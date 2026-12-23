//! JSON-RPC server exposing an Ethereum-compatible API over the chain.

use std::net::SocketAddr;
use std::sync::Arc;

use jsonrpsee::server::{RpcModule, Server, ServerHandle};
use jsonrpsee::types::error::ErrorObjectOwned;
use serde_json::{json, Value};

use alloy_primitives::{Address, B256, U256};
use unicrium_consensus::{next_base_fee, Chain};
use unicrium_evm::{CallEnv, ExecutionResult, Executor, StateOverlay};
use unicrium_types::{decode_raw_transaction, BLOCK_GAS_LIMIT, STAKING_ADDRESS};

/// Log scans and state proofs read a lot of data per request: only a few run at once, so that RPC users
/// cannot take the machine away from consensus.
const MAX_HEAVY_CALLS: usize = 6;
static HEAVY_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct HeavySlot;

impl Drop for HeavySlot {
    fn drop(&mut self) {
        HEAVY_CALLS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn heavy_slot() -> Result<HeavySlot, ErrorObjectOwned> {
    // wait a little for a free slot, then ask the caller to retry
    for _ in 0..100 {
        let r = HEAVY_CALLS.fetch_update(std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire, |n| {
            (n < MAX_HEAVY_CALLS).then_some(n + 1)
        });
        if r.is_ok() {
            return Ok(HeavySlot);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err(ErrorObjectOwned::owned(-32005, "the node is busy, try again", None::<()>))
}

/// Priority fee (tip) suggested to wallets: 1 gwei. Base fees here are tiny,
/// so this dominates the price but still costs only 0.000021 UNM per transfer.
const SUGGESTED_TIP: u128 = 1_000_000_000;

/// Max requests in one JSON-RPC batch. Unlimited batches let one HTTP request
/// (one hit on nginx's rate limit) carry thousands of eth_calls.
const MAX_BATCH_REQUESTS: u32 = 50;

use crate::hexfmt::*;
use crate::serialize::{block_to_json, receipt_to_json, tx_to_json};

/// Build the RPC module backed by `chain`.
pub fn build_module(chain: Chain) -> RpcModule<Chain> {
    let mut module = RpcModule::new(chain);

    module
        .register_method("web3_clientVersion", |_params, _ctx, _| {
            Ok::<_, ErrorObjectOwned>(json!("unicrium/0.1.0"))
        })
        .unwrap();

    module
        .register_method("net_version", |_p, _ctx, _| {
            Ok::<_, ErrorObjectOwned>(json!(unicrium_types::chain_id().to_string()))
        })
        .unwrap();

    module
        .register_method("eth_chainId", |_p, _ctx, _| {
            Ok::<_, ErrorObjectOwned>(json!(quantity(unicrium_types::chain_id())))
        })
        .unwrap();

    module
        .register_method("eth_blockNumber", |_p, chain, _| {
            let n = chain.head_number().map_err(internal)?;
            Ok::<_, ErrorObjectOwned>(json!(quantity(n)))
        })
        .unwrap();

    module
        .register_method("eth_gasPrice", |_p, chain, _| {
            // Legacy-tx price that will be accepted in the next block: its
            // base fee plus the suggested tip.
            let head = chain.head_block().map_err(internal)?;
            let price = next_base_fee(&head).saturating_add(SUGGESTED_TIP);
            Ok::<_, ErrorObjectOwned>(json!(quantity_u128(price)))
        })
        .unwrap();

    module
        .register_method("eth_maxPriorityFeePerGas", |_p, _chain, _| {
            Ok::<_, ErrorObjectOwned>(json!(quantity_u128(SUGGESTED_TIP)))
        })
        .unwrap();

    module
        .register_blocking_method("eth_feeHistory", |params, chain, _| {
            // params: [blockCount, newestBlock, rewardPercentiles?]
            let mut seq = params.sequence();
            let count_v: Value = seq.next().map_err(|_| invalid_params("blockCount"))?;
            let newest_s: String = seq.next().map_err(|_| invalid_params("newestBlock"))?;
            let percentiles: Option<Vec<f64>> =
                seq.optional_next().map_err(|_| invalid_params("rewardPercentiles"))?;
            // At most 100 percentiles, each 0..=100 and increasing (as geth); unbounded lists
            // made one request allocate gigabytes.
            if let Some(p) = &percentiles {
                if p.len() > 100 || p.iter().any(|x| !(0.0..=100.0).contains(x)) || p.windows(2).any(|w| w[1] < w[0]) {
                    return Err(invalid_params("rewardPercentiles: at most 100 increasing values between 0 and 100"));
                }
            }
            let count = match &count_v {
                Value::Number(n) => n.as_u64().unwrap_or(0),
                Value::String(s) => parse_quantity(s).map_err(invalid_params)?,
                _ => return Err(invalid_params("blockCount")),
            }
            .clamp(1, 1024);
            let newest = resolve_block_number(&chain, &newest_s).map_err(invalid_params)?;
            let oldest = newest.saturating_sub(count - 1);
            let mut base_fees = Vec::new();
            let mut ratios = Vec::new();
            let mut rewards = Vec::new();
            let mut last = None;
            for n in oldest..=newest {
                let Some(b) = chain.blocks().get_block_by_number(n).map_err(internal)? else {
                    break;
                };
                base_fees.push(json!(quantity_u128(b.header.base_fee_per_gas)));
                ratios.push(json!(b.header.gas_used as f64 / b.header.gas_limit.max(1) as f64));
                if let Some(p) = &percentiles {
                    rewards.push(json!(p.iter().map(|_| quantity_u128(SUGGESTED_TIP)).collect::<Vec<_>>()));
                }
                last = Some(b);
            }
            // One extra entry: the base fee of the block after `newest`.
            if let Some(b) = &last {
                base_fees.push(json!(quantity_u128(next_base_fee(b))));
            }
            let mut out = json!({
                "oldestBlock": quantity(oldest),
                "baseFeePerGas": base_fees,
                "gasUsedRatio": ratios,
            });
            if percentiles.is_some() {
                out["reward"] = json!(rewards);
            }
            Ok::<_, ErrorObjectOwned>(out)
        })
        .unwrap();

    module
        .register_blocking_method("eth_estimateGas", |params, chain, _| {
            // params: [{ from?, to?, data?, value?, gas? }, block?]
            // The block argument is optional; wallets often send only [call].
            let mut seq = params.sequence();
            let call: Value = seq.next().map_err(|_| invalid_params("expected [callObject, block?]"))?;
            let _block: Option<String> = seq.optional_next().map_err(|_| invalid_params("block"))?;
            let req = parse_call_object(&call)?;

            // Staking actions bypass the EVM and cost exactly the intrinsic
            // gas the mempool requires.
            if req.to == Some(STAKING_ADDRESS) {
                let data_gas: u64 = req.data.iter().map(|b| if *b == 0 { 4 } else { 16 }).sum();
                return Ok(json!(quantity(21_000 + data_gas)));
            }

            let cap = req.gas.unwrap_or(BLOCK_GAS_LIMIT).min(BLOCK_GAS_LIMIT);
            let ctx = call_env(&chain)?;
            let run = |gas: u64| -> Result<ExecutionResult, ErrorObjectOwned> {
                let mut overlay = StateOverlay::new(chain.state().clone());
                Executor::default()
                    .simulate(&mut overlay, ctx.clone(), req.from, req.to, req.data.clone(), req.value, gas)
                    .map_err(|e| ErrorObjectOwned::owned(-32000, e.to_string(), None::<()>))
            };

            // At the cap: if it fails here it fails at any gas.
            let first = run(cap)?;
            let used = match &first {
                ExecutionResult::Success { gas_used, .. } => *gas_used,
                ExecutionResult::Revert { output, .. } => return Err(revert_error(output.as_ref())),
                ExecutionResult::Halt { reason, .. } => {
                    return Err(ErrorObjectOwned::owned(
                        -32000,
                        format!("gas required exceeds allowance ({cap}): {reason:?}"),
                        None::<()>,
                    ))
                }
            };
            // gas_used can be below what the call needs (EIP-150 keeps 1/64
            // back for sub-calls, refunds are subtracted), so binary-search the
            // smallest limit that still succeeds, to within ~1.5%.
            // Most calls (plain transfers, simple contract calls) succeed at
            // exactly the gas they used; only search when that isn't enough.
            if matches!(run(used)?, ExecutionResult::Success { .. }) {
                return Ok(json!(quantity(used)));
            }
            let (mut lo, mut hi) = (used, cap);
            while hi - lo > (hi / 64).max(1) {
                let mid = lo + (hi - lo) / 2;
                match run(mid)? {
                    ExecutionResult::Success { .. } => hi = mid,
                    _ => lo = mid,
                }
            }
            Ok::<_, ErrorObjectOwned>(json!(quantity(hi)))
        })
        .unwrap();

    module
        .register_method("eth_syncing", |_p, _chain, _| Ok::<_, ErrorObjectOwned>(json!(false)))
        .unwrap();

    module
        .register_method("net_listening", |_p, _chain, _| Ok::<_, ErrorObjectOwned>(json!(true)))
        .unwrap();

    module
        .register_method("eth_accounts", |_p, _chain, _| {
            Ok::<_, ErrorObjectOwned>(json!(Vec::<String>::new()))
        })
        .unwrap();

    module
        .register_method("eth_getBalance", |params, chain, _| {
            let (addr_s, _block): (String, Option<String>) =
                params.parse().map_err(|_| invalid_params("expected [address, block]"))?;
            let addr = parse_address(&addr_s).map_err(invalid_params)?;
            let acct = chain
                .state()
                .get_account(&addr)
                .map_err(internal)?
                .unwrap_or_default();
            Ok::<_, ErrorObjectOwned>(json!(quantity_u256(acct.balance)))
        })
        .unwrap();

    module
        .register_method("eth_getTransactionCount", |params, chain, _| {
            let (addr_s, block): (String, Option<String>) =
                params.parse().map_err(|_| invalid_params("expected [address, block]"))?;
            let addr = parse_address(&addr_s).map_err(invalid_params)?;
            let acct = chain
                .state()
                .get_account(&addr)
                .map_err(internal)?
                .unwrap_or_default();
            // "pending" counts this sender's transactions waiting in the pool,
            // so wallets that send several in a row do not reuse a nonce.
            let n = if block.as_deref() == Some("pending") { chain.mempool().next_nonce(&addr, acct.nonce) } else { acct.nonce };
            Ok::<_, ErrorObjectOwned>(json!(quantity(n)))
        })
        .unwrap();

    module
        .register_method("unicrium_getStake", |params, chain, _| {
            let (addr_s,): (String,) = params
                .parse()
                .map_err(|_| invalid_params("expected [address]"))?;
            let addr = parse_address(&addr_s).map_err(invalid_params)?;
            let info = chain.state().get_stake(&addr).map_err(internal)?.unwrap_or_default();
            Ok::<_, ErrorObjectOwned>(json!({
                "staked": quantity_u256(info.staked),
                "jailed": info.jailed,
                "unbonding": quantity_u256(info.unbonding_amount),
                "missedBlocks": info.missed_blocks,
                // BFT liveness in the current window (FAIR-1: judged every 1,000 blocks; a validator
                // eligible for >= 500 that signed < 10% is jailed). From the signer lists in blocks.
                "windowSigned": info.window_signed,
                "windowEligible": info.window_eligible,
                "consensusPubkey": info.consensus_pubkey.map(|pk| {
                    format!("0x{}", pk.iter().map(|b| format!("{b:02x}")).collect::<String>())
                }),
            }))
        })
        .unwrap();

    module
        .register_method("unicrium_getValidatorSnapshot", |params, chain, _| {
            let (height,): (u64,) = params
                .parse()
                .map_err(|_| invalid_params("expected [height]"))?;
            match chain.validator_snapshot(height).map_err(internal)? {
                Some(list) => {
                    let out: Vec<_> = list
                        .iter()
                        .map(|e| {
                            json!({
                                "pubkey": format!(
                                    "0x{}",
                                    e.pubkey.iter().map(|b| format!("{b:02x}")).collect::<String>()
                                ),
                                "power": e.power,
                            })
                        })
                        .collect();
                    Ok::<_, ErrorObjectOwned>(json!(out))
                }
                None => Ok(json!(null)),
            }
        })
        .unwrap();

    // Light clients: everything needed to check a block against a trusted validator set. The client
    // re-hashes `headerRlp` (keccak256 = block hash), checks that the commit certificate (protobuf,
    // as stored) carries Ed25519 precommits of more than 2/3 of `validators` for that hash, and then
    // trusts the header's state root for eth_getProof answers.
    module
        .register_blocking_method("unicrium_getLightBlock", |params, chain, _| {
            let (tag,): (String,) = params.parse().map_err(|_| invalid_params("expected [blockNumber | \"latest\"]"))?;
            let number = resolve_block_number(&chain, &tag).map_err(invalid_params)?;
            let hx = |b: &[u8]| format!("0x{}", hex::encode(b));
            let Some(block) = chain.blocks().get_block_by_number(number).map_err(internal)? else {
                return Ok::<_, ErrorObjectOwned>(json!(null));
            };
            let cert = chain.commit_certificate(number).map_err(internal)?;
            let validators: Vec<_> = chain
                .validator_snapshot(number)
                .map_err(internal)?
                .unwrap_or_default()
                .iter()
                .map(|e| json!({ "pubkey": hx(&e.pubkey), "power": e.power }))
                .collect();
            Ok(json!({
                "number": format!("0x{number:x}"),
                "hash": hx(block.header.hash().as_slice()),
                "headerRlp": hx(&block.header.rlp()),
                "certificate": cert.as_deref().map(hx),
                "validators": validators,
            }))
        })
        .unwrap();

    // EIP-1186 proofs against the head state (only "latest"; past states are not kept). Extra
    // fields: blockNumber/blockHash/stateRoot tell which header's state root the proof is for.
    module
        .register_blocking_method("eth_getProof", |params, chain, _| {
            let (address, slots, tag): (Address, Vec<B256>, String) =
                params.parse().map_err(|_| invalid_params("expected [address, [slots], \"latest\"]"))?;
            if !matches!(tag.as_str(), "latest" | "pending" | "safe" | "finalized") {
                let n = resolve_block_number(&chain, &tag).map_err(invalid_params)?;
                if n != chain.head_number().map_err(internal)? {
                    return Err(invalid_params("only the latest state can be proven"));
                }
            }
            if slots.len() > 64 {
                return Err(invalid_params("at most 64 storage slots"));
            }
            let _busy = heavy_slot()?;
            let hx = |b: &[u8]| format!("0x{}", hex::encode(b));
            // the head can move while the proof is built: retry until the proof matches a header
            for _ in 0..5 {
                let head = chain.head_block().map_err(internal)?;
                let p = chain.state().proof(&address, &slots).map_err(internal)?;
                if p.state_root != head.header.state_root {
                    continue;
                }
                let acct = p.account.clone().unwrap_or_default();
                return Ok(json!({
                    "address": address,
                    "accountProof": p.account_proof.iter().map(|n| hx(n)).collect::<Vec<_>>(),
                    "balance": format!("0x{:x}", acct.balance),
                    "codeHash": if p.account.is_some() { hx(acct.code_hash.as_slice()) } else { hx(alloy_primitives::keccak256([]).as_slice()) },
                    "nonce": format!("0x{:x}", acct.nonce),
                    "storageHash": hx(p.storage_root.as_slice()),
                    "storageProof": p.storage.iter().map(|(k, v, proof)| json!({
                        "key": hx(k.as_slice()),
                        "value": format!("0x{v:x}"),
                        "proof": proof.iter().map(|n| hx(n)).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                    "blockNumber": format!("0x{:x}", head.header.number),
                    "blockHash": hx(head.header.hash().as_slice()),
                    "stateRoot": hx(p.state_root.as_slice()),
                }));
            }
            Err(internal("the head kept moving; try again"))
        })
        .unwrap();

    module
        .register_method("unicrium_getValidators", |_p, chain, _| {
            let vset = chain.validators();
            let list: Vec<_> = vset
                .validators()
                .map(|(addr, stake)| json!({
                    "address": format!("{addr:?}"),
                    "stake": quantity_u256(*stake),
                }))
                .collect();
            Ok::<_, ErrorObjectOwned>(json!(list))
        })
        .unwrap();

    module
        .register_method("unicrium_stakingInfo", |_p, chain, _| {
            let vset = chain.validators();
            let count = vset.len();
            let total = vset.total_stake();
            Ok::<_, ErrorObjectOwned>(json!({
                "validatorCount": count,
                "totalStake": quantity_u256(total),
            }))
        })
        .unwrap();

    module
        .register_method("eth_getCode", |params, chain, _| {
            let (addr_s, _block): (String, Option<String>) =
                params.parse().map_err(|_| invalid_params("expected [address, block]"))?;
            let addr = parse_address(&addr_s).map_err(invalid_params)?;
            let acct = chain
                .state()
                .get_account(&addr)
                .map_err(internal)?
                .unwrap_or_default();
            let code = chain.state().get_code(&acct.code_hash).map_err(internal)?;
            Ok::<_, ErrorObjectOwned>(json!(bytes_to_data(&code)))
        })
        .unwrap();

    module
        .register_blocking_method("eth_call", |params, chain, _| {
            // params: [{ to, data, from?, value? }, block?]
            let mut seq = params.sequence();
            let call: Value = seq.next().map_err(|_| invalid_params("expected [callObject, block?]"))?;
            let _block: Option<String> = seq.optional_next().map_err(|_| invalid_params("block"))?;
            let req = parse_call_object(&call)?;
            if req.to.is_none() {
                return Err(invalid_params("missing 'to'"));
            }
            // Simulate in the block after head, with the same PREVRANDAO
            // derivation (parent hash) and hardfork the chain itself uses.
            let ctx = call_env(&chain)?;
            let gas = req.gas.unwrap_or(BLOCK_GAS_LIMIT).min(BLOCK_GAS_LIMIT);
            let mut overlay = StateOverlay::new(chain.state().clone());
            let result = Executor::default()
                .simulate(&mut overlay, ctx, req.from, req.to, req.data, req.value, gas)
                .map_err(internal)?;
            match result {
                ExecutionResult::Success { output, .. } => {
                    Ok::<_, ErrorObjectOwned>(json!(data(output.data().as_ref())))
                }
                ExecutionResult::Revert { output, .. } => Err(revert_error(output.as_ref())),
                ExecutionResult::Halt { reason, .. } => Err(ErrorObjectOwned::owned(
                    -32000,
                    format!("execution halted: {reason:?}"),
                    None::<()>,
                )),
            }
        })
        .unwrap();

    module
        .register_method("eth_getStorageAt", |params, chain, _| {
            let (addr_s, slot_s, _block): (String, String, Option<String>) = params
                .parse()
                .map_err(|_| invalid_params("expected [address, slot, block]"))?;
            let addr = parse_address(&addr_s).map_err(invalid_params)?;
            let slot_bytes = parse_data(&slot_s).map_err(invalid_params)?;
            let mut arr = [0u8; 32];
            let off = 32usize.saturating_sub(slot_bytes.len());
            arr[off..].copy_from_slice(&slot_bytes[slot_bytes.len().saturating_sub(32)..]);
            let slot = alloy_primitives::U256::from_be_bytes(arr);
            let value = chain.state().get_storage(&addr, &slot).map_err(internal)?;
            Ok::<_, ErrorObjectOwned>(json!(b256(&alloy_primitives::B256::from(value.to_be_bytes::<32>()))))
        })
        .unwrap();

    module
        .register_blocking_method("eth_getBlockByNumber", |params, chain, _| {
            let (block_s, full): (String, bool) = params
                .parse()
                .map_err(|_| invalid_params("expected [block, full]"))?;
            let number = resolve_block_number(&chain, &block_s).map_err(invalid_params)?;
            match chain.blocks().get_block_by_number(number).map_err(internal)? {
                Some(b) => Ok::<_, ErrorObjectOwned>(block_to_json(&b, full)),
                None => Ok(Value::Null),
            }
        })
        .unwrap();

    module
        .register_blocking_method("eth_getBlockByHash", |params, chain, _| {
            let (hash_s, full): (String, bool) = params
                .parse()
                .map_err(|_| invalid_params("expected [hash, full]"))?;
            let hash = parse_b256(&hash_s).map_err(invalid_params)?;
            match chain.blocks().get_block_by_hash(&hash).map_err(internal)? {
                Some(b) => Ok::<_, ErrorObjectOwned>(block_to_json(&b, full)),
                None => Ok(Value::Null),
            }
        })
        .unwrap();

    module
        .register_blocking_method("eth_getTransactionByHash", |params, chain, _| {
            let (hash_s,): (String,) =
                params.parse().map_err(|_| invalid_params("expected [hash]"))?;
            let hash = parse_b256(&hash_s).map_err(invalid_params)?;
            let block_hash = match chain.blocks().block_hash_for_tx(&hash).map_err(internal)? {
                Some(h) => h,
                // Not in a block yet: a pooled tx is reported as pending (wallets
                // poll this; an unknown hash looked like a dropped tx).
                None => {
                    return Ok::<_, ErrorObjectOwned>(
                        chain.mempool().get(&hash).map(|tx| tx_to_json(&tx, None, None, None)).unwrap_or(Value::Null),
                    )
                }
            };
            let block = match chain.blocks().get_block_by_hash(&block_hash).map_err(internal)? {
                Some(b) => b,
                None => return Ok(Value::Null),
            };
            for (i, tx) in block.transactions.iter().enumerate() {
                if tx.hash() == hash {
                    return Ok(tx_to_json(
                        tx,
                        Some(&block_hash),
                        Some(block.header.number),
                        Some(i as u64),
                    ));
                }
            }
            Ok(Value::Null)
        })
        .unwrap();

    module
        .register_blocking_method("eth_getLogs", |params, chain, _| {
            let (filter_v,): (Value,) = params.parse().map_err(|_| invalid_params("expected [filter]"))?;
            let filter = crate::logs::Filter::parse(&filter_v).map_err(invalid_params)?;
            let _busy = heavy_slot()?;
            let (mut out, mut size) = (vec![], 0usize);
            if let Some(h) = filter_v.get("blockHash").and_then(|v| v.as_str()) {
                if filter_v.get("fromBlock").is_some() || filter_v.get("toBlock").is_some() {
                    return Err(invalid_params("blockHash cannot be combined with fromBlock/toBlock"));
                }
                let hash = parse_b256(h).map_err(invalid_params)?;
                let block = chain.blocks().get_block_by_hash(&hash).map_err(internal)?.ok_or_else(|| invalid_params("unknown block"))?;
                let receipts = chain.blocks().get_receipts(&hash).map_err(internal)?;
                crate::logs::block_logs(&filter, &receipts, &hash, block.header.number, &mut out, &mut size).map_err(|e| ErrorObjectOwned::owned(-32005, e, None::<()>))?;
                return Ok::<_, ErrorObjectOwned>(Value::Array(out));
            }
            let tag = |k: &str| filter_v.get(k).and_then(|v| v.as_str()).unwrap_or("latest").to_string();
            let head = chain.head_number().map_err(internal)?;
            let from = resolve_block_number(&chain, &tag("fromBlock")).map_err(invalid_params)?;
            let to = resolve_block_number(&chain, &tag("toBlock")).map_err(invalid_params)?.min(head);
            if from > to {
                return Ok(Value::Array(out));
            }
            if to - from >= crate::logs::MAX_RANGE {
                return Err(ErrorObjectOwned::owned(-32005, format!("block range larger than {}; split the query", crate::logs::MAX_RANGE), None::<()>));
            }
            for n in from..=to {
                let Some(hash) = chain.blocks().canonical_hash(n).map_err(internal)? else { continue };
                let receipts = chain.blocks().get_receipts(&hash).map_err(internal)?;
                if receipts.iter().all(|r| r.logs.is_empty()) {
                    continue;
                }
                crate::logs::block_logs(&filter, &receipts, &hash, n, &mut out, &mut size).map_err(|e| ErrorObjectOwned::owned(-32005, e, None::<()>))?;
            }
            Ok(Value::Array(out))
        })
        .unwrap();

    // Polling filters (ethers' contract.on uses these).
    fn logs_between(chain: &Chain, filter: &crate::logs::Filter, from: u64, to: u64) -> Result<Vec<Value>, ErrorObjectOwned> {
        let _busy = heavy_slot()?;
        let (mut out, mut size) = (vec![], 0usize);
        for n in from..=to {
            let Some(hash) = chain.blocks().canonical_hash(n).map_err(internal)? else { continue };
            let receipts = chain.blocks().get_receipts(&hash).map_err(internal)?;
            if receipts.iter().all(|r| r.logs.is_empty()) {
                continue;
            }
            crate::logs::block_logs(filter, &receipts, &hash, n, &mut out, &mut size).map_err(|e| ErrorObjectOwned::owned(-32005, e, None::<()>))?;
        }
        Ok(out)
    }
    fn filter_id(params: jsonrpsee::types::Params) -> Result<u64, ErrorObjectOwned> {
        let (id,): (String,) = params.parse().map_err(|_| invalid_params("expected [filterId]"))?;
        parse_quantity(&id).map_err(invalid_params)
    }

    module
        .register_method("eth_newFilter", |params, chain, _| {
            let (filter_v,): (Value,) = params.parse().map_err(|_| invalid_params("expected [filter]"))?;
            let filter = crate::logs::Filter::parse(&filter_v).map_err(invalid_params)?;
            let head = chain.head_number().map_err(internal)?;
            let num = |k: &str| -> Result<Option<u64>, ErrorObjectOwned> {
                match filter_v.get(k).and_then(|v| v.as_str()) {
                    None | Some("latest") | Some("pending") => Ok(None),
                    Some(t) => resolve_block_number(&chain, t).map(Some).map_err(invalid_params),
                }
            };
            let (from, to) = (num("fromBlock")?, num("toBlock")?);
            if let Some(f) = from {
                if head.saturating_sub(f) >= crate::logs::MAX_RANGE {
                    return Err(ErrorObjectOwned::owned(-32005, format!("fromBlock more than {} blocks back", crate::logs::MAX_RANGE), None::<()>));
                }
            }
            let id = crate::logs::install(crate::logs::Kind::Logs { filter, from, to }, head).map_err(|e| ErrorObjectOwned::owned(-32005, e, None::<()>))?;
            Ok::<_, ErrorObjectOwned>(json!(quantity(id)))
        })
        .unwrap();

    module
        .register_method("eth_newBlockFilter", |_params, chain, _| {
            let head = chain.head_number().map_err(internal)?;
            let id = crate::logs::install(crate::logs::Kind::Blocks, head).map_err(|e| ErrorObjectOwned::owned(-32005, e, None::<()>))?;
            Ok::<_, ErrorObjectOwned>(json!(quantity(id)))
        })
        .unwrap();

    module
        .register_method("eth_uninstallFilter", |params, _chain, _| {
            let id = filter_id(params)?;
            Ok::<_, ErrorObjectOwned>(json!(crate::logs::filters().lock().unwrap().remove(&id).is_some()))
        })
        .unwrap();

    module
        .register_blocking_method("eth_getFilterChanges", |params, chain, _| {
            let id = filter_id(params)?;
            let head = chain.head_number().map_err(internal)?;
            // Take what we need under the lock, scan without it.
            let (kind_is_blocks, filter, start, end) = {
                let mut m = crate::logs::filters().lock().unwrap();
                let Some(f) = m.get_mut(&id) else { return Err(ErrorObjectOwned::owned(-32000, "filter not found", None::<()>)) };
                f.touched = std::time::Instant::now();
                let start = f.next;
                match &f.kind {
                    crate::logs::Kind::Blocks => { f.next = head + 1; (true, None, start, head) }
                    crate::logs::Kind::Logs { filter, to, .. } => {
                        let end = to.map_or(head, |t| t.min(head)).min(start + crate::logs::MAX_RANGE - 1);
                        f.next = end.max(start.saturating_sub(1)) + 1;
                        (false, Some(crate::logs::Filter { addresses: filter.addresses.clone(), topics: filter.topics.clone() }), start, end)
                    }
                }
            };
            if start > end {
                return Ok::<_, ErrorObjectOwned>(json!([]));
            }
            if kind_is_blocks {
                let mut out = vec![];
                for n in start..=end {
                    if let Some(h) = chain.blocks().canonical_hash(n).map_err(internal)? { out.push(json!(b256(&h))); }
                }
                return Ok(Value::Array(out));
            }
            Ok(Value::Array(logs_between(&chain, filter.as_ref().unwrap(), start, end)?))
        })
        .unwrap();

    module
        .register_blocking_method("eth_getFilterLogs", |params, chain, _| {
            let id = filter_id(params)?;
            let head = chain.head_number().map_err(internal)?;
            let (filter, from, to) = {
                let mut m = crate::logs::filters().lock().unwrap();
                let Some(f) = m.get_mut(&id) else { return Err(ErrorObjectOwned::owned(-32000, "filter not found", None::<()>)) };
                f.touched = std::time::Instant::now();
                match &f.kind {
                    crate::logs::Kind::Logs { filter, from, to } => (crate::logs::Filter { addresses: filter.addresses.clone(), topics: filter.topics.clone() }, from.unwrap_or(head), to.map_or(head, |t| t.min(head))),
                    crate::logs::Kind::Blocks => return Err(invalid_params("not a log filter")),
                }
            };
            if from > to { return Ok::<_, ErrorObjectOwned>(json!([])); }
            if to - from >= crate::logs::MAX_RANGE {
                return Err(ErrorObjectOwned::owned(-32005, format!("block range larger than {}", crate::logs::MAX_RANGE), None::<()>));
            }
            Ok(Value::Array(logs_between(&chain, &filter, from, to)?))
        })
        .unwrap();

    module
        .register_blocking_method("eth_getTransactionReceipt", |params, chain, _| {
            let (hash_s,): (String,) =
                params.parse().map_err(|_| invalid_params("expected [hash]"))?;
            let hash = parse_b256(&hash_s).map_err(invalid_params)?;
            let block_hash = match chain.blocks().block_hash_for_tx(&hash).map_err(internal)? {
                Some(h) => h,
                None => return Ok::<_, ErrorObjectOwned>(Value::Null),
            };
            let block = match chain.blocks().get_block_by_hash(&block_hash).map_err(internal)? {
                Some(b) => b,
                None => return Ok(Value::Null),
            };
            let receipts = chain.blocks().get_receipts(&block_hash).map_err(internal)?;
            for (i, r) in receipts.iter().enumerate() {
                if r.tx_hash == hash {
                    let tx = block.transactions.get(i);
                    let from = tx.and_then(|t| t.recover_signer().ok());
                    let to = tx.and_then(|t| t.to);
                    return Ok(receipt_to_json(
                        r,
                        &block_hash,
                        block.header.number,
                        i as u64,
                        from.as_ref(),
                        to.as_ref(),
                        crate::logs::first_log_index(&receipts, i),
                    ));
                }
            }
            Ok(Value::Null)
        })
        .unwrap();

    module
        .register_method("eth_sendRawTransaction", |params, chain, _| {
            let (raw_s,): (String,) =
                params.parse().map_err(|_| invalid_params("expected [rawTx]"))?;
            let raw = parse_data(&raw_s).map_err(invalid_params)?;
            let tx = decode_raw_transaction(&raw)
                .map_err(|e| invalid_params(format!("decode: {e}")))?;
            let hash = tx.hash();
            chain
                .submit_transaction(tx)
                .map_err(|e| invalid_params(format!("rejected: {e}")))?;
            Ok::<_, ErrorObjectOwned>(json!(b256(&hash)))
        })
        .unwrap();

    module
        .register_blocking_method("eth_getBlockTransactionCountByNumber", |params, chain, _| {
            let (block_s,): (String,) =
                params.parse().map_err(|_| invalid_params("expected [block]"))?;
            let number = resolve_block_number(&chain, &block_s).map_err(invalid_params)?;
            let count = chain
                .blocks()
                .get_block_by_number(number)
                .map_err(internal)?
                .map(|b| b.transactions.len() as u64)
                .unwrap_or(0);
            Ok::<_, ErrorObjectOwned>(json!(quantity(count)))
        })
        .unwrap();

    // ---- transaction pool (geth-compatible) ----
    // pending: can run now; queued: waits for an earlier nonce of its sender
    // (dropped after mempool::QUEUED_TTL).
    module
        .register_blocking_method("txpool_content", |_p, chain, _| {
            let mut pending = serde_json::Map::new();
            let mut queued = serde_json::Map::new();
            for e in chain.mempool().entries() {
                let side = if e.ready { &mut pending } else { &mut queued };
                let by_nonce = side.entry(address(&e.sender)).or_insert_with(|| json!({}));
                by_nonce[e.tx.nonce.to_string()] = tx_to_json(&e.tx, None, None, None);
            }
            Ok::<_, ErrorObjectOwned>(json!({ "pending": pending, "queued": queued }))
        })
        .unwrap();

    module
        .register_blocking_method("txpool_status", |_p, chain, _| {
            let entries = chain.mempool().entries();
            let ready = entries.iter().filter(|e| e.ready).count() as u64;
            Ok::<_, ErrorObjectOwned>(json!({
                "pending": quantity(ready),
                "queued": quantity(entries.len() as u64 - ready),
            }))
        })
        .unwrap();

    module
}

/// Most subscriptions one WebSocket connection may hold.
const MAX_SUBS_PER_CONNECTION: u32 = 64;

/// Start the JSON-RPC server on `addr` and return a handle (drop/stop to shut
/// down).
pub async fn serve(chain: Chain, addr: SocketAddr) -> std::io::Result<ServerHandle> {
    let server = Server::builder()
        .set_batch_request_config(jsonrpsee::server::BatchRequestConfig::Limit(MAX_BATCH_REQUESTS))
        .max_subscriptions_per_connection(MAX_SUBS_PER_CONNECTION)
        // A raw tx is at most ~250 KB hex (mempool cap); 2 MB leaves room for batches.
        .max_request_body_size(2 * 1024 * 1024)
        .max_response_body_size(16 * 1024 * 1024)
        .max_connections(400)
        .build(addr)
        .await?;
    let hub = crate::subs::start(chain.clone());
    let mut module = build_module(chain);
    crate::subs::register(&mut module, hub);
    let handle = server.start(module);
    Ok(handle)
}

/// A parsed `eth_call` / `eth_estimateGas` call object.
struct CallRequest {
    from: Address,
    to: Option<Address>,
    data: Vec<u8>,
    value: U256,
    gas: Option<u64>,
}

fn parse_call_object(call: &Value) -> Result<CallRequest, ErrorObjectOwned> {
    let addr = |k: &str| -> Result<Option<Address>, ErrorObjectOwned> {
        match call.get(k).and_then(|v| v.as_str()) {
            Some(s) => parse_address(s).map(Some).map_err(invalid_params),
            None => Ok(None),
        }
    };
    let data = call
        .get("data")
        .or_else(|| call.get("input"))
        .and_then(|v| v.as_str())
        .map(parse_data)
        .transpose()
        .map_err(invalid_params)?
        .unwrap_or_default();
    let value = match call.get("value").and_then(|v| v.as_str()) {
        Some(s) => U256::from_str_radix(s.trim_start_matches("0x"), 16)
            .map_err(|e| invalid_params(format!("value: {e}")))?,
        None => U256::ZERO,
    };
    let gas = match call.get("gas").and_then(|v| v.as_str()) {
        Some(s) => Some(parse_quantity(s).map_err(invalid_params)?),
        None => None,
    };
    Ok(CallRequest {
        from: addr("from")?.unwrap_or_default(),
        to: addr("to")?,
        data,
        value,
        gas,
    })
}

/// Simulation context: the block after head, with the same PREVRANDAO
/// derivation (parent hash) real blocks use.
fn call_env(chain: &Chain) -> Result<CallEnv, ErrorObjectOwned> {
    let head = chain.head_block().map_err(internal)?;
    Ok(CallEnv {
        number: head.header.number + 1,
        timestamp: head.header.timestamp,
        prevrandao: head.hash(),
    })
}

/// Ethereum's convention for a reverted call: code 3, revert data in `data`
/// (wallets decode `Error(string)` from it to show the reason).
fn revert_error(output: &[u8]) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(3, "execution reverted", Some(data(output)))
}

fn resolve_block_number(chain: &Chain, tag: &str) -> Result<u64, String> {
    match tag {
        "latest" | "pending" | "safe" | "finalized" => {
            chain.head_number().map_err(|e| e.to_string())
        }
        "earliest" => Ok(0),
        other => parse_quantity(other),
    }
}

fn internal<E: std::fmt::Display>(e: E) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32603, format!("internal error: {e}"), None::<()>)
}

fn invalid_params<E: std::fmt::Display>(e: E) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32602, format!("invalid params: {e}"), None::<()>)
}

// Helper to turn a U256 into a B256 for storage-slot responses.
trait IntoB256 {
    fn into(self) -> alloy_primitives::B256;
}
impl IntoB256 for alloy_primitives::U256 {
    fn into(self) -> alloy_primitives::B256 {
        alloy_primitives::B256::from(self.to_be_bytes::<32>())
    }
}

// Keep Arc import meaningful for downstream linkers using the module type.
#[allow(unused)]
type _ChainArc = Arc<Chain>;

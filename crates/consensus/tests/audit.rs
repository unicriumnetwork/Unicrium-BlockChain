//! Regression tests for the Nov 2026 audit findings. Each test reproduced
//! the bug against the pre-fix code and passes after its fix.
use std::collections::BTreeMap;
use std::sync::Arc;

use alloy_primitives::{keccak256, Address, Bytes, U256};
use k256::ecdsa::SigningKey;
use unicrium_consensus::{Chain, GenesisAccount, GenesisConfig, ValidatorSet};
use unicrium_mempool::Mempool;
use unicrium_storage::{BlockStore, Database, StateDb};
use unicrium_types::{Signature, Transaction, TxKind, TxRequest, CHAIN_ID, WEI_PER_UNM};

const TS: u64 = 1_704_067_200;

fn key() -> SigningKey {
    SigningKey::from_slice(&[7u8; 32]).unwrap()
}

fn addr(k: &SigningKey) -> Address {
    let enc = k.verifying_key().to_encoded_point(false);
    Address::from_slice(&keccak256(&enc.as_bytes()[1..])[12..])
}

/// Block signer for chains without a validator set.
fn proposer() -> SigningKey {
    SigningKey::from_slice(&[9u8; 32]).unwrap()
}

/// A chain with one funded account and no validator set.
fn chain(funded: Address, bal: U256) -> Chain {
    let db = Database::open(tempfile::tempdir().unwrap().into_path()).unwrap();
    let state = StateDb::new(db.clone());
    let blocks = BlockStore::new(db);
    let mut alloc = BTreeMap::new();
    alloc.insert(funded, GenesisAccount::Balance(bal));
    GenesisConfig { timestamp: TS, alloc, ..Default::default() }
        .initialize(&state, &blocks)
        .unwrap();
    let pool = Arc::new(Mempool::new(state.clone()));
    Chain::new(state, blocks, pool, ValidatorSet::new())
}

fn legacy_tx(
    k: &SigningKey,
    nonce: u64,
    to: Option<Address>,
    value: U256,
    input: Vec<u8>,
    gas: u64,
    gas_price: u128,
) -> Transaction {
    let req = TxRequest {
        kind: TxKind::Legacy { gas_price },
        chain_id: CHAIN_ID,
        nonce,
        gas_limit: gas,
        to,
        value,
        input: Bytes::from(input),
    };
    let (sig, rec) = k.sign_prehash_recoverable(req.signing_hash().as_slice()).unwrap();
    Transaction {
        kind: req.kind.clone(),
        chain_id: req.chain_id,
        nonce,
        gas_limit: gas,
        to,
        value,
        input: req.input.clone(),
        signature: Signature {
            r: U256::from_be_slice(&sig.r().to_bytes()),
            s: U256::from_be_slice(&sig.s().to_bytes()),
            y_parity: rec.is_y_odd(),
        },
    }
}

/// Same commitment as the chain: keccak of the concatenated tx hashes.
fn tx_root(txs: &[Transaction]) -> alloy_primitives::B256 {
    if txs.is_empty() {
        return alloy_trie::EMPTY_ROOT_HASH;
    }
    let mut buf = Vec::new();
    for t in txs {
        buf.extend_from_slice(t.hash().as_slice());
    }
    keccak256(&buf)
}

fn tx(k: &SigningKey, nonce: u64, to: Option<Address>, value: U256, input: Vec<u8>, gas: u64) -> Transaction {
    legacy_tx(k, nonce, to, value, input, gas, 2_000_000_000)
}

/// Contract created in tx1 and called in tx2 of the same block must run its
/// code. The overlay used to serve only persisted code, so the call ran no
/// code at all and silently accepted value.
#[test]
fn same_block_contract_runs_its_code() {
    let k = key();
    let a = addr(&k);
    let c = chain(a, U256::from(WEI_PER_UNM));
    // runtime: PUSH1 0 DUP1 REVERT; initcode returns those 4 bytes.
    let initcode = vec![0x63, 0x60, 0x00, 0x80, 0xfd, 0x60, 0x00, 0x52, 0x60, 0x04, 0x60, 0x1c, 0xf3];
    let contract = a.create(0);
    c.submit_transaction(tx(&k, 0, None, U256::ZERO, initcode, 100_000)).unwrap();
    c.submit_transaction(tx(&k, 1, Some(contract), U256::from(12345), vec![], 50_000)).unwrap();
    let b = c.produce_block(&proposer(), TS + 10, 0).unwrap();
    assert_eq!(b.transactions.len(), 2);
    let receipts = c.blocks().get_receipts(&b.hash()).unwrap();
    assert!(receipts[0].success, "create failed");
    assert!(!receipts[1].success, "call to always-reverting contract succeeded");
    let bal = c.state().get_account(&contract).unwrap().map(|x| x.balance).unwrap_or_default();
    assert_eq!(bal, U256::ZERO);
}

/// PREVRANDAO must be identical for the producer and the importer. It used
/// to come from mix_hash: zero while producing, the staking root once the
/// header was final — so the importer rejected every block that read it.
#[test]
fn prevrandao_same_for_producer_and_importer() {
    let k = key();
    let a = addr(&k);
    let producer = chain(a, U256::from(WEI_PER_UNM));
    let importer = chain(a, U256::from(WEI_PER_UNM));
    // initcode: PREVRANDAO PUSH1 0 SSTORE STOP
    let initcode = vec![0x44, 0x60, 0x00, 0x55, 0x00];
    producer.submit_transaction(tx(&k, 0, None, U256::ZERO, initcode, 100_000)).unwrap();
    let block = producer.produce_block(&proposer(), TS + 10, 0).unwrap();
    let parent = block.header.parent_hash;
    importer.import_block_at(block, TS + 10).unwrap();
    // The stored value is the parent hash on both nodes.
    let contract = a.create(0);
    let slot0 = importer.state().get_storage(&contract, &U256::ZERO).unwrap();
    assert_eq!(slot0, U256::from_be_bytes(parent.0));
    assert_eq!(producer.state().compute_state_root().unwrap(), importer.state().compute_state_root().unwrap());
}

/// Two txs each affordable alone but not together: the second is invalid
/// once the first runs. It used to fail the whole block, and since both stayed
/// in the pool, every later block as well — any user could halt the chain.
#[test]
fn unaffordable_tx_pair_does_not_halt_production() {
    let k = key();
    let a = addr(&k);
    let bal = U256::from(WEI_PER_UNM);
    let c = chain(a, bal);
    let spend = bal * U256::from(9) / U256::from(10);
    let to = Some(Address::repeat_byte(0x22));
    c.submit_transaction(tx(&k, 0, to, spend, vec![], 21_000)).unwrap();
    c.submit_transaction(tx(&k, 1, to, spend, vec![], 21_000)).unwrap();
    let b1 = c.produce_block(&proposer(), TS + 10, 0).unwrap();
    assert_eq!(b1.transactions.len(), 1, "only the affordable tx is included");
    assert_eq!(b1.transactions[0].nonce, 0);
    assert!(c.mempool().is_empty(), "the invalid tx is evicted");
    let b2 = c.produce_block(&proposer(), TS + 20, 0).unwrap();
    assert_eq!(b2.header.number, 2);
}

/// An imported block that carries a tx which can't execute is invalid.
#[test]
fn import_rejects_block_with_invalid_tx() {
    let k = key();
    let a = addr(&k);
    let producer = chain(a, U256::from(WEI_PER_UNM));
    let importer = chain(a, U256::from(WEI_PER_UNM));
    let t0 = tx(&k, 0, Some(Address::repeat_byte(1)), U256::from(1), vec![], 21_000);
    producer.submit_transaction(t0).unwrap();
    let mut block = producer.produce_block(&proposer(), TS + 10, 0).unwrap();
    // Replay the same nonce: can't execute after the first.
    block.transactions.push(tx(&k, 0, Some(Address::repeat_byte(2)), U256::from(1), vec![], 21_000));
    // Keep the header consistent with the body so the block reaches execution.
    block.header.transactions_root = tx_root(&block.transactions);
    let err = importer.import_block_at(block, TS + 10).unwrap_err();
    assert!(err.to_string().contains("invalid transaction"), "{err}");
    assert_eq!(importer.head_number().unwrap(), 0);
}

/// A malformed staking tx used to be free and left the nonce untouched when
/// it failed, so the exact same tx could be resubmitted into block after
/// block. Now it pays gas like a transfer and always consumes its nonce.
#[test]
fn failed_staking_tx_pays_and_consumes_nonce() {
    let k = key();
    let a = addr(&k);
    let bal = U256::from(WEI_PER_UNM);
    let c = chain(a, bal);
    let staking = Some(unicrium_types::STAKING_ADDRESS);
    // value 0, no calldata: not a valid staking action.
    let t = tx(&k, 0, staking, U256::ZERO, vec![], 21_000);
    c.submit_transaction(t.clone()).unwrap();
    let b = c.produce_block(&proposer(), TS + 10, 0).unwrap();
    let r = c.blocks().get_receipts(&b.hash()).unwrap();
    assert_eq!(r.len(), 1);
    assert!(!r[0].success);
    assert_eq!(r[0].gas_used, 21_000);
    let acct = c.state().get_account(&a).unwrap().unwrap();
    assert_eq!(acct.nonce, 1, "nonce consumed");
    assert!(acct.balance < bal, "fee charged");
    assert!(c.submit_transaction(t).is_err(), "replay rejected");
}

/// A stake deposit pays the gas fee on top of the staked value.
#[test]
fn stake_deposit_charges_fee() {
    let k = key();
    let a = addr(&k);
    let bal = U256::from(10_000u64) * U256::from(WEI_PER_UNM);
    let c = chain(a, bal);
    let amount = U256::from(1_000u64) * U256::from(WEI_PER_UNM);
    c.submit_transaction(tx(&k, 0, Some(unicrium_types::STAKING_ADDRESS), amount, vec![], 21_000)).unwrap();
    let b = c.produce_block(&proposer(), TS + 10, 0).unwrap();
    let r = c.blocks().get_receipts(&b.hash()).unwrap();
    assert!(r[0].success);
    let acct = c.state().get_account(&a).unwrap().unwrap();
    let price = U256::from(b.transactions[0].effective_gas_price(b.header.base_fee_per_gas));
    assert_eq!(acct.balance, bal - amount - U256::from(21_000u64) * price);
    assert_eq!(c.state().get_stake(&a).unwrap().unwrap().staked, amount);
}

/// Header fields an importer must recompute instead of trusting.
#[test]
fn import_rejects_tampered_header_fields() {
    let k = key();
    let a = addr(&k);
    let producer = chain(a, U256::from(WEI_PER_UNM));
    producer
        .submit_transaction(tx(&k, 0, Some(Address::repeat_byte(1)), U256::from(1), vec![], 21_000))
        .unwrap();
    let good = producer.produce_block(&proposer(), TS + 10, 0).unwrap();

    type Tamper = fn(&mut unicrium_types::Block);
    let cases: &[(&str, Tamper)] = &[
        ("base_fee_per_gas", |b| b.header.base_fee_per_gas += 1),
        ("gas_limit", |b| b.header.gas_limit *= 10),
        ("transactions_root", |b| b.transactions.clear()),
        ("receipts_root", |b| b.header.receipts_root = alloy_primitives::B256::ZERO),
        ("logs_bloom", |b| b.header.logs_bloom = alloy_primitives::Bloom::repeat_byte(1)),
        ("extra_data", |b| b.header.extra_data = Bytes::from(vec![0u8; 33])),
        ("difficulty", |b| b.header.difficulty = U256::from(1)),
    ];
    for (field, tamper) in cases {
        let importer = chain(a, U256::from(WEI_PER_UNM));
        let mut bad = good.clone();
        tamper(&mut bad);
        let err = importer.import_block_at(bad, TS + 10).unwrap_err().to_string();
        assert!(err.contains(field), "{field}: got {err}");
        assert_eq!(importer.head_number().unwrap(), 0, "{field}: tampered block committed");
    }
    let importer = chain(a, U256::from(WEI_PER_UNM));
    importer.import_block_at(good, TS + 10).unwrap();
}

/// A block that fails validation after execution must leave no trace. The
/// importer used to persist the executed state before checking the roots,
/// so a rejected block still changed balances/nonces on disk.
#[test]
fn rejected_block_leaves_state_untouched() {
    let k = key();
    let a = addr(&k);
    let producer = chain(a, U256::from(WEI_PER_UNM));
    let importer = chain(a, U256::from(WEI_PER_UNM));
    let root_before = importer.state().compute_state_root().unwrap();
    producer
        .submit_transaction(tx(&k, 0, Some(Address::repeat_byte(1)), U256::from(5), vec![], 21_000))
        .unwrap();
    let mut block = producer.produce_block(&proposer(), TS + 10, 0).unwrap();
    block.header.state_root = alloy_primitives::B256::repeat_byte(0xee);
    let err = importer.import_block_at(block, TS + 10).unwrap_err();
    assert!(err.to_string().contains("state root"), "{err}");
    assert_eq!(importer.state().compute_state_root().unwrap(), root_before);
    assert_eq!(importer.state().get_account(&a).unwrap().unwrap().nonce, 0);
    assert_eq!(importer.head_number().unwrap(), 0);
}

/// A single tx with a nonce gap can never be included, but it used to count
/// as pending work, keeping the producer on the <=1 s interval forever (an
/// empty block every second).
#[test]
fn nonce_gap_tx_does_not_force_fast_blocks() {
    let k = key();
    let a = addr(&k);
    let c = chain(a, U256::from(WEI_PER_UNM));
    c.submit_transaction(tx(&k, 5, Some(Address::repeat_byte(1)), U256::from(1), vec![], 21_000)).unwrap();
    assert!(c.next_interval_ms().unwrap() > 1000, "producer should stay idle");
}

/// A pooled tx whose nonce was consumed by a different tx in an imported
/// block is evicted instead of lingering forever.
#[test]
fn import_evicts_txs_with_consumed_nonce() {
    let k = key();
    let a = addr(&k);
    let producer = chain(a, U256::from(WEI_PER_UNM));
    let importer = chain(a, U256::from(WEI_PER_UNM));
    producer.submit_transaction(tx(&k, 0, Some(Address::repeat_byte(1)), U256::from(1), vec![], 21_000)).unwrap();
    importer.submit_transaction(tx(&k, 0, Some(Address::repeat_byte(2)), U256::from(2), vec![], 21_000)).unwrap();
    let block = producer.produce_block(&proposer(), TS + 10, 0).unwrap();
    importer.import_block_at(block, TS + 10).unwrap();
    assert!(importer.mempool().is_empty());
}

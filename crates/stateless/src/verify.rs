//! Stateless block check: the node's `Chain::validate_stage` (BFT path) against a witness.
//!
//! Given the parent header (trusted: the device verified it through its commit certificate), the
//! proposed block and a witness, re-run everything the node runs before voting and committing:
//! static header rules, every transaction, emission, staking actions, liveness and slashing, and
//! compare gas used, receipts root, logs bloom, staking root (mix_hash) and state root. The witness
//! only supplies data; each value it supplies is either proven against the parent's roots or would
//! make a root differ. Not checked here: the commit certificate in the BFT data (the caller checks
//! it with Ed25519 against the parent's validator set), double-sign evidence signatures, and the
//! "not too far in the future" timestamp rule (no clock on the device).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use alloy_primitives::{keccak256, Address, Bloom, Bytes, B256, U256};
use serde::{Deserialize, Serialize};

use crate::exec::{ExecError, Executor, StakingEvent, StakingKind};
use crate::state::{staking_root, Direct, Missing, NodePool, Overlay, WitnessState};
use crate::types::*;

/// What the device needs besides the parent header and the block.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Witness {
    /// Nodes of the parent's account trie and storage tries on the paths this block touches.
    pub nodes: Vec<Bytes>,
    /// Bytecode of the contracts it runs.
    pub codes: Vec<Bytes>,
    /// Every staking record of the parent state (checked against the parent's mix_hash).
    pub stakes: Vec<(Address, StakeInfo)>,
    /// Validator snapshot of height number - 1 (liveness accounting).
    pub prev_snapshot: Vec<ValidatorSnapshotEntry>,
    pub params: StakingParams,
    pub genesis_ts: u64,
    pub chain_id: u64,
}

/// The wire form: only byte strings and integers (postcard), records as JSON, so it does not depend
/// on how a library version serializes its own types.
#[derive(Serialize, Deserialize)]
struct Wire {
    nodes: Vec<Vec<u8>>,
    codes: Vec<Vec<u8>>,
    stakes: Vec<([u8; 20], Vec<u8>)>,
    prev_snapshot: Vec<([u8; 32], u64, [u8; 20])>,
    params: Vec<u8>,
    genesis_ts: u64,
    chain_id: u64,
}

impl Witness {
    pub fn encode(&self) -> Vec<u8> {
        let wire = Wire {
            nodes: self.nodes.iter().map(|n| n.to_vec()).collect(),
            codes: self.codes.iter().map(|c| c.to_vec()).collect(),
            stakes: self.stakes.iter().map(|(a, i)| (a.0 .0, serde_json::to_vec(i).expect("serializes"))).collect(),
            prev_snapshot: self.prev_snapshot.iter().map(|e| (e.pubkey, e.power, e.staker.0 .0)).collect(),
            params: serde_json::to_vec(&self.params).expect("serializes"),
            genesis_ts: self.genesis_ts,
            chain_id: self.chain_id,
        };
        postcard::to_allocvec(&wire).expect("witness serializes")
    }

    pub fn decode(b: &[u8]) -> Option<Witness> {
        let w: Wire = postcard::from_bytes(b).ok()?;
        let mut stakes = Vec::with_capacity(w.stakes.len());
        for (a, j) in w.stakes {
            stakes.push((Address::from(a), serde_json::from_slice(&j).ok()?));
        }
        Some(Witness {
            nodes: w.nodes.into_iter().map(Bytes::from).collect(),
            codes: w.codes.into_iter().map(Bytes::from).collect(),
            stakes,
            prev_snapshot: w
                .prev_snapshot
                .into_iter()
                .map(|(pubkey, power, staker)| ValidatorSnapshotEntry { pubkey, power, staker: Address::from(staker) })
                .collect(),
            params: serde_json::from_slice(&w.params).ok()?,
            genesis_ts: w.genesis_ts,
            chain_id: w.chain_id,
        })
    }
}

#[derive(Debug, Clone)]
pub enum VerifyError {
    /// The witness lacks something.
    Missing(Missing),
    /// The block is invalid (or the witness lies: then some root differs).
    Invalid(String),
}

impl From<ExecError> for VerifyError {
    fn from(e: ExecError) -> Self {
        match e {
            ExecError::Missing(m) => VerifyError::Missing(m),
            ExecError::Invalid(s) => VerifyError::Invalid(s),
        }
    }
}

pub struct Verified {
    pub hash: B256,
    pub gas_used: u64,
    pub txs: usize,
}

fn check<T: PartialEq + core::fmt::Debug>(field: &str, header: T, expected: T) -> Result<(), VerifyError> {
    if header != expected {
        return Err(VerifyError::Invalid(format!("{field}: header {header:?}, expected {expected:?}")));
    }
    Ok(())
}

/// chain.rs next_base_fee
pub fn next_base_fee(parent: &Header) -> u128 {
    let parent_base = if parent.base_fee_per_gas == 0 { INITIAL_BASE_FEE } else { parent.base_fee_per_gas };
    let target = BLOCK_GAS_LIMIT / 2;
    let used = parent.gas_used;
    if used == target {
        parent_base
    } else if used > target {
        let delta = parent_base.saturating_mul((used - target) as u128) / target as u128 / 8;
        parent_base.saturating_add(delta.max(1))
    } else {
        let delta = parent_base.saturating_mul((target - used) as u128) / target as u128 / 8;
        parent_base.saturating_sub(delta)
    }
}

fn transactions_root(txs: &[Transaction]) -> B256 {
    if txs.is_empty() {
        return EMPTY_ROOT_HASH;
    }
    let mut buf = Vec::with_capacity(txs.len() * 32);
    for tx in txs {
        buf.extend_from_slice(tx.hash().as_slice());
    }
    keccak256(&buf)
}

fn receipts_root(receipts: &[Receipt]) -> B256 {
    if receipts.is_empty() {
        return EMPTY_ROOT_HASH;
    }
    let mut buf = Vec::with_capacity(receipts.len() * 33);
    for r in receipts {
        buf.extend_from_slice(r.tx_hash.as_slice());
        buf.push(r.success as u8);
    }
    keccak256(&buf)
}

fn bloom(receipts: &[Receipt]) -> Bloom {
    let mut bloom = Bloom::ZERO;
    for r in receipts {
        for log in &r.logs {
            bloom.accrue(alloy_primitives::BloomInput::Raw(log.address.as_slice()));
            for topic in &log.topics {
                bloom.accrue(alloy_primitives::BloomInput::Raw(topic.as_slice()));
            }
        }
    }
    bloom
}

/// chain.rs credit (after the overlay is persisted).
fn credit(st: &mut WitnessState<'_>, addr: &Address, amount: U256) {
    if amount.is_zero() {
        return;
    }
    let mut acct = st.get_account(addr).unwrap_or_default();
    acct.balance = acct.balance.saturating_add(amount);
    st.set_account(addr, &acct);
}

/// chain.rs apply_staking_events
fn apply_staking_events(st: &mut WitnessState<'_>, params: &StakingParams, events: &[StakingEvent], block_ts: u64) {
    let mut registered: Option<BTreeSet<[u8; 32]>> = None;
    for ev in events {
        let mut info = st.get_stake(&ev.staker).unwrap_or_default();
        match ev.kind {
            StakingKind::Stake => {
                info.staked = info.staked.saturating_add(ev.amount);
                if let Some(pk) = ev.pubkey {
                    match info.consensus_pubkey {
                        Some(_) => {}
                        None => {
                            // one scan per block; this staker has no key yet, so any holder is another one
                            let keys = registered
                                .get_or_insert_with(|| st.all_stakes().iter().filter_map(|(_, i)| i.consensus_pubkey).collect());
                            if keys.insert(pk) {
                                info.consensus_pubkey = Some(pk);
                            }
                        }
                    }
                }
            }
            StakingKind::Unstake => {
                if info.staked < ev.amount {
                    continue;
                }
                info.staked -= ev.amount;
                info.unbonding_amount = info.unbonding_amount.saturating_add(ev.amount);
                info.unbonding_at = block_ts.saturating_add(params.unbonding_secs);
            }
            StakingKind::Unjail => {
                if info.tombstoned || block_ts < info.jailed_until {
                    continue;
                }
                info.jailed = false;
                info.jailed_until = 0;
                info.missed_blocks = 0;
                info.window_eligible = 0;
                info.window_signed = 0;
            }
        }
        st.set_stake(&ev.staker, &info);
    }
}

/// chain.rs apply_consensus_effects (BFT block: `bft` is present)
fn apply_consensus_effects(st: &mut WitnessState<'_>, w: &Witness, block: &Block) {
    let ts = block.header.timestamp;
    // 1. matured unbonding
    for (addr, mut info) in st.all_stakes() {
        if !info.unbonding_amount.is_zero() && info.unbonding_at <= ts {
            credit(st, &addr, info.unbonding_amount);
            info.unbonding_amount = U256::ZERO;
            info.unbonding_at = 0;
            st.set_stake(&addr, &info);
        }
    }
    let Some(bft) = &block.bft else { return };
    let number = block.header.number;
    let mut params = w.params.clone();
    if number >= FAIR_FORK_HEIGHT {
        params.liveness_window = FAIR_LIVENESS_WINDOW;
        params.min_eligible_blocks = FAIR_MIN_ELIGIBLE_BLOCKS;
        params.min_signed_pct = FAIR_MIN_SIGNED_PCT;
    }
    // 2. liveness
    if number > 1 {
        for entry in &w.prev_snapshot {
            let Some(mut info) = st.get_stake(&entry.staker) else { continue };
            info.window_eligible += 1;
            if bft.last_commit_signers.binary_search(&B256::from(entry.pubkey)).is_ok() {
                info.window_signed += 1;
            }
            st.set_stake(&entry.staker, &info);
        }
    }
    if params.liveness_window > 0 && number % params.liveness_window == 0 {
        for (addr, mut info) in st.all_stakes() {
            if info.window_eligible == 0 && info.window_signed == 0 {
                continue;
            }
            let judged = info.window_eligible >= params.min_eligible_blocks;
            let too_few = info.window_signed.saturating_mul(100) < info.window_eligible.saturating_mul(params.min_signed_pct);
            if judged && too_few && !info.jailed {
                let fine = info.staked * U256::from(params.downtime_slash_bps) / U256::from(10_000u64);
                info.staked -= fine;
                credit(st, &ECOSYSTEM_FUND_ADDRESS, fine);
                info.jailed = true;
                info.jailed_until = ts.saturating_add(params.min_jail_secs);
            }
            info.window_eligible = 0;
            info.window_signed = 0;
            st.set_stake(&addr, &info);
        }
    }
    // 3. double-sign evidence
    for ev in &bft.evidence {
        if ev.height > number || number.saturating_sub(ev.height) > params.max_evidence_age {
            continue;
        }
        let pk: [u8; 32] = ev.pubkey.0;
        let found = st.all_stakes().into_iter().find(|(_, i)| i.consensus_pubkey == Some(pk));
        let Some((addr, mut info)) = found else { continue };
        if info.tombstoned {
            continue;
        }
        let bps = U256::from(params.double_sign_slash_bps);
        let mut fine = (info.staked + info.unbonding_amount) * bps / U256::from(10_000u64);
        let from_bonded = fine.min(info.staked);
        info.staked -= from_bonded;
        fine -= from_bonded;
        let from_unbonding = fine.min(info.unbonding_amount);
        info.unbonding_amount -= from_unbonding;
        credit(st, &ECOSYSTEM_FUND_ADDRESS, from_bonded + from_unbonding);
        info.tombstoned = true;
        info.jailed = true;
        info.jailed_until = u64::MAX;
        st.set_stake(&addr, &info);
    }
}

/// What a block touches: accounts, (account, slot) pairs, and the code it runs.
pub struct Touched {
    pub accounts: Vec<Address>,
    pub slots: Vec<(Address, U256)>,
    pub codes: Vec<Bytes>,
}

/// Run the block against a full state (`direct`) and report what it reads and writes, so a witness
/// can be fetched in one pass. Does not check the roots (no tries here); [`verify_block`] does.
pub fn touched(parent: &Header, block: &Block, w: &Witness, direct: &dyn Direct) -> Result<Touched, VerifyError> {
    let stakes: BTreeMap<Address, StakeInfo> = w.stakes.iter().cloned().collect();
    let pool: NodePool = BTreeMap::new();
    let mut st = WitnessState::new(parent.state_root, &pool, &[], stakes).with_direct(direct);
    let ex = Executor { chain_id: w.chain_id, genesis_ts: w.genesis_ts };
    let outcome = {
        let mut overlay = Overlay::new(&mut st);
        let outcome = ex.execute_block(&mut overlay, block, parent.timestamp)?;
        overlay.persist();
        outcome
    };
    apply_staking_events(&mut st, &w.params, &outcome.staking_events, block.header.timestamp);
    apply_consensus_effects(&mut st, w, block);
    Ok(Touched {
        accounts: st.touched_accounts.iter().copied().collect(),
        slots: st.touched_slots.iter().copied().collect(),
        codes: st.codes_read(),
    })
}

/// Check `block` on top of `parent` with `w`. `beneficiary`: the proposer's staker, if known.
pub fn verify_block(parent: &Header, block: &Block, w: &Witness, beneficiary: Option<Address>) -> Result<Verified, VerifyError> {
    let h = &block.header;
    if h.number != parent.number + 1 {
        return Err(VerifyError::Invalid(format!("number {} on parent {}", h.number, parent.number)));
    }
    check("parent_hash", h.parent_hash, parent.hash())?;
    if h.timestamp < parent.timestamp {
        return Err(VerifyError::Invalid(format!("timestamp {} before parent {}", h.timestamp, parent.timestamp)));
    }
    if let Some(b) = beneficiary {
        check("beneficiary", h.beneficiary, b)?;
    }
    if block.bft.is_none() {
        return Err(VerifyError::Invalid("no BFT data".into()));
    }
    // validate_static_header
    check("gas_limit", h.gas_limit, BLOCK_GAS_LIMIT)?;
    if h.gas_used > h.gas_limit {
        return Err(VerifyError::Invalid("gas used over the limit".into()));
    }
    check("base_fee_per_gas", h.base_fee_per_gas, next_base_fee(parent))?;
    check("ommers_hash", h.ommers_hash, block.bft_commitment())?;
    check("difficulty", h.difficulty, U256::ZERO)?;
    if h.extra_data.len() > MAX_EXTRA_DATA_BYTES {
        return Err(VerifyError::Invalid("extra_data too long".into()));
    }
    check("transactions_root", h.transactions_root, transactions_root(&block.transactions))?;

    // the staking records must be the parent's
    let stakes: BTreeMap<Address, StakeInfo> = w.stakes.iter().cloned().collect();
    if stakes.len() != w.stakes.len() {
        return Err(VerifyError::Invalid("duplicate staking records in the witness".into()));
    }
    check("parent staking root", staking_root(&stakes), parent.mix_hash)?;

    let pool: NodePool = w.nodes.iter().map(|n| (keccak256(n), n.clone())).collect();
    let mut st = WitnessState::new(parent.state_root, &pool, &w.codes, stakes);
    let ex = Executor { chain_id: w.chain_id, genesis_ts: w.genesis_ts };
    let outcome = {
        let mut overlay = Overlay::new(&mut st);
        let outcome = ex.execute_block(&mut overlay, block, parent.timestamp)?;
        overlay.persist();
        outcome
    };
    check("gas_used", h.gas_used, outcome.gas_used)?;
    check("receipts_root", h.receipts_root, receipts_root(&outcome.receipts))?;
    check("logs_bloom", h.logs_bloom, bloom(&outcome.receipts))?;

    apply_staking_events(&mut st, &w.params, &outcome.staking_events, h.timestamp);
    apply_consensus_effects(&mut st, w, block);

    check("mix_hash (staking root)", h.mix_hash, staking_root(&st.stakes))?;
    let root = st.state_root();
    if let Some(m) = st.missing.take() {
        return Err(VerifyError::Missing(m));
    }
    check("state_root", h.state_root, root)?;
    Ok(Verified { hash: block.hash(), gas_used: outcome.gas_used, txs: block.transactions.len() })
}

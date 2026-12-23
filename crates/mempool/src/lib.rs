//! Transaction pool.
//!
//! Validates incoming transactions against current world state and orders
//! them for block production: grouped by sender, ascending nonce within a
//! sender, senders ranked by the fee of their next-executable transaction.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use alloy_primitives::{Address, B256, U256};
use parking_lot::RwLock;
use thiserror::Error;

use unicrium_storage::StateDb;
use unicrium_types::{check_chain_id, Transaction, TxKind, BLOCK_GAS_LIMIT, STAKING_ADDRESS};

/// Intrinsic gas floor for a plain transaction (no calldata).
const BASE_TX_GAS: u64 = 21_000;
const ZERO_BYTE_GAS: u64 = 4;
const NONZERO_BYTE_GAS: u64 = 16;
const CREATE_GAS: u64 = 32_000;
/// Gas per 32-byte word of contract creation code, and its largest size (EIP-3860).
const INITCODE_WORD_GAS: u64 = 2;
const MAX_INITCODE_BYTES: usize = 49_152;

/// Most transactions the pool holds in total.
pub const MAX_POOL_TXS: usize = 10_000;
/// Most transactions one sender may have pooled.
pub const MAX_TXS_PER_SENDER: usize = 64;
/// A tx replacing one with the same sender and nonce must raise both its max
/// fee and its tip by at least this many percent (as geth does).
pub const REPLACEMENT_BUMP_PERCENT: u128 = 10;
/// A tx that cannot run yet because an earlier nonce of its sender is missing
/// is dropped after this long. Without a limit one such tx stayed forever.
pub const QUEUED_TTL: Duration = Duration::from_secs(600);
/// Lowest max fee per gas and lowest tip accepted (1 gwei). The base fee can fall to a few wei, so
/// without a minimum tip spam is almost free; wallets here already pay the suggested 1 gwei tip.
pub const MIN_GAS_PRICE: u128 = 1_000_000_000;
/// Largest calldata per transaction (as geth's 128 KB tx size limit). Huge transactions made
/// blocks too big to gossip and stalled consensus.
pub const MAX_TX_INPUT_BYTES: usize = 120 * 1024;
/// A tx may be at most this many nonces ahead of its sender's account nonce.
pub const MAX_NONCE_AHEAD: u64 = 64;
/// Calldata bytes of all transactions one block may carry (its JSON encoding, about twice
/// this, must stay well under the 4 MiB gossip message limit).
pub const MAX_BLOCK_TX_BYTES: usize = 1024 * 1024;
/// Calldata bytes held by the whole pool.
pub const MAX_POOL_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PoolError {
    #[error("invalid signature / cannot recover signer")]
    BadSignature,
    #[error("wrong chain id")]
    WrongChainId,
    #[error("nonce too low: account is at {account}, tx has {tx}")]
    NonceTooLow { account: u64, tx: u64 },
    #[error("insufficient balance for value + max gas cost")]
    InsufficientFunds,
    #[error("gas limit {0} below intrinsic gas {1}")]
    IntrinsicGas(u64, u64),
    #[error("gas limit exceeds block gas limit")]
    ExceedsBlockGasLimit,
    #[error("transaction already known")]
    AlreadyKnown,
    #[error("replacement transaction underpriced (needs a {REPLACEMENT_BUMP_PERCENT}% fee bump)")]
    ReplacementUnderpriced,
    #[error("transaction pool is full")]
    PoolFull,
    #[error("sender already has {MAX_TXS_PER_SENDER} pooled transactions")]
    SenderLimit,
    #[error("storage error: {0}")]
    Storage(String),
    #[error("max fee and priority fee per gas must be at least 1 gwei")]
    Underpriced,
    #[error("priority fee per gas is higher than the max fee per gas")]
    TipAboveFeeCap,
    #[error("contract creation code above {MAX_INITCODE_BYTES} bytes")]
    InitcodeTooLarge,
    #[error("a staking transaction carries at most 32 bytes of data")]
    StakingData,
    #[error("transaction too large (calldata above {MAX_TX_INPUT_BYTES} bytes)")]
    TooLarge,
    #[error("nonce too far ahead: account is at {account}, tx has {tx}")]
    NonceTooHigh { account: u64, tx: u64 },
}

/// Intrinsic gas cost of a transaction's payload.
pub fn intrinsic_gas(tx: &Transaction) -> u64 {
    let mut gas = BASE_TX_GAS;
    if tx.to.is_none() {
        gas += CREATE_GAS + INITCODE_WORD_GAS * (tx.input.len() as u64).div_ceil(32);
    }
    for &byte in tx.input.iter() {
        gas += if byte == 0 { ZERO_BYTE_GAS } else { NONZERO_BYTE_GAS };
    }
    gas
}

/// A validated, pooled transaction with its recovered sender.
#[derive(Clone)]
struct Pooled {
    tx: Transaction,
    sender: Address,
    added: Instant,
}

/// A pooled transaction as reported by `txpool_*` RPC methods.
pub struct PoolEntry {
    pub tx: Transaction,
    pub sender: Address,
    /// True if it can run now (part of its sender's gap-free run from the
    /// account nonce); false if it waits for an earlier nonce.
    pub ready: bool,
}

/// Thread-safe transaction pool.
pub struct Mempool {
    state: StateDb,
    inner: RwLock<Inner>,
}

#[derive(Default)]
struct Inner {
    /// All pooled txs by hash.
    by_hash: HashMap<B256, Pooled>,
    /// Sender -> (nonce -> tx hash).
    by_sender: HashMap<Address, HashMap<u64, B256>>,
    /// Calldata bytes of all pooled txs.
    bytes: usize,
}

impl Mempool {
    pub fn new(state: StateDb) -> Self {
        Mempool {
            state,
            inner: RwLock::new(Inner::default()),
        }
    }

    /// Total gas limit of the *executable* pooled transactions — each sender's
    /// gap-free run from its account nonce (the demand signal for block
    /// timing). Counting every pooled tx meant a single tx with a nonce gap,
    /// which can never be included, kept the producer on the sub-second
    /// interval forever, making an empty block every second.
    pub fn pending_gas(&self) -> u64 {
        let inner = self.inner.read();
        let mut total = 0u64;
        for (sender, nonces) in inner.by_sender.iter() {
            let mut next = self.account_nonce(sender);
            while let Some(p) = nonces.get(&next).and_then(|h| inner.by_hash.get(h)) {
                total = total.saturating_add(p.tx.gas_limit);
                next += 1;
            }
        }
        total
    }

    fn account_nonce(&self, sender: &Address) -> u64 {
        self.state
            .get_account(sender)
            .ok()
            .flatten()
            .map(|a| a.nonce)
            .unwrap_or(0)
    }

    /// Drop every tx whose nonce is below its sender's account nonce. Those
    /// can never execute (e.g. a different tx with the same nonce was
    /// included, possibly in a peer's block). Call after each committed block.
    /// Also drops txs that have waited longer than [`QUEUED_TTL`] behind a
    /// missing nonce.
    pub fn evict_stale(&self) {
        self.evict_stale_at(Instant::now());
    }

    fn evict_stale_at(&self, now: Instant) {
        let mut inner = self.inner.write();
        let senders: Vec<Address> = inner.by_sender.keys().copied().collect();
        for sender in senders {
            let account_nonce = self.account_nonce(&sender);
            let nonces = &inner.by_sender[&sender];
            let mut run_end = account_nonce;
            while nonces.contains_key(&run_end) {
                run_end += 1;
            }
            let stale: Vec<B256> = nonces
                .iter()
                .filter(|(n, h)| {
                    **n < account_nonce
                        || (**n > run_end
                            && inner.by_hash.get(*h).is_some_and(|p| now.duration_since(p.added) >= QUEUED_TTL))
                })
                .map(|(_, h)| *h)
                .collect();
            for h in stale {
                inner.remove_hash(&h);
            }
        }
    }

    /// Whether any pooled tx can run now (some sender has a tx at its account
    /// nonce). Block timing must use this, not `is_empty`: a tx behind a nonce
    /// gap made the BFT loop produce empty blocks back to back.
    pub fn has_ready(&self) -> bool {
        let inner = self.inner.read();
        inner
            .by_sender
            .iter()
            .any(|(sender, nonces)| nonces.contains_key(&self.account_nonce(sender)))
    }

    /// Every pooled tx with its sender and whether it can run now.
    pub fn entries(&self) -> Vec<PoolEntry> {
        let inner = self.inner.read();
        let mut out = Vec::with_capacity(inner.by_hash.len());
        for (sender, nonces) in inner.by_sender.iter() {
            let mut next = self.account_nonce(sender);
            let mut keys: Vec<u64> = nonces.keys().copied().collect();
            keys.sort_unstable();
            for n in keys {
                let ready = n == next;
                if ready {
                    next += 1;
                }
                if let Some(p) = nonces.get(&n).and_then(|h| inner.by_hash.get(h)) {
                    out.push(PoolEntry { tx: p.tx.clone(), sender: p.sender, ready });
                }
            }
        }
        out
    }

    /// Hashes of all pooled txs.
    pub fn hashes(&self) -> Vec<B256> {
        self.inner.read().by_hash.keys().copied().collect()
    }

    pub fn len(&self) -> usize {
        self.inner.read().by_hash.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, hash: &B256) -> bool {
        self.inner.read().by_hash.contains_key(hash)
    }

    /// Validate and insert a transaction. Returns its hash on success.
    pub fn add_transaction(&self, tx: Transaction) -> Result<B256, PoolError> {
        check_chain_id(tx.chain_id).map_err(|_| PoolError::WrongChainId)?;

        let hash = tx.hash();
        if self.contains(&hash) {
            return Err(PoolError::AlreadyKnown);
        }

        if tx.input.len() > MAX_TX_INPUT_BYTES {
            return Err(PoolError::TooLarge);
        }
        if tx.max_fee_per_gas() < MIN_GAS_PRICE || tip(&tx) < MIN_GAS_PRICE {
            return Err(PoolError::Underpriced);
        }
        // The EVM refuses these before charging anything, so in the pool they would take block space for free.
        if tip(&tx) > tx.max_fee_per_gas() {
            return Err(PoolError::TipAboveFeeCap);
        }
        if tx.to.is_none() && tx.input.len() > MAX_INITCODE_BYTES {
            return Err(PoolError::InitcodeTooLarge);
        }
        // Staking transactions pay a flat fee whatever their size.
        if tx.to == Some(STAKING_ADDRESS) && tx.input.len() > 32 {
            return Err(PoolError::StakingData);
        }
        let sender = tx.recover_signer().map_err(|_| PoolError::BadSignature)?;

        // Gas sanity.
        if tx.gas_limit > BLOCK_GAS_LIMIT {
            return Err(PoolError::ExceedsBlockGasLimit);
        }
        let intrinsic = intrinsic_gas(&tx);
        if tx.gas_limit < intrinsic {
            return Err(PoolError::IntrinsicGas(tx.gas_limit, intrinsic));
        }

        // State-dependent checks.
        let account = self
            .state
            .get_account(&sender)
            .map_err(|e| PoolError::Storage(e.to_string()))?
            .unwrap_or_default();

        if tx.nonce < account.nonce {
            return Err(PoolError::NonceTooLow {
                account: account.nonce,
                tx: tx.nonce,
            });
        }
        if tx.nonce > account.nonce.saturating_add(MAX_NONCE_AHEAD) {
            return Err(PoolError::NonceTooHigh { account: account.nonce, tx: tx.nonce });
        }

        // Balance must cover value + gas_limit * max_fee_per_gas.
        let max_gas_cost = U256::from(tx.gas_limit) * U256::from(tx.max_fee_per_gas());
        let required = tx.value.saturating_add(max_gas_cost);
        if account.balance < required {
            return Err(PoolError::InsufficientFunds);
        }

        let mut inner = self.inner.write();
        let existing = inner
            .by_sender
            .get(&sender)
            .and_then(|n| n.get(&tx.nonce))
            .copied();
        match existing {
            // Same sender + nonce: a replacement. It must pay meaningfully
            // more, and the old tx goes away entirely (it used to stay in
            // by_hash forever, still counted as pending work).
            Some(old_hash) => {
                let old = &inner.by_hash[&old_hash].tx;
                if !is_fee_bump(old, &tx) {
                    return Err(PoolError::ReplacementUnderpriced);
                }
                inner.remove_hash(&old_hash);
            }
            None => {
                // Full (by count or bytes): make room by dropping the cheapest tx of another
                // sender if the new one pays more; otherwise refuse. A full pool used to refuse
                // everything, so spam could lock out every other user.
                while inner.by_hash.len() >= MAX_POOL_TXS || inner.bytes + tx.input.len() > MAX_POOL_BYTES {
                    let cheapest = inner
                        .by_hash
                        .iter()
                        .filter(|(_, p)| p.sender != sender)
                        .min_by_key(|(_, p)| (p.tx.max_fee_per_gas(), std::cmp::Reverse(p.tx.nonce)))
                        .map(|(h, p)| (*h, p.tx.max_fee_per_gas()));
                    match cheapest {
                        Some((h, fee)) if fee < tx.max_fee_per_gas() => inner.remove_hash(&h),
                        _ => return Err(PoolError::PoolFull),
                    }
                }
                if inner.by_sender.get(&sender).map_or(0, |n| n.len()) >= MAX_TXS_PER_SENDER {
                    return Err(PoolError::SenderLimit);
                }
            }
        }
        inner.bytes += tx.input.len();
        inner.by_hash.insert(hash, Pooled { tx: tx.clone(), sender, added: Instant::now() });
        inner
            .by_sender
            .entry(sender)
            .or_default()
            .insert(tx.nonce, hash);
        Ok(hash)
    }

    /// The nonce a new transaction from `sender` should use: the account
    /// nonce, moved past every pooled transaction that follows it without a gap.
    pub fn next_nonce(&self, sender: &Address, account_nonce: u64) -> u64 {
        let inner = self.inner.read();
        let mut n = account_nonce;
        if let Some(by_nonce) = inner.by_sender.get(sender) {
            while by_nonce.contains_key(&n) {
                n += 1;
            }
        }
        n
    }

    pub fn get(&self, hash: &B256) -> Option<Transaction> {
        self.inner.read().by_hash.get(hash).map(|p| p.tx.clone())
    }

    /// Remove transactions that have been included in a block.
    pub fn remove(&self, hashes: &[B256]) {
        let mut inner = self.inner.write();
        for hash in hashes {
            inner.remove_hash(hash);
        }
    }

    /// Select an ordered, gas-bounded set of transactions for the next block.
    ///
    /// For each sender we emit a gap-free run starting at the account's current
    /// nonce. Senders are ordered by the effective fee of their first ready tx
    /// (highest first). Stops once the cumulative gas would exceed
    /// [`BLOCK_GAS_LIMIT`].
    pub fn ready_transactions(&self, base_fee: u128) -> Vec<Transaction> {
        let inner = self.inner.read();

        // Build per-sender ready runs.
        let mut runs: Vec<(u128, Vec<Transaction>)> = Vec::new();
        for (sender, nonces) in inner.by_sender.iter() {
            let account_nonce = self
                .state
                .get_account(sender)
                .ok()
                .flatten()
                .map(|a| a.nonce)
                .unwrap_or(0);

            let mut run = Vec::new();
            let mut next = account_nonce;
            while let Some(hash) = nonces.get(&next) {
                if let Some(p) = inner.by_hash.get(hash) {
                    run.push(p.tx.clone());
                    next += 1;
                } else {
                    break;
                }
            }
            if let Some(first) = run.first() {
                runs.push((first.effective_gas_price(base_fee), run));
            }
        }

        // Highest fee first.
        runs.sort_by(|a, b| b.0.cmp(&a.0));

        // Candidates for the block. The executor includes each one only if its gas limit fits
        // the gas the block has actually left (as geth does), and defers the rest; so a single
        // tx declaring the whole block's gas no longer keeps everything else out. The declared
        // gas of the candidates is bounded to keep block building cheap, and their calldata is
        // bounded so the block always fits in one gossip message.
        let mut selected = Vec::new();
        let (mut declared, mut bytes) = (0u64, 0usize);
        for (_, run) in runs {
            for tx in run {
                let d = declared.saturating_add(tx.gas_limit);
                let b = bytes + tx.input.len();
                if d > BLOCK_GAS_LIMIT.saturating_mul(3) || b > MAX_BLOCK_TX_BYTES {
                    break; // the rest of this sender's run must wait as well (nonce order)
                }
                declared = d;
                bytes = b;
                selected.push(tx);
            }
            if selected.len() >= 5000 {
                break;
            }
        }
        selected
    }
}

impl Inner {
    fn remove_hash(&mut self, hash: &B256) {
        if let Some(p) = self.by_hash.remove(hash) {
            self.bytes = self.bytes.saturating_sub(p.tx.input.len());
            if let Some(nonces) = self.by_sender.get_mut(&p.sender) {
                // Only unlink the nonce slot if it still points at this tx.
                if nonces.get(&p.tx.nonce) == Some(hash) {
                    nonces.remove(&p.tx.nonce);
                }
                if nonces.is_empty() {
                    self.by_sender.remove(&p.sender);
                }
            }
        }
    }
}

/// The tip a tx offers per gas (legacy: its whole gas price).
fn tip(tx: &Transaction) -> u128 {
    match tx.kind {
        TxKind::Legacy { gas_price } => gas_price,
        TxKind::Eip1559 {
            max_priority_fee_per_gas,
            ..
        } => max_priority_fee_per_gas,
    }
}

/// Whether `new` raises both the max fee and the tip of `old` by at least
/// [`REPLACEMENT_BUMP_PERCENT`].
fn is_fee_bump(old: &Transaction, new: &Transaction) -> bool {
    let bumped = |old: u128| old.saturating_mul(100 + REPLACEMENT_BUMP_PERCENT) / 100;
    new.max_fee_per_gas() >= bumped(old.max_fee_per_gas()) && tip(new) >= bumped(tip(old))
}

// Helper so callers can reason about fee ordering.
trait FeeOrder {
    fn fee_for_sort(&self, base_fee: u128) -> u128;
}
impl FeeOrder for Transaction {
    fn fee_for_sort(&self, base_fee: u128) -> u128 {
        match self.kind {
            TxKind::Legacy { gas_price } => gas_price,
            TxKind::Eip1559 { .. } => self.effective_gas_price(base_fee),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{keccak256, Bytes};
    use k256::ecdsa::SigningKey;
    use unicrium_storage::Database;
    use unicrium_types::{Account, Signature, TxRequest, CHAIN_ID};

    fn state_with(addr: Address, balance: U256, nonce: u64) -> StateDb {
        let dir = tempfile::tempdir().unwrap();
        let s = StateDb::new(Database::open(dir.into_path()).unwrap());
        let mut a = Account::default();
        a.balance = balance;
        a.nonce = nonce;
        s.set_account(&addr, &a).unwrap();
        s
    }

    fn addr_of(key: &SigningKey) -> Address {
        let vk = key.verifying_key();
        let enc = vk.to_encoded_point(false);
        let h = keccak256(&enc.as_bytes()[1..]);
        Address::from_slice(&h[12..])
    }

    fn signed_tx(key: &SigningKey, nonce: u64, gas_price: u128) -> Transaction {
        let req = TxRequest {
            kind: TxKind::Legacy { gas_price },
            chain_id: CHAIN_ID,
            nonce,
            gas_limit: 21_000,
            to: Some(Address::repeat_byte(0x22)),
            value: U256::from(1u64),
            input: Bytes::new(),
        };
        let hash = req.signing_hash();
        let (sig, recid) = key.sign_prehash_recoverable(hash.as_slice()).unwrap();
        Transaction {
            kind: req.kind.clone(),
            chain_id: req.chain_id,
            nonce: req.nonce,
            gas_limit: req.gas_limit,
            to: req.to,
            value: req.value,
            input: req.input.clone(),
            signature: Signature {
                r: U256::from_be_slice(&sig.r().to_bytes()),
                s: U256::from_be_slice(&sig.s().to_bytes()),
                y_parity: recid.is_y_odd(),
            },
        }
    }

    fn signed(key: &SigningKey, kind: TxKind, to: Option<Address>, input: Vec<u8>, gas_limit: u64) -> Transaction {
        let req = TxRequest { kind, chain_id: CHAIN_ID, nonce: 0, gas_limit, to, value: U256::from(1u64), input: Bytes::from(input) };
        let (sig, recid) = key.sign_prehash_recoverable(req.signing_hash().as_slice()).unwrap();
        Transaction { kind: req.kind.clone(), chain_id: req.chain_id, nonce: 0, gas_limit, to, value: req.value, input: req.input.clone(),
            signature: Signature { r: U256::from_be_slice(&sig.r().to_bytes()), s: U256::from_be_slice(&sig.s().to_bytes()), y_parity: recid.is_y_odd() } }
    }

    #[test]
    fn refuses_txs_that_would_take_block_space_for_almost_nothing() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let pool = Mempool::new(state_with(addr_of(&key), U256::from(10u128).pow(U256::from(22)), 0));
        let fees = |max_fee_per_gas, max_priority_fee_per_gas| TxKind::Eip1559 { max_fee_per_gas, max_priority_fee_per_gas };
        const G: u128 = MIN_GAS_PRICE;
        let to = Some(Address::repeat_byte(0x22));
        let add = |tx| pool.add_transaction(tx);
        assert_eq!(add(signed(&key, fees(G, 0), to, vec![], 21_000)), Err(PoolError::Underpriced), "no tip");
        assert_eq!(add(signed(&key, fees(2 * G, 3 * G), to, vec![], 21_000)), Err(PoolError::TipAboveFeeCap));
        assert_eq!(add(signed(&key, fees(2 * G, G), None, vec![0; MAX_INITCODE_BYTES + 1], 5_000_000)), Err(PoolError::InitcodeTooLarge));
        assert_eq!(add(signed(&key, fees(2 * G, G), Some(STAKING_ADDRESS), vec![1; 33], 100_000)), Err(PoolError::StakingData));
        assert!(add(signed(&key, fees(2 * G, G), Some(STAKING_ADDRESS), vec![1; 32], 100_000)).is_ok());
    }

    #[test]
    fn accepts_valid_tx() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 0);
        let pool = Mempool::new(state);
        let tx = signed_tx(&key, 0, 1_000_000_000);
        assert!(pool.add_transaction(tx).is_ok());
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn gap_tx_is_not_ready_and_expires() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 13);
        let pool = Mempool::new(state);
        // nonce 14 while the account is at 13: pooled, but cannot run
        pool.add_transaction(signed_tx(&key, 14, 1_000_000_000)).unwrap();
        assert_eq!(pool.len(), 1);
        assert!(!pool.has_ready(), "a tx behind a nonce gap is not ready work");
        assert_eq!(pool.pending_gas(), 0);
        let e = pool.entries();
        assert_eq!(e.len(), 1);
        assert!(!e[0].ready);
        // kept before the TTL, dropped after it
        pool.evict_stale_at(Instant::now());
        assert_eq!(pool.len(), 1);
        pool.evict_stale_at(Instant::now() + QUEUED_TTL + Duration::from_secs(1));
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn filling_the_gap_makes_both_ready_and_they_do_not_expire() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 13);
        let pool = Mempool::new(state);
        pool.add_transaction(signed_tx(&key, 14, 1_000_000_000)).unwrap();
        pool.add_transaction(signed_tx(&key, 13, 1_000_000_000)).unwrap();
        assert!(pool.has_ready());
        assert!(pool.entries().iter().all(|e| e.ready));
        assert_eq!(pool.ready_transactions(0).len(), 2);
        // ready txs are never dropped by age
        pool.evict_stale_at(Instant::now() + QUEUED_TTL * 10);
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn spam_limits_underpriced_too_large_too_far_ahead() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let pool = Mempool::new(state_with(addr, U256::from(10u128).pow(U256::from(22)), 5));
        assert_eq!(pool.add_transaction(signed_tx(&key, 5, 7)), Err(PoolError::Underpriced));
        assert!(matches!(pool.add_transaction(signed_tx(&key, 5 + MAX_NONCE_AHEAD + 1, 1_000_000_000)), Err(PoolError::NonceTooHigh { .. })));
        let mut big = signed_tx(&key, 5, 1_000_000_000);
        big.input = Bytes::from(vec![0u8; MAX_TX_INPUT_BYTES + 1]);
        assert_eq!(pool.add_transaction(big), Err(PoolError::TooLarge));
        assert!(pool.add_transaction(signed_tx(&key, 5 + MAX_NONCE_AHEAD, 1_000_000_000)).is_ok());
    }

    fn signed_tx_input(key: &SigningKey, nonce: u64, input_len: usize, gas_limit: u64) -> Transaction {
        let req = TxRequest { kind: TxKind::Legacy { gas_price: 1_000_000_000 }, chain_id: CHAIN_ID, nonce, gas_limit, to: Some(Address::repeat_byte(0x22)), value: U256::from(1u64), input: Bytes::from(vec![1u8; input_len]) };
        let hash = req.signing_hash();
        let (sig, recid) = key.sign_prehash_recoverable(hash.as_slice()).unwrap();
        Transaction { kind: req.kind.clone(), chain_id: req.chain_id, nonce, gas_limit, to: req.to, value: req.value, input: req.input.clone(),
            signature: Signature { r: U256::from_be_slice(&sig.r().to_bytes()), s: U256::from_be_slice(&sig.s().to_bytes()), y_parity: recid.is_y_odd() } }
    }

    #[test]
    fn block_candidates_are_capped_by_bytes_not_stopped_by_one_big_gas_limit() {
        let pool;
        let keys: Vec<SigningKey> = (0..12).map(|_| SigningKey::random(&mut rand::thread_rng())).collect();
        {
            let dir = tempfile::tempdir().unwrap();
            let s = StateDb::new(Database::open(dir.into_path()).unwrap());
            for k in &keys { let mut a = Account::default(); a.balance = U256::from(10u128).pow(U256::from(22)); s.set_account(&addr_of(k), &a).unwrap(); }
            pool = Mempool::new(s);
        }
        // one tx declaring the whole block's gas, and 11 normal ones: all are candidates
        pool.add_transaction(signed_tx_input(&keys[0], 0, 0, BLOCK_GAS_LIMIT)).unwrap();
        for k in &keys[1..] { pool.add_transaction(signed_tx_input(k, 0, 100 * 1024, 2_000_000)).unwrap(); }
        let sel = pool.ready_transactions(0);
        let bytes: usize = sel.iter().map(|t| t.input.len()).sum();
        assert!(bytes <= MAX_BLOCK_TX_BYTES, "candidate calldata {bytes} within the block byte cap");
        assert!(sel.len() >= 10, "the big gas limit does not stop selection ({} selected)", sel.len());
    }

    #[test]
    fn rejects_low_nonce() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 5);
        let pool = Mempool::new(state);
        let tx = signed_tx(&key, 2, 1_000_000_000);
        assert!(matches!(
            pool.add_transaction(tx),
            Err(PoolError::NonceTooLow { .. })
        ));
    }

    #[test]
    fn rejects_insufficient_funds() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(1u64), 0);
        let pool = Mempool::new(state);
        let tx = signed_tx(&key, 0, 1_000_000_000);
        assert_eq!(
            pool.add_transaction(tx),
            Err(PoolError::InsufficientFunds)
        );
    }

    #[test]
    fn replacement_needs_fee_bump_and_drops_old() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 0);
        let pool = Mempool::new(state);
        let first = signed_tx(&key, 0, 1_000_000_000);
        pool.add_transaction(first.clone()).unwrap();
        // +5%: rejected.
        assert_eq!(
            pool.add_transaction(signed_tx(&key, 0, 1_050_000_000)),
            Err(PoolError::ReplacementUnderpriced)
        );
        // +10%: replaces, and the old one is gone entirely.
        let second = signed_tx(&key, 0, 1_100_000_000);
        pool.add_transaction(second.clone()).unwrap();
        assert_eq!(pool.len(), 1);
        assert!(!pool.contains(&first.hash()));
        assert!(pool.contains(&second.hash()));
        assert_eq!(pool.pending_gas(), 21_000);
    }

    #[test]
    fn per_sender_limit() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(22)), 0);
        let pool = Mempool::new(state);
        for n in 0..MAX_TXS_PER_SENDER as u64 {
            pool.add_transaction(signed_tx(&key, n, 1_000_000_000)).unwrap();
        }
        assert_eq!(
            pool.add_transaction(signed_tx(&key, MAX_TXS_PER_SENDER as u64, 1_000_000_000)),
            Err(PoolError::SenderLimit)
        );
    }

    #[test]
    fn pending_gas_counts_only_executable_txs() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 0);
        let pool = Mempool::new(state);
        pool.add_transaction(signed_tx(&key, 5, 1_000_000_000)).unwrap();
        assert_eq!(pool.pending_gas(), 0, "nonce gap: nothing executable");
        pool.add_transaction(signed_tx(&key, 0, 1_000_000_000)).unwrap();
        assert_eq!(pool.pending_gas(), 21_000);
    }

    #[test]
    fn evicts_txs_below_account_nonce() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 0);
        let pool = Mempool::new(state.clone());
        pool.add_transaction(signed_tx(&key, 0, 1_000_000_000)).unwrap();
        pool.add_transaction(signed_tx(&key, 1, 1_000_000_000)).unwrap();
        // Nonce 0 got used by some other tx (e.g. in a peer's block).
        let mut a = state.get_account(&addr).unwrap().unwrap();
        a.nonce = 1;
        state.set_account(&addr, &a).unwrap();
        pool.evict_stale();
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.ready_transactions(1_000_000_000)[0].nonce, 1);
    }

    #[test]
    fn orders_gapfree_run() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let addr = addr_of(&key);
        let state = state_with(addr, U256::from(10u128).pow(U256::from(20)), 0);
        let pool = Mempool::new(state);
        // Insert nonce 0,1,2 out of order.
        pool.add_transaction(signed_tx(&key, 2, 1_000_000_000)).unwrap();
        pool.add_transaction(signed_tx(&key, 0, 1_000_000_000)).unwrap();
        pool.add_transaction(signed_tx(&key, 1, 1_000_000_000)).unwrap();
        let ready = pool.ready_transactions(1_000_000_000);
        let nonces: Vec<u64> = ready.iter().map(|t| t.nonce).collect();
        assert_eq!(nonces, vec![0, 1, 2]);
    }
}

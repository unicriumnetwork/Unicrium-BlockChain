//! The state a block runs against, backed by a witness instead of a database.
//!
//! [`WitnessState`] plays the node's `StateDb` stage: reads come from the parent's state tries
//! (resolved node by node from the witness, every node checked against its hash, so a value read
//! here is proven against the parent's state root), writes are kept in memory, and the new state
//! root is computed by updating the sparse tries exactly like the node's full recomputation would
//! come out. [`Overlay`] is the node's `StateOverlay` (evm/src/db_adapter.rs) on top of it.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use alloy_primitives::{keccak256, Address, Bytes, B256, U256};
use alloy_rlp::{Decodable, Encodable, Header as RlpHeader};
use revm::primitives::{AccountInfo, Bytecode, HashMap as RevmHashMap};
use revm::{Database, DatabaseCommit};

use crate::trie::{SparseTrie, TrieError};
use crate::types::{Account, StakeInfo, EMPTY_ROOT_HASH, KECCAK_EMPTY};

/// Which trie a node belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrieId {
    Accounts,
    Storage(Address),
}

/// Something the witness lacks (the gateway adds it and tries again; on the device it is an error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    Node { trie: TrieId, path: Vec<u8>, hash: B256 },
    Code(B256),
    /// A node in the witness does not hash to its reference, or cannot be decoded.
    BadWitness,
}

/// Witness nodes by hash (account and storage tries share one pool).
pub type NodePool = BTreeMap<B256, Bytes>;

/// Direct reads from a full state (the gateway): used once per block to learn which accounts and
/// slots it touches, so their proofs can be fetched in one go. Same meaning as the trie reads: an
/// empty account is absent.
pub trait Direct {
    fn account(&self, address: &Address) -> Option<Account>;
    fn storage(&self, address: &Address, slot: &U256) -> U256;
    fn code(&self, hash: &B256) -> Bytes;
}

pub struct WitnessState<'w> {
    nodes: &'w NodePool,
    codes: BTreeMap<B256, Bytes>,
    account_trie: SparseTrie,
    /// pre-state accounts as read (None = absent), so a second read needs no trie walk
    pre_accounts: BTreeMap<Address, Option<Account>>,
    storage_tries: BTreeMap<Address, SparseTrie>,
    /// writes of this block (None = deleted)
    accounts: BTreeMap<Address, Option<Account>>,
    storage: BTreeMap<(Address, U256), U256>,
    pub stakes: BTreeMap<Address, StakeInfo>,
    /// first thing the witness lacked; once set the result of the run is that
    pub missing: Option<Missing>,
    direct: Option<&'w dyn Direct>,
    /// accounts and slots read or written (for the gateway's witness)
    pub touched_accounts: BTreeSet<Address>,
    pub touched_slots: BTreeSet<(Address, U256)>,
}

fn decode_account(leaf: &[u8]) -> Option<Account> {
    let mut b = leaf;
    let h = RlpHeader::decode(&mut b).ok()?;
    if !h.list {
        return None;
    }
    let nonce = u64::decode(&mut b).ok()?;
    let balance = U256::decode(&mut b).ok()?;
    let storage_root = B256::decode(&mut b).ok()?;
    let code_hash = B256::decode(&mut b).ok()?;
    Some(Account { nonce, balance, code_hash, storage_root })
}

/// storage/src/state.rs encode_account_leaf
pub fn encode_account_leaf(account: &Account, storage_root: B256) -> Vec<u8> {
    let mut list = Vec::new();
    account.nonce.encode(&mut list);
    account.balance.encode(&mut list);
    storage_root.encode(&mut list);
    account.code_hash.encode(&mut list);
    let mut out = Vec::new();
    RlpHeader { list: true, payload_length: list.len() }.encode(&mut out);
    out.extend_from_slice(&list);
    out
}

impl<'w> WitnessState<'w> {
    pub fn new(state_root: B256, nodes: &'w NodePool, codes: &[Bytes], stakes: BTreeMap<Address, StakeInfo>) -> Self {
        let codes = codes.iter().map(|c| (keccak256(c), c.clone())).collect();
        WitnessState {
            nodes,
            codes,
            account_trie: SparseTrie::new(state_root),
            pre_accounts: BTreeMap::new(),
            storage_tries: BTreeMap::new(),
            accounts: BTreeMap::new(),
            storage: BTreeMap::new(),
            stakes,
            missing: None,
            direct: None,
            touched_accounts: BTreeSet::new(),
            touched_slots: BTreeSet::new(),
        }
    }

    /// Read everything from `direct` instead of the witness (no roots: see [`Self::touched_accounts`]).
    pub fn with_direct(mut self, direct: &'w dyn Direct) -> Self {
        self.direct = Some(direct);
        self
    }

    fn note(&mut self, trie: TrieId, e: TrieError) {
        if self.missing.is_none() {
            self.missing = Some(match e {
                TrieError::MissingNode { path, hash } => Missing::Node { trie, path, hash },
                _ => Missing::BadWitness,
            });
        }
    }

    fn pre_account(&mut self, address: &Address) -> Option<Account> {
        if let Some(a) = self.pre_accounts.get(address) {
            return a.clone();
        }
        self.touched_accounts.insert(*address);
        if let Some(d) = self.direct {
            let a = d.account(address).filter(|a| !a.is_empty());
            self.pre_accounts.insert(*address, a.clone());
            return a;
        }
        let nodes = self.nodes;
        let mut resolve = |_: &[u8], h: B256| nodes.get(&h).map(|n| n.to_vec());
        let got = match self.account_trie.get(&keccak256(address), &mut resolve) {
            Ok(v) => v,
            Err(e) => {
                self.note(TrieId::Accounts, e);
                return None;
            }
        };
        let acct = match got {
            Some(leaf) => match decode_account(&leaf) {
                Some(a) => Some(a),
                None => {
                    self.missing.get_or_insert(Missing::BadWitness);
                    None
                }
            },
            None => None,
        };
        self.pre_accounts.insert(*address, acct.clone());
        acct
    }

    fn storage_trie(&mut self, address: &Address) -> &mut SparseTrie {
        if !self.storage_tries.contains_key(address) {
            let root = self.pre_account(address).map(|a| a.storage_root).unwrap_or(EMPTY_ROOT_HASH);
            self.storage_tries.insert(*address, SparseTrie::new(root));
        }
        self.storage_tries.get_mut(address).unwrap()
    }

    // ---- the StateDb interface the executor and the chain logic use

    pub fn get_account(&mut self, address: &Address) -> Option<Account> {
        if let Some(a) = self.accounts.get(address) {
            return a.clone();
        }
        self.pre_account(address)
    }

    pub fn set_account(&mut self, address: &Address, account: &Account) {
        self.touched_accounts.insert(*address);
        self.accounts.insert(*address, Some(account.clone()));
    }

    pub fn delete_account(&mut self, address: &Address) {
        self.touched_accounts.insert(*address);
        self.accounts.insert(*address, None);
    }

    /// The codes read (direct mode), for the witness.
    pub fn codes_read(&self) -> Vec<Bytes> {
        self.codes.values().filter(|c| !c.is_empty()).cloned().collect()
    }

    pub fn get_storage(&mut self, address: &Address, slot: &U256) -> U256 {
        if let Some(v) = self.storage.get(&(*address, *slot)) {
            return *v;
        }
        self.touched_slots.insert((*address, *slot));
        if let Some(d) = self.direct {
            return d.storage(address, slot);
        }
        let nodes = self.nodes;
        let key = keccak256(slot.to_be_bytes::<32>());
        let mut resolve = |_: &[u8], h: B256| nodes.get(&h).map(|n| n.to_vec());
        let r = self.storage_trie(address).get(&key, &mut resolve);
        match r {
            Ok(Some(v)) => {
                let mut b = v.as_slice();
                match U256::decode(&mut b) {
                    Ok(x) => x,
                    Err(_) => {
                        self.missing.get_or_insert(Missing::BadWitness);
                        U256::ZERO
                    }
                }
            }
            Ok(None) => U256::ZERO,
            Err(e) => {
                self.note(TrieId::Storage(*address), e);
                U256::ZERO
            }
        }
    }

    pub fn set_storage(&mut self, address: &Address, slot: &U256, value: &U256) {
        self.touched_slots.insert((*address, *slot));
        self.storage.insert((*address, *slot), *value);
    }

    pub fn get_code(&mut self, code_hash: &B256) -> Bytes {
        if *code_hash == KECCAK_EMPTY {
            return Bytes::new();
        }
        if let Some(d) = self.direct {
            if !self.codes.contains_key(code_hash) {
                let c = d.code(code_hash);
                self.codes.insert(*code_hash, c);
            }
        }
        match self.codes.get(code_hash) {
            Some(c) => c.clone(),
            None => {
                self.missing.get_or_insert(Missing::Code(*code_hash));
                Bytes::new()
            }
        }
    }

    pub fn set_code(&mut self, code: &Bytes) {
        self.codes.insert(keccak256(code), code.clone());
    }

    pub fn get_stake(&self, address: &Address) -> Option<StakeInfo> {
        self.stakes.get(address).cloned()
    }

    /// storage/src/state.rs set_stake: an empty record is deleted.
    pub fn set_stake(&mut self, address: &Address, info: &StakeInfo) {
        if info.is_empty() {
            self.stakes.remove(address);
        } else {
            self.stakes.insert(*address, info.clone());
        }
    }

    /// all_stakes: the records in key (address) order, like the node's RocksDB iteration.
    pub fn all_stakes(&self) -> Vec<(Address, StakeInfo)> {
        self.stakes.iter().map(|(a, i)| (*a, i.clone())).collect()
    }

    /// compute_state_root after this block's writes: storage tries first (zero slots pruned), then
    /// the account trie (empty and deleted accounts are not in it).
    pub fn state_root(&mut self) -> B256 {
        let nodes = self.nodes;
        let mut resolve = |_: &[u8], h: B256| nodes.get(&h).map(|n| n.to_vec());
        // storage writes
        let writes: Vec<((Address, U256), U256)> = self.storage.iter().map(|(k, v)| (*k, *v)).collect();
        for ((address, slot), value) in writes {
            let key = keccak256(slot.to_be_bytes::<32>());
            let r = if value.is_zero() {
                self.storage_trie(&address).remove(&key, &mut resolve)
            } else {
                let mut enc = Vec::new();
                value.encode(&mut enc);
                self.storage_trie(&address).insert(&key, enc, &mut resolve)
            };
            if let Err(e) = r {
                self.note(TrieId::Storage(address), e);
            }
        }
        // every account whose leaf may change
        let mut touched: Vec<Address> = self.accounts.keys().copied().collect();
        for (a, _) in self.storage.keys() {
            if !touched.contains(a) {
                touched.push(*a);
            }
        }
        for address in touched {
            let acct = self.get_account(&address);
            let key = keccak256(address);
            let r = match acct {
                Some(a) if !a.is_empty() => {
                    let sroot = match self.storage_tries.get_mut(&address) {
                        Some(t) => t.root(),
                        None => self.pre_account(&address).map(|p| p.storage_root).unwrap_or(EMPTY_ROOT_HASH),
                    };
                    self.account_trie.insert(&key, encode_account_leaf(&a, sroot), &mut resolve)
                }
                _ => self.account_trie.remove(&key, &mut resolve),
            };
            if let Err(e) = r {
                self.note(TrieId::Accounts, e);
            }
        }
        self.account_trie.root()
    }
}

/// compute_staking_root: a trie over keccak(staker) -> JSON(StakeInfo), all records.
pub fn staking_root(stakes: &BTreeMap<Address, StakeInfo>) -> B256 {
    let mut t = SparseTrie::new(EMPTY_ROOT_HASH);
    let mut none = |_: &[u8], _: B256| None;
    for (addr, info) in stakes {
        let val = serde_json::to_vec(info).expect("StakeInfo serializes");
        t.insert(&keccak256(addr), val, &mut none).expect("insert into a fully known trie");
    }
    t.root()
}

// ---------------------------------------------------------------- the node's StateOverlay

pub struct Overlay<'a, 'w> {
    pub state: &'a mut WitnessState<'w>,
    accounts: BTreeMap<Address, Option<Account>>,
    storage: BTreeMap<(Address, U256), U256>,
    code: BTreeMap<B256, Bytes>,
}

impl<'a, 'w> Overlay<'a, 'w> {
    pub fn new(state: &'a mut WitnessState<'w>) -> Self {
        Overlay { state, accounts: BTreeMap::new(), storage: BTreeMap::new(), code: BTreeMap::new() }
    }

    fn load_account(&mut self, address: &Address) -> Account {
        if let Some(pending) = self.accounts.get(address) {
            return pending.clone().unwrap_or_default();
        }
        self.state.get_account(address).unwrap_or_default()
    }

    fn load_code(&mut self, code_hash: &B256) -> Bytes {
        if let Some(code) = self.code.get(code_hash) {
            return code.clone();
        }
        self.state.get_code(code_hash)
    }

    fn load_storage(&mut self, address: &Address, slot: &U256) -> U256 {
        if let Some(v) = self.storage.get(&(*address, *slot)) {
            return *v;
        }
        self.state.get_storage(address, slot)
    }

    pub fn persist(self) {
        for code in self.code.values() {
            self.state.set_code(code);
        }
        for ((address, slot), value) in &self.storage {
            self.state.set_storage(address, slot, value);
        }
        for (address, maybe) in &self.accounts {
            match maybe {
                Some(a) => self.state.set_account(address, a),
                None => self.state.delete_account(address),
            }
        }
    }

    fn err(&self) -> Result<(), Missing> {
        match &self.state.missing {
            Some(m) => Err(m.clone()),
            None => Ok(()),
        }
    }
}

impl Database for Overlay<'_, '_> {
    type Error = Missing;

    fn basic(&mut self, address: revm::primitives::Address) -> Result<Option<AccountInfo>, Missing> {
        let addr = Address::from(address.0 .0);
        let acct = self.load_account(&addr);
        self.err()?;
        if acct.is_empty() {
            return Ok(None);
        }
        let code = self.load_code(&acct.code_hash);
        self.err()?;
        let bytecode = if code.is_empty() { None } else { Some(Bytecode::new_raw(code.0.clone().into())) };
        Ok(Some(AccountInfo {
            balance: revm::primitives::U256::from_be_bytes(acct.balance.to_be_bytes::<32>()),
            nonce: acct.nonce,
            code_hash: revm::primitives::B256::from(acct.code_hash.0),
            code: bytecode,
        }))
    }

    fn code_by_hash(&mut self, code_hash: revm::primitives::B256) -> Result<Bytecode, Missing> {
        let code = self.load_code(&B256::from(code_hash.0));
        self.err()?;
        Ok(Bytecode::new_raw(code.0.clone().into()))
    }

    fn storage(&mut self, address: revm::primitives::Address, index: revm::primitives::U256) -> Result<revm::primitives::U256, Missing> {
        let v = self.load_storage(&Address::from(address.0 .0), &U256::from_be_bytes(index.to_be_bytes::<32>()));
        self.err()?;
        Ok(revm::primitives::U256::from_be_bytes(v.to_be_bytes::<32>()))
    }

    fn block_hash(&mut self, _number: u64) -> Result<revm::primitives::B256, Missing> {
        Ok(revm::primitives::B256::ZERO)
    }
}

impl DatabaseCommit for Overlay<'_, '_> {
    fn commit(&mut self, changes: RevmHashMap<revm::primitives::Address, revm::primitives::Account>) {
        for (revm_addr, revm_acct) in changes {
            if !revm_acct.is_touched() {
                continue;
            }
            let address = Address::from(revm_addr.0 .0);
            if revm_acct.is_selfdestructed() {
                self.accounts.insert(address, None);
                continue;
            }
            let info = &revm_acct.info;
            let mut acct = self.load_account(&address);
            acct.nonce = info.nonce;
            acct.balance = U256::from_be_bytes(info.balance.to_be_bytes::<32>());
            acct.code_hash = B256::from(info.code_hash.0);
            if let Some(code) = &info.code {
                if !code.is_empty() {
                    self.code.insert(acct.code_hash, Bytes::from(code.original_bytes().to_vec()));
                }
            }
            for (slot, value) in revm_acct.storage.iter() {
                if value.is_changed() {
                    self.storage.insert(
                        (address, U256::from_be_bytes(slot.to_be_bytes::<32>())),
                        U256::from_be_bytes(value.present_value().to_be_bytes::<32>()),
                    );
                }
            }
            self.accounts.insert(address, Some(acct));
        }
    }
}

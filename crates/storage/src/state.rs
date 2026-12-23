//! Persistent world state: accounts, contract storage, code, and the
//! Ethereum-compatible state root computed via a Merkle Patricia Trie.

use alloy_primitives::{keccak256, Address, Bytes, B256, U256};
use alloy_rlp::Encodable;
use alloy_trie::{HashBuilder, Nibbles};
use std::collections::BTreeMap;
use unicrium_types::{Account, StakeInfo, ValidatorSnapshotEntry};

use crate::db::{cf, Database, PendingSlots, Result, StorageError};

/// Read/write access to the persistent world state.
#[derive(Clone)]
pub struct StateDb {
    db: Database,
}

impl StateDb {
    pub fn new(db: Database) -> Self {
        StateDb { db }
    }

    pub fn database(&self) -> &Database {
        &self.db
    }

    // ---- Accounts -------------------------------------------------------

    pub fn get_account(&self, address: &Address) -> Result<Option<Account>> {
        match self.db.get(cf::ACCOUNTS, address.as_slice())? {
            Some(bytes) => {
                let acct = serde_json::from_slice(&bytes)
                    .map_err(|e| StorageError::Codec(e.to_string()))?;
                Ok(Some(acct))
            }
            None => Ok(None),
        }
    }

    pub fn set_account(&self, address: &Address, account: &Account) -> Result<()> {
        let bytes = serde_json::to_vec(account)
            .map_err(|e| StorageError::Codec(e.to_string()))?;
        self.db.put(cf::ACCOUNTS, address.as_slice(), &bytes)
    }

    pub fn delete_account(&self, address: &Address) -> Result<()> {
        self.db.delete(cf::ACCOUNTS, address.as_slice())
    }

    // ---- Staking --------------------------------------------------------

    pub fn get_stake(&self, address: &Address) -> Result<Option<StakeInfo>> {
        match self.db.get(cf::STAKING, address.as_slice())? {
            Some(bytes) => {
                let info = serde_json::from_slice(&bytes)
                    .map_err(|e| StorageError::Codec(e.to_string()))?;
                Ok(Some(info))
            }
            None => Ok(None),
        }
    }

    pub fn set_stake(&self, address: &Address, info: &StakeInfo) -> Result<()> {
        if info.is_empty() {
            return self.db.delete(cf::STAKING, address.as_slice());
        }
        let bytes = serde_json::to_vec(info)
            .map_err(|e| StorageError::Codec(e.to_string()))?;
        self.db.put(cf::STAKING, address.as_slice(), &bytes)
    }

    // ---- Validator set snapshots -----------------------------------------

    /// Validator set snapshot effective at `height` (written at commit of
    /// `height - 1`). None means no snapshot was persisted for that height.
    pub fn get_validator_snapshot(
        &self,
        height: u64,
    ) -> Result<Option<Vec<ValidatorSnapshotEntry>>> {
        match self.db.get(cf::VSETS, &height.to_be_bytes())? {
            Some(bytes) => {
                let entries = serde_json::from_slice(&bytes)
                    .map_err(|e| StorageError::Codec(e.to_string()))?;
                Ok(Some(entries))
            }
            None => Ok(None),
        }
    }

    pub fn set_validator_snapshot(
        &self,
        height: u64,
        entries: &[ValidatorSnapshotEntry],
    ) -> Result<()> {
        let bytes = serde_json::to_vec(entries)
            .map_err(|e| StorageError::Codec(e.to_string()))?;
        self.db.put(cf::VSETS, &height.to_be_bytes(), &bytes)
    }

    /// All staking records (address -> StakeInfo). Used to rebuild the active
    /// validator set each block and to compute the staking root.
    pub fn all_stakes(&self) -> Result<Vec<(Address, StakeInfo)>> {
        let mut out = Vec::new();
        for (k, v) in self.db.iter_cf(cf::STAKING)? {
            if k.len() == 20 {
                let addr = Address::from_slice(&k);
                let info: StakeInfo = serde_json::from_slice(&v)
                    .map_err(|e| StorageError::Codec(e.to_string()))?;
                out.push((addr, info));
            }
        }
        Ok(out)
    }

    /// Deterministic commitment over all staking records, surfaced in the
    /// block header so peers can verify staking state independently.
    pub fn compute_staking_root(&self) -> Result<B256> {
        let mut leaves: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
        for (addr, info) in self.all_stakes()? {
            let key = keccak256(addr.as_slice());
            let val = serde_json::to_vec(&info)
                .map_err(|e| StorageError::Codec(e.to_string()))?;
            leaves.insert(key, val);
        }
        Ok(build_trie_root(leaves))
    }

    // ---- Contract storage ----------------------------------------------

    fn storage_key(address: &Address, slot: &U256) -> Vec<u8> {
        let mut key = Vec::with_capacity(52);
        key.extend_from_slice(address.as_slice());
        key.extend_from_slice(&slot.to_be_bytes::<32>());
        key
    }

    pub fn get_storage(&self, address: &Address, slot: &U256) -> Result<U256> {
        match self.db.get(cf::STORAGE, &Self::storage_key(address, slot))? {
            Some(bytes) if bytes.len() == 32 => {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&bytes);
                Ok(U256::from_be_bytes(arr))
            }
            _ => Ok(U256::ZERO),
        }
    }

    pub fn set_storage(&self, address: &Address, slot: &U256, value: &U256) -> Result<()> {
        let key = Self::storage_key(address, slot);
        if value.is_zero() {
            // Zero slots are pruned to keep the trie minimal (EVM semantics).
            let _ = self.db.delete(cf::STORAGE, &key);
            Ok(())
        } else {
            self.db.put(cf::STORAGE, &key, &value.to_be_bytes::<32>())
        }
    }

    // ---- Code -----------------------------------------------------------

    pub fn get_code(&self, code_hash: &B256) -> Result<Bytes> {
        match self.db.get(cf::CODE, code_hash.as_slice())? {
            Some(bytes) => Ok(Bytes::from(bytes)),
            None => Ok(Bytes::new()),
        }
    }

    pub fn set_code(&self, code: &Bytes) -> Result<B256> {
        let hash = keccak256(code);
        self.db.put(cf::CODE, hash.as_slice(), code)?;
        Ok(hash)
    }

    // ---- State root -----------------------------------------------------

    /// Compute the global state root over all accounts. Each account is RLP-
    /// encoded as `[nonce, balance, storage_root, code_hash]` (Ethereum's
    /// account leaf layout) and inserted into a Merkle Patricia Trie keyed by
    /// `keccak256(address)`.
    ///
    /// Storage roots of accounts this handle has not modified come from the
    /// shared cache; only modified accounts are rehashed. The result is the
    /// same as rehashing everything.
    pub fn compute_state_root(&self) -> Result<B256> {
        self.warm_roots()?;
        let pending = self.db.pending_storage();
        // Gather and sort leaves by hashed key — HashBuilder requires
        // nibble-sorted insertion order.
        let mut leaves: BTreeMap<B256, Vec<u8>> = BTreeMap::new();

        for (key, value) in self.db.iter_cf(cf::ACCOUNTS)? {
            if key.len() != 20 {
                continue;
            }
            let address = Address::from_slice(&key);
            let account: Account = serde_json::from_slice(&value)
                .map_err(|e| StorageError::Codec(e.to_string()))?;
            if account.is_empty() {
                continue;
            }
            let storage_root = self.storage_root_with(&address, pending.get(&address.0 .0))?;
            let encoded = encode_account_leaf(&account, storage_root);
            leaves.insert(keccak256(address.as_slice()), encoded);
        }

        Ok(build_trie_root(leaves))
    }

    /// EIP-1186 style proof against the current state root: the account trie path for `address`
    /// and, for each of `slots`, the path in its storage trie. An absent account or zero slot comes
    /// with a proof of absence. Built from the same leaves as [`Self::compute_state_root`].
    pub fn proof(&self, address: &Address, slots: &[B256]) -> Result<StateProof> {
        self.warm_roots()?;
        let pending = self.db.pending_storage();
        let mut leaves: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
        for (key, value) in self.db.iter_cf(cf::ACCOUNTS)? {
            if key.len() != 20 {
                continue;
            }
            let a = Address::from_slice(&key);
            let account: Account = serde_json::from_slice(&value)
                .map_err(|e| StorageError::Codec(e.to_string()))?;
            if account.is_empty() {
                continue;
            }
            let storage_root = self.storage_root_with(&a, pending.get(&a.0 .0))?;
            leaves.insert(keccak256(a.as_slice()), encode_account_leaf(&account, storage_root));
        }
        let target = Nibbles::unpack(keccak256(address.as_slice()));
        let (state_root, account_proof) = root_with_proof(leaves, &[target.clone()]);
        let account = self.get_account(address)?.filter(|a| !a.is_empty());
        // storage trie of this account
        let sleaves = self.storage_leaves(address, pending.get(&address.0 .0))?;
        let targets: Vec<Nibbles> = slots.iter().map(|s| Nibbles::unpack(keccak256(s.as_slice()))).collect();
        let values: Vec<U256> = slots
            .iter()
            .map(|s| self.get_storage(address, &U256::from_be_bytes(s.0)).unwrap_or_default())
            .collect();
        let (storage_root, nodes) = root_with_proof(sleaves, &targets);
        let storage = slots
            .iter()
            .zip(targets.iter())
            .zip(values)
            .map(|((slot, t), v)| (*slot, v, nodes.matching_nodes_sorted(t).into_iter().map(|(_, n)| n.to_vec()).collect()))
            .collect();
        Ok(StateProof {
            state_root,
            account,
            storage_root,
            account_proof: account_proof.matching_nodes_sorted(&target).into_iter().map(|(_, n)| n.to_vec()).collect(),
            storage,
        })
    }

    /// Proof nodes, in one pass per trie, for `accounts` in the account trie and for each
    /// `(account, slots)` in that account's storage trie (present or absent keys alike). Read-only;
    /// for witnesses of stateless validators.
    pub fn multiproof_nodes(&self, accounts: &[Address], slots: &[(Address, Vec<B256>)]) -> Result<Vec<Vec<u8>>> {
        self.warm_roots()?;
        let pending = self.db.pending_storage();
        let mut out = Vec::new();
        if !accounts.is_empty() {
            let mut leaves: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
            for (key, value) in self.db.iter_cf(cf::ACCOUNTS)? {
                if key.len() != 20 {
                    continue;
                }
                let a = Address::from_slice(&key);
                let account: Account = serde_json::from_slice(&value)
                    .map_err(|e| StorageError::Codec(e.to_string()))?;
                if account.is_empty() {
                    continue;
                }
                let storage_root = self.storage_root_with(&a, pending.get(&a.0 .0))?;
                leaves.insert(keccak256(a.as_slice()), encode_account_leaf(&account, storage_root));
            }
            let targets: Vec<Nibbles> = accounts.iter().map(|a| Nibbles::unpack(keccak256(a.as_slice()))).collect();
            let (_, nodes) = root_with_proof(leaves, &targets);
            out.extend(nodes.into_inner().into_values().map(|n| n.to_vec()));
        }
        for (a, ss) in slots {
            let leaves = self.storage_leaves(a, pending.get(&a.0 .0))?;
            if leaves.is_empty() {
                continue;
            }
            let targets: Vec<Nibbles> = ss.iter().map(|s| Nibbles::unpack(keccak256(s.as_slice()))).collect();
            let (_, nodes) = root_with_proof(leaves, &targets);
            out.extend(nodes.into_inner().into_values().map(|n| n.to_vec()));
        }
        Ok(out)
    }

    /// Trie nodes on the path `nibbles` (a prefix of a hashed key) in the account trie
    /// (`account = None`) or in `account`'s storage trie: every node whose path is a prefix of it,
    /// so the node at `nibbles` itself if there is one. Read-only; for witnesses of stateless
    /// validators (the light validator gateway).
    pub fn trie_nodes(&self, account: Option<&Address>, nibbles: &[u8]) -> Result<Vec<Vec<u8>>> {
        self.warm_roots()?;
        let pending = self.db.pending_storage();
        let leaves = match account {
            Some(a) => self.storage_leaves(a, pending.get(&a.0 .0))?,
            None => {
                let mut leaves: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
                for (key, value) in self.db.iter_cf(cf::ACCOUNTS)? {
                    if key.len() != 20 {
                        continue;
                    }
                    let a = Address::from_slice(&key);
                    let account: Account = serde_json::from_slice(&value)
                        .map_err(|e| StorageError::Codec(e.to_string()))?;
                    if account.is_empty() {
                        continue;
                    }
                    let storage_root = self.storage_root_with(&a, pending.get(&a.0 .0))?;
                    leaves.insert(keccak256(a.as_slice()), encode_account_leaf(&account, storage_root));
                }
                leaves
            }
        };
        let mut path: Vec<u8> = nibbles.iter().map(|n| n & 0x0f).take(64).collect();
        path.resize(64, 0);
        let target = Nibbles::from_nibbles_unchecked(path);
        let (_, nodes) = root_with_proof(leaves, &[target.clone()]);
        Ok(nodes.matching_nodes_sorted(&target).into_iter().map(|(_, n)| n.to_vec()).collect())
    }

    /// Compute the storage trie root for a single account.
    pub fn compute_storage_root(&self, address: &Address) -> Result<B256> {
        let pending = self.db.pending_storage();
        self.storage_root_with(address, pending.get(&address.0 .0))
    }

    fn storage_root_with(&self, address: &Address, pending: Option<&PendingSlots>) -> Result<B256> {
        let generation = {
            let cache = self.db.roots().lock();
            if pending.is_none() {
                if let Some(root) = cache.map.get(&address.0 .0) {
                    return Ok(B256::from(*root));
                }
            }
            cache.generation
        };
        let leaves = self.storage_leaves(address, pending)?;
        let root = build_trie_root(leaves);
        if pending.is_none() {
            let mut cache = self.db.roots().lock();
            if cache.generation == generation {
                cache.map.insert(address.0 .0, root.0);
            }
        }
        Ok(root)
    }

    /// Storage trie leaves of `address`: committed slots overlaid with `pending` writes.
    fn storage_leaves(&self, address: &Address, pending: Option<&PendingSlots>) -> Result<BTreeMap<B256, Vec<u8>>> {
        let mut leaves: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
        for (key, value) in self.db.iter_prefix(cf::STORAGE, address.as_slice())? {
            if pending.is_some_and(|p| p.contains_key(key.as_ref())) {
                continue;
            }
            add_slot_leaf(&mut leaves, &key, &value);
        }
        if let Some(p) = pending {
            for (key, value) in p {
                if let Some(value) = value {
                    add_slot_leaf(&mut leaves, key, value);
                }
            }
        }
        Ok(leaves)
    }

    /// After a restart: fill the cache with one pass over contract storage
    /// (keys are ordered by address), plus the empty root for accounts
    /// without storage.
    fn warm_roots(&self) -> Result<()> {
        let generation = {
            let cache = self.db.roots().lock();
            if cache.warm {
                return Ok(());
            }
            cache.generation
        };
        let mut found: Vec<([u8; 20], B256)> = Vec::new();
        let mut current: Option<[u8; 20]> = None;
        let mut leaves: BTreeMap<B256, Vec<u8>> = BTreeMap::new();
        self.db.for_each_committed(cf::STORAGE, |key, value| {
            if key.len() != 52 {
                return;
            }
            let mut a = [0u8; 20];
            a.copy_from_slice(&key[..20]);
            if current != Some(a) {
                if let Some(prev) = current {
                    found.push((prev, build_trie_root(std::mem::take(&mut leaves))));
                }
                current = Some(a);
            }
            add_slot_leaf(&mut leaves, key, value);
        })?;
        if let Some(prev) = current {
            found.push((prev, build_trie_root(leaves)));
        }
        let mut cache = self.db.roots().lock();
        if cache.generation == generation {
            for (a, root) in found {
                cache.map.insert(a, root.0);
            }
            cache.warm = true;
        }
        Ok(())
    }
}

/// Add one storage slot (key = address ++ slot, 32-byte value) as a trie leaf.
fn add_slot_leaf(leaves: &mut BTreeMap<B256, Vec<u8>>, key: &[u8], value: &[u8]) {
    if key.len() != 52 || value.len() != 32 {
        return;
    }
    let mut val_bytes = [0u8; 32];
    val_bytes.copy_from_slice(value);
    let val = U256::from_be_bytes(val_bytes);
    if val.is_zero() {
        return;
    }
    // Storage leaf value is the RLP of the big-endian-trimmed integer.
    let mut encoded = Vec::new();
    val.encode(&mut encoded);
    leaves.insert(keccak256(&key[20..]), encoded);
}

/// RLP-encode an account leaf as `[nonce, balance, storage_root, code_hash]`.
fn encode_account_leaf(account: &Account, storage_root: B256) -> Vec<u8> {
    use alloy_rlp::Header as RlpHeader;
    let mut list = Vec::new();
    account.nonce.encode(&mut list);
    account.balance.encode(&mut list);
    storage_root.encode(&mut list);
    account.code_hash.encode(&mut list);
    let mut out = Vec::new();
    RlpHeader {
        list: true,
        payload_length: list.len(),
    }
    .encode(&mut out);
    out.extend_from_slice(&list);
    out
}

/// An EIP-1186 style state proof (see [`StateDb::proof`]).
#[derive(Debug, Clone)]
pub struct StateProof {
    pub state_root: B256,
    pub account: Option<Account>,
    pub storage_root: B256,
    pub account_proof: Vec<Vec<u8>>,
    /// (slot, value, proof nodes from the storage root down)
    pub storage: Vec<(B256, U256, Vec<Vec<u8>>)>,
}

/// Trie root plus the proof nodes for `targets`.
fn root_with_proof(leaves: BTreeMap<B256, Vec<u8>>, targets: &[Nibbles]) -> (B256, alloy_trie::proof::ProofNodes) {
    let mut builder = HashBuilder::default().with_proof_retainer(alloy_trie::proof::ProofRetainer::new(targets.to_vec()));
    for (hashed_key, value) in leaves {
        builder.add_leaf(Nibbles::unpack(hashed_key.as_slice()), &value);
    }
    let root = builder.root();
    (root, builder.take_proof_nodes())
}

/// Build a Merkle Patricia Trie root from hashed-key leaves.
fn build_trie_root(leaves: BTreeMap<B256, Vec<u8>>) -> B256 {
    if leaves.is_empty() {
        return alloy_trie::EMPTY_ROOT_HASH;
    }
    let mut builder = HashBuilder::default();
    for (hashed_key, value) in leaves {
        let nibbles = Nibbles::unpack(hashed_key.as_slice());
        builder.add_leaf(nibbles, &value);
    }
    builder.root()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mkstate() -> StateDb {
        let dir = tempfile::tempdir().unwrap();
        // Leak the dir so it outlives the test db handle.
        let path = dir.into_path();
        StateDb::new(Database::open(path).unwrap())
    }

    #[test]
    fn account_roundtrip() {
        let s = mkstate();
        let addr = Address::repeat_byte(0xab);
        let mut acct = Account::default();
        acct.balance = U256::from(1234u64);
        acct.nonce = 5;
        s.set_account(&addr, &acct).unwrap();
        assert_eq!(s.get_account(&addr).unwrap().unwrap(), acct);
    }

    #[test]
    fn storage_roundtrip_and_zero_prune() {
        let s = mkstate();
        let addr = Address::repeat_byte(1);
        let slot = U256::from(7u64);
        s.set_storage(&addr, &slot, &U256::from(99u64)).unwrap();
        assert_eq!(s.get_storage(&addr, &slot).unwrap(), U256::from(99u64));
        s.set_storage(&addr, &slot, &U256::ZERO).unwrap();
        assert_eq!(s.get_storage(&addr, &slot).unwrap(), U256::ZERO);
    }

    #[test]
    fn empty_state_root_is_empty_trie() {
        let s = mkstate();
        assert_eq!(s.compute_state_root().unwrap(), alloy_trie::EMPTY_ROOT_HASH);
    }

    #[test]
    fn state_root_changes_with_accounts() {
        let s = mkstate();
        let root0 = s.compute_state_root().unwrap();
        let addr = Address::repeat_byte(2);
        let mut acct = Account::default();
        acct.balance = U256::from(1u64);
        s.set_account(&addr, &acct).unwrap();
        let root1 = s.compute_state_root().unwrap();
        assert_ne!(root0, root1);
        // Deterministic: recomputing yields the same root.
        assert_eq!(root1, s.compute_state_root().unwrap());
    }

    /// The original algorithm: rescan everything for every account.
    fn slow_root(s: &StateDb) -> B256 {
        let all = s.db.iter_cf(cf::STORAGE).unwrap();
        let mut leaves = BTreeMap::new();
        for (key, value) in s.db.iter_cf(cf::ACCOUNTS).unwrap() {
            let address = Address::from_slice(&key);
            let account: Account = serde_json::from_slice(&value).unwrap();
            if account.is_empty() {
                continue;
            }
            let mut slots = BTreeMap::new();
            for (k, v) in &all {
                if k.len() == 52 && &k[..20] == address.as_slice() {
                    add_slot_leaf(&mut slots, k, v);
                }
            }
            leaves.insert(
                keccak256(address.as_slice()),
                encode_account_leaf(&account, build_trie_root(slots)),
            );
        }
        build_trie_root(leaves)
    }

    #[test]
    fn cached_root_matches_full_rescan() {
        let base = mkstate();
        let mut x: u64 = 0x9e3779b97f4a7c15;
        let mut rnd = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        for round in 0..60 {
            // Alternate staged blocks (committed or discarded) and direct writes.
            let staged = round % 4 != 3;
            let st = if staged { StateDb::new(base.db.staged()) } else { base.clone() };
            for _ in 0..25 {
                let addr = Address::repeat_byte(1 + rnd(12) as u8);
                match rnd(6) {
                    0 => {
                        let mut a = Account::default();
                        a.balance = U256::from(1 + rnd(1000));
                        st.set_account(&addr, &a).unwrap();
                    }
                    1 if rnd(4) == 0 => st.delete_account(&addr).unwrap(),
                    _ => st
                        .set_storage(&addr, &U256::from(rnd(20)), &U256::from(rnd(4)))
                        .unwrap(),
                }
                if rnd(5) == 0 {
                    assert_eq!(st.compute_state_root().unwrap(), slow_root(&st), "round {round}");
                }
            }
            let before = base.compute_state_root().unwrap();
            assert_eq!(before, slow_root(&base));
            assert_eq!(st.compute_state_root().unwrap(), slow_root(&st));
            if staged && rnd(3) > 0 {
                let after = st.compute_state_root().unwrap();
                st.db.commit_staged().unwrap();
                assert_eq!(base.compute_state_root().unwrap(), after);
            } else if staged {
                assert_eq!(base.compute_state_root().unwrap(), before, "discarded block leaked");
            }
            assert_eq!(base.compute_state_root().unwrap(), slow_root(&base));
        }
    }

    /// UNI_DB=/path/to/copy cargo test --release -p unicrium-storage real_db -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_db_root_matches() {
        let s = StateDb::new(Database::open(std::env::var("UNI_DB").unwrap()).unwrap());
        let t = std::time::Instant::now();
        let cold = s.compute_state_root().unwrap();
        println!("cold {:?}", t.elapsed());
        let t = std::time::Instant::now();
        assert_eq!(s.compute_state_root().unwrap(), cold);
        println!("warm {:?} root {cold}", t.elapsed());
        let t = std::time::Instant::now();
        assert_eq!(slow_root(&s), cold);
        println!("old algorithm (one shared scan) {:?}", t.elapsed());
    }
}

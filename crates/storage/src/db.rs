//! RocksDB-backed key-value store with named column families.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use rocksdb::{ColumnFamilyDescriptor, Options, DB};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("rocksdb error: {0}")]
    RocksDb(#[from] rocksdb::Error),

    #[error("column family not found: {0}")]
    MissingColumnFamily(String),

    #[error("codec error: {0}")]
    Codec(String),

    #[error("not found")]
    NotFound,
}

pub type Result<T> = std::result::Result<T, StorageError>;

/// Column family names.
pub mod cf {
    /// Block headers and bodies, keyed by block hash.
    pub const BLOCKS: &str = "blocks";
    /// Maps block number -> canonical block hash.
    pub const CANONICAL: &str = "canonical";
    /// Account state, keyed by address.
    pub const ACCOUNTS: &str = "accounts";
    /// Contract storage slots, keyed by address++slot.
    pub const STORAGE: &str = "storage";
    /// Contract bytecode, keyed by code hash.
    pub const CODE: &str = "code";
    /// Transaction receipts, keyed by tx hash.
    pub const RECEIPTS: &str = "receipts";
    /// Maps tx hash -> block hash (for lookups).
    pub const TX_INDEX: &str = "tx_index";
    /// Miscellaneous chain metadata (head pointer, genesis hash, etc).
    pub const META: &str = "meta";

    /// Validator staking records: address -> StakeInfo (JSON).
    pub const STAKING: &str = "staking";

    /// Per-height validator set snapshots: be64(height) -> JSON Vec<ValidatorSnapshotEntry>.
    pub const VSETS: &str = "vsets";

    /// BFT consensus data: commit certificates of decided blocks and the
    /// consensus app's undecided proposals (see unicrium-bft).
    pub const BFT: &str = "bft";

    pub const ALL: &[&str] = &[
        BLOCKS, CANONICAL, ACCOUNTS, STORAGE, CODE, RECEIPTS, TX_INDEX, META, STAKING, VSETS, BFT,
    ];
}

/// Upper bound for the write-ahead log; reaching it flushes the oldest data.
const MAX_WAL_BYTES: u64 = 64 * 1024 * 1024;
/// Memory for unflushed writes, across all column families.
const TOTAL_WRITE_BUFFER_BYTES: usize = 48 * 1024 * 1024;
/// Per column family.
const CF_WRITE_BUFFER_BYTES: usize = 8 * 1024 * 1024;

/// Pending writes of a staged handle: cf -> key -> Some(value) | None (delete).
type Staging = HashMap<String, BTreeMap<Vec<u8>, Option<Vec<u8>>>>;

/// Thin wrapper around a RocksDB instance exposing typed CF access.
///
/// A handle is either *direct* (writes go straight to RocksDB) or *staged*
/// (see [`Database::staged`]): writes are buffered in memory, reads see the
/// buffer layered over the database, and [`Database::commit_staged`] writes
/// everything in one atomic batch. Other handles on the same database never
/// see staged writes until they are committed.
#[derive(Clone)]
pub struct Database {
    db: Arc<DB>,
    staging: Option<Arc<Mutex<Staging>>>,
    /// Storage trie roots of committed state, shared by every handle.
    roots: Arc<Mutex<RootCache>>,
}

/// Cached storage roots (address bytes -> root) of *committed* contract
/// storage. Entries are dropped whenever a committed write touches that
/// account's slots. `generation` changes on every such write, so a root that
/// was computed while a write happened is never stored.
#[derive(Default)]
pub(crate) struct RootCache {
    pub(crate) generation: u64,
    pub(crate) warm: bool,
    pub(crate) map: HashMap<[u8; 20], [u8; 32]>,
}

/// Pending storage writes of one account: full key -> new value or deletion.
pub(crate) type PendingSlots = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

impl Database {
    /// Open (creating if necessary) a database at `path` with all column
    /// families registered.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        opts.increase_parallelism(num_cpus());
        // Without a limit RocksDB keeps the write-ahead log until every column
        // family has flushed, which grows to gigabytes on a small state.
        opts.set_max_total_wal_size(MAX_WAL_BYTES);
        opts.set_db_write_buffer_size(TOTAL_WRITE_BUFFER_BYTES);
        opts.set_keep_log_file_num(5);
        opts.set_max_log_file_size(4 * 1024 * 1024);

        let cfs: Vec<ColumnFamilyDescriptor> = cf::ALL
            .iter()
            .map(|name| {
                let mut cf_opts = Options::default();
                cf_opts.set_compression_type(rocksdb::DBCompressionType::Lz4);
                cf_opts.set_write_buffer_size(CF_WRITE_BUFFER_BYTES);
                ColumnFamilyDescriptor::new(*name, cf_opts)
            })
            .collect();

        let db = DB::open_cf_descriptors(&opts, path, cfs)?;
        Ok(Database {
            db: Arc::new(db),
            staging: None,
            roots: Arc::default(),
        })
    }

    /// A new staged handle on the same database, with an empty buffer.
    pub fn staged(&self) -> Database {
        Database {
            db: self.db.clone(),
            staging: Some(Arc::new(Mutex::new(Staging::new()))),
            roots: self.roots.clone(),
        }
    }

    pub(crate) fn roots(&self) -> &Mutex<RootCache> {
        &self.roots
    }

    /// Forget the cached roots of the accounts owning these STORAGE keys.
    /// Called before and after the write itself.
    fn forget_roots<'a>(&self, keys: impl Iterator<Item = &'a [u8]>) {
        let mut cache = self.roots.lock();
        let mut touched = false;
        for k in keys {
            touched = true;
            match k.get(..20).and_then(|a| <[u8; 20]>::try_from(a).ok()) {
                Some(a) => {
                    cache.map.remove(&a);
                }
                None => cache.map.clear(),
            }
        }
        if touched {
            cache.generation += 1;
        }
    }

    /// Staged (uncommitted) storage writes grouped by account.
    pub(crate) fn pending_storage(&self) -> BTreeMap<[u8; 20], PendingSlots> {
        let mut out: BTreeMap<[u8; 20], PendingSlots> = BTreeMap::new();
        if let Some(staging) = &self.staging {
            if let Some(m) = staging.lock().get(cf::STORAGE) {
                for (k, v) in m {
                    if let Some(a) = k.get(..20).and_then(|a| <[u8; 20]>::try_from(a).ok()) {
                        out.entry(a).or_default().insert(k.clone(), v.clone());
                    }
                }
            }
        }
        out
    }

    /// Visit every committed entry of a column family in key order.
    pub(crate) fn for_each_committed(&self, cf_name: &str, mut f: impl FnMut(&[u8], &[u8])) -> Result<()> {
        let cf = self.handle(cf_name)?;
        for item in self.db.iterator_cf(cf, rocksdb::IteratorMode::Start) {
            let (k, v) = item?;
            f(&k, &v);
        }
        Ok(())
    }

    /// Write every buffered change of a staged handle in one atomic RocksDB
    /// batch and clear the buffer. A crash leaves either all or none of it.
    pub fn commit_staged(&self) -> Result<()> {
        let staging = self.staging.as_ref().ok_or_else(|| {
            StorageError::Codec("commit_staged on a direct handle".into())
        })?;
        let pending = std::mem::take(&mut *staging.lock());
        let mut batch = rocksdb::WriteBatch::default();
        for (cf_name, entries) in &pending {
            let cf = self.handle(cf_name)?;
            for (key, value) in entries {
                match value {
                    Some(v) => batch.put_cf(cf, key, v),
                    None => batch.delete_cf(cf, key),
                }
            }
        }
        let touched = || {
            pending
                .get(cf::STORAGE)
                .into_iter()
                .flat_map(|m| m.keys().map(|k| k.as_slice()))
        };
        self.forget_roots(touched());
        self.db.write(batch)?;
        self.forget_roots(touched());
        Ok(())
    }

    fn handle(&self, name: &str) -> Result<&rocksdb::ColumnFamily> {
        self.db
            .cf_handle(name)
            .ok_or_else(|| StorageError::MissingColumnFamily(name.to_string()))
    }

    fn stage(&self, cf_name: &str, key: &[u8], value: Option<&[u8]>) -> Result<bool> {
        let Some(staging) = &self.staging else {
            return Ok(false);
        };
        self.handle(cf_name)?; // reject unknown CFs early, like direct writes
        staging
            .lock()
            .entry(cf_name.to_string())
            .or_default()
            .insert(key.to_vec(), value.map(|v| v.to_vec()));
        Ok(true)
    }

    pub fn put(&self, cf_name: &str, key: &[u8], value: &[u8]) -> Result<()> {
        if self.stage(cf_name, key, Some(value))? {
            return Ok(());
        }
        let cf = self.handle(cf_name)?;
        if cf_name == cf::STORAGE {
            self.forget_roots(std::iter::once(key));
        }
        self.db.put_cf(cf, key, value)?;
        if cf_name == cf::STORAGE {
            self.forget_roots(std::iter::once(key));
        }
        Ok(())
    }

    pub fn get(&self, cf_name: &str, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(staging) = &self.staging {
            if let Some(v) = staging.lock().get(cf_name).and_then(|m| m.get(key)) {
                return Ok(v.clone());
            }
        }
        let cf = self.handle(cf_name)?;
        Ok(self.db.get_cf(cf, key)?)
    }

    pub fn delete(&self, cf_name: &str, key: &[u8]) -> Result<()> {
        if self.stage(cf_name, key, None)? {
            return Ok(());
        }
        let cf = self.handle(cf_name)?;
        if cf_name == cf::STORAGE {
            self.forget_roots(std::iter::once(key));
        }
        self.db.delete_cf(cf, key)?;
        if cf_name == cf::STORAGE {
            self.forget_roots(std::iter::once(key));
        }
        Ok(())
    }

    /// Apply a batch of writes atomically (into the buffer, if staged).
    pub fn write_batch(&self, batch: WriteBatch) -> Result<()> {
        if self.staging.is_some() {
            for (cf_name, key, value) in batch.ops {
                self.stage(&cf_name, &key, value.as_deref())?;
            }
            return Ok(());
        }
        let mut inner = rocksdb::WriteBatch::default();
        for (cf_name, key, value) in &batch.ops {
            let cf = self.handle(cf_name)?;
            match value {
                Some(v) => inner.put_cf(cf, key, v),
                None => inner.delete_cf(cf, key),
            }
        }
        let touched = || {
            batch
                .ops
                .iter()
                .filter(|(c, _, _)| c == cf::STORAGE)
                .map(|(_, k, _)| k.as_slice())
        };
        self.forget_roots(touched());
        self.db.write(inner)?;
        self.forget_roots(touched());
        Ok(())
    }

    /// Construct an atomic write batch bound to this database's CFs.
    pub fn batch(&self) -> WriteBatch {
        WriteBatch {
            ops: Vec::new(),
            db: self.db.clone(),
        }
    }

    /// Committed entries of a column family whose key starts with `prefix`,
    /// in key order. Ignores any staged buffer (use on direct handles).
    pub fn iter_prefix(&self, cf_name: &str, prefix: &[u8]) -> Result<Vec<(Box<[u8]>, Box<[u8]>)>> {
        let cf = self.handle(cf_name)?;
        let mut out = Vec::new();
        let iter = self.db.iterator_cf(
            cf,
            rocksdb::IteratorMode::From(prefix, rocksdb::Direction::Forward),
        );
        for item in iter {
            let (k, v) = item?;
            if !k.starts_with(prefix) {
                break;
            }
            out.push((k, v));
        }
        Ok(out)
    }

    /// Consistent on-disk copy of the whole database (RocksDB checkpoint: hard links to the immutable
    /// files, so it is fast and small at first). The caller makes sure no commit runs concurrently if it
    /// needs a block boundary. `path` must not exist yet.
    pub fn checkpoint(&self, path: impl AsRef<Path>) -> Result<()> {
        let cp = rocksdb::checkpoint::Checkpoint::new(&self.db)?;
        cp.create_checkpoint(path)?;
        Ok(())
    }

    /// Visit every committed entry of a column family in key order, starting at `from`, without
    /// loading the column family into memory. Stops early when `f` returns false.
    pub fn for_each_from(&self, cf_name: &str, from: &[u8], mut f: impl FnMut(&[u8], &[u8]) -> Result<bool>) -> Result<()> {
        let cf = self.handle(cf_name)?;
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::From(from, rocksdb::Direction::Forward));
        for item in iter {
            let (k, v) = item?;
            if !f(&k, &v)? {
                break;
            }
        }
        Ok(())
    }

    /// All entries of a column family in key order (buffer included, if staged).
    pub fn iter_cf(&self, cf_name: &str) -> Result<Vec<(Box<[u8]>, Box<[u8]>)>> {
        let cf = self.handle(cf_name)?;
        let mut out = Vec::new();
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        for item in iter {
            let (k, v) = item?;
            out.push((k, v));
        }
        let Some(staging) = &self.staging else {
            return Ok(out);
        };
        let staging = staging.lock();
        let Some(pending) = staging.get(cf_name).filter(|m| !m.is_empty()) else {
            return Ok(out);
        };
        // RocksDB's default order is bytewise, the same as BTreeMap<Vec<u8>>.
        let mut merged: BTreeMap<Vec<u8>, Box<[u8]>> =
            out.into_iter().map(|(k, v)| (k.into_vec(), v)).collect();
        for (k, v) in pending {
            match v {
                Some(v) => {
                    merged.insert(k.clone(), v.clone().into_boxed_slice());
                }
                None => {
                    merged.remove(k);
                }
            }
        }
        Ok(merged
            .into_iter()
            .map(|(k, v)| (k.into_boxed_slice(), v))
            .collect())
    }
}

/// Atomic multi-CF write batch.
pub struct WriteBatch {
    ops: Vec<(String, Vec<u8>, Option<Vec<u8>>)>,
    db: Arc<DB>,
}

impl WriteBatch {
    fn check_cf(&self, cf_name: &str) -> Result<()> {
        self.db
            .cf_handle(cf_name)
            .map(|_| ())
            .ok_or_else(|| StorageError::MissingColumnFamily(cf_name.to_string()))
    }

    pub fn put(&mut self, cf_name: &str, key: &[u8], value: &[u8]) -> Result<()> {
        self.check_cf(cf_name)?;
        self.ops
            .push((cf_name.to_string(), key.to_vec(), Some(value.to_vec())));
        Ok(())
    }

    pub fn delete(&mut self, cf_name: &str, key: &[u8]) -> Result<()> {
        self.check_cf(cf_name)?;
        self.ops.push((cf_name.to_string(), key.to_vec(), None));
        Ok(())
    }
}

fn num_cpus() -> i32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as i32)
        .unwrap_or(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_put_get() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.put(cf::META, b"head", b"0x01").unwrap();
        assert_eq!(db.get(cf::META, b"head").unwrap().unwrap(), b"0x01");
        assert!(db.get(cf::META, b"missing").unwrap().is_none());
    }

    #[test]
    fn staged_writes_are_private_until_committed() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.put(cf::ACCOUNTS, b"a", b"old").unwrap();
        db.put(cf::ACCOUNTS, b"c", b"gone").unwrap();

        let st = db.staged();
        st.put(cf::ACCOUNTS, b"a", b"new").unwrap();
        st.put(cf::ACCOUNTS, b"b", b"added").unwrap();
        st.delete(cf::ACCOUNTS, b"c").unwrap();

        // The stage sees its own writes, merged in key order...
        assert_eq!(st.get(cf::ACCOUNTS, b"a").unwrap().unwrap(), b"new");
        assert!(st.get(cf::ACCOUNTS, b"c").unwrap().is_none());
        let keys: Vec<Vec<u8>> = st
            .iter_cf(cf::ACCOUNTS)
            .unwrap()
            .into_iter()
            .map(|(k, _)| k.into_vec())
            .collect();
        assert_eq!(keys, vec![b"a".to_vec(), b"b".to_vec()]);
        // ...other handles don't.
        assert_eq!(db.get(cf::ACCOUNTS, b"a").unwrap().unwrap(), b"old");
        assert!(db.get(cf::ACCOUNTS, b"b").unwrap().is_none());

        st.commit_staged().unwrap();
        assert_eq!(db.get(cf::ACCOUNTS, b"a").unwrap().unwrap(), b"new");
        assert_eq!(db.get(cf::ACCOUNTS, b"b").unwrap().unwrap(), b"added");
        assert!(db.get(cf::ACCOUNTS, b"c").unwrap().is_none());
    }

    #[test]
    fn dropped_stage_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        {
            let st = db.staged();
            st.put(cf::META, b"head", b"x").unwrap();
            let mut b = st.batch();
            b.put(cf::META, b"other", b"y").unwrap();
            st.write_batch(b).unwrap();
        }
        assert!(db.get(cf::META, b"head").unwrap().is_none());
        assert!(db.get(cf::META, b"other").unwrap().is_none());
    }

    #[test]
    fn atomic_batch() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let mut b = db.batch();
        b.put(cf::ACCOUNTS, b"a", b"1").unwrap();
        b.put(cf::ACCOUNTS, b"b", b"2").unwrap();
        db.write_batch(b).unwrap();
        assert_eq!(db.get(cf::ACCOUNTS, b"a").unwrap().unwrap(), b"1");
        assert_eq!(db.get(cf::ACCOUNTS, b"b").unwrap().unwrap(), b"2");
    }
}

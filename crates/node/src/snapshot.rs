//! State snapshots: start a node from a recent block instead of replaying the chain from genesis.
//!
//! A snapshot holds the world state at one finalized block H (accounts, contract storage, code), the staking
//! records and the validator-set snapshots around H, block H itself and its commit certificate.
//!
//! Import verifies what can be verified:
//!   - the file's SHA-256 trailer (complete, undamaged download),
//!   - chain id and genesis hash against the local genesis file,
//!   - block H's hash against a hash the operator trusts (`--trusted-hash`, e.g. from the explorer),
//!   - accounts + storage against block H's state root (recomputed), every code entry against its hash,
//!   - block H's commit data (the precommits for H-1 it carries) against the imported validator set.
//! Staking records and validator snapshots are not covered by the header's state root yet; they come from
//! the snapshot's source, and every block synced after H is then checked against them by consensus.
//!
//! File layout: MAGIC | u32 header length | header JSON | records | END | sha256(everything before).
//! A record is: u8 table | u32 key length | key | u32 value length | value.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use alloy_primitives::{keccak256, B256};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use unicrium_consensus::GenesisConfig;
use unicrium_storage::{cf, BlockStore, Database, StateDb, StorageError};
use unicrium_types::Block;

const MAGIC: &[u8; 8] = b"UNISNAP1";
const END: &[u8; 8] = b"UNISEND1";
/// Validator snapshots kept below H: consensus needs H-1 and up; evidence may look a little further back.
const VSET_HISTORY: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Table {
    Accounts = 1,
    Storage = 2,
    Code = 3,
    Staking = 4,
    Vsets = 5,
    Block = 6,
    Certificate = 7,
}
impl Table {
    fn from_u8(v: u8) -> Option<Table> {
        Some(match v {
            1 => Table::Accounts,
            2 => Table::Storage,
            3 => Table::Code,
            4 => Table::Staking,
            5 => Table::Vsets,
            6 => Table::Block,
            7 => Table::Certificate,
            _ => return None,
        })
    }
    fn cf(self) -> &'static str {
        match self {
            Table::Accounts => cf::ACCOUNTS,
            Table::Storage => cf::STORAGE,
            Table::Code => cf::CODE,
            Table::Staking => cf::STAKING,
            Table::Vsets => cf::VSETS,
            Table::Block => cf::BLOCKS,
            Table::Certificate => cf::BFT,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Header {
    pub version: u32,
    pub chain_id: u64,
    pub genesis_hash: B256,
    pub height: u64,
    pub block_hash: B256,
    pub state_root: B256,
    pub created_unix: u64,
    pub counts: std::collections::BTreeMap<String, u64>,
}

struct Writer {
    out: BufWriter<File>,
    hash: Sha256,
    bytes: u64,
}
impl Writer {
    fn put(&mut self, data: &[u8]) -> Result<()> {
        self.out.write_all(data)?;
        self.hash.update(data);
        self.bytes += data.len() as u64;
        Ok(())
    }
    fn record(&mut self, t: Table, k: &[u8], v: &[u8]) -> Result<()> {
        self.put(&[t as u8])?;
        self.put(&(k.len() as u32).to_be_bytes())?;
        self.put(k)?;
        self.put(&(v.len() as u32).to_be_bytes())?;
        self.put(v)
    }
}

/// Write a snapshot of the database at `db_path` (a stopped node's data or a checkpoint) to `out`.
/// Returns the header. The file is written as `out.part` and renamed when complete.
pub fn export(db_path: &Path, out: &Path) -> Result<Header> {
    let db = Database::open(db_path).with_context(|| format!("open {}", db_path.display()))?;
    let blocks = BlockStore::new(db.clone());
    let height = blocks.head_number()?;
    let block_hash = blocks.head_hash()?.ok_or_else(|| anyhow!("database has no head"))?;
    let block = blocks.get_block_by_hash(&block_hash)?.ok_or_else(|| anyhow!("head block missing"))?;
    let genesis_hash = blocks.genesis_hash()?.ok_or_else(|| anyhow!("database has no genesis"))?;
    let cert = blocks.get_commit_certificate(height)?.ok_or_else(|| anyhow!("no commit certificate for head {height}"))?;
    let raw_block = db.get(cf::BLOCKS, block_hash.as_slice())?.ok_or_else(|| anyhow!("head block bytes missing"))?;

    // count first, so the header can say what follows
    let mut counts = std::collections::BTreeMap::new();
    for t in [Table::Accounts, Table::Storage, Table::Code, Table::Staking] {
        let mut n = 0u64;
        db.for_each_from(t.cf(), &[], |_, _| { n += 1; Ok(true) })?;
        counts.insert(format!("{t:?}").to_lowercase(), n);
    }
    let vset_from = height.saturating_sub(VSET_HISTORY).to_be_bytes();
    let mut nv = 0u64;
    db.for_each_from(cf::VSETS, &vset_from, |_, _| { nv += 1; Ok(true) })?;
    counts.insert("vsets".into(), nv);

    let header = Header {
        version: 1,
        chain_id: unicrium_types::chain_id(),
        genesis_hash,
        height,
        block_hash,
        state_root: block.header.state_root,
        created_unix: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs(),
        counts,
    };
    let part = PathBuf::from(format!("{}.part", out.display()));
    let mut w = Writer { out: BufWriter::new(File::create(&part)?), hash: Sha256::new(), bytes: 0 };
    w.put(MAGIC)?;
    let hj = serde_json::to_vec(&header)?;
    w.put(&(hj.len() as u32).to_be_bytes())?;
    w.put(&hj)?;
    w.record(Table::Block, block_hash.as_slice(), &raw_block)?;
    w.record(Table::Certificate, &height.to_be_bytes(), &cert)?;
    for t in [Table::Accounts, Table::Storage, Table::Code, Table::Staking] {
        db.for_each_from(t.cf(), &[], |k, v| { w.record(t, k, v).map_err(|e| StorageError::Codec(e.to_string()))?; Ok(true) })?;
    }
    db.for_each_from(cf::VSETS, &vset_from, |k, v| { w.record(Table::Vsets, k, v).map_err(|e| StorageError::Codec(e.to_string()))?; Ok(true) })?;
    let Writer { out: mut fout, hash, .. } = w;
    fout.write_all(END)?;
    fout.write_all(&hash.finalize())?;
    fout.flush()?;
    fout.get_ref().sync_all()?;
    drop(fout);
    std::fs::rename(&part, out)?;
    Ok(header)
}

/// Read and check the whole file (trailer hash), returning the header and the records.
fn read_file(path: &Path) -> Result<(Header, Vec<(Table, Vec<u8>, Vec<u8>)>)> {
    let len = std::fs::metadata(path)?.len();
    if len < (MAGIC.len() + 4 + END.len() + 32) as u64 {
        bail!("file too short");
    }
    // verify the trailer first, streaming
    {
        let mut r = BufReader::new(File::open(path)?);
        let mut h = Sha256::new();
        let mut left = len - (END.len() + 32) as u64;
        let mut buf = vec![0u8; 1 << 20];
        while left > 0 {
            let want = left.min(buf.len() as u64) as usize;
            let n = r.read(&mut buf[..want])?;
            if n == 0 { bail!("unexpected end of file"); }
            h.update(&buf[..n]);
            left -= n as u64;
        }
        let mut tail = [0u8; 40];
        r.read_exact(&mut tail)?;
        if &tail[..8] != END { bail!("missing end marker (incomplete download?)"); }
        if tail[8..] != h.finalize()[..] { bail!("checksum mismatch: the file is damaged"); }
    }
    let mut r = BufReader::new(File::open(path)?);
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC { bail!("not a Unicrium state snapshot"); }
    let mut n4 = [0u8; 4];
    r.read_exact(&mut n4)?;
    let mut hj = vec![0u8; u32::from_be_bytes(n4) as usize];
    r.read_exact(&mut hj)?;
    let header: Header = serde_json::from_slice(&hj)?;
    if header.version != 1 { bail!("unsupported snapshot version {}", header.version); }
    let body_end = len - (END.len() + 32) as u64;
    let mut pos = (8 + 4 + hj.len()) as u64;
    let mut records = Vec::new();
    while pos < body_end {
        let mut t = [0u8; 1];
        r.read_exact(&mut t)?;
        let table = Table::from_u8(t[0]).ok_or_else(|| anyhow!("unknown table {}", t[0]))?;
        r.read_exact(&mut n4)?;
        let mut k = vec![0u8; u32::from_be_bytes(n4) as usize];
        r.read_exact(&mut k)?;
        r.read_exact(&mut n4)?;
        let mut v = vec![0u8; u32::from_be_bytes(n4) as usize];
        r.read_exact(&mut v)?;
        pos += (1 + 4 + k.len() + 4 + v.len()) as u64;
        records.push((table, k, v));
    }
    if pos != body_end { bail!("record framing does not match the file length"); }
    Ok((header, records))
}

/// Import a snapshot into an empty data dir. `trusted_hash`: the hash of block H from a source the operator
/// trusts; without it the import refuses unless `allow_untrusted` is set.
pub fn import(db_path: &Path, genesis: &GenesisConfig, file: &Path, trusted_hash: Option<B256>, allow_untrusted: bool) -> Result<Header> {
    let (header, records) = read_file(file)?;
    println!("snapshot: block {} {} (state root {})", header.height, header.block_hash, header.state_root);
    genesis.apply_chain_id();
    if header.chain_id != unicrium_types::chain_id() {
        bail!("snapshot is for chain {}, this node is configured for {}", header.chain_id, unicrium_types::chain_id());
    }
    match trusted_hash {
        Some(h) if h != header.block_hash => bail!("block {} hash is {}, but you trust {h}", header.height, header.block_hash),
        Some(_) => println!("ok   block hash matches the trusted hash"),
        None if allow_untrusted => println!("WARN no trusted hash given: trusting the snapshot source for block {}", header.height),
        None => bail!("give --trusted-hash <hash of block {}> from a source you trust (e.g. the explorer), or --allow-untrusted", header.height),
    }

    if db_path.exists() && std::fs::read_dir(db_path)?.next().is_some() {
        bail!("{} is not empty: state sync needs a fresh data dir (move the old db away first)", db_path.display());
    }
    let db = Database::open(db_path)?;
    let state = StateDb::new(db.clone());
    let blocks = BlockStore::new(db.clone());
    // genesis first: it gives the genesis hash to compare and the genesis block, then its state is replaced
    genesis.initialize(&state, &blocks).map_err(|e| anyhow!("genesis: {e}"))?;
    let local_genesis = blocks.genesis_hash()?.ok_or_else(|| anyhow!("genesis not written"))?;
    if local_genesis != header.genesis_hash {
        bail!("snapshot genesis {} differs from this node's genesis {local_genesis}", header.genesis_hash);
    }
    println!("ok   genesis {local_genesis}");
    for name in [cf::ACCOUNTS, cf::STORAGE, cf::CODE, cf::STAKING, cf::VSETS] {
        let mut keys = Vec::new();
        db.for_each_from(name, &[], |k, _| { keys.push(k.to_vec()); Ok(true) })?;
        let mut b = db.batch();
        for k in keys { b.delete(name, &k)?; }
        db.write_batch(b)?;
    }

    let mut block: Option<Block> = None;
    let mut cert: Option<Vec<u8>> = None;
    let mut counts = std::collections::BTreeMap::<String, u64>::new();
    let mut batch = db.batch();
    let mut in_batch = 0usize;
    for (t, k, v) in &records {
        match t {
            Table::Block => {
                let b: Block = serde_json::from_slice(v).context("block H")?;
                if b.hash().as_slice() != k.as_slice() { bail!("block bytes do not match their hash"); }
                block = Some(b);
                continue;
            }
            Table::Certificate => { cert = Some(v.clone()); continue; }
            Table::Code => {
                if keccak256(v).as_slice() != k.as_slice() { bail!("code entry does not match its hash"); }
            }
            _ => {}
        }
        batch.put(t.cf(), k, v)?;
        *counts.entry(format!("{t:?}").to_lowercase()).or_default() += 1;
        in_batch += 1;
        if in_batch >= 20_000 { db.write_batch(std::mem::replace(&mut batch, db.batch()))?; in_batch = 0; }
    }
    db.write_batch(batch)?;
    let block = block.ok_or_else(|| anyhow!("snapshot has no block"))?;
    let cert = cert.ok_or_else(|| anyhow!("snapshot has no commit certificate"))?;
    if block.hash() != header.block_hash || block.header.number != header.height {
        bail!("snapshot block does not match its header");
    }
    for (k, n) in &header.counts {
        if counts.get(k).copied().unwrap_or(0) != *n { bail!("{k}: header says {n}, file has {}", counts.get(k).copied().unwrap_or(0)); }
    }

    // the state must be exactly the one block H commits to
    let root = state.compute_state_root().map_err(|e| anyhow!("state root: {e}"))?;
    if root != block.header.state_root {
        bail!("state root mismatch: computed {root}, block {} says {}", header.height, block.header.state_root);
    }
    println!("ok   state root {root} ({} accounts, {} storage slots, {} code)", counts.get("accounts").unwrap_or(&0), counts.get("storage").unwrap_or(&0), counts.get("code").unwrap_or(&0));

    // block H carries the precommits for H-1: they must be valid under the imported validator set
    if header.height > 1 {
        let bft = block.bft.as_ref().ok_or_else(|| anyhow!("block {} has no BFT data", header.height))?;
        let entries = state.get_validator_snapshot(header.height - 1).map_err(|e| anyhow!("{e}"))?
            .ok_or_else(|| anyhow!("no validator snapshot for {}", header.height - 1))?;
        let vset = unicrium_bft::app::vset_from_snapshot(&entries).ok_or_else(|| anyhow!("empty validator set at {}", header.height - 1))?;
        unicrium_bft::bft_data::verify_last_commit(bft, header.height - 1, block.header.parent_hash, Some(&vset))
            .map_err(|e| anyhow!("the commit carried by block {} does not verify against the snapshot's validator set: {e}", header.height))?;
        println!("ok   block {} carries a valid commit for {} signed by more than 2/3 of the snapshot's validators", header.height, header.height - 1);
    }

    blocks.put_block(&block)?;
    blocks.put_commit_certificate(header.height, &cert)?;
    blocks.set_canonical(header.height, &header.block_hash)?;
    blocks.set_head(header.height, &header.block_hash)?;
    blocks.set_earliest_block(header.height)?;
    println!("done: the node starts at block {}; blocks before it are not stored here", header.height);
    Ok(header)
}

/// Periodic snapshots on a running node: a checkpoint at a block boundary, exported in the background,
/// keeping the newest `keep` files and a `latest.json` pointer next to them.
pub fn make_periodic(chain: &unicrium_consensus::Chain, dir: &Path, keep: usize) -> Result<Header> {
    std::fs::create_dir_all(dir)?;
    let cp = dir.join(".checkpoint");
    if cp.exists() { std::fs::remove_dir_all(&cp)?; }
    let height = chain.checkpoint(&cp).map_err(|e| anyhow!("checkpoint: {e}"))?;
    let out = dir.join(format!("unicrium-{height}.snap"));
    let res = export(&cp, &out);
    let _ = std::fs::remove_dir_all(&cp);
    let header = res?;
    let size = std::fs::metadata(&out)?.len();
    let latest = serde_json::json!({ "height": header.height, "block_hash": header.block_hash, "state_root": header.state_root,
        "file": out.file_name().unwrap().to_string_lossy(), "bytes": size, "created_unix": header.created_unix });
    std::fs::write(dir.join("latest.json.part"), serde_json::to_vec_pretty(&latest)?)?;
    std::fs::rename(dir.join("latest.json.part"), dir.join("latest.json"))?;
    // keep only the newest files
    let mut snaps: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "snap")).collect();
    snaps.sort();
    snaps.sort_by_key(|p| p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.rsplit('-').next()).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0));
    while snaps.len() > keep.max(1) { let old = snaps.remove(0); let _ = std::fs::remove_file(&old); }
    Ok(header)
}

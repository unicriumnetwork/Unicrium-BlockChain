//! Block, receipt, and chain-metadata persistence.

use alloy_primitives::B256;
use unicrium_types::{Block, Receipt};

use crate::db::{cf, Database, Result, StorageError};

const META_HEAD: &[u8] = b"head_hash";
const META_HEAD_NUMBER: &[u8] = b"head_number";
const META_GENESIS: &[u8] = b"genesis_hash";
/// Lowest block this node has (set by state sync; absent = every block since genesis).
const META_EARLIEST: &[u8] = b"earliest_block";

/// Persistence for blocks and the canonical chain.
#[derive(Clone)]
pub struct BlockStore {
    db: Database,
}

impl BlockStore {
    pub fn new(db: Database) -> Self {
        BlockStore { db }
    }

    // ---- Blocks ---------------------------------------------------------

    pub fn put_block(&self, block: &Block) -> Result<()> {
        let hash = block.hash();
        let bytes = serde_json::to_vec(block)
            .map_err(|e| StorageError::Codec(e.to_string()))?;
        let mut batch = self.db.batch();
        batch.put(cf::BLOCKS, hash.as_slice(), &bytes)?;
        // Index every transaction -> block hash.
        for tx in &block.transactions {
            batch.put(cf::TX_INDEX, tx.hash().as_slice(), hash.as_slice())?;
        }
        self.db.write_batch(batch)?;
        Ok(())
    }

    pub fn get_block_by_hash(&self, hash: &B256) -> Result<Option<Block>> {
        match self.db.get(cf::BLOCKS, hash.as_slice())? {
            Some(bytes) => {
                let block = serde_json::from_slice(&bytes)
                    .map_err(|e| StorageError::Codec(e.to_string()))?;
                Ok(Some(block))
            }
            None => Ok(None),
        }
    }

    pub fn get_block_by_number(&self, number: u64) -> Result<Option<Block>> {
        match self.canonical_hash(number)? {
            Some(hash) => self.get_block_by_hash(&hash),
            None => Ok(None),
        }
    }

    // ---- Canonical chain ------------------------------------------------

    pub fn canonical_hash(&self, number: u64) -> Result<Option<B256>> {
        match self.db.get(cf::CANONICAL, &number.to_be_bytes())? {
            Some(bytes) if bytes.len() == 32 => Ok(Some(B256::from_slice(&bytes))),
            _ => Ok(None),
        }
    }

    pub fn set_canonical(&self, number: u64, hash: &B256) -> Result<()> {
        self.db
            .put(cf::CANONICAL, &number.to_be_bytes(), hash.as_slice())
    }

    // ---- Head pointer ---------------------------------------------------

    pub fn head_hash(&self) -> Result<Option<B256>> {
        match self.db.get(cf::META, META_HEAD)? {
            Some(bytes) if bytes.len() == 32 => Ok(Some(B256::from_slice(&bytes))),
            _ => Ok(None),
        }
    }

    pub fn head_number(&self) -> Result<u64> {
        match self.db.get(cf::META, META_HEAD_NUMBER)? {
            Some(bytes) if bytes.len() == 8 => {
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&bytes);
                Ok(u64::from_be_bytes(arr))
            }
            _ => Ok(0),
        }
    }

    pub fn set_head(&self, number: u64, hash: &B256) -> Result<()> {
        let mut batch = self.db.batch();
        batch.put(cf::META, META_HEAD, hash.as_slice())?;
        batch.put(cf::META, META_HEAD_NUMBER, &number.to_be_bytes())?;
        self.db.write_batch(batch)?;
        Ok(())
    }

    pub fn genesis_hash(&self) -> Result<Option<B256>> {
        match self.db.get(cf::META, META_GENESIS)? {
            Some(bytes) if bytes.len() == 32 => Ok(Some(B256::from_slice(&bytes))),
            _ => Ok(None),
        }
    }

    pub fn set_genesis_hash(&self, hash: &B256) -> Result<()> {
        self.db.put(cf::META, META_GENESIS, hash.as_slice())
    }

    // ---- Receipts -------------------------------------------------------

    /// Lowest block number stored. A node restored from a state snapshot has no older blocks.
    pub fn earliest_block(&self) -> Result<u64> {
        match self.db.get(cf::META, META_EARLIEST)? {
            Some(b) if b.len() == 8 => Ok(u64::from_be_bytes(b.as_slice().try_into().unwrap())),
            _ => Ok(0),
        }
    }

    pub fn set_earliest_block(&self, number: u64) -> Result<()> {
        self.db.put(cf::META, META_EARLIEST, &number.to_be_bytes())
    }

    pub fn put_receipts(&self, block_hash: &B256, receipts: &[Receipt]) -> Result<()> {
        let bytes = serde_json::to_vec(receipts)
            .map_err(|e| StorageError::Codec(e.to_string()))?;
        self.db.put(cf::RECEIPTS, block_hash.as_slice(), &bytes)
    }

    pub fn get_receipts(&self, block_hash: &B256) -> Result<Vec<Receipt>> {
        match self.db.get(cf::RECEIPTS, block_hash.as_slice())? {
            Some(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| StorageError::Codec(e.to_string())),
            None => Ok(Vec::new()),
        }
    }

    /// Database handle (for callers that keep their own records alongside
    /// blocks, e.g. the BFT app's undecided proposals).
    pub fn database(&self) -> &Database {
        &self.db
    }

    // ---- BFT commit certificates ----------------------------------------

    fn certificate_key(number: u64) -> [u8; 9] {
        let mut k = [0u8; 9];
        k[0] = b'c';
        k[1..].copy_from_slice(&number.to_be_bytes());
        k
    }

    /// Store the encoded commit certificate that finalized block `number`.
    /// Written in the same staged batch as the block itself.
    pub fn put_commit_certificate(&self, number: u64, bytes: &[u8]) -> Result<()> {
        self.db.put(cf::BFT, &Self::certificate_key(number), bytes)
    }

    pub fn get_commit_certificate(&self, number: u64) -> Result<Option<Vec<u8>>> {
        self.db.get(cf::BFT, &Self::certificate_key(number))
    }

    pub fn block_hash_for_tx(&self, tx_hash: &B256) -> Result<Option<B256>> {
        match self.db.get(cf::TX_INDEX, tx_hash.as_slice())? {
            Some(bytes) if bytes.len() == 32 => Ok(Some(B256::from_slice(&bytes))),
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{Address, Bloom, Bytes, U256};
    use unicrium_types::Header;

    fn dummy_block(number: u64, parent: B256) -> Block {
        Block {
            header: Header {
                parent_hash: parent,
                ommers_hash: B256::ZERO,
                beneficiary: Address::ZERO,
                state_root: B256::ZERO,
                transactions_root: B256::ZERO,
                receipts_root: B256::ZERO,
                logs_bloom: Bloom::ZERO,
                difficulty: U256::ZERO,
                number,
                gas_limit: 30_000_000,
                gas_used: 0,
                timestamp: 1700000000 + number,
                extra_data: Bytes::new(),
                mix_hash: B256::ZERO,
                nonce: 0,
                base_fee_per_gas: 1_000_000_000,
            },
            transactions: vec![],
            seal: None,
            bft: None,
        }
    }

    fn store() -> BlockStore {
        let dir = tempfile::tempdir().unwrap();
        BlockStore::new(Database::open(dir.into_path()).unwrap())
    }

    #[test]
    fn block_put_get_roundtrip() {
        let s = store();
        let b = dummy_block(1, B256::repeat_byte(9));
        let h = b.hash();
        s.put_block(&b).unwrap();
        s.set_canonical(1, &h).unwrap();
        assert_eq!(s.get_block_by_hash(&h).unwrap().unwrap(), b);
        assert_eq!(s.get_block_by_number(1).unwrap().unwrap(), b);
    }

    #[test]
    fn head_tracking() {
        let s = store();
        assert_eq!(s.head_number().unwrap(), 0);
        let b = dummy_block(42, B256::ZERO);
        let h = b.hash();
        s.put_block(&b).unwrap();
        s.set_head(42, &h).unwrap();
        assert_eq!(s.head_number().unwrap(), 42);
        assert_eq!(s.head_hash().unwrap().unwrap(), h);
    }
}

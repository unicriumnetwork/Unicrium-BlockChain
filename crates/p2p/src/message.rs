//! Wire messages broadcast over the gossip network.

use serde::{Deserialize, Serialize};
use unicrium_types::{Block, Transaction};

/// GossipSub topic names.
pub mod topics {
    pub const BLOCKS: &str = "/unicrium/blocks/1";
    pub const TRANSACTIONS: &str = "/unicrium/txs/1";
}

/// A message published to the network.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GossipMessage {
    /// A newly produced block.
    NewBlock(Box<Block>),
    /// A transaction to be added to peers' mempools.
    NewTransaction(Box<Transaction>),
}

impl GossipMessage {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("gossip message serializable")
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    pub fn topic(&self) -> &'static str {
        match self {
            GossipMessage::NewBlock(_) => topics::BLOCKS,
            GossipMessage::NewTransaction(_) => topics::TRANSACTIONS,
        }
    }
}

/// Request sent over the request-response protocol for block synchronization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SyncRequest {
    /// Ask a peer for its current head (number + hash).
    GetHead,
    /// Ask a peer for a contiguous range of blocks [from, to] inclusive.
    GetBlocks { from: u64, to: u64 },
}

/// Response to a [`SyncRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SyncResponse {
    /// Peer's current head.
    Head { number: u64 },
    /// Blocks for a requested range (may be fewer than asked if peer is short).
    Blocks(Vec<Block>),
}

impl SyncRequest {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("sync request serializable")
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

impl SyncResponse {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("sync response serializable")
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

/// Max blocks returned in a single GetBlocks response (bounds message size).
pub const MAX_BLOCKS_PER_RESPONSE: u64 = 128;

/// Byte budget for one GetBlocks response. libp2p's cbor codec refuses
/// responses over 10 MiB, and 128 full blocks can far exceed that — such a
/// response was dropped and the syncing node never caught up. Stay under the
/// codec limit (always sending at least one block).
pub const MAX_SYNC_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Keep the longest prefix of `blocks` whose encoded size fits in
/// [`MAX_SYNC_RESPONSE_BYTES`] (at least one block).
pub fn cap_sync_blocks(blocks: Vec<Block>) -> Vec<Block> {
    let mut total = 0usize;
    let mut out = Vec::with_capacity(blocks.len());
    for b in blocks {
        let size = serde_json::to_vec(&b).map(|v| v.len()).unwrap_or(usize::MAX);
        if !out.is_empty() && total.saturating_add(size) > MAX_SYNC_RESPONSE_BYTES {
            break;
        }
        total = total.saturating_add(size);
        out.push(b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicrium_types::{Address, Bloom, Bytes, Header, B256, U256};

    fn block_with_extra(n: u64, extra: usize) -> Block {
        Block {
            header: Header {
                parent_hash: B256::ZERO,
                ommers_hash: B256::ZERO,
                beneficiary: Address::ZERO,
                state_root: B256::ZERO,
                transactions_root: B256::ZERO,
                receipts_root: B256::ZERO,
                logs_bloom: Bloom::ZERO,
                difficulty: U256::ZERO,
                number: n,
                gas_limit: 0,
                gas_used: 0,
                timestamp: 0,
                extra_data: Bytes::from(vec![0xab; extra]),
                mix_hash: B256::ZERO,
                nonce: 0,
                base_fee_per_gas: 0,
            },
            transactions: vec![],
            seal: None,
            bft: None,
        }
    }

    #[test]
    fn sync_response_stays_under_codec_limit() {
        // 128 blocks of ~1 MiB encoded each would be ~128 MiB.
        let blocks: Vec<Block> = (0..128).map(|n| block_with_extra(n, 512 * 1024)).collect();
        let capped = cap_sync_blocks(blocks);
        let size: usize = capped.iter().map(|b| serde_json::to_vec(b).unwrap().len()).sum();
        assert!(!capped.is_empty() && capped.len() < 128);
        assert!(size <= MAX_SYNC_RESPONSE_BYTES);
        // Contiguous prefix.
        assert!(capped.iter().enumerate().all(|(i, b)| b.header.number == i as u64));
    }

    #[test]
    fn oversized_single_block_still_sent() {
        let capped = cap_sync_blocks(vec![block_with_extra(0, 9 * 1024 * 1024)]);
        assert_eq!(capped.len(), 1);
    }
}

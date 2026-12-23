//! Encoding of a Unicrium block inside a consensus [`Value`](crate::Value).
//!
//! Behind a trait so the wire format can move from JSON to a canonical
//! binary encoding (RLP/SSZ) without touching the consensus glue.

use bytes::Bytes;
use unicrium_types::Block;

use crate::value::{Value, ValueId};

pub trait BlockCodec {
    fn encode(&self, block: &Block) -> Bytes;
    fn decode(&self, bytes: &[u8]) -> Option<Block>;
}

/// JSON encoding (the format blocks already use in storage and gossip).
#[derive(Clone, Copy, Debug, Default)]
pub struct JsonBlockCodec;

impl BlockCodec for JsonBlockCodec {
    fn encode(&self, block: &Block) -> Bytes {
        serde_json::to_vec(block).expect("block serializes").into()
    }

    fn decode(&self, bytes: &[u8]) -> Option<Block> {
        serde_json::from_slice(bytes).ok()
    }
}

/// The codec used by the node.
pub const CODEC: JsonBlockCodec = JsonBlockCodec;

/// Wrap a block into a consensus value; the id is the block hash.
pub fn value_from_block(block: &Block) -> Value {
    Value::new(ValueId::new(block.hash().0), CODEC.encode(block))
}

/// Unwrap a block from a consensus value, checking that the id matches its hash and the body its header.
pub fn block_from_value(value: &Value) -> Option<Block> {
    let block = CODEC.decode(&value.block)?;
    (block.hash().0 == *value.id.as_bytes() && unicrium_consensus::bft_body_matches_header(&block)).then_some(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicrium_types::{Bloom, Bytes as EvmBytes, Header, B256, U256};

    fn block(n: u64) -> Block {
        let mut b = Block {
            header: Header {
                parent_hash: B256::repeat_byte(1), ommers_hash: B256::ZERO,
                beneficiary: Default::default(), state_root: B256::repeat_byte(2),
                transactions_root: B256::ZERO, receipts_root: B256::ZERO, logs_bloom: Bloom::ZERO,
                difficulty: U256::ZERO, number: n, gas_limit: 30_000_000, gas_used: 0,
                timestamp: 1_800_000_000, extra_data: EvmBytes::new(), mix_hash: B256::ZERO,
                nonce: 0, base_fee_per_gas: 7,
            },
            transactions: vec![],
            seal: None,
            bft: None,
        };
        b.header.ommers_hash = b.bft_commitment();
        b.header.transactions_root = "0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421".parse().unwrap();
        b
    }

    #[test]
    fn changed_body_under_the_same_header_is_rejected() {
        let mut b = block(5);
        b.bft = Some(unicrium_types::BftData::default());
        let v = value_from_block(&b);
        assert_eq!(v.id.as_bytes(), &block(5).hash().0, "same header, same id");
        assert!(block_from_value(&v).is_none());
    }

    #[test]
    fn value_roundtrips_and_id_is_block_hash() {
        let b = block(5);
        let v = value_from_block(&b);
        assert_eq!(v.id.as_bytes(), &b.hash().0);
        assert_eq!(block_from_value(&v).unwrap(), b);
    }

    #[test]
    fn value_with_mismatched_id_is_rejected() {
        let mut v = value_from_block(&block(5));
        v.id = ValueId::new(block(6).hash().0);
        assert!(block_from_value(&v).is_none());
    }
}

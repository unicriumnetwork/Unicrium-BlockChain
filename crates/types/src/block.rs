//! Block and header types.

use alloy_primitives::{keccak256, Address, Bloom, Bytes, B256, U256};
use alloy_rlp::Encodable;
use serde::{Deserialize, Serialize};

use crate::error::{Result, TypeError};
use crate::transaction::{recover_address, Signature, Transaction};

/// Block header. Field layout mirrors a post-London Ethereum header so that
/// tooling, explorers, and `eth_getBlockByNumber` responses are compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub parent_hash: B256,
    pub ommers_hash: B256,
    pub beneficiary: Address,
    pub state_root: B256,
    pub transactions_root: B256,
    pub receipts_root: B256,
    pub logs_bloom: Bloom,
    pub difficulty: U256,
    pub number: u64,
    pub gas_limit: u64,
    pub gas_used: u64,
    pub timestamp: u64,
    pub extra_data: Bytes,
    pub mix_hash: B256,
    pub nonce: u64,
    pub base_fee_per_gas: u128,
}

impl Header {
    /// Compute the block hash as `keccak256(rlp(header))`.
    pub fn hash(&self) -> B256 {
        let mut buf = Vec::new();
        self.encode_for_hash(&mut buf);
        keccak256(&buf)
    }

    /// The RLP encoding the block hash is taken over (light clients re-hash it themselves).
    pub fn rlp(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        self.encode_for_hash(&mut buf);
        buf
    }

    fn encode_for_hash(&self, out: &mut Vec<u8>) {
        use alloy_rlp::Header as RlpHeader;
        let mut list = Vec::new();
        self.parent_hash.encode(&mut list);
        self.ommers_hash.encode(&mut list);
        self.beneficiary.encode(&mut list);
        self.state_root.encode(&mut list);
        self.transactions_root.encode(&mut list);
        self.receipts_root.encode(&mut list);
        self.logs_bloom.encode(&mut list);
        self.difficulty.encode(&mut list);
        self.number.encode(&mut list);
        self.gas_limit.encode(&mut list);
        self.gas_used.encode(&mut list);
        self.timestamp.encode(&mut list);
        self.extra_data.encode(&mut list);
        self.mix_hash.encode(&mut list);
        self.nonce.to_be_bytes().encode(&mut list);
        self.base_fee_per_gas.encode(&mut list);
        RlpHeader {
            list: true,
            payload_length: list.len(),
        }
        .encode(out);
        out.extend_from_slice(&list);
    }
}

/// A full block: header plus its transactions, sealed by its proposer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub header: Header,
    pub transactions: Vec<Transaction>,
    /// The proposer's secp256k1 signature over [`Header::hash`]. Kept outside
    /// the header so the block hash doesn't depend on it. `None` only for
    /// genesis and for chains with no validator set.
    #[serde(default)]
    pub seal: Option<Signature>,
    /// BFT-only consensus data (parent's commit certificate, its signers,
    /// double-sign evidence). Committed by the header through `ommers_hash`
    /// ([`BftData::commitment`]); `None` on PoS chains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bft: Option<BftData>,
}

/// Consensus data a BFT block carries so that every node applies liveness
/// accounting and slashing from the same, decided input.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BftData {
    /// Encoded commit certificate of the parent block (empty at height 1).
    #[serde(default)]
    pub last_commit: Bytes,
    /// Ed25519 consensus pubkeys whose precommits are in `last_commit`,
    /// sorted ascending, no duplicates.
    #[serde(default)]
    pub last_commit_signers: Vec<B256>,
    /// Double-sign evidence applied by this block.
    #[serde(default)]
    pub evidence: Vec<DoubleSignEvidence>,
}

/// Two conflicting votes signed by the same validator for the same height,
/// round and vote type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoubleSignEvidence {
    /// The offender's Ed25519 consensus pubkey.
    pub pubkey: B256,
    pub height: u64,
    pub round: u32,
    /// Protobuf-encoded votes (as signed) and their Ed25519 signatures.
    pub vote_a: Bytes,
    pub sig_a: Bytes,
    pub vote_b: Bytes,
    pub sig_b: Bytes,
}

impl BftData {
    /// Header commitment (`ommers_hash`): keccak of the JSON encoding.
    pub fn commitment(&self) -> B256 {
        keccak256(serde_json::to_vec(self).expect("BftData serializes"))
    }
}

impl Block {
    /// The `ommers_hash` this block's header must carry.
    pub fn bft_commitment(&self) -> B256 {
        self.bft.as_ref().map(BftData::commitment).unwrap_or(B256::ZERO)
    }
}

impl Block {
    pub fn hash(&self) -> B256 {
        self.header.hash()
    }

    pub fn number(&self) -> u64 {
        self.header.number
    }

    /// Sign the header hash with the proposer's key.
    pub fn sign(&mut self, key: &k256::ecdsa::SigningKey) -> Result<()> {
        let (sig, recid) = key
            .sign_prehash_recoverable(self.hash().as_slice())
            .map_err(|e| TypeError::Signature(e.to_string()))?;
        self.seal = Some(Signature {
            r: U256::from_be_slice(&sig.r().to_bytes()),
            s: U256::from_be_slice(&sig.s().to_bytes()),
            y_parity: recid.is_y_odd(),
        });
        Ok(())
    }

    /// The address that signed this block's seal.
    pub fn seal_signer(&self) -> Result<Address> {
        let seal = self
            .seal
            .as_ref()
            .ok_or_else(|| TypeError::Signature("block is not sealed".into()))?;
        recover_address(&self.hash(), seal)
    }
}

/// The Ethereum address of a secp256k1 key.
pub fn address_of(key: &k256::ecdsa::SigningKey) -> Address {
    let encoded = key.verifying_key().to_encoded_point(false);
    Address::from_slice(&keccak256(&encoded.as_bytes()[1..])[12..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> Block {
        Block {
            header: Header {
                parent_hash: B256::repeat_byte(1),
                ommers_hash: B256::ZERO,
                beneficiary: Address::ZERO,
                state_root: B256::ZERO,
                transactions_root: B256::ZERO,
                receipts_root: B256::ZERO,
                logs_bloom: Bloom::ZERO,
                difficulty: U256::ZERO,
                number: 1,
                gas_limit: 30_000_000,
                gas_used: 0,
                timestamp: 1,
                extra_data: Bytes::new(),
                mix_hash: B256::ZERO,
                nonce: 0,
                base_fee_per_gas: 1,
            },
            transactions: vec![],
            seal: None,
            bft: None,
        }
    }

    #[test]
    fn seal_recovers_signer_and_leaves_hash_unchanged() {
        let key = k256::ecdsa::SigningKey::from_slice(&[3u8; 32]).unwrap();
        let mut b = block();
        let hash = b.hash();
        b.sign(&key).unwrap();
        assert_eq!(b.hash(), hash);
        assert_eq!(b.seal_signer().unwrap(), address_of(&key));
        // Any header change invalidates the seal.
        b.header.timestamp += 1;
        assert_ne!(b.seal_signer().unwrap(), address_of(&key));
    }

    #[test]
    fn unsealed_block_has_no_signer() {
        assert!(block().seal_signer().is_err());
    }
}

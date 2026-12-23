//! Transaction types for Unicrium.
//!
//! Supports both EIP-1559 (dynamic fee) and legacy transactions, with
//! EIP-155 replay protection keyed to [`crate::constants::CHAIN_ID`].

use alloy_primitives::{keccak256, Address, Bytes, B256, U256};
use alloy_rlp::{Buf, BufMut, Decodable, Encodable, Header as RlpHeader};
use k256::ecdsa::{RecoveryId, Signature as EcdsaSignature, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::constants::CHAIN_ID;
use crate::error::{Result, TypeError};

/// EIP-2718 transaction type identifier.
pub const TX_TYPE_LEGACY: u8 = 0x00;
pub const TX_TYPE_EIP1559: u8 = 0x02;

/// A 65-byte ECDSA signature split into its components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub r: U256,
    pub s: U256,
    /// Parity / recovery bit (`y_parity` for typed txs, EIP-155 `v` is derived).
    pub y_parity: bool,
}

/// The fee/structure-bearing payload of a transaction, independent of signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TxKind {
    /// Pre-EIP-1559 legacy transaction.
    Legacy { gas_price: u128 },
    /// EIP-1559 dynamic-fee transaction.
    Eip1559 {
        max_fee_per_gas: u128,
        max_priority_fee_per_gas: u128,
    },
}

/// A signed transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    pub kind: TxKind,
    pub chain_id: u64,
    pub nonce: u64,
    pub gas_limit: u64,
    /// `None` indicates contract creation.
    pub to: Option<Address>,
    pub value: U256,
    pub input: Bytes,
    pub signature: Signature,
}

/// An unsigned transaction request, used to build the signing hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxRequest {
    pub kind: TxKind,
    pub chain_id: u64,
    pub nonce: u64,
    pub gas_limit: u64,
    pub to: Option<Address>,
    pub value: U256,
    pub input: Bytes,
}

impl Transaction {
    /// EIP-2718 type byte.
    pub fn tx_type(&self) -> u8 {
        match self.kind {
            TxKind::Legacy { .. } => TX_TYPE_LEGACY,
            TxKind::Eip1559 { .. } => TX_TYPE_EIP1559,
        }
    }

    /// Effective gas price given a block `base_fee`. For legacy txs this is the
    /// flat gas price; for EIP-1559 it is `min(max_fee, base_fee + priority)`.
    pub fn effective_gas_price(&self, base_fee: u128) -> u128 {
        match self.kind {
            TxKind::Legacy { gas_price } => gas_price,
            TxKind::Eip1559 {
                max_fee_per_gas,
                max_priority_fee_per_gas,
            } => max_fee_per_gas.min(base_fee.saturating_add(max_priority_fee_per_gas)),
        }
    }

    /// The maximum fee the sender is willing to pay per gas.
    pub fn max_fee_per_gas(&self) -> u128 {
        match self.kind {
            TxKind::Legacy { gas_price } => gas_price,
            TxKind::Eip1559 {
                max_fee_per_gas, ..
            } => max_fee_per_gas,
        }
    }

    /// The request portion (everything except the signature).
    pub fn request(&self) -> TxRequest {
        TxRequest {
            kind: self.kind.clone(),
            chain_id: self.chain_id,
            nonce: self.nonce,
            gas_limit: self.gas_limit,
            to: self.to,
            value: self.value,
            input: self.input.clone(),
        }
    }

    /// The transaction hash: `keccak256` of the EIP-2718 envelope.
    pub fn hash(&self) -> B256 {
        let mut buf = Vec::new();
        self.encode_enveloped(&mut buf);
        keccak256(&buf)
    }

    /// Recover the sender address from the signature.
    pub fn recover_signer(&self) -> Result<Address> {
        let sig_hash = self.request().signing_hash();
        recover_address(&sig_hash, &self.signature)
    }

    /// Encode the full signed transaction as an EIP-2718 envelope.
    /// Legacy txs are encoded as a bare RLP list; typed txs are prefixed
    /// with their type byte.
    pub fn encode_enveloped(&self, out: &mut Vec<u8>) {
        match self.kind {
            TxKind::Legacy { .. } => self.encode_legacy_signed(out),
            TxKind::Eip1559 { .. } => {
                out.put_u8(TX_TYPE_EIP1559);
                self.encode_1559_signed(out);
            }
        }
    }

    fn encode_legacy_signed(&self, out: &mut Vec<u8>) {
        let gas_price = match self.kind {
            TxKind::Legacy { gas_price } => gas_price,
            _ => unreachable!(),
        };
        // EIP-155 v = recovery_id + chain_id*2 + 35
        let v = self.signature.y_parity as u64 + self.chain_id * 2 + 35;
        let mut list = Vec::new();
        self.nonce.encode(&mut list);
        gas_price.encode(&mut list);
        self.gas_limit.encode(&mut list);
        encode_optional_to(&self.to, &mut list);
        self.value.encode(&mut list);
        self.input.encode(&mut list);
        v.encode(&mut list);
        self.signature.r.encode(&mut list);
        self.signature.s.encode(&mut list);
        write_list_header(out, list.len());
        out.extend_from_slice(&list);
    }

    fn encode_1559_signed(&self, out: &mut Vec<u8>) {
        let (max_fee, max_prio) = match self.kind {
            TxKind::Eip1559 {
                max_fee_per_gas,
                max_priority_fee_per_gas,
            } => (max_fee_per_gas, max_priority_fee_per_gas),
            _ => unreachable!(),
        };
        let mut list = Vec::new();
        self.chain_id.encode(&mut list);
        self.nonce.encode(&mut list);
        max_prio.encode(&mut list);
        max_fee.encode(&mut list);
        self.gas_limit.encode(&mut list);
        encode_optional_to(&self.to, &mut list);
        self.value.encode(&mut list);
        self.input.encode(&mut list);
        // empty access list
        write_list_header(&mut list, 0);
        (self.signature.y_parity as u8).encode(&mut list);
        self.signature.r.encode(&mut list);
        self.signature.s.encode(&mut list);
        write_list_header(out, list.len());
        out.extend_from_slice(&list);
    }
}

impl TxRequest {
    /// The hash over which the signature is computed.
    pub fn signing_hash(&self) -> B256 {
        let mut buf = Vec::new();
        match self.kind {
            TxKind::Legacy { gas_price } => {
                // EIP-155 signing payload: rlp(nonce, gasprice, gaslimit, to,
                // value, data, chainid, 0, 0)
                let mut list = Vec::new();
                self.nonce.encode(&mut list);
                gas_price.encode(&mut list);
                self.gas_limit.encode(&mut list);
                encode_optional_to(&self.to, &mut list);
                self.value.encode(&mut list);
                self.input.encode(&mut list);
                self.chain_id.encode(&mut list);
                0u8.encode(&mut list);
                0u8.encode(&mut list);
                write_list_header(&mut buf, list.len());
                buf.extend_from_slice(&list);
            }
            TxKind::Eip1559 {
                max_fee_per_gas,
                max_priority_fee_per_gas,
            } => {
                buf.put_u8(TX_TYPE_EIP1559);
                let mut list = Vec::new();
                self.chain_id.encode(&mut list);
                self.nonce.encode(&mut list);
                max_priority_fee_per_gas.encode(&mut list);
                max_fee_per_gas.encode(&mut list);
                self.gas_limit.encode(&mut list);
                encode_optional_to(&self.to, &mut list);
                self.value.encode(&mut list);
                self.input.encode(&mut list);
                write_list_header(&mut list, 0); // empty access list
                write_list_header(&mut buf, list.len());
                buf.extend_from_slice(&list);
            }
        }
        keccak256(&buf)
    }
}

/// Encode an optional recipient: `Some(addr)` as a 20-byte string, `None`
/// (contract creation) as an empty string.
fn encode_optional_to(to: &Option<Address>, out: &mut Vec<u8>) {
    match to {
        Some(addr) => addr.encode(out),
        None => out.put_u8(alloy_rlp::EMPTY_STRING_CODE),
    }
}

/// Write an RLP list header for a payload of `payload_len` bytes.
fn write_list_header(out: &mut Vec<u8>, payload_len: usize) {
    RlpHeader {
        list: true,
        payload_length: payload_len,
    }
    .encode(out);
}

/// Recover an Ethereum address from a 32-byte message hash and signature.
pub fn recover_address(msg_hash: &B256, sig: &Signature) -> Result<Address> {
    let mut sig_bytes = [0u8; 64];
    sig_bytes[..32].copy_from_slice(&sig.r.to_be_bytes::<32>());
    sig_bytes[32..].copy_from_slice(&sig.s.to_be_bytes::<32>());

    let signature = EcdsaSignature::from_slice(&sig_bytes)
        .map_err(|e| TypeError::Signature(e.to_string()))?;
    let recid = RecoveryId::from_byte(sig.y_parity as u8)
        .ok_or_else(|| TypeError::Signature("bad recovery id".into()))?;

    let verifying_key =
        VerifyingKey::recover_from_prehash(msg_hash.as_slice(), &signature, recid)
            .map_err(|_| TypeError::Recovery)?;

    let encoded = verifying_key.to_encoded_point(false);
    // Uncompressed point: 0x04 || X(32) || Y(32). Hash the 64-byte tail.
    let public_key = &encoded.as_bytes()[1..];
    let hash = keccak256(public_key);
    Ok(Address::from_slice(&hash[12..]))
}

/// Validate the chain id against the configured Unicrium chain.
pub fn check_chain_id(got: u64) -> Result<()> {
    let expected = crate::constants::chain_id();
    if got != expected {
        return Err(TypeError::ChainId {
            expected,
            got,
        });
    }
    Ok(())
}

// Allow Transaction to be RLP-decoded from an enveloped byte stream.
impl Decodable for Signature {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let r = U256::decode(buf)?;
        let s = U256::decode(buf)?;
        Ok(Signature {
            r,
            s,
            y_parity: false,
        })
    }
}

#[allow(unused)]
fn advance(buf: &mut &[u8], n: usize) {
    buf.advance(n);
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::ecdsa::SigningKey;

    fn sign_request(req: &TxRequest, key: &SigningKey) -> Signature {
        let hash = req.signing_hash();
        let (sig, recid) = key
            .sign_prehash_recoverable(hash.as_slice())
            .expect("sign");
        let r = U256::from_be_slice(&sig.r().to_bytes());
        let s = U256::from_be_slice(&sig.s().to_bytes());
        Signature {
            r,
            s,
            y_parity: recid.is_y_odd(),
        }
    }

    fn addr_of(key: &SigningKey) -> Address {
        let vk = key.verifying_key();
        let enc = vk.to_encoded_point(false);
        let hash = keccak256(&enc.as_bytes()[1..]);
        Address::from_slice(&hash[12..])
    }

    #[test]
    fn roundtrip_recover_eip1559() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let expected = addr_of(&key);
        let req = TxRequest {
            kind: TxKind::Eip1559 {
                max_fee_per_gas: 20_000_000_000,
                max_priority_fee_per_gas: 1_000_000_000,
            },
            chain_id: CHAIN_ID,
            nonce: 7,
            gas_limit: 21_000,
            to: Some(Address::repeat_byte(0x11)),
            value: U256::from(1_000_000u64),
            input: Bytes::new(),
        };
        let sig = sign_request(&req, &key);
        let tx = Transaction {
            kind: req.kind.clone(),
            chain_id: req.chain_id,
            nonce: req.nonce,
            gas_limit: req.gas_limit,
            to: req.to,
            value: req.value,
            input: req.input.clone(),
            signature: sig,
        };
        assert_eq!(tx.recover_signer().unwrap(), expected);
    }

    #[test]
    fn roundtrip_recover_legacy() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let expected = addr_of(&key);
        let req = TxRequest {
            kind: TxKind::Legacy {
                gas_price: 10_000_000_000,
            },
            chain_id: CHAIN_ID,
            nonce: 0,
            gas_limit: 21_000,
            to: None,
            value: U256::ZERO,
            input: Bytes::from_static(b"\x60\x00"),
        };
        let sig = sign_request(&req, &key);
        let tx = Transaction {
            kind: req.kind.clone(),
            chain_id: req.chain_id,
            nonce: req.nonce,
            gas_limit: req.gas_limit,
            to: req.to,
            value: req.value,
            input: req.input.clone(),
            signature: sig,
        };
        assert_eq!(tx.recover_signer().unwrap(), expected);
    }

    #[test]
    fn wrong_chain_id_rejected() {
        assert!(check_chain_id(1).is_err());
        assert!(check_chain_id(CHAIN_ID).is_ok());
    }

    #[test]
    fn effective_gas_price_caps_at_max_fee() {
        let tx_kind = TxKind::Eip1559 {
            max_fee_per_gas: 100,
            max_priority_fee_per_gas: 10,
        };
        let tx = Transaction {
            kind: tx_kind,
            chain_id: CHAIN_ID,
            nonce: 0,
            gas_limit: 21000,
            to: None,
            value: U256::ZERO,
            input: Bytes::new(),
            signature: Signature {
                r: U256::from(1),
                s: U256::from(1),
                y_parity: false,
            },
        };
        // base_fee + priority = 95 + 10 = 105, capped to max_fee 100
        assert_eq!(tx.effective_gas_price(95), 100);
        // base_fee 50 + priority 10 = 60, under cap
        assert_eq!(tx.effective_gas_price(50), 60);
    }
}

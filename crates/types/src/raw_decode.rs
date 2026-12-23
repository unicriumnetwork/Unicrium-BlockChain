//! Decoding of raw EIP-2718 transaction envelopes (as submitted via
//! `eth_sendRawTransaction`).

use alloy_primitives::{Address, Bytes, U256};
use alloy_rlp::{Decodable, Header as RlpHeader};

use crate::error::{Result, TypeError};
use crate::transaction::{Signature, Transaction, TxKind, TX_TYPE_EIP1559};

/// Decode a raw transaction. Supports legacy (RLP list) and EIP-1559
/// (`0x02 || rlp(...)`) envelopes.
pub fn decode_raw_transaction(raw: &[u8]) -> Result<Transaction> {
    if raw.is_empty() {
        return Err(TypeError::Rlp("empty input".into()));
    }
    match raw[0] {
        TX_TYPE_EIP1559 => decode_1559(&raw[1..]),
        // 0xc0..=0xff is an RLP list header => legacy transaction.
        b if b >= 0xc0 => decode_legacy(raw),
        other => Err(TypeError::InvalidTransaction(format!(
            "unsupported tx type byte 0x{other:02x}"
        ))),
    }
}

fn take_header(buf: &mut &[u8]) -> Result<()> {
    let header = RlpHeader::decode(buf).map_err(|e| TypeError::Rlp(e.to_string()))?;
    if !header.list {
        return Err(TypeError::Rlp("expected list".into()));
    }
    Ok(())
}

fn decode_to(buf: &mut &[u8]) -> Result<Option<Address>> {
    // Peek: an empty string (0x80) means contract creation.
    if buf.first() == Some(&alloy_rlp::EMPTY_STRING_CODE) {
        *buf = &buf[1..];
        Ok(None)
    } else {
        let addr = Address::decode(buf).map_err(|e| TypeError::Rlp(e.to_string()))?;
        Ok(Some(addr))
    }
}

fn decode_legacy(raw: &[u8]) -> Result<Transaction> {
    let mut buf = raw;
    take_header(&mut buf)?;

    let nonce = u64::decode(&mut buf).map_err(rlp)?;
    let gas_price = u128::decode(&mut buf).map_err(rlp)?;
    let gas_limit = u64::decode(&mut buf).map_err(rlp)?;
    let to = decode_to(&mut buf)?;
    let value = U256::decode(&mut buf).map_err(rlp)?;
    let input = Bytes::decode(&mut buf).map_err(rlp)?;
    let v = u64::decode(&mut buf).map_err(rlp)?;
    let r = U256::decode(&mut buf).map_err(rlp)?;
    let s = U256::decode(&mut buf).map_err(rlp)?;

    // EIP-155: v = recovery + chain_id*2 + 35
    let (chain_id, y_parity) = if v >= 35 {
        let cid = (v - 35) / 2;
        let parity = ((v - 35) % 2) == 1;
        (cid, parity)
    } else if v == 27 || v == 28 {
        (crate::constants::chain_id(), v == 28)
    } else {
        return Err(TypeError::Signature("invalid v".into()));
    };

    Ok(Transaction {
        kind: TxKind::Legacy { gas_price },
        chain_id,
        nonce,
        gas_limit,
        to,
        value,
        input,
        signature: Signature { r, s, y_parity },
    })
}

fn decode_1559(raw: &[u8]) -> Result<Transaction> {
    let mut buf = raw;
    take_header(&mut buf)?;

    let chain_id = u64::decode(&mut buf).map_err(rlp)?;
    let nonce = u64::decode(&mut buf).map_err(rlp)?;
    let max_priority_fee_per_gas = u128::decode(&mut buf).map_err(rlp)?;
    let max_fee_per_gas = u128::decode(&mut buf).map_err(rlp)?;
    let gas_limit = u64::decode(&mut buf).map_err(rlp)?;
    let to = decode_to(&mut buf)?;
    let value = U256::decode(&mut buf).map_err(rlp)?;
    let input = Bytes::decode(&mut buf).map_err(rlp)?;
    // Skip the access list (we don't use it, but must consume it).
    skip_access_list(&mut buf)?;
    let y_parity_u = u8::decode(&mut buf).map_err(rlp)?;
    let r = U256::decode(&mut buf).map_err(rlp)?;
    let s = U256::decode(&mut buf).map_err(rlp)?;

    Ok(Transaction {
        kind: TxKind::Eip1559 {
            max_fee_per_gas,
            max_priority_fee_per_gas,
        },
        chain_id,
        nonce,
        gas_limit,
        to,
        value,
        input,
        signature: Signature {
            r,
            s,
            y_parity: y_parity_u != 0,
        },
    })
}

fn skip_access_list(buf: &mut &[u8]) -> Result<()> {
    let header = RlpHeader::decode(buf).map_err(rlp)?;
    if !header.list {
        return Err(TypeError::Rlp("access list must be a list".into()));
    }
    // Advance past the (ignored) payload.
    if buf.len() < header.payload_length {
        return Err(TypeError::Rlp("truncated access list".into()));
    }
    *buf = &buf[header.payload_length..];
    Ok(())
}

fn rlp(e: alloy_rlp::Error) -> TypeError {
    TypeError::Rlp(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::TxRequest;
    use crate::constants::CHAIN_ID;
    use alloy_primitives::keccak256;
    use k256::ecdsa::SigningKey;

    #[test]
    fn decode_roundtrip_1559() {
        let key = SigningKey::random(&mut rand::thread_rng());
        let req = TxRequest {
            kind: TxKind::Eip1559 {
                max_fee_per_gas: 50_000_000_000,
                max_priority_fee_per_gas: 2_000_000_000,
            },
            chain_id: CHAIN_ID,
            nonce: 3,
            gas_limit: 100_000,
            to: Some(Address::repeat_byte(0xcd)),
            value: U256::from(7777u64),
            input: Bytes::from_static(b"\xde\xad\xbe\xef"),
        };
        let hash = req.signing_hash();
        let (sig, recid) = key.sign_prehash_recoverable(hash.as_slice()).unwrap();
        let tx = Transaction {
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
        };

        let mut encoded = Vec::new();
        tx.encode_enveloped(&mut encoded);
        let decoded = decode_raw_transaction(&encoded).unwrap();
        assert_eq!(decoded.nonce, tx.nonce);
        assert_eq!(decoded.value, tx.value);
        assert_eq!(decoded.chain_id, CHAIN_ID);
        assert_eq!(decoded.recover_signer().unwrap(), tx.recover_signer().unwrap());
        let _ = keccak256(&encoded);
    }
}

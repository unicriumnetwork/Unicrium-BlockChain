//! Helpers for the Ethereum JSON-RPC hex conventions (`QUANTITY` and `DATA`).

use alloy_primitives::{Address, Bytes, B256, U256};

/// Encode an integer as a minimal `0x`-prefixed hex QUANTITY.
pub fn quantity(value: u64) -> String {
    format!("0x{value:x}")
}

pub fn quantity_u128(value: u128) -> String {
    format!("0x{value:x}")
}

pub fn quantity_u256(value: U256) -> String {
    format!("0x{value:x}")
}

/// Encode bytes as `0x`-prefixed DATA.
pub fn data(bytes: &[u8]) -> String {
    format!("0x{}", alloy_primitives::hex::encode(bytes))
}

pub fn b256(h: &B256) -> String {
    data(h.as_slice())
}

pub fn address(a: &Address) -> String {
    data(a.as_slice())
}

/// Parse a `0x`-prefixed QUANTITY into a u64.
pub fn parse_quantity(s: &str) -> Result<u64, String> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    u64::from_str_radix(s, 16).map_err(|e| e.to_string())
}

/// Parse a `0x`-prefixed DATA string into raw bytes.
pub fn parse_data(s: &str) -> Result<Vec<u8>, String> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    alloy_primitives::hex::decode(s).map_err(|e| e.to_string())
}

pub fn parse_address(s: &str) -> Result<Address, String> {
    let bytes = parse_data(s)?;
    if bytes.len() != 20 {
        return Err("address must be 20 bytes".into());
    }
    Ok(Address::from_slice(&bytes))
}

pub fn parse_b256(s: &str) -> Result<B256, String> {
    let bytes = parse_data(s)?;
    if bytes.len() != 32 {
        return Err("hash must be 32 bytes".into());
    }
    Ok(B256::from_slice(&bytes))
}

pub fn bytes_to_data(b: &Bytes) -> String {
    data(b.as_ref())
}

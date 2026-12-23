//! Conversions between alloy-primitives types and revm's re-exported
//! primitive types. revm re-exports its own `alloy_primitives`, so these are
//! usually transmute-free but we go through byte representations to remain
//! correct across minor version skew.

use alloy_primitives::{Address, B256, U256};
use revm::primitives::{
    Address as RevmAddress, B256 as RevmB256, U256 as RevmU256,
};

#[inline]
pub fn addr_to_revm(a: Address) -> RevmAddress {
    RevmAddress::from(a.0 .0)
}

#[inline]
pub fn addr_to_alloy(a: RevmAddress) -> Address {
    Address::from(a.0 .0)
}

#[inline]
pub fn b256_to_revm(h: B256) -> RevmB256 {
    RevmB256::from(h.0)
}

#[inline]
pub fn b256_to_alloy(h: RevmB256) -> B256 {
    B256::from(h.0)
}

#[inline]
pub fn u256_to_revm(v: U256) -> RevmU256 {
    RevmU256::from_be_bytes(v.to_be_bytes::<32>())
}

#[inline]
pub fn u256_to_alloy(v: RevmU256) -> U256 {
    U256::from_be_bytes(v.to_be_bytes::<32>())
}

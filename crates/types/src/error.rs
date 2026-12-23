//! Error types shared across the Unicrium codebase.

use thiserror::Error;

/// Errors that can arise when constructing, decoding, or validating core types.
#[derive(Debug, Error)]
pub enum TypeError {
    #[error("rlp decode error: {0}")]
    Rlp(String),

    #[error("invalid signature: {0}")]
    Signature(String),

    #[error("failed to recover signer from signature")]
    Recovery,

    #[error("invalid chain id: expected {expected}, got {got}")]
    ChainId { expected: u64, got: u64 },

    #[error("hex decode error: {0}")]
    Hex(String),

    #[error("invalid transaction: {0}")]
    InvalidTransaction(String),
}

pub type Result<T> = std::result::Result<T, TypeError>;

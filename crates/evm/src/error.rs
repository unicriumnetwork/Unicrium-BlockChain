//! EVM execution errors.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum EvmError {
    #[error("signer recovery failed: {0}")]
    Recovery(String),

    #[error("execution error: {0}")]
    Execution(String),

    #[error("storage error: {0}")]
    Storage(String),

    /// A transaction in an imported block can't be executed (bad signature,
    /// nonce, funds, base fee, gas). The block is invalid.
    #[error("invalid transaction: {0}")]
    InvalidTransaction(String),
}

pub type Result<T> = std::result::Result<T, EvmError>;

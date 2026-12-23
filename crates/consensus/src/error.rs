//! Consensus and chain errors.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConsensusError {
    #[error("storage error: {0}")]
    Storage(String),

    #[error("evm error: {0}")]
    Evm(String),

    #[error("unknown parent: {0}")]
    UnknownParent(String),

    #[error("parent hash mismatch: header says {header}, chain head is {head}")]
    ParentMismatch { header: String, head: String },

    #[error("non-sequential block number: expected {expected}, got {got}")]
    BadNumber { expected: u64, got: u64 },

    #[error("state root mismatch: header {header}, computed {computed}")]
    StateRootMismatch { header: String, computed: String },

    #[error("invalid proposer: {0}")]
    InvalidProposer(String),

    /// The block's seal is missing, malformed, or not by its beneficiary.
    #[error("invalid seal: {0}")]
    InvalidSeal(String),

    #[error("gas used {used} exceeds block gas limit {limit}")]
    GasLimitExceeded { used: u64, limit: u64 },

    #[error("gas used mismatch: header {header}, computed {computed}")]
    GasUsedMismatch { header: u64, computed: u64 },

    /// A header field doesn't match what the block's contents / parent imply.
    #[error("invalid header {field}: header {header}, expected {expected}")]
    InvalidHeader {
        field: &'static str,
        header: String,
        expected: String,
    },

    #[error("genesis already initialized")]
    GenesisExists,

    #[error("chain not initialized (no genesis)")]
    NotInitialized,
}

pub type Result<T> = std::result::Result<T, ConsensusError>;

//! EVM execution layer built on revm.

pub mod convert;
pub mod db_adapter;
pub mod error;
pub mod executor;
pub mod pq;

pub use db_adapter::StateOverlay;
pub use error::{EvmError, Result};
pub use executor::{CallEnv, ExecMode, ExecutionOutcome, Executor, StakingEvent, StakingKind};

// Re-export the SpecId so the node can configure the hardfork.
pub use revm::primitives::{ExecutionResult, SpecId};

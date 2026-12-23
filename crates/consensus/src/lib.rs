//! Proof-of-Stake consensus and chain management for Unicrium.

pub mod chain;
pub mod error;
pub mod genesis;
pub mod slot;
pub mod timing;
pub mod validator;

pub use chain::{bft_body_matches_header, next_base_fee, staking_snapshot, Chain, SNAPSHOT_DELAY};
pub use error::{ConsensusError, Result};
pub use genesis::{BftGenesis, BftGenesisValidator, GenesisAccount, GenesisAccountState, GenesisConfig};
pub use timing::next_block_interval_ms;
pub use validator::{Validator, ValidatorSet};

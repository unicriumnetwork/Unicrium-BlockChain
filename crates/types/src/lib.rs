//! Core types for the Unicrium blockchain.
//!
//! Built on `alloy-primitives` so that `Address`, `B256`, and `U256` are
//! bit-for-bit compatible with the rest of the Ethereum tooling ecosystem.

pub mod block;
pub mod constants;
pub mod error;
pub mod raw_decode;
pub mod receipt;
pub mod staking;
pub mod transaction;

pub use block::{address_of, BftData, Block, DoubleSignEvidence, Header};
pub use raw_decode::decode_raw_transaction;
pub use constants::{
    PQ_FORK_HEIGHT,
    FUND_FORK_HEIGHT, FUND_RECIPIENTS,
    FAIR_FORK_HEIGHT, FAIR_LIVENESS_WINDOW, FAIR_MIN_ELIGIBLE_BLOCKS, FAIR_MIN_SIGNED_PCT,
    cumulative_emission_wei, emission_between_wei, genesis_timestamp, max_supply_wei,
    set_genesis_timestamp, split_emission, BLOCK_GAS_LIMIT, CHAIN_ID, chain_id, set_chain_id,
    DECIMALS, ECOSYSTEM_FUND_ADDRESS, EMISSION_ERA_SECS, EMISSION_YEAR_SECS, GENESIS_SUPPLY_UNM,
    INITIAL_YEARLY_EMISSION_UNM, SERVICE_POOL_ADDRESS, INITIAL_BASE_FEE, STAKING_ADDRESS, MIN_VALIDATOR_STAKE_UNM, MAX_BLOCK_TIME_SECS, MAX_SUPPLY_UNM, MIN_BLOCK_TIME_SECS, TARGET_BLOCK_TIME_SECS, WEI_PER_UNM,
};
pub use error::{Result, TypeError};
pub use receipt::{Account, Log, Receipt};
pub use staking::{StakeInfo, StakingParams};
pub use transaction::{
    check_chain_id, recover_address, Signature, Transaction, TxKind, TxRequest,
};

// Re-export the primitive types so downstream crates depend on one source.
pub use alloy_primitives::{
    keccak256, Address, Bloom, Bytes, FixedBytes, B256, U256,
};
pub use staking::ValidatorSnapshotEntry;

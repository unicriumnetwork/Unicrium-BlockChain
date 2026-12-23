//! Validator staking records.
//!
//! Staking is kept as a separate state layer from `Account` so that accounts
//! remain bit-for-bit Ethereum-standard (nonce, balance, storage_root,
//! code_hash). Stake info is committed via its own MPT root, surfaced in the
//! block header's `mix_hash` field.

use alloy_primitives::{Address, U256};
use serde::{Deserialize, Serialize};

/// Per-validator staking state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StakeInfo {
    /// Actively bonded stake (counts toward validator selection weight).
    pub staked: U256,
    /// If true, the validator is jailed (excluded from the proposer set) for
    /// failing to produce when scheduled. Stake stays locked while jailed.
    pub jailed: bool,
    /// Amount currently unbonding (withdrawn from `staked`, not yet claimable).
    /// Reserved for the unbonding feature; unused in the initial staking phase.
    pub unbonding_amount: U256,
    /// Block height at which `unbonding_amount` becomes claimable.
    /// Reserved for the unbonding feature; unused in the initial staking phase.
    pub unbonding_at: u64,
    /// Consecutive/accumulated scheduled slots this validator failed to
    /// produce. When it reaches the jail threshold the validator is jailed.
    /// Reset to 0 whenever the validator successfully produces a block.
    #[serde(default)]
    pub missed_blocks: u64,
    /// 32-byte Ed25519 consensus public key registered via stake-deposit
    /// calldata. Required to enter the validator set; immutable once set.
    #[serde(default)]
    pub consensus_pubkey: Option<[u8; 32]>,
    /// Permanently ineligible (double-signed). Never unjailable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tombstoned: bool,
    /// Earliest block timestamp at which an UNJL tx is honoured.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub jailed_until: u64,
    /// BFT liveness: blocks in the current window this validator was in the
    /// set for, and how many of those it signed (from the next block's
    /// last-commit signer list).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub window_eligible: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub window_signed: u64,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Default for StakeInfo {
    fn default() -> Self {
        StakeInfo {
            staked: U256::ZERO,
            jailed: false,
            unbonding_amount: U256::ZERO,
            unbonding_at: 0,
            missed_blocks: 0,
            consensus_pubkey: None,
            tombstoned: false,
            jailed_until: 0,
            window_eligible: 0,
            window_signed: 0,
        }
    }
}

impl StakeInfo {
    pub fn is_empty(&self) -> bool {
        self.staked.is_zero()
            && !self.jailed
            && self.unbonding_amount.is_zero()
            && self.unbonding_at == 0
            && self.missed_blocks == 0
            && self.consensus_pubkey.is_none()
            && !self.tombstoned
            && self.jailed_until == 0
            && self.window_eligible == 0
            && self.window_signed == 0
    }
}

/// One entry of a persisted per-height validator set snapshot.
/// Written by the chain at commit of height H-1, effective for height H.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorSnapshotEntry {
    /// Registered Ed25519 consensus public key (raw 32 bytes).
    pub pubkey: [u8; 32],
    /// Voting power in whole UNM (staked / WEI_PER_UNM).
    pub power: u64,
    /// EVM address of the staker that registered `pubkey`; credited with the
    /// proposer share of emission for blocks this validator proposes.
    #[serde(default)]
    pub staker: Address,
}

/// Staking / slashing parameters. Consensus-critical: every node must use the
/// same values (they come from the genesis `bft.staking` section).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StakingParams {
    /// BFT liveness window, in blocks (tumbling: evaluated every N blocks).
    pub liveness_window: u64,
    /// A validator signing fewer than this % of the blocks it was eligible
    /// for in a window is jailed.
    pub min_signed_pct: u64,
    /// Validators eligible for fewer than this many blocks in a window (just
    /// joined) are not judged in it.
    pub min_eligible_blocks: u64,
    /// Downtime slash, basis points of bonded stake (10 = 0.1%).
    pub downtime_slash_bps: u64,
    /// Double-sign slash, basis points of bonded + unbonding stake (500 = 5%).
    pub double_sign_slash_bps: u64,
    /// Minimum time in jail before UNJL is honoured.
    pub min_jail_secs: u64,
    /// Time from unstake to release of the funds.
    pub unbonding_secs: u64,
    /// Oldest double-sign evidence accepted, in blocks behind the head.
    pub max_evidence_age: u64,
    /// Size of the active BFT validator set (top N by stake).
    pub max_validators: usize,
}

impl Default for StakingParams {
    fn default() -> Self {
        StakingParams {
            liveness_window: 10_000,
            min_signed_pct: 5,
            min_eligible_blocks: 5_000,
            downtime_slash_bps: 10,
            double_sign_slash_bps: 500,
            min_jail_secs: 600,
            unbonding_secs: 14 * 24 * 3600,
            max_evidence_age: 100_000,
            max_validators: 20,
        }
    }
}

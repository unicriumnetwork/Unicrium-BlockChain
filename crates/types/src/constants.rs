//! Chain-wide constants and tokenomics for the Unicrium network.

use std::sync::atomic::{AtomicU64, Ordering};

use alloy_primitives::{Address, U256};

/// Unicrium chain identifier (EIP-155). Fixed; never changes.
pub const CHAIN_ID: u64 = 592013;

/// Runtime chain id, set once at node startup from genesis (defaults to [`CHAIN_ID`]).
static RUNTIME_CHAIN_ID: AtomicU64 = AtomicU64::new(CHAIN_ID);

/// Set the active chain id. Call once at boot from `genesis.chain_id`.
pub fn set_chain_id(id: u64) {
    RUNTIME_CHAIN_ID.store(id, Ordering::Relaxed);
}

/// Active runtime chain id (genesis-driven); falls back to [`CHAIN_ID`].
pub fn chain_id() -> u64 {
    RUNTIME_CHAIN_ID.load(Ordering::Relaxed)
}

/// Genesis timestamp (unix seconds), set once at boot from genesis. Emission
/// is a function of time since genesis, so every node must agree on it.
static GENESIS_TIMESTAMP: AtomicU64 = AtomicU64::new(0);

pub fn set_genesis_timestamp(ts: u64) {
    GENESIS_TIMESTAMP.store(ts, Ordering::Relaxed);
}

pub fn genesis_timestamp() -> u64 {
    GENESIS_TIMESTAMP.load(Ordering::Relaxed)
}

/// Number of decimals for the native UNM token (Ethereum-style, 18 decimals).
pub const DECIMALS: u32 = 18;

/// 1 UNM expressed in wei (10^18).
pub const WEI_PER_UNM: u128 = 1_000_000_000_000_000_000;

/// Maximum total supply: 100,000,000 UNM = 20M at genesis + up to 80M emitted.
pub const MAX_SUPPLY_UNM: u128 = 100_000_000;

/// Supply created at genesis.
pub const GENESIS_SUPPLY_UNM: u128 = 20_000_000;

/// Reserved protocol address that receives stake deposits. Value sent here is
/// removed from the EVM balance world and credited to the staking layer
/// (mirrors Ethereum's deposit contract, where deposited ETH leaves the
/// execution layer). No EVM code lives here; transfers to it are intercepted
/// before the EVM and handled natively.
pub const STAKING_ADDRESS: Address =
    alloy_primitives::address!("00000000000000000000000000000000000000ff");

/// Protocol-reserved address that accumulates the service-node share of
/// emission (message storage, relaying, SFU) until the service reward
/// mechanism exists. No private key: funds move only by a protocol upgrade.
pub const SERVICE_POOL_ADDRESS: Address =
    alloy_primitives::address!("00000000000000000000000000000000000000fd");

/// Protocol-reserved address that accumulates the ecosystem-fund share of
/// emission (developer grants, incentivized testnet, audits). No private key:
/// to be governed by a multisig/governance contract in a later upgrade.
pub const ECOSYSTEM_FUND_ADDRESS: Address =
    alloy_primitives::address!("00000000000000000000000000000000000000fc");

/// Minimum stake required to become a validator: 1000 UNM.
pub const MIN_VALIDATOR_STAKE_UNM: u128 = 1000;

/// Target seconds between blocks (adaptive timing centers around this).
pub const TARGET_BLOCK_TIME_SECS: u64 = 5;

/// Minimum and maximum adaptive block time bounds (seconds).
pub const MIN_BLOCK_TIME_SECS: u64 = 2;
pub const MAX_BLOCK_TIME_SECS: u64 = 15;

/// Hard fork "PQ-1": from this block on the EVM has the ML-DSA-65 signature verification precompile
/// at 0x…0d01 and the EIP-8355 ones at 0x12–0x14 (crates/evm/src/pq.rs). Every validator must run a binary with this value before the
/// chain reaches it; older binaries would compute a different result for calls to that address.
/// Devnet/test builds may set UNICRIUM_PQ_FORK_HEIGHT_DEVNET at compile time (scripts/pq-localnet.sh);
/// release builds must not: the height for the public network (chain 592013) is the literal below.
pub const PQ_FORK_HEIGHT: u64 = match option_env!("UNICRIUM_PQ_FORK_HEIGHT_DEVNET") {
    Some(s) => parse_height(s),
    None => 1_070_000, // public network activation (scheduled 2026-12-05 at head 1_057_687, ~37 h at 11 s/block)
};

/// Hard fork "FAIR-1": from this block on
///  * the block proposer is drawn by voting power (stake), not in plain rotation: a validator with 1% of the
///    power proposes about 1% of the blocks (and earns about 1% of the proposer share), and an offline small
///    validator is rarely asked to propose, so it barely slows the chain (crates/consensus-bft/src/context.rs);
///  * downtime is judged every FAIR_LIVENESS_WINDOW blocks instead of the genesis window, so a validator that
///    stopped signing leaves the active set within hours, not days (crates/consensus/src/chain.rs).
/// Every node (validators, sentries, phones) must run a binary with this value before the chain reaches it.
/// Devnet/test builds may set UNICRIUM_FAIR_FORK_HEIGHT_DEVNET at compile time; release builds must not.
pub const FAIR_FORK_HEIGHT: u64 = match option_env!("UNICRIUM_FAIR_FORK_HEIGHT_DEVNET") {
    Some(s) => parse_height(s),
    None => 1_100_000, // public network activation (scheduled 2026-12-09 at head 1_089_518, ~29 h at 9.9 s/block)
};
/// FAIR-1 downtime rule: judged every 1,000 blocks; needs at least 500 blocks in the set; jailed when it
/// signed fewer than 10% of them (low on purpose: a slow but live validator is not always in the certificate).
pub const FAIR_LIVENESS_WINDOW: u64 = 1_000;
pub const FAIR_MIN_ELIGIBLE_BLOCKS: u64 = 500;
pub const FAIR_MIN_SIGNED_PCT: u64 = 10;

/// Hard fork "FUND-1": the ecosystem fund (0x…fc) and the service pool (0x…fd) have no key and no
/// spending code, so their UNM could never be used. At this block their whole balance (including the
/// block's own emission) is paid out in equal thirds to the three founder wallets (decided
/// 2026-12-11). Emission keeps flowing into the pools afterwards.
/// Devnet/test builds may set UNICRIUM_FUND_FORK_HEIGHT_DEVNET at compile time; release builds must not.
pub const FUND_FORK_HEIGHT: u64 = match option_env!("UNICRIUM_FUND_FORK_HEIGHT_DEVNET") {
    Some(s) => parse_height(s),
    None => 1_117_000, // public network (rescheduled 2026-12-12 at head 1_114_200, ~7.5 h at 9.6 s/block; 1_112_000 passed unused)
};
/// FUND-1 recipients: treasury, 0x5cC6…, 0xd332…. The first also gets the wei left over by the division.
pub const FUND_RECIPIENTS: [Address; 3] = [
    alloy_primitives::address!("f1b7DC13ee8aa4239C90c2cFFc1c4d23268e5DBc"),
    alloy_primitives::address!("5cC653964450eC237a585b066bbbd9e7C78d1442"),
    alloy_primitives::address!("d33210f5AA2E93C9842cc02Ad5A37F29dC5C12ED"),
];

const fn parse_height(s: &str) -> u64 {
    let b = s.as_bytes();
    assert!(!b.is_empty(), "UNICRIUM_PQ_FORK_HEIGHT_DEVNET is empty");
    let mut i = 0;
    let mut v: u64 = 0;
    while i < b.len() {
        assert!(b[i] >= b'0' && b[i] <= b'9', "UNICRIUM_PQ_FORK_HEIGHT_DEVNET must be a number");
        v = v * 10 + (b[i] - b'0') as u64;
        i += 1;
    }
    v
}

/// Block gas limit (matches Ethereum default ceiling).
pub const BLOCK_GAS_LIMIT: u64 = 30_000_000;

/// Genesis base fee per gas (wei) for the EIP-1559 fee market.
pub const INITIAL_BASE_FEE: u128 = 1_000_000_000; // 1 gwei

// ---- Emission --------------------------------------------------------------
//
// Emission is time-based, not per block: 10M UNM per year at first, halving
// every 4 years, approaching (never exceeding) 80M. A block mints exactly the
// schedule's increase between its parent's timestamp and its own, so block
// frequency (idle gaps, bursts) doesn't change how much is created, and the
// cap holds by construction.

/// One emission year: 365.25 days.
pub const EMISSION_YEAR_SECS: u64 = 31_557_600;

/// One emission era (between halvings): 4 years.
pub const EMISSION_ERA_SECS: u64 = 4 * EMISSION_YEAR_SECS;

/// Yearly emission during the first era.
pub const INITIAL_YEARLY_EMISSION_UNM: u128 = 10_000_000;

/// Shares of each block's emission, in percent.
pub const VALIDATOR_SHARE_PCT: u64 = 70;
pub const SERVICE_POOL_SHARE_PCT: u64 = 20;
// The ecosystem fund gets the remainder (10%), so rounding never loses wei.

/// Returns the maximum supply expressed in wei.
pub fn max_supply_wei() -> U256 {
    U256::from(MAX_SUPPLY_UNM) * U256::from(WEI_PER_UNM)
}

/// Total emitted between genesis and `elapsed` seconds after it, in wei.
pub fn cumulative_emission_wei(elapsed: u64) -> U256 {
    let era_total_first =
        U256::from(INITIAL_YEARLY_EMISSION_UNM * 4) * U256::from(WEI_PER_UNM);
    let full_eras = elapsed / EMISSION_ERA_SECS;
    let mut total = U256::ZERO;
    for k in 0..full_eras.min(64) {
        total += era_total_first >> (k as usize);
    }
    if full_eras < 64 {
        let rem = elapsed % EMISSION_ERA_SECS;
        let era_total = era_total_first >> (full_eras as usize);
        total += era_total * U256::from(rem) / U256::from(EMISSION_ERA_SECS);
    }
    total
}

/// Emission minted by a block with `timestamp` on a parent with `parent_ts`.
pub fn emission_between_wei(parent_ts: u64, timestamp: u64) -> U256 {
    let g = genesis_timestamp();
    let a = cumulative_emission_wei(parent_ts.saturating_sub(g));
    let b = cumulative_emission_wei(timestamp.saturating_sub(g));
    b.saturating_sub(a)
}

/// Split an emission amount into (validator, service pool, ecosystem fund).
pub fn split_emission(total: U256) -> (U256, U256, U256) {
    let validator = total * U256::from(VALIDATOR_SHARE_PCT) / U256::from(100);
    let service = total * U256::from(SERVICE_POOL_SHARE_PCT) / U256::from(100);
    let ecosystem = total - validator - service;
    (validator, service, ecosystem)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unm(n: u128) -> U256 {
        U256::from(n) * U256::from(WEI_PER_UNM)
    }

    #[test]
    fn chain_id_is_unicrium() {
        assert_eq!(CHAIN_ID, 592013);
    }

    #[test]
    fn first_year_emits_ten_million() {
        assert_eq!(cumulative_emission_wei(EMISSION_YEAR_SECS), unm(10_000_000));
        assert_eq!(cumulative_emission_wei(EMISSION_ERA_SECS), unm(40_000_000));
    }

    #[test]
    fn halves_every_era() {
        let e1 = cumulative_emission_wei(EMISSION_ERA_SECS);
        let e2 = cumulative_emission_wei(2 * EMISSION_ERA_SECS) - e1;
        assert_eq!(e2, e1 / U256::from(2));
    }

    #[test]
    fn never_exceeds_eighty_million() {
        let forever = cumulative_emission_wei(u64::MAX);
        assert!(forever <= unm(80_000_000));
        assert!(forever > unm(79_999_999));
        assert!(unm(GENESIS_SUPPLY_UNM) + forever <= max_supply_wei());
    }

    #[test]
    fn emission_is_independent_of_block_frequency() {
        // One block after an hour mints the same as 720 blocks 5s apart.
        let one = emission_between_wei(0, 3600);
        let many = (0..720u64).fold(U256::ZERO, |acc, i| {
            acc + emission_between_wei(i * 5, (i + 1) * 5)
        });
        // Integer division per step may lose a few wei, never gain.
        assert!(many <= one && one - many < U256::from(1000));
    }

    #[test]
    fn split_is_exact() {
        let total = unm(1) + U256::from(7);
        let (v, s, e) = split_emission(total);
        assert_eq!(v + s + e, total);
        assert_eq!(v, total * U256::from(70) / U256::from(100));
    }
}

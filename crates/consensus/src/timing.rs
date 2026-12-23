//! Adaptive block timing.
//!
//! Policy:
//! - Empty mempool  -> long idle interval (chain stays alive, no frequent
//!   reward-bearing empty blocks).
//! - Pending work   -> sub-second, scaling with demand: the more gas is
//!   waiting in the mempool, the closer to the fast floor we get.
//!
//! Demand is measured as pending mempool gas relative to one block's gas
//! limit, linearly mapping an empty-but-nonzero mempool to [`SLOW_FLOOR_MS`]
//! and a full-block's worth of pending gas (or more) to [`FAST_FLOOR_MS`].

use unicrium_types::BLOCK_GAS_LIMIT;

/// Fastest interval (ms) under heavy load. Sub-second, but high enough to let
/// block gossip + signature verification + state commit complete across a
/// multi-node network without forking.
pub const FAST_FLOOR_MS: u64 = 250;

/// Slowest interval (ms) while the mempool still has at least some work.
pub const SLOW_FLOOR_MS: u64 = 1000;

/// Idle interval (ms) when the mempool is completely empty: 15 minutes.
pub const IDLE_INTERVAL_MS: u64 = 15 * 60 * 1000;

/// Compute the delay (in milliseconds) before producing the next block.
///
/// `pending_gas` is the sum of gas limits of all transactions currently ready
/// in the mempool.
pub fn next_block_interval_ms(pending_gas: u64) -> u64 {
    if pending_gas == 0 {
        return IDLE_INTERVAL_MS;
    }
    // Fraction of a full block's gas that is waiting (capped at 1.0).
    let fullness = (pending_gas as f64 / BLOCK_GAS_LIMIT as f64).min(1.0);
    // Linear: fullness 0 -> SLOW_FLOOR, fullness 1 -> FAST_FLOOR.
    let span = (SLOW_FLOOR_MS - FAST_FLOOR_MS) as f64;
    let interval = SLOW_FLOOR_MS as f64 - fullness * span;
    (interval.round() as u64).clamp(FAST_FLOOR_MS, SLOW_FLOOR_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_idle() {
        assert_eq!(next_block_interval_ms(0), IDLE_INTERVAL_MS);
    }

    #[test]
    fn light_load_near_slow_floor() {
        // A tiny amount of pending gas -> close to SLOW_FLOOR.
        let i = next_block_interval_ms(21_000);
        assert!(i > FAST_FLOOR_MS && i <= SLOW_FLOOR_MS);
    }

    #[test]
    fn heavy_load_hits_fast_floor() {
        assert_eq!(next_block_interval_ms(BLOCK_GAS_LIMIT), FAST_FLOOR_MS);
        assert_eq!(next_block_interval_ms(BLOCK_GAS_LIMIT * 3), FAST_FLOOR_MS);
    }

    #[test]
    fn always_subsecond_under_load() {
        assert!(next_block_interval_ms(BLOCK_GAS_LIMIT) < 1000);
    }
}

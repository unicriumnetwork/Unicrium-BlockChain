//! Round (proposer slot) rules shared by the block producer and the importer.
//!
//! After a parent block at time `T`, wall-clock time is cut into fixed windows
//! of [`ROUND_TIMEOUT_SECS`]: round `r` is the window
//! `[T + r*ROUND_TIMEOUT_SECS, T + (r+1)*ROUND_TIMEOUT_SECS)`.
//!
//! A block's round is *derived* from its timestamp, never chosen freely:
//! `round == (block.timestamp - parent.timestamp) / ROUND_TIMEOUT_SECS`.
//! So at any moment exactly one validator — the proposer of the current
//! window — may produce. The old rule ("lowest round <= elapsed/timeout where
//! I am the proposer") opened ~100 rounds at once after a 10-minute idle gap,
//! letting several validators produce the same height simultaneously, which
//! forked the network.

/// Length of one proposer window, in seconds.
pub const ROUND_TIMEOUT_SECS: u64 = 6;

/// A producer does not start a block in the last `ROUND_PROPOSE_GUARD_SECS`
/// of its window, so the block has at least this long to reach peers before
/// the next window's proposer becomes eligible.
pub const ROUND_PROPOSE_GUARD_SECS: u64 = 2;

/// Maximum amount a block timestamp may be ahead of the importer's clock.
/// Prevents a proposer from writing a future timestamp to unlock a later
/// round (and so skip other validators, getting them jailed).
pub const MAX_FUTURE_DRIFT_SECS: u64 = 15;

/// The round a block with `timestamp` built on a parent with `parent_ts`
/// belongs to. `None` if the timestamp goes backwards.
pub fn round_at(parent_ts: u64, timestamp: u64) -> Option<u64> {
    timestamp
        .checked_sub(parent_ts)
        .map(|elapsed| elapsed / ROUND_TIMEOUT_SECS)
}

/// The round a producer may propose in at `now`, or `None` if `now` is inside
/// the guard band at the end of a window (or before the parent's timestamp).
pub fn proposable_round(parent_ts: u64, now: u64) -> Option<u64> {
    let elapsed = now.checked_sub(parent_ts)?;
    let offset = elapsed % ROUND_TIMEOUT_SECS;
    if offset < ROUND_TIMEOUT_SECS - ROUND_PROPOSE_GUARD_SECS {
        Some(elapsed / ROUND_TIMEOUT_SECS)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_is_derived_from_timestamp() {
        assert_eq!(round_at(100, 100), Some(0));
        assert_eq!(round_at(100, 105), Some(0));
        assert_eq!(round_at(100, 106), Some(1));
        assert_eq!(round_at(100, 100 + 600), Some(100));
        assert_eq!(round_at(100, 99), None);
    }

    #[test]
    fn guard_band_blocks_end_of_window() {
        // offsets 0..=3 of a 6s window are proposable, 4 and 5 are not.
        assert_eq!(proposable_round(100, 100), Some(0));
        assert_eq!(proposable_round(100, 103), Some(0));
        assert_eq!(proposable_round(100, 104), None);
        assert_eq!(proposable_round(100, 105), None);
        assert_eq!(proposable_round(100, 106), Some(1));
        assert_eq!(proposable_round(100, 99), None);
    }

    #[test]
    fn exactly_one_round_open_after_long_idle() {
        // 10 minutes after the parent only round 100 is open — not 0..=100.
        assert_eq!(proposable_round(1_000, 1_600), Some(100));
        assert_eq!(round_at(1_000, 1_600), Some(100));
    }
}

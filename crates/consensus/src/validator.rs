//! Proof-of-Stake validator set and proposer selection.

use std::collections::BTreeMap;

use alloy_primitives::{Address, B256, U256};
use serde::{Deserialize, Serialize};

/// A validator's registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validator {
    pub address: Address,
    /// Staked amount in wei; weights proposer selection.
    pub stake: U256,
}

/// The active validator set.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ValidatorSet {
    /// Sorted by address for deterministic iteration.
    validators: BTreeMap<Address, U256>,
}

impl ValidatorSet {
    pub fn new() -> Self {
        ValidatorSet {
            validators: BTreeMap::new(),
        }
    }

    pub fn from_validators(list: impl IntoIterator<Item = Validator>) -> Self {
        let mut set = ValidatorSet::new();
        for v in list {
            set.validators.insert(v.address, v.stake);
        }
        set
    }

    pub fn add(&mut self, address: Address, stake: U256) {
        self.validators.insert(address, stake);
    }

    pub fn remove(&mut self, address: &Address) {
        self.validators.remove(address);
    }

    pub fn is_validator(&self, address: &Address) -> bool {
        self.validators.contains_key(address)
    }

    pub fn len(&self) -> usize {
        self.validators.len()
    }

    pub fn is_empty(&self) -> bool {
        self.validators.is_empty()
    }

    pub fn total_stake(&self) -> U256 {
        self.validators
            .values()
            .fold(U256::ZERO, |acc, s| acc + *s)
    }

    pub fn validators(&self) -> impl Iterator<Item = (&Address, &U256)> {
        self.validators.iter()
    }

    /// Deterministically select the proposer for a given block height.
    ///
    /// Uses stake-weighted selection seeded by the parent hash and height, so
    /// every honest node computes the same proposer without coordination.
    pub fn proposer_for(&self, height: u64, parent_hash: &B256, round: u64) -> Option<Address> {
        if self.validators.is_empty() {
            return None;
        }
        let total = self.total_stake();
        if total.is_zero() {
            // No stake — fall back to round-robin by index, advanced by round.
            let idx = ((height as usize) + (round as usize)) % self.validators.len();
            return self.validators.keys().nth(idx).copied();
        }

        // Seed: keccak(parent_hash || height || round) mod total_stake.
        // Including `round` rotates the proposer when the primary fails to
        // produce within the timeout, giving liveness without a full BFT round.
        let mut seed_input = Vec::with_capacity(48);
        seed_input.extend_from_slice(parent_hash.as_slice());
        seed_input.extend_from_slice(&height.to_be_bytes());
        seed_input.extend_from_slice(&round.to_be_bytes());
        let seed = alloy_primitives::keccak256(&seed_input);
        let target = U256::from_be_bytes(seed.0) % total;

        tracing::debug!(
            "proposer_for h={height} r={round} parent={} total_stake={total} target={target} set={:?}",
            parent_hash,
            self.validators.iter().map(|(a,s)| (a.to_string(), s.to_string())).collect::<Vec<_>>()
        );

        // Walk validators accumulating stake until we pass the target.
        let mut cumulative = U256::ZERO;
        for (addr, stake) in self.validators.iter() {
            cumulative += *stake;
            if target < cumulative {
                tracing::debug!("proposer_for -> selected {addr}");
                return Some(*addr);
            }
        }
        // Rounding fallback.
        self.validators.keys().next_back().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set() -> ValidatorSet {
        ValidatorSet::from_validators(vec![
            Validator {
                address: Address::repeat_byte(1),
                stake: U256::from(100u64),
            },
            Validator {
                address: Address::repeat_byte(2),
                stake: U256::from(200u64),
            },
            Validator {
                address: Address::repeat_byte(3),
                stake: U256::from(700u64),
            },
        ])
    }

    #[test]
    fn proposer_is_deterministic() {
        let s = set();
        let parent = B256::repeat_byte(0xaa);
        let p1 = s.proposer_for(10, &parent, 0);
        let p2 = s.proposer_for(10, &parent, 0);
        assert_eq!(p1, p2);
        assert!(p1.is_some());
        assert!(s.is_validator(&p1.unwrap()));
    }

    #[test]
    fn total_stake_sums() {
        assert_eq!(set().total_stake(), U256::from(1000u64));
    }

    #[test]
    fn empty_set_has_no_proposer() {
        let s = ValidatorSet::new();
        assert!(s.proposer_for(1, &B256::ZERO, 0).is_none());
    }
}

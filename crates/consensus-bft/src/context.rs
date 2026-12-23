// Derived from Malachite (https://github.com/circlefin/malachite, commit 8ee5d998), Copyright Circle Internet Group, Inc.,
// licensed under Apache-2.0 (third_party/malachite/LICENSE). Modified by Unicrium (2025-2026).

use bytes::Bytes;

use malachitebft_core_types::LinearTimeouts;
use malachitebft_core_types::{Context, NilOrVal, Round, ValidatorSet as _};

use crate::address::*;
use crate::height::*;
use crate::proposal::*;
use crate::proposal_part::*;
use crate::signing::*;
use crate::validator_set::*;
use crate::value::*;
use crate::vote::*;

/// Malachite context for Unicrium: Ed25519 consensus keys, a value is a full
/// Unicrium block, its id is the block hash.
#[derive(Clone, Debug, Default)]
pub struct UnicriumContext;

impl UnicriumContext {
    pub fn new() -> Self {
        Self
    }

    /// The proposer of `round` at `height`. Deterministic on every node.
    ///
    /// Below [`unicrium_types::FAIR_FORK_HEIGHT`]: plain rotation over the validator set (ordered by power
    /// desc, address asc), offset by height and round, so every validator proposes equally often whatever
    /// its stake.
    ///
    /// From FAIR-1 on: drawn by voting power. Round 0 is a weighted draw seeded by the height; each later
    /// round draws again among the validators not yet drawn at this height (refilling once all have been
    /// drawn), so a round never goes back to a proposer that just failed while others remain.
    pub fn select_proposer<'a>(
        &self,
        validator_set: &'a ValidatorSet,
        height: Height,
        round: Round,
    ) -> &'a Validator {
        assert!(validator_set.count() > 0);
        assert!(round != Round::Nil && round.as_i64() >= 0);

        let h = height.as_u64();
        let r = round.as_i64() as u64;
        if h < unicrium_types::FAIR_FORK_HEIGHT {
            let proposer_index = (h as usize).saturating_sub(1).wrapping_add(r as usize) % validator_set.count();
            return validator_set.get_by_index(proposer_index).expect("proposer_index is valid");
        }
        weighted_proposer(validator_set, h, r)
    }
}

/// FAIR-1 proposer: weighted draws without replacement, one per round up to `round`.
fn weighted_proposer(validator_set: &ValidatorSet, height: u64, round: u64) -> &Validator {
    use sha2::{Digest, Sha256};
    let all = &validator_set.validators;
    // validators with zero power are never drawn; if every power is zero, fall back to rotation
    let mut left: Vec<usize> = (0..all.len()).filter(|&i| all[i].voting_power > 0).collect();
    if left.is_empty() {
        return &all[(height as usize).saturating_sub(1).wrapping_add(round as usize) % all.len()];
    }
    // Every cycle of `left.len()` draws starts again from the full set, so whole cycles before `round` can be
    // skipped: the result is the same, and a peer's message naming a huge round costs no more than a small one.
    let cycle = left.len() as u64;
    let mut draw = (round / cycle) * cycle;
    loop {
        if left.is_empty() {
            left = (0..all.len()).filter(|&i| all[i].voting_power > 0).collect();
        }
        let total: u128 = left.iter().map(|&i| all[i].voting_power as u128).sum();
        let digest = Sha256::new()
            .chain_update(b"unicrium/fair-1/proposer")
            .chain_update(height.to_be_bytes())
            .chain_update(draw.to_be_bytes())
            .finalize();
        let mut point = u128::from_be_bytes(digest[..16].try_into().expect("16 bytes")) % total;
        let mut pick = 0;
        for (k, &i) in left.iter().enumerate() {
            let p = all[i].voting_power as u128;
            if point < p {
                pick = k;
                break;
            }
            point -= p;
        }
        if draw == round {
            return &all[left[pick]];
        }
        left.remove(pick);
        draw += 1;
    }
}

impl Context for UnicriumContext {
    type Address = Address;
    type ProposalPart = ProposalPart;
    type Height = Height;
    type Proposal = Proposal;
    type ValidatorSet = ValidatorSet;
    type Validator = Validator;
    type Timeouts = LinearTimeouts;
    type Value = Value;
    type Vote = Vote;
    type Extension = Bytes;
    type SigningScheme = Ed25519;

    fn select_proposer<'a>(
        &self,
        validator_set: &'a Self::ValidatorSet,
        height: Self::Height,
        round: Round,
    ) -> &'a Self::Validator {
        UnicriumContext::select_proposer(self, validator_set, height, round)
    }

    fn new_proposal(
        &self,
        height: Height,
        round: Round,
        value: Value,
        pol_round: Round,
        address: Address,
    ) -> Proposal {
        Proposal::new(height, round, value, pol_round, address)
    }

    fn new_prevote(
        &self,
        height: Height,
        round: Round,
        value_id: NilOrVal<ValueId>,
        address: Address,
    ) -> Vote {
        Vote::new_prevote(height, round, value_id, address)
    }

    fn new_precommit(
        &self,
        height: Height,
        round: Round,
        value_id: NilOrVal<ValueId>,
        address: Address,
    ) -> Vote {
        Vote::new_precommit(height, round, value_id, address)
    }
}

#[cfg(test)]
mod fair_tests {
    use super::*;
    use crate::{PrivateKey, Validator};

    /// Validators with the given powers, in the canonical order (power desc, address asc).
    fn vset(powers: &[u64]) -> ValidatorSet {
        let mut v: Vec<Validator> = powers
            .iter()
            .enumerate()
            .map(|(i, &p)| Validator::new(PrivateKey::from([i as u8 + 1; 32]).public_key(), p))
            .collect();
        v.sort_by(|a, b| b.voting_power.cmp(&a.voting_power).then_with(|| a.address.cmp(&b.address)));
        ValidatorSet::new(v)
    }

    #[test]
    fn deterministic() {
        let vs = vset(&[201_100, 201_100, 201_100, 201_100, 20_001, 1_000]);
        for h in [1u64, 2, 1_095_000, 9_999_999] {
            for r in 0..8 {
                assert_eq!(weighted_proposer(&vs, h, r).address, weighted_proposer(&vs, h, r).address);
            }
        }
    }

    /// The rule as first written: one draw per round from round 0. Skipping whole cycles must not change it.
    fn slow_proposer(vs: &ValidatorSet, height: u64, round: u64) -> Address {
        use sha2::{Digest, Sha256};
        let all = &vs.validators;
        let mut left: Vec<usize> = Vec::new();
        for draw in 0.. {
            if left.is_empty() {
                left = (0..all.len()).filter(|&i| all[i].voting_power > 0).collect();
            }
            let total: u128 = left.iter().map(|&i| all[i].voting_power as u128).sum();
            let d = Sha256::new()
                .chain_update(b"unicrium/fair-1/proposer")
                .chain_update(height.to_be_bytes())
                .chain_update((draw as u64).to_be_bytes())
                .finalize();
            let mut point = u128::from_be_bytes(d[..16].try_into().unwrap()) % total;
            let k = left
                .iter()
                .position(|&i| {
                    let p = all[i].voting_power as u128;
                    if point < p { true } else { point -= p; false }
                })
                .unwrap();
            if draw as u64 == round {
                return all[left[k]].address;
            }
            left.remove(k);
        }
        unreachable!()
    }

    #[test]
    fn skipping_cycles_changes_nothing() {
        for powers in [&[201_100u64, 201_100, 200_898, 201_100, 1_000][..], &[7], &[5, 0, 3], &[9, 8, 7, 6, 5, 4, 3, 2, 1]] {
            let vs = vset(powers);
            for h in 1_100_000..1_100_060u64 {
                for r in 0..40 {
                    assert_eq!(weighted_proposer(&vs, h, r).address, slow_proposer(&vs, h, r), "h {h} r {r}");
                }
            }
        }
    }

    #[test]
    fn a_huge_round_is_cheap() {
        let vs = vset(&[201_100, 201_100, 201_100, 1_000]);
        let t = std::time::Instant::now();
        for i in 0..1_000u64 {
            weighted_proposer(&vs, 1_200_000 + i, u32::MAX as u64 - i);
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn round_zero_follows_voting_power() {
        // mainnet-like: four servers, a 2.4% phone, a 0.12% phone
        let powers = [201_100u64, 201_100, 201_100, 201_100, 20_001, 1_000];
        let vs = vset(&powers);
        let total: u64 = powers.iter().sum();
        let n = 200_000u64;
        let mut count = std::collections::HashMap::new();
        for h in 1..=n {
            *count.entry(weighted_proposer(&vs, h, 0).address).or_insert(0u64) += 1;
        }
        for v in vs.iter() {
            let want = v.voting_power as f64 / total as f64;
            let got = *count.get(&v.address).unwrap_or(&0) as f64 / n as f64;
            assert!((got - want).abs() < 0.004 + want * 0.05, "power {} share {got:.4} want {want:.4}", v.voting_power);
        }
    }

    #[test]
    fn later_rounds_pick_someone_new_until_all_tried() {
        let vs = vset(&[500, 300, 150, 40, 10]);
        for h in 1..2_000u64 {
            let firsts: Vec<_> = (0..5).map(|r| weighted_proposer(&vs, h, r).address).collect();
            let mut uniq = firsts.clone();
            uniq.sort();
            uniq.dedup();
            assert_eq!(uniq.len(), 5, "height {h}: rounds 0..5 must try every validator once");
            // after everyone was tried, the draws start over (still valid validators)
            assert!(vs.get_by_address(&weighted_proposer(&vs, h, 7).address).is_some());
        }
    }

    #[test]
    fn zero_power_is_never_drawn() {
        let vs = vset(&[100, 0, 50]);
        let zero = vs.iter().find(|v| v.voting_power == 0).unwrap().address;
        for h in 1..5_000u64 {
            for r in 0..4 {
                assert_ne!(weighted_proposer(&vs, h, r).address, zero);
            }
        }
    }

    #[test]
    fn rotation_unchanged_before_the_fork() {
        let vs = vset(&[10, 10, 10, 10]);
        let ctx = UnicriumContext::new();
        if unicrium_types::FAIR_FORK_HEIGHT == u64::MAX {
            for h in 1..50u64 {
                for r in 0..3u32 {
                    let want = ((h as usize - 1) + r as usize) % 4;
                    let got = ctx.select_proposer(&vs, Height::new(h), Round::new(r));
                    assert_eq!(got.address, vs.get_by_index(want).unwrap().address);
                }
            }
        }
    }
}

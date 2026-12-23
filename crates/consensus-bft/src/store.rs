//! Persistent store for the consensus app's undecided proposals.
//!
//! Lives in the node's RocksDB (`bft` column family) next to the chain, so
//! after a crash a proposer re-sends the exact value it already proposed for a
//! height/round (re-building a different one would be equivocation). Decided
//! blocks are not kept here: they are the chain's canonical blocks, and their
//! commit certificates are written with them (see `Chain::bft_commit_block`).

use bytes::Bytes;
use malachitebft_app_channel::app::types::codec::Codec;
use malachitebft_app_channel::app::types::core::Round;
use malachitebft_app_channel::app::types::ProposedValue;
use unicrium_storage::{cf, Database};

use crate::codec::proto::ProtobufCodec;
use crate::streaming::ProposalParts;
use crate::{Height, UnicriumContext, ValueId};

const UNDECIDED: u8 = b'u';
const PARTS: u8 = b'p';

pub struct ProposalStore {
    db: Database,
}

fn round_u32(round: Round) -> u32 {
    round.as_u32().unwrap_or(u32::MAX)
}

impl ProposalStore {
    /// `db` must be a direct (non-staged) handle.
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    fn undecided_key(height: Height, round: Round, id: &ValueId) -> Vec<u8> {
        let mut k = Vec::with_capacity(1 + 8 + 4 + 32);
        k.push(UNDECIDED);
        k.extend_from_slice(&height.as_u64().to_be_bytes());
        k.extend_from_slice(&round_u32(round).to_be_bytes());
        k.extend_from_slice(id.as_bytes());
        k
    }

    fn parts_key(height: Height, id: &ValueId) -> Vec<u8> {
        let mut k = Vec::with_capacity(1 + 8 + 32);
        k.push(PARTS);
        k.extend_from_slice(&height.as_u64().to_be_bytes());
        k.extend_from_slice(id.as_bytes());
        k
    }

    /// Keep a proposal. One judged invalid never replaces a valid one with the same id.
    pub fn store_undecided(&self, value: &ProposedValue<UnicriumContext>) -> eyre::Result<()> {
        let bytes = ProtobufCodec.encode(value)?;
        let key = Self::undecided_key(value.height, value.round, &value.value.id());
        if value.validity.is_invalid() {
            let old: Option<ProposedValue<UnicriumContext>> =
                self.db.get(cf::BFT, &key)?.and_then(|b| ProtobufCodec.decode(Bytes::from(b)).ok());
            if old.is_some_and(|o| o.validity.is_valid()) {
                return Ok(());
            }
        }
        self.db.put(cf::BFT, &key, &bytes)?;
        Ok(())
    }

    fn decode_all(rows: Vec<(Box<[u8]>, Box<[u8]>)>) -> Vec<ProposedValue<UnicriumContext>> {
        rows.into_iter()
            .filter_map(|(_, v)| ProtobufCodec.decode(Bytes::from(v.into_vec())).ok())
            .collect()
    }

    /// Undecided proposals for a height and round.
    pub fn undecided(&self, height: Height, round: Round) -> eyre::Result<Vec<ProposedValue<UnicriumContext>>> {
        let mut prefix = vec![UNDECIDED];
        prefix.extend_from_slice(&height.as_u64().to_be_bytes());
        prefix.extend_from_slice(&round_u32(round).to_be_bytes());
        Ok(Self::decode_all(self.db.iter_prefix(cf::BFT, &prefix)?))
    }

    /// The first undecided proposal at `height` with value id `id`, any round; a valid one if there is any.
    pub fn undecided_by_id(&self, height: Height, id: &ValueId) -> eyre::Result<Option<ProposedValue<UnicriumContext>>> {
        let mut prefix = vec![UNDECIDED];
        prefix.extend_from_slice(&height.as_u64().to_be_bytes());
        let mut found: Vec<_> = Self::decode_all(self.db.iter_prefix(cf::BFT, &prefix)?)
            .into_iter()
            .filter(|p| &p.value.id() == id)
            .collect();
        let i = found.iter().position(|p| p.validity.is_valid()).unwrap_or(0);
        Ok((!found.is_empty()).then(|| found.swap_remove(i)))
    }

    pub fn store_parts(&self, height: Height, id: &ValueId, parts: &ProposalParts) -> eyre::Result<()> {
        self.db
            .put(cf::BFT, &Self::parts_key(height, id), &serde_json::to_vec(parts)?)?;
        Ok(())
    }

    pub fn parts(&self, height: Height, id: &ValueId) -> eyre::Result<Option<ProposalParts>> {
        Ok(match self.db.get(cf::BFT, &Self::parts_key(height, id))? {
            Some(b) => Some(serde_json::from_slice(&b)?),
            None => None,
        })
    }

    /// Drop undecided proposals and parts for heights below `height`.
    pub fn prune_below(&self, height: Height) -> eyre::Result<()> {
        for tag in [UNDECIDED, PARTS] {
            for (k, _) in self.db.iter_prefix(cf::BFT, &[tag])? {
                if k.len() < 9 {
                    continue;
                }
                let h = u64::from_be_bytes(k[1..9].try_into().expect("8 bytes"));
                if h >= height.as_u64() {
                    break; // keys are ordered by height
                }
                self.db.delete(cf::BFT, &k)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use malachitebft_app_channel::app::types::core::Validity;
    use crate::{Address, Value};

    fn proposal(h: u64, r: u32, id: u8) -> ProposedValue<UnicriumContext> {
        ProposedValue {
            height: Height::new(h),
            round: Round::new(r),
            valid_round: Round::Nil,
            proposer: Address::new([9; 20]),
            value: Value::new(ValueId::new([id; 32]), Bytes::from_static(b"blk")),
            validity: Validity::Valid,
        }
    }

    #[test]
    fn an_invalid_copy_never_hides_a_valid_proposal() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProposalStore::new(Database::open(dir.path()).unwrap());
        let good = proposal(7, 1, 3);
        store.store_undecided(&good).unwrap();
        let mut bad = good.clone();
        bad.validity = Validity::Invalid;
        store.store_undecided(&bad).unwrap(); // same round
        let mut earlier = proposal(7, 0, 3);
        earlier.validity = Validity::Invalid;
        store.store_undecided(&earlier).unwrap(); // an earlier round sorts first
        let got = store.undecided_by_id(Height::new(7), &good.value.id()).unwrap().unwrap();
        assert!(got.validity.is_valid());
        assert_eq!(got.round, Round::new(1));
    }

    #[test]
    fn stores_finds_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProposalStore::new(Database::open(dir.path()).unwrap());
        store.store_undecided(&proposal(5, 0, 1)).unwrap();
        store.store_undecided(&proposal(5, 1, 2)).unwrap();
        store.store_undecided(&proposal(6, 0, 3)).unwrap();
        assert_eq!(store.undecided(Height::new(5), Round::new(0)).unwrap().len(), 1);
        let found = store.undecided_by_id(Height::new(5), &ValueId::new([2; 32])).unwrap().unwrap();
        assert_eq!(found.round, Round::new(1));
        store.prune_below(Height::new(6)).unwrap();
        assert!(store.undecided(Height::new(5), Round::new(1)).unwrap().is_empty());
        assert_eq!(store.undecided(Height::new(6), Round::new(0)).unwrap().len(), 1);
    }
}

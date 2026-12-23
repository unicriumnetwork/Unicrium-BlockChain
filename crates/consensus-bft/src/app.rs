// Derived from Malachite (https://github.com/circlefin/malachite, commit 8ee5d998), Copyright Circle Internet Group, Inc.,
// licensed under Apache-2.0 (third_party/malachite/LICENSE). Modified by Unicrium (2025-2026).

//! The consensus application: answers Malachite's requests by building,
//! validating and committing Unicrium blocks on the [`Chain`].

use std::time::{Duration, Instant};

use bytes::Bytes;
use eyre::eyre;
use prost::Message;
use sha3::Digest;
use tracing::{debug, error, info, warn};

use malachitebft_app_channel::app::engine::host::{HeightParams, Next};
use malachitebft_app_channel::app::streaming::{StreamContent, StreamId, StreamMessage};
use malachitebft_app_channel::app::types::codec::Codec;
use malachitebft_app_channel::app::types::core::utils::height::HeightRangeExt;
use malachitebft_app_channel::app::types::core::{CommitCertificate, Round, Validity};
use malachitebft_app_channel::app::types::sync::RawDecidedValue;
use malachitebft_app_channel::app::types::{LocallyProposedValue, PeerId, ProposedValue};
use malachitebft_app_channel::{AppMsg, Channels, NetworkMsg, Reply};

use unicrium_consensus::{Chain, GenesisConfig};

use crate::bft_data;
use crate::block_codec::{block_from_value, value_from_block, BlockCodec, CODEC};
use crate::codec::proto::{decode_commit_certificate, encode_commit_certificate, ProtobufCodec};
use crate::store::ProposalStore;
use crate::streaming::{PartStreamsMap, ProposalParts};
use crate::{
    Address, Ed25519Signer, Height, LinearTimeouts, ProposalData, ProposalFin, ProposalInit,
    ProposalPart, PublicKey, UnicriumContext, Validator, ValidatorSet, Value,
};

/// After this many failed commits of the same height the app gives up and
/// exits (the process supervisor restarts it) instead of looping forever.
const MAX_COMMIT_ATTEMPTS: u32 = 3;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// How long to hold the next height after a block stamped `block_ts`.
///
/// Counted from the block's timestamp, not from when this node committed it,
/// so every validator wakes at the same moment and a node that is replaying
/// old blocks (catching up) does not wait between them.
fn idle_wait(now_ts: u64, block_ts: u64, max_idle: Duration) -> Duration {
    max_idle.saturating_sub(Duration::from_secs(now_ts.saturating_sub(block_ts)))
}

/// A `Finalized` reply held back while the mempool is idle.
struct PendingStart {
    reply: Reply<Next<UnicriumContext>>,
    deadline: Instant,
}

pub struct State {
    pub ctx: UnicriumContext,
    pub chain: Chain,
    pub genesis: GenesisConfig,
    pub address: Address,
    signer: Ed25519Signer,
    store: ProposalStore,
    pub current_height: Height,
    pub current_round: Round,
    streams: PartStreamsMap,
    /// Fully streamed proposals for a later height, validated once we get there.
    future_parts: Vec<ProposalParts>,
    max_idle: Duration,
    /// Malachite target time: how long a height stays open for late precommits (BftConfig::finalize_wait_ms).
    finalize_wait: Option<Duration>,
    pending_start: Option<PendingStart>,
    commit_failures: u32,
    /// Double-sign evidence reported by the engine, waiting to be put in a
    /// block we propose (pruned once the offender is tombstoned).
    pending_evidence: Vec<unicrium_types::DoubleSignEvidence>,
}

impl State {
    pub fn new(
        chain: Chain,
        genesis: GenesisConfig,
        signer: Ed25519Signer,
        address: Address,
        max_idle: Duration,
        finalize_wait: Option<Duration>,
    ) -> Self {
        let store = ProposalStore::new(chain.blocks().database().clone());
        Self {
            ctx: UnicriumContext::new(),
            chain,
            genesis,
            address,
            signer,
            store,
            current_height: Height::new(1),
            current_round: Round::Nil,
            streams: PartStreamsMap::new(),
            future_parts: Vec::new(),
            max_idle,
            finalize_wait,
            pending_start: None,
            commit_failures: 0,
            pending_evidence: Vec::new(),
        }
    }

    // ---- validator set ------------------------------------------------------

    /// The validator set for `height`: the static genesis set below the BFT
    /// activation height, the staking snapshot (written when height-2 was
    /// committed, or seeded by genesis) from it on. Identical on every node.
    pub fn validator_set(&self, height: Height) -> eyre::Result<ValidatorSet> {
        let bft = self.genesis.bft.clone().unwrap_or_default();
        let validators: Vec<Validator> = if height.as_u64() < bft.activation_height {
            bft.validators
                .iter()
                .filter_map(|v| {
                    PublicKey::from_bytes(v.pubkey.0)
                        .ok()
                        .map(|pk| Validator::with_staker(pk, v.power, v.staker.0 .0))
                })
                .collect()
        } else {
            let entries = self
                .chain
                .validator_snapshot(height.as_u64())
                .map_err(|e| eyre!("validator snapshot {height}: {e}"))?
                .ok_or_else(|| eyre!("no validator snapshot for height {height}"))?;
            return vset_from_snapshot(&entries).ok_or_else(|| eyre!("empty validator set at height {height}"));
        };
        if validators.is_empty() {
            return Err(eyre!("empty validator set at height {height}"));
        }
        Ok(ordered_vset(validators))
    }

    fn height_params(&self, height: Height) -> eyre::Result<HeightParams<UnicriumContext>> {
        Ok(HeightParams::new(
            self.validator_set(height)?,
            LinearTimeouts::default(),
            self.finalize_wait,
        ))
    }

    /// EVM address credited as proposer when `proposer` proposes at `height`.
    /// Who built a synced block. A value locked in one round can be re-proposed unchanged by the next
    /// round's proposer, so the certificate's round (and the `proposer` sync reports for it) is not
    /// always the builder: the header's `nonce` is the round the block was built in, and the builder is
    /// that round's proposer. Live nodes credited exactly that validator (the one that streamed the
    /// parts), so this is the same rule, not a new one. The decided block is already authenticated by
    /// the commit certificate; this keeps the beneficiary check for synced blocks without rejecting
    /// re-proposed ones (e.g. block 710, built in round 1 by one validator, decided in round 2).
    fn synced_builder(&self, height: Height, cert_round: Round, proposer: &Address, block: &unicrium_types::Block) -> eyre::Result<Address> {
        let built = block.header.nonce;
        if cert_round.as_i64() < 0 || built > cert_round.as_i64() as u64 {
            return Err(eyre!("block built in round {built}, after its certificate round {cert_round}"));
        }
        if built == cert_round.as_i64() as u64 {
            return Ok(*proposer);
        }
        let vset = self.validator_set(height)?;
        Ok(self.ctx.select_proposer(&vset, height, Round::new(built as u32)).address)
    }

    fn beneficiary(&self, height: Height, proposer: &Address) -> eyre::Result<alloy_primitives::Address> {
        let vset = self.validator_set(height)?;
        let v = vset
            .get_by_address(proposer)
            .ok_or_else(|| eyre!("proposer {proposer} not in validator set at {height}"))?;
        Ok(alloy_primitives::Address::from(v.staker))
    }

    // ---- proposing ----------------------------------------------------------

    async fn propose(&mut self, height: Height, round: Round) -> eyre::Result<LocallyProposedValue<UnicriumContext>> {
        // Re-send the very same value if we already built one for this
        // height and round (e.g. after a restart): a different one would be
        // equivocation.
        if let Some(p) = self
            .store
            .undecided(height, round)?
            .into_iter()
            .find(|p| p.proposer == self.address)
        {
            return Ok(LocallyProposedValue::new(p.height, p.round, p.value));
        }
        let beneficiary = self.beneficiary(height, &self.address)?;
        let data = self.bft_data_for(height)?;
        let block = self
            .chain
            .bft_build_block(beneficiary, unix_now(), round.as_u32().unwrap_or(0) as u64, data)
            .map_err(|e| eyre!("building block: {e}"))?;
        if block.header.number != height.as_u64() {
            return Err(eyre!("chain head at {} while proposing {height}", block.header.number - 1));
        }
        let value = value_from_block(&block);
        let proposal = ProposedValue {
            height,
            round,
            valid_round: Round::Nil,
            proposer: self.address,
            value: value.clone(),
            validity: Validity::Valid,
        };
        self.store.store_undecided(&proposal)?;
        info!(%height, %round, txs = block.transactions.len(), id = %value.id(), "Proposing block");
        Ok(LocallyProposedValue::new(height, round, value))
    }

    // ---- consensus data in blocks (liveness + slashing) ---------------------

    /// The parent's commit certificate + signers and pending evidence for a
    /// block we propose at `height`.
    fn bft_data_for(&mut self, height: Height) -> eyre::Result<unicrium_types::BftData> {
        let h = height.as_u64();
        let (cert, vset) = if h > 1 {
            let cert = self.chain.commit_certificate(h - 1).map_err(|e| eyre!("{e}"))?;
            (cert, Some(self.validator_set(Height::new(h - 1))?))
        } else {
            (None, None)
        };
        let evidence = self.evidence_to_include(h);
        bft_data::build(h, cert.as_deref(), vset.as_ref(), evidence)
    }

    /// Pending evidence that is still actionable: offender not yet
    /// tombstoned, not too old, and still verifying.
    fn evidence_to_include(&mut self, height: u64) -> Vec<unicrium_types::DoubleSignEvidence> {
        let max_age = self.chain.staking_params().max_evidence_age;
        let tombstoned: std::collections::BTreeSet<[u8; 32]> = self
            .chain
            .state()
            .all_stakes()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, i)| i.tombstoned)
            .filter_map(|(_, i)| i.consensus_pubkey)
            .collect();
        self.pending_evidence.retain(|ev| {
            !tombstoned.contains(&ev.pubkey.0) && height.saturating_sub(ev.height) <= max_age
        });
        self.pending_evidence
            .iter()
            .filter(|ev| {
                let vset = self.validator_set(Height::new(ev.height)).ok();
                bft_data::verify_evidence(ev, vset.as_ref()).is_ok()
            })
            .cloned()
            .collect()
    }

    /// Verify a block's consensus data before accepting it: the parent's
    /// commit certificate (signatures, > 2/3 power, signer list) and every
    /// piece of double-sign evidence.
    fn verify_bft_data(&self, height: Height, block: &unicrium_types::Block) -> eyre::Result<()> {
        let data = block.bft.as_ref().ok_or_else(|| eyre!("block carries no BFT data"))?;
        let h = height.as_u64();
        if h > 1 {
            let parent = self
                .chain
                .blocks()
                .get_block_by_number(h - 1)
                .map_err(|e| eyre!("{e}"))?
                .ok_or_else(|| eyre!("parent {} not found", h - 1))?;
            let vset = self.validator_set(Height::new(h - 1))?;
            bft_data::verify_last_commit(data, h - 1, parent.hash(), Some(&vset))?;
        } else {
            bft_data::verify_last_commit(data, 0, alloy_primitives::B256::ZERO, None)?;
        }
        for ev in &data.evidence {
            let vset = self.validator_set(Height::new(ev.height)).ok();
            bft_data::verify_evidence(ev, vset.as_ref())?;
        }
        Ok(())
    }

    fn add_evidence(&mut self, records: Vec<unicrium_types::DoubleSignEvidence>) {
        for ev in records {
            let key = bft_data::evidence_key(&ev);
            if !self.pending_evidence.iter().any(|e| bft_data::evidence_key(e) == key) {
                warn!(height = ev.height, round = ev.round, "double-sign evidence recorded");
                self.pending_evidence.push(ev);
            }
        }
    }

    fn proposal_hash(height: Height, round: Round, data: &[Bytes]) -> Vec<u8> {
        let mut hasher = sha3::Keccak256::new();
        hasher.update(height.as_u64().to_be_bytes());
        hasher.update(round.as_i64().to_be_bytes());
        for d in data {
            hasher.update(d);
        }
        hasher.finalize().to_vec()
    }

    /// The signed parts of a locally proposed value: Init, one Data part with
    /// the whole encoded block, Fin with our signature over all of it.
    fn build_parts(&self, value: &LocallyProposedValue<UnicriumContext>, pol_round: Round) -> ProposalParts {
        let data = value.value.block.clone();
        let hash = Self::proposal_hash(value.height, value.round, std::slice::from_ref(&data));
        ProposalParts {
            height: value.height,
            round: value.round,
            proposer: self.address,
            parts: vec![
                ProposalPart::Init(ProposalInit::new(value.height, value.round, pol_round, self.address)),
                ProposalPart::Data(ProposalData::new(data)),
                ProposalPart::Fin(ProposalFin::new(self.signer.sign(&hash))),
            ],
        }
    }

    fn stream_messages(&self, parts: &ProposalParts) -> Vec<StreamMessage<ProposalPart>> {
        let mut id = Vec::with_capacity(12);
        id.extend_from_slice(&parts.height.as_u64().to_be_bytes());
        id.extend_from_slice(&parts.round.as_u32().unwrap_or(0).to_be_bytes());
        let stream_id = StreamId::new(id.into());
        let mut msgs: Vec<_> = parts
            .parts
            .iter()
            .enumerate()
            .map(|(i, p)| StreamMessage::new(stream_id.clone(), i as u64, StreamContent::Data(p.clone())))
            .collect();
        msgs.push(StreamMessage::new(stream_id, parts.parts.len() as u64, StreamContent::Fin));
        msgs
    }

    // ---- validating ---------------------------------------------------------

    /// Check proposer and signature of fully received parts.
    fn check_parts(&self, parts: &ProposalParts) -> eyre::Result<()> {
        let vset = self.validator_set(parts.height)?;
        let expected = self.ctx.select_proposer(&vset, parts.height, parts.round).address;
        if parts.proposer != expected {
            return Err(eyre!("wrong proposer {} (expected {expected})", parts.proposer));
        }
        let fin = parts.fin().ok_or_else(|| eyre!("missing Fin part"))?;
        let init = parts.init().ok_or_else(|| eyre!("missing Init part"))?;
        if init.height != parts.height || init.round != parts.round || init.proposer != parts.proposer {
            return Err(eyre!("Init part does not match the stream"));
        }
        // Honest proposers send exactly one Data part (build_parts). The signed hash does not
        // separate parts, so a peer could split the data into several parts with the same
        // signature; refuse anything but one Init, one Data and one Fin.
        let counts = parts.parts.iter().fold((0, 0, 0), |(i, d, f), p| {
            (i + p.as_init().is_some() as usize, d + p.as_data().is_some() as usize, f + p.as_fin().is_some() as usize)
        });
        if counts != (1, 1, 1) || parts.parts.len() != 3 {
            return Err(eyre!("proposal must have exactly one Init, one Data and one Fin part"));
        }
        let data: Vec<Bytes> = parts.parts.iter().filter_map(|p| p.as_data()).map(|d| d.data.clone()).collect();
        let hash = Self::proposal_hash(parts.height, parts.round, &data);
        let proposer = vset.get_by_address(&parts.proposer).expect("checked above");
        if !Ed25519Signer::verify(&hash, &fin.signature, &proposer.public_key) {
            return Err(eyre!("bad proposal signature"));
        }
        Ok(())
    }

    /// Assemble the value and validate its block against our chain head
    /// exactly like an import. Returns it with the resulting validity.
    fn validate_parts(&self, parts: &ProposalParts) -> eyre::Result<ProposedValue<UnicriumContext>> {
        let init = parts.init().ok_or_else(|| eyre!("missing Init part"))?;
        let data = parts
            .parts
            .iter()
            .find_map(|p| p.as_data())
            .map(|d| d.data.clone())
            .ok_or_else(|| eyre!("missing Data part"))?;
        let block = CODEC.decode(&data).ok_or_else(|| eyre!("undecodable block"))?;
        // Keep the proposer's exact bytes: the engine matches this value
        // against the one in the signed proposal.
        let value = Value::new(crate::ValueId::new(block.hash().0), data);
        // A second copy with the same header (so the same id) but another body must not reach the store,
        // where it would take the place of the good one.
        if block_from_value(&value).is_none() {
            return Err(eyre!("the block's body does not match its header"));
        }
        let beneficiary = self.beneficiary(parts.height, &parts.proposer)?;
        let checked = self
            .verify_bft_data(parts.height, &block)
            .and_then(|()| {
                self.chain
                    .bft_verify_block(&block, beneficiary, Some(unix_now()))
                    .map_err(|e| eyre!("{e}"))
            });
        let validity = match checked {
            Ok(()) if block.header.number == parts.height.as_u64() => Validity::Valid,
            Ok(()) => Validity::Invalid,
            Err(e) => {
                warn!(height = %parts.height, round = %parts.round, "Invalid proposed block: {e}");
                Validity::Invalid
            }
        };
        Ok(ProposedValue {
            height: parts.height,
            round: parts.round,
            valid_round: init.pol_round,
            proposer: parts.proposer,
            value,
            validity,
        })
    }

    fn accept_parts(&mut self, parts: ProposalParts) -> eyre::Result<Option<ProposedValue<UnicriumContext>>> {
        if let Err(e) = self.check_parts(&parts) {
            error!(height = %parts.height, round = %parts.round, "Rejecting proposal: {e}");
            return Ok(None);
        }
        // Anything wrong with the proposal's content rejects the proposal; it must never end
        // the consensus task (that let one peer stop every node).
        let value = match self.validate_parts(&parts) {
            Ok(v) => v,
            Err(e) => {
                error!(height = %parts.height, round = %parts.round, "Rejecting proposal: {e}");
                return Ok(None);
            }
        };
        self.store.store_undecided(&value)?;
        self.store.store_parts(parts.height, &value.value.id(), &parts)?;
        Ok(Some(value))
    }

    /// Keep a proposal for one of the next 3 heights until that height starts. Where the validator set is
    /// already known the proposer and signature are checked first, so strangers cannot fill memory or push
    /// out an honest proposal; the few sets that cannot be checked yet never displace checked ones.
    fn keep_future(&mut self, parts: ProposalParts) {
        const MAX_CHECKED: usize = 8;
        const MAX_UNCHECKED: usize = 2;
        if parts.height.as_u64() > self.current_height.as_u64() + 3 || self.future_parts.contains(&parts) {
            return;
        }
        let checked = self.validator_set(parts.height).is_ok();
        if checked {
            if let Err(e) = self.check_parts(&parts) {
                warn!(height = %parts.height, round = %parts.round, "Dropping early proposal: {e}");
                return;
            }
        }
        let known: Vec<bool> = self.future_parts.iter().map(|p| self.validator_set(p.height).is_ok()).collect();
        let limit = if checked { MAX_CHECKED } else { MAX_UNCHECKED };
        if known.iter().filter(|k| **k == checked).count() >= limit {
            if let Some(i) = known.iter().position(|k| *k == checked) {
                self.future_parts.remove(i);
            }
        }
        self.future_parts.push(parts);
    }

    async fn received_part(
        &mut self,
        from: PeerId,
        part: StreamMessage<ProposalPart>,
    ) -> eyre::Result<Option<ProposedValue<UnicriumContext>>> {
        let Some(parts) = self.streams.insert(from, part) else {
            return Ok(None);
        };
        if parts.height < self.current_height {
            return Ok(None);
        }
        if parts.height > self.current_height {
            self.keep_future(parts);
            return Ok(None);
        }
        self.accept_parts(parts)
    }

    // ---- committing ---------------------------------------------------------

    fn commit(&mut self, certificate: &CommitCertificate<UnicriumContext>) -> eyre::Result<()> {
        let height = certificate.height;
        let proposal = self
            .store
            .undecided_by_id(height, &certificate.value_id)?
            .ok_or_else(|| eyre!("no proposal with id {} at {height}", certificate.value_id))?;
        let block = block_from_value(&proposal.value).ok_or_else(|| eyre!("decided value has no valid block"))?;
        // Live: the stored proposal is the builder's (same round as the block). Synced: it carries the
        // certificate round's proposer, which differs from the builder when the value was re-proposed.
        let builder = if proposal.round.as_i64() >= 0 && block.header.nonce == proposal.round.as_i64() as u64 {
            proposal.proposer
        } else {
            self.synced_builder(height, certificate.round, &proposal.proposer, &block)?
        };
        let beneficiary = self.beneficiary(height, &builder)?;
        let cert = encode_commit_certificate(certificate)?.encode_to_vec();
        self.chain
            .bft_commit_block(&block, beneficiary, &cert)
            .map_err(|e| eyre!("commit {height}: {e}"))?;
        self.store.prune_below(height.increment())?;
        Ok(())
    }

    fn decided_value(&self, height: Height) -> Option<RawDecidedValue<UnicriumContext>> {
        let block = self.chain.blocks().get_block_by_number(height.as_u64()).ok()??;
        let cert_bytes = self.chain.commit_certificate(height.as_u64()).ok()??;
        let proto = crate::proto::CommitCertificate::decode(cert_bytes.as_slice()).ok()?;
        let certificate = decode_commit_certificate(proto).ok()?;
        let value_bytes = ProtobufCodec.encode(&value_from_block(&block)).ok()?;
        Some(RawDecidedValue { certificate, value_bytes })
    }

    fn start_next(&mut self, reply: Reply<Next<UnicriumContext>>) {
        let height = self.current_height;
        match self.height_params(height) {
            Ok(params) => {
                if reply.send(Next::Start(height, params)).is_err() {
                    error!("Failed to send Next::Start");
                }
            }
            Err(e) => error!(%height, "Cannot start height: {e}"),
        }
    }
}

/// Run the consensus application until the consensus channel closes or a
/// commit fails repeatedly.
pub async fn run(state: &mut State, channels: &mut Channels<UnicriumContext>) -> eyre::Result<()> {
    loop {
        // While a `Finalized` reply is held back (idle mempool), wake on a
        // new transaction or when max_idle runs out.
        let idle_wake = async {
            match &state.pending_start {
                Some(p) => {
                    let deadline = tokio::time::Instant::from_std(p.deadline);
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => {}
                        _ = state.chain.wait_for_work() => {}
                    }
                }
                None => std::future::pending::<()>().await,
            }
        };

        let msg = tokio::select! {
            msg = channels.consensus.recv() => match msg {
                Some(msg) => msg,
                None => return Err(eyre!("Consensus channel closed unexpectedly")),
            },
            _ = idle_wake => {
                if let Some(p) = state.pending_start.take() {
                    state.start_next(p.reply);
                }
                continue;
            }
        };

        handle(state, channels, msg).await?;
    }
}

/// CometBFT ordering: voting power descending, then address ascending.
fn ordered_vset(mut validators: Vec<Validator>) -> ValidatorSet {
    validators.sort_by(|a, b| b.voting_power.cmp(&a.voting_power).then_with(|| a.address.cmp(&b.address)));
    ValidatorSet::new(validators)
}

/// The consensus validator set described by a staking snapshot (entries with power 0 or a bad key are
/// left out). Shared by consensus and by state-snapshot import, so both read a snapshot the same way.
pub fn vset_from_snapshot(entries: &[unicrium_types::ValidatorSnapshotEntry]) -> Option<ValidatorSet> {
    let v: Vec<Validator> = entries
        .iter()
        .filter_map(|e| PublicKey::from_bytes(e.pubkey).ok().map(|pk| Validator::with_staker(pk, e.power, e.staker.0 .0)))
        .filter(|v| v.voting_power > 0)
        .collect();
    (!v.is_empty()).then(|| ordered_vset(v))
}

async fn handle(
    state: &mut State,
    channels: &mut Channels<UnicriumContext>,
    msg: AppMsg<UnicriumContext>,
) -> eyre::Result<()> {
    match msg {
        AppMsg::ConsensusReady { reply } => {
            // Start from the chain's head, not a separate consensus store:
            // the chain is the source of truth after a crash.
            let head = state.chain.head_number().map_err(|e| eyre!("{e}"))?;
            let start = Height::new(head + 1);
            state.current_height = start;
            info!(%start, "Consensus is ready");
            let params = state.height_params(start)?;
            if reply.send((start, params)).is_err() {
                error!("Failed to send ConsensusReady reply");
            }
        }

        AppMsg::StartedRound { height, round, proposer, role, reply_value } => {
            info!(%height, %round, %proposer, ?role, "Started round");
            state.current_height = height;
            state.current_round = round;

            let ready: Vec<_> = {
                let (now, later): (Vec<_>, Vec<_>) =
                    std::mem::take(&mut state.future_parts).into_iter().partition(|p| p.height == height);
                state.future_parts = later.into_iter().filter(|p| p.height > height).collect();
                now
            };
            for parts in ready {
                state.accept_parts(parts)?;
            }

            let proposals = state.store.undecided(height, round)?;
            if reply_value.send(proposals).is_err() {
                error!("Failed to send undecided proposals");
            }
        }

        AppMsg::GetValue { height, round, timeout: _, reply } => {
            match state.propose(height, round).await {
                Ok(value) => {
                    if reply.send(value.clone()).is_err() {
                        error!("Failed to send GetValue reply");
                    }
                    let parts = state.build_parts(&value, Round::Nil);
                    state.store.store_parts(height, &value.value.id(), &parts)?;
                    for msg in state.stream_messages(&parts) {
                        channels.network.send(NetworkMsg::PublishProposalPart(msg)).await?;
                    }
                }
                // No reply: the round times out and the next proposer tries.
                Err(e) => error!(%height, %round, "Could not build a proposal: {e}"),
            }
        }

        AppMsg::ReceivedProposalPart { from, part, reply } => {
            let value = state.received_part(from, part).await?;
            // A valid proposal for our next height arrived while we idle: stop idling.
            // (Any part from any peer used to end the idle wait.)
            if value.is_some() || state.future_parts.iter().any(|p| p.height.as_u64() == state.current_height.as_u64() + 1) {
                if let Some(p) = state.pending_start.take() {
                    state.start_next(p.reply);
                }
            }
            if reply.send(value).is_err() {
                error!("Failed to send ReceivedProposalPart reply");
            }
        }

        AppMsg::Decided { certificate, reply, .. } => {
            debug!(height = %certificate.height, round = %certificate.round, "Decided");
            if reply.send(()).is_err() {
                error!("Failed to send Decided reply");
            }
        }

        AppMsg::Finalized { certificate, reply, evidence, .. } => {
            let height = certificate.height;
            if !evidence.votes.is_empty() {
                if let Ok(vset) = state.validator_set(height) {
                    let records: Vec<_> = evidence
                        .votes
                        .iter()
                        .flat_map(|(_, pairs)| bft_data::evidence_from(pairs, &vset))
                        .collect();
                    state.add_evidence(records);
                }
            }
            match state.commit(&certificate) {
                Ok(()) => {
                    state.commit_failures = 0;
                    state.current_height = height.increment();
                    state.current_round = Round::Nil;
                    if !state.chain.mempool().has_ready() && !state.max_idle.is_zero() {
                        // Nothing that can run (a tx behind a nonce gap does
                        // not count): wait for a tx (or max_idle)
                        // before starting the next height, instead of
                        // churning out empty blocks.
                        let wait = state
                            .chain
                            .head_timestamp()
                            .map(|ts| idle_wait(unix_now(), ts, state.max_idle))
                            .unwrap_or(state.max_idle);
                        state.pending_start = Some(PendingStart {
                            reply,
                            deadline: Instant::now() + wait,
                        });
                    } else {
                        state.start_next(reply);
                    }
                }
                Err(e) => {
                    state.commit_failures += 1;
                    error!(%height, attempt = state.commit_failures, "Commit failed: {e}");
                    if state.commit_failures >= MAX_COMMIT_ATTEMPTS {
                        return Err(eyre!("giving up on height {height} after {} failed commits: {e}", state.commit_failures));
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let params = state.height_params(height)?;
                    if reply.send(Next::Restart(height, params)).is_err() {
                        error!("Failed to send Next::Restart");
                    }
                }
            }
        }

        AppMsg::ProcessSyncedValue { height, round, proposer, value_bytes, reply } => {
            let decoded: Option<Value> = ProtobufCodec.decode(value_bytes).ok();
            let proposal = match decoded.and_then(|v| block_from_value(&v).map(|b| (v, b))) {
                Some((value, block)) => {
                    let validity = match state
                        .verify_bft_data(height, &block)
                        .and_then(|()| state.synced_builder(height, round, &proposer, &block))
                        .and_then(|builder| state.beneficiary(height, &builder))
                        .and_then(|b| state.chain.bft_verify_block(&block, b, None).map_err(|e| eyre!("{e}")))
                    {
                        Ok(()) => Validity::Valid,
                        Err(e) => {
                            warn!(%height, "Invalid synced block: {e}");
                            Validity::Invalid
                        }
                    };
                    let p = ProposedValue { height, round, valid_round: Round::Nil, proposer, value, validity };
                    state.store.store_undecided(&p)?;
                    Some(p)
                }
                None => {
                    error!(%height, %round, "Undecodable synced value");
                    None
                }
            };
            if reply.send(proposal).is_err() {
                error!("Failed to send ProcessSyncedValue reply");
            }
        }

        AppMsg::GetDecidedValues { range, reply } => {
            let values: Vec<_> = range.iter_heights().filter_map(|h| state.decided_value(h)).collect();
            if reply.send(values).is_err() {
                error!("Failed to send GetDecidedValues reply");
            }
        }

        AppMsg::GetHistoryMinHeight { reply } => {
            // Every block since the first BFT height, or since the state snapshot this node started from.
            let first = state.genesis.bft.as_ref().map(|b| b.activation_height.max(1)).unwrap_or(1);
            let first = first.max(state.chain.blocks().earliest_block().unwrap_or(0));
            if reply.send(Height::new(first)).is_err() {
                error!("Failed to send GetHistoryMinHeight reply");
            }
        }

        AppMsg::RestreamProposal { height, round, value_id, .. } => {
            // Replay the original signed parts verbatim (re-signing as
            // someone else would forge a signature).
            if let Some(parts) = state.store.parts(height, &value_id)? {
                for msg in state.stream_messages(&parts) {
                    channels.network.send(NetworkMsg::PublishProposalPart(msg)).await?;
                }
            } else {
                info!(%height, %round, %value_id, "No cached parts to restream");
            }
        }

        AppMsg::ExtendVote { reply, .. } => {
            if reply.send(None).is_err() {
                error!("Failed to send ExtendVote reply");
            }
        }

        AppMsg::VerifyVoteExtension { reply, .. } => {
            if reply.send(Ok(())).is_err() {
                error!("Failed to send VerifyVoteExtension reply");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod idle_tests {
    use super::idle_wait;
    use std::time::Duration;

    #[test]
    fn idle_wait_counts_from_block_timestamp() {
        let max = Duration::from_secs(60);
        assert_eq!(idle_wait(100, 100, max), max);
        assert_eq!(idle_wait(110, 100, max), Duration::from_secs(50));
        assert_eq!(idle_wait(160, 100, max), Duration::ZERO);
        // Catching up on an old block: no wait.
        assert_eq!(idle_wait(9_999, 100, max), Duration::ZERO);
        // A block stamped slightly ahead of our clock never waits longer than max.
        assert_eq!(idle_wait(100, 103, max), max);
    }
}

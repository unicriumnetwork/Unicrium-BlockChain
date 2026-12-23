//! The chain: orchestrates block production and import across the storage,
//! EVM, mempool, and validator-set layers.

use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc::UnboundedSender, Notify};

use alloy_primitives::{Address, Bloom, Bytes, B256, U256};
use parking_lot::{Mutex, RwLock};

use unicrium_evm::{ExecMode, Executor, StateOverlay};
use unicrium_mempool::Mempool;
use unicrium_storage::{BlockStore, StateDb};
use k256::ecdsa::SigningKey;
use unicrium_types::{
    address_of,
    BftData, Block, Header, Receipt, Transaction, BLOCK_GAS_LIMIT, INITIAL_BASE_FEE,
};

use crate::error::{ConsensusError, Result};
use crate::slot::{round_at, MAX_FUTURE_DRIFT_SECS};
use crate::timing::next_block_interval_ms;
use crate::validator::ValidatorSet;

/// Shared, thread-safe chain handle.
#[derive(Clone)]
pub struct Chain {
    inner: Arc<ChainInner>,
}

struct ChainInner {
    state: StateDb,
    blocks: BlockStore,
    mempool: Arc<Mempool>,
    executor: Executor,
    validators: RwLock<ValidatorSet>,
    /// Serializes every path that executes and commits a block (local
    /// production, p2p import, BFT commit). Without it, a block produced
    /// locally and one imported from a peer at the same height could both
    /// execute against — and write into — the same parent state at once.
    commit_lock: Mutex<()>,
    /// Signalled whenever new work (a transaction) arrives, so an idle
    /// block producer can wake immediately instead of sleeping out its
    /// full idle interval.
    wake: Notify,
    /// Sink for locally-submitted txs, forwarded to peers via gossip so every
    /// validator's mempool sees them (not just the RPC node).
    tx_gossip: OnceLock<UnboundedSender<Transaction>>,
    /// Staking / slashing parameters (genesis `bft.staking`; defaults on PoS).
    params: RwLock<unicrium_types::StakingParams>,
}

impl Chain {
    pub fn new(
        state: StateDb,
        blocks: BlockStore,
        mempool: Arc<Mempool>,
        validators: ValidatorSet,
    ) -> Self {
        Chain {
            inner: Arc::new(ChainInner {
                state,
                blocks,
                mempool,
                executor: Executor::default(),
                validators: RwLock::new(validators),
                commit_lock: Mutex::new(()),
                wake: Notify::new(),
                tx_gossip: OnceLock::new(),
                params: RwLock::new(unicrium_types::StakingParams::default()),
            }),
        }
    }

    /// Install the consensus-critical staking parameters (from genesis).
    pub fn set_staking_params(&self, params: unicrium_types::StakingParams) {
        *self.inner.params.write() = params;
    }

    pub fn staking_params(&self) -> unicrium_types::StakingParams {
        self.inner.params.read().clone()
    }

    pub fn state(&self) -> &StateDb {
        &self.inner.state
    }

    pub fn blocks(&self) -> &BlockStore {
        &self.inner.blocks
    }

    pub fn mempool(&self) -> &Arc<Mempool> {
        &self.inner.mempool
    }

    /// Submit a transaction to the mempool and wake the block producer so a
    /// block can be made without waiting out the idle interval. Returns the
    /// transaction hash on success.
    pub fn submit_transaction(
        &self,
        tx: Transaction,
    ) -> std::result::Result<B256, unicrium_mempool::PoolError> {
        let gossip_copy = tx.clone();
        let hash = self.inner.mempool.add_transaction(tx)?;
        // Wake the producer only for work it can include now; a tx behind a
        // nonce gap would just make an extra empty block.
        if self.inner.mempool.has_ready() {
            self.inner.wake.notify_one();
        }
        if let Some(sink) = self.inner.tx_gossip.get() {
            let _ = sink.send(gossip_copy);
        }
        Ok(hash)
    }

    /// Install the sink used to gossip locally-submitted transactions.
    pub fn set_tx_gossip(&self, sink: UnboundedSender<Transaction>) {
        let _ = self.inner.tx_gossip.set(sink);
    }

    /// Wake the block producer (e.g. after a tx arrived via gossip).
    pub fn notify_wake(&self) {
        self.inner.wake.notify_one();
    }

    /// Wait until new work arrives (a transaction was submitted).
    pub async fn wait_for_work(&self) {
        self.inner.wake.notified().await;
    }

    pub fn validators(&self) -> ValidatorSet {
        self.inner.validators.read().clone()
    }

    /// Fetch a contiguous range of canonical blocks [from, to] inclusive,
    /// stopping at the current head. Used to answer peer sync requests.
    pub fn blocks_in_range(&self, from: u64, to: u64) -> Vec<Block> {
        let mut out = Vec::new();
        let mut n = from;
        while n <= to {
            match self.inner.blocks.get_block_by_number(n) {
                Ok(Some(b)) => out.push(b),
                _ => break,
            }
            n += 1;
        }
        out
    }

    pub fn head_number(&self) -> Result<u64> {
        self.inner
            .blocks
            .head_number()
            .map_err(|e| ConsensusError::Storage(e.to_string()))
    }

    pub fn head_block(&self) -> Result<Block> {
        let hash = self
            .inner
            .blocks
            .head_hash()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?
            .ok_or(ConsensusError::NotInitialized)?;
        self.inner
            .blocks
            .get_block_by_hash(&hash)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?
            .ok_or(ConsensusError::NotInitialized)
    }

    /// Recommended seconds to wait before producing the next block.
    /// Milliseconds to wait before producing the next block.
    /// Return the scheduled proposer for the next block, if a validator set
    /// exists. Used by the producer loop to only attempt production when it is
    /// this node's turn.
    pub fn next_proposer(&self) -> Result<Option<alloy_primitives::Address>> {
        let parent = self.head_block()?;
        let number = parent.header.number + 1;
        let parent_hash = parent.hash();
        let vset = self.inner.validators.read();
        if vset.is_empty() {
            return Ok(None);
        }
        Ok(vset.proposer_for(number, &parent_hash, 0))
    }

    /// Timestamp of the current head block (for round-timeout calculation).
    pub fn head_timestamp(&self) -> Result<u64> {
        Ok(self.head_block()?.header.timestamp)
    }

    /// The scheduled proposer for the next height at a specific round.
    pub fn proposer_at_round(&self, round: u64) -> Result<Option<alloy_primitives::Address>> {
        let parent = self.head_block()?;
        let number = parent.header.number + 1;
        let parent_hash = parent.hash();
        let vset = self.inner.validators.read();
        if vset.is_empty() {
            return Ok(None);
        }
        Ok(vset.proposer_for(number, &parent_hash, round))
    }

    pub fn next_interval_ms(&self) -> Result<u64> {
        Ok(next_block_interval_ms(self.inner.mempool.pending_gas()))
    }

    /// Produce a new block on top of the current head, drawing transactions
    /// from the mempool. The address of `signer` becomes the beneficiary and
    /// must be the scheduled proposer for the new height; the block is sealed
    /// with `signer`.
    pub fn produce_block(
        &self,
        signer: &SigningKey,
        timestamp: u64,
        round: u64,
    ) -> Result<Block> {
        let proposer = address_of(signer);
        let _guard = self.inner.commit_lock.lock();
        let parent = self.head_block()?;
        let number = parent.header.number + 1;
        let parent_hash = parent.hash();

        if timestamp < parent.header.timestamp {
            return Err(ConsensusError::InvalidProposer(format!(
                "timestamp {timestamp} before parent {}",
                parent.header.timestamp
            )));
        }

        // Verify the proposer is scheduled for this round (skip if the set is
        // empty, e.g. a single-node dev chain with no staking yet).
        {
            let vset = self.inner.validators.read();
            if !vset.is_empty() {
                // The round must be the one the timestamp falls in (the same
                // rule import_block enforces). This also catches the head
                // having moved — a peer block imported — between the producer
                // picking its round and getting the commit lock.
                if round_at(parent.header.timestamp, timestamp) != Some(round) {
                    return Err(ConsensusError::InvalidProposer(format!(
                        "round {round} does not match timestamp {timestamp} (parent ts {})",
                        parent.header.timestamp
                    )));
                }
                match vset.proposer_for(number, &parent_hash, round) {
                    Some(expected) if expected == proposer => {}
                    Some(expected) => {
                        return Err(ConsensusError::InvalidProposer(format!(
                            "expected {expected}, got {proposer} (round {round})"
                        )))
                    }
                    None => {}
                }
            }
        }

        let (st, mut candidate, receipts) = self.build_stage(&parent, proposer, timestamp, round, None)?;
        // Seal the final header so peers can verify who produced it.
        candidate
            .sign(signer)
            .map_err(|e| ConsensusError::InvalidSeal(e.to_string()))?;

        let next_vset = self.commit_block(&st, &candidate, &receipts, true)?;
        self.finalize(st, &candidate, next_vset)?;
        Ok(candidate)
    }

    /// Build and fully execute a block on `parent` into a fresh stage (nothing
    /// is committed). Returns the stage, the block with every execution-derived
    /// header field filled in, and its receipts.
    fn build_stage(
        &self,
        parent: &Block,
        beneficiary: Address,
        timestamp: u64,
        round: u64,
        bft: Option<BftData>,
    ) -> Result<(Stage, Block, Vec<Receipt>)> {
        let header = self.draft_header(parent, beneficiary, timestamp, round);
        // Select by the base fee this block will actually charge.
        let txs = self
            .inner
            .mempool
            .ready_transactions(header.base_fee_per_gas);

        // Execute against an overlay layered on current (parent) state.
        // Everything this block writes is staged and lands in one atomic
        // batch only after every check has passed.
        let st = self.stage();
        let mut overlay = StateOverlay::new(st.state.clone());
        let mut candidate = Block {
            header,
            transactions: txs,
            seal: None,
            bft,
        };
        // Commit to the BFT data before anything else depends on the header.
        candidate.header.ommers_hash = candidate.bft_commitment();

        let outcome = self
            .inner
            .executor
            .execute_block(&mut overlay, &candidate, ExecMode::Produce, parent.header.timestamp)
            .map_err(|e| ConsensusError::Evm(e.to_string()))?;
        // Drop txs that couldn't run: from the block, and from the pool so they
        // aren't picked again.
        candidate.transactions = outcome.transactions.clone();
        if !outcome.rejected.is_empty() {
            for (hash, why) in &outcome.rejected {
                tracing::info!("dropping invalid tx {hash}: {why}");
            }
            let hashes: Vec<B256> = outcome.rejected.iter().map(|(h, _)| *h).collect();
            self.inner.mempool.remove(&hashes);
        }

        if outcome.gas_used > BLOCK_GAS_LIMIT {
            return Err(ConsensusError::GasLimitExceeded {
                used: outcome.gas_used,
                limit: BLOCK_GAS_LIMIT,
            });
        }

        // Persist overlay so the state root reflects this block's changes.
        overlay
            .persist()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;

        // Apply native staking actions (EVM balance was already debited),
        // then consensus effects (unbonding release, liveness, slashing).
        self.apply_staking_events(&st, &outcome.staking_events, candidate.header.timestamp)?;
        self.apply_consensus_effects(&st, &candidate)?;

        let state_root = st.state
            .compute_state_root()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;

        // Finalize header fields now that execution is known.
        let staking_root = st.state
            .compute_staking_root()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        candidate.header.gas_used = outcome.gas_used;
        candidate.header.state_root = state_root;
        candidate.header.receipts_root = compute_receipts_root(&outcome.receipts);
        candidate.header.transactions_root =
            compute_transactions_root(&candidate.transactions);
        candidate.header.logs_bloom = compute_bloom(&outcome.receipts);
        // Commit the staking-layer state via mix_hash so peers verify it.
        candidate.header.mix_hash = staking_root;
        Ok((st, candidate, outcome.receipts))
    }

    /// Import a block produced elsewhere: re-execute and fully validate before
    /// committing. This is the path used for blocks received over p2p.
    pub fn import_block(&self, block: Block) -> Result<Vec<Receipt>> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.import_block_at(block, now)
    }

    /// [`Chain::import_block`] with an explicit "current time", for tests.
    pub fn import_block_at(&self, block: Block, now: u64) -> Result<Vec<Receipt>> {
        let _guard = self.inner.commit_lock.lock();
        let parent = self.head_block()?;
        let (st, receipts) = self.validate_stage(&parent, &block, Some(now), ProposerAuth::Pos)?;
        let next_vset = self.commit_block(&st, &block, &receipts, true)?;
        self.finalize(st, &block, next_vset)?;
        Ok(receipts)
    }

    /// Fully validate `block` as the child of `parent` — header, timestamp,
    /// proposer authentication, re-execution and every derived root — into a
    /// fresh stage. Nothing is committed. `now` bounds the timestamp
    /// (None skips the future-drift check, for blocks consensus already
    /// decided).
    fn validate_stage(
        &self,
        parent: &Block,
        block: &Block,
        now: Option<u64>,
        auth: ProposerAuth,
    ) -> Result<(Stage, Vec<Receipt>)> {
        let expected_number = parent.header.number + 1;

        if block.header.number != expected_number {
            return Err(ConsensusError::BadNumber {
                expected: expected_number,
                got: block.header.number,
            });
        }
        let parent_hash = parent.hash();
        if block.header.parent_hash != parent_hash {
            return Err(ConsensusError::ParentMismatch {
                header: hex(&block.header.parent_hash),
                head: hex(&parent_hash),
            });
        }

        // Timestamp sanity. A proposer controls its block's timestamp, and
        // both the round (PoS) and the emission minted are derived from it,
        // so a future timestamp would let it claim a later round or mint
        // ahead of schedule.
        if block.header.timestamp < parent.header.timestamp {
            return Err(ConsensusError::InvalidProposer(format!(
                "timestamp {} before parent {}",
                block.header.timestamp, parent.header.timestamp
            )));
        }
        if let Some(now) = now {
            if block.header.timestamp > now.saturating_add(MAX_FUTURE_DRIFT_SECS) {
                return Err(ConsensusError::InvalidProposer(format!(
                    "timestamp {} too far in the future (now {now})",
                    block.header.timestamp
                )));
            }
        }

        match auth {
            ProposerAuth::Pos => {
                if block.bft.is_some() {
                    return Err(ConsensusError::InvalidHeader {
                        field: "bft",
                        header: "present".into(),
                        expected: "absent on PoS blocks".into(),
                    });
                }
                let vset = self.inner.validators.read();
                if !vset.is_empty() {
                    let round = block.header.nonce;
                    // The round is not the proposer's choice: it is fixed by
                    // how long after the parent the block was made. Only one
                    // validator is eligible at any time, so two can't build
                    // the same height.
                    if round_at(parent.header.timestamp, block.header.timestamp) != Some(round) {
                        return Err(ConsensusError::InvalidProposer(format!(
                            "round {round} does not match timestamp {} (parent ts {})",
                            block.header.timestamp, parent.header.timestamp
                        )));
                    }
                    if let Some(expected) =
                        vset.proposer_for(block.header.number, &parent_hash, round)
                    {
                        if expected != block.header.beneficiary {
                            return Err(ConsensusError::InvalidProposer(format!(
                                "expected {expected}, got {}",
                                block.header.beneficiary
                            )));
                        }
                    }
                }
            }
            ProposerAuth::Bft { beneficiary } => {
                // Consensus authenticated the proposer (signed proposal); the
                // block must credit that proposer's staker and nobody else.
                if block.header.beneficiary != beneficiary {
                    return Err(ConsensusError::InvalidProposer(format!(
                        "beneficiary {} is not the proposer's staker {beneficiary}",
                        block.header.beneficiary
                    )));
                }
            }
        }

        // Header fields fixed by the parent and the body, checked before any
        // execution. The header hash covers all of them, so once they're
        // verified the hash commits to the exact transaction list.
        validate_static_header(parent, block)?;

        // The seal proves the scheduled proposer made this block. Without it,
        // anyone who could reach the p2p port could author blocks in any
        // validator's name (only the beneficiary field was checked). Under
        // BFT the signed proposal and the commit certificate do this job.
        if matches!(auth, ProposerAuth::Pos) && !self.inner.validators.read().is_empty() {
            let signer = block
                .seal_signer()
                .map_err(|e| ConsensusError::InvalidSeal(e.to_string()))?;
            if signer != block.header.beneficiary {
                return Err(ConsensusError::InvalidSeal(format!(
                    "sealed by {signer}, beneficiary is {}",
                    block.header.beneficiary
                )));
            }
        }

        // Re-execute.
        let st = self.stage();
        let mut overlay = StateOverlay::new(st.state.clone());
        let outcome = self
            .inner
            .executor
            .execute_block(&mut overlay, block, ExecMode::Import, parent.header.timestamp)
            .map_err(|e| ConsensusError::Evm(e.to_string()))?;

        if outcome.gas_used != block.header.gas_used {
            return Err(ConsensusError::GasUsedMismatch {
                header: block.header.gas_used,
                computed: outcome.gas_used,
            });
        }
        check_header_field(
            "receipts_root",
            block.header.receipts_root,
            compute_receipts_root(&outcome.receipts),
        )?;
        check_header_field(
            "logs_bloom",
            block.header.logs_bloom,
            compute_bloom(&outcome.receipts),
        )?;

        overlay
            .persist()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;

        // Apply native staking actions (EVM balance was already debited),
        // then consensus effects — identical to the proposer's build_stage.
        self.apply_staking_events(&st, &outcome.staking_events, block.header.timestamp)?;
        self.apply_consensus_effects(&st, block)?;

        // Verify the staking-layer commitment (mix_hash) matches what we
        // independently computed. Catches any divergence in staking state.
        let staking_root = st.state
            .compute_staking_root()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        if staking_root != block.header.mix_hash {
            tracing::warn!(
                "STAKING root mismatch blk={} header={} computed={}",
                block.header.number, hex(&block.header.mix_hash), hex(&staking_root)
            );
            return Err(ConsensusError::StateRootMismatch {
                header: hex(&block.header.mix_hash),
                computed: hex(&staking_root),
            });
        }

        let computed_root = st.state
            .compute_state_root()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;

        if computed_root != block.header.state_root {
            tracing::warn!(
                "STATE root mismatch blk={} header={} computed={}",
                block.header.number, hex(&block.header.state_root), hex(&computed_root)
            );
            return Err(ConsensusError::StateRootMismatch {
                header: hex(&block.header.state_root),
                computed: hex(&computed_root),
            });
        }

        Ok((st, outcome.receipts))
    }

    // ===== BFT (Malachite) path ===========================================
    // The proposer builds a fully executed block (every root filled in); the
    // other validators re-execute and verify it exactly like `import_block`
    // before voting; the decided block is committed as-is together with its
    // commit certificate. Proposer selection and rounds are the BFT engine's
    // job, so none of the PoS round/seal/miss rules apply here.

    /// Build a fully executed block on the current head without committing
    /// it. `beneficiary` is the proposer's staker (receives the proposer
    /// share of emission). The timestamp is clamped to be no earlier than the
    /// parent's.
    pub fn bft_build_block(
        &self,
        beneficiary: Address,
        timestamp: u64,
        round: u64,
        bft: BftData,
    ) -> Result<Block> {
        let _guard = self.inner.commit_lock.lock();
        let parent = self.head_block()?;
        let timestamp = timestamp.max(parent.header.timestamp);
        let (_st, block, _receipts) =
            self.build_stage(&parent, beneficiary, timestamp, round, Some(bft))?;
        Ok(block)
    }

    /// Validate a proposed block against the current head exactly as
    /// `import_block` would (header, timestamp ≤ now + drift, re-execution,
    /// roots), with `beneficiary` = the proposer's staker. Commits nothing.
    pub fn bft_verify_block(&self, block: &Block, beneficiary: Address, now: Option<u64>) -> Result<()> {
        let _guard = self.inner.commit_lock.lock();
        let parent = self.head_block()?;
        if block.bft.is_none() {
            return Err(ConsensusError::InvalidHeader {
                field: "bft",
                header: "absent".into(),
                expected: "BFT consensus data".into(),
            });
        }
        self.validate_stage(&parent, block, now, ProposerAuth::Bft { beneficiary })
            .map(|_| ())
    }

    /// Commit a block consensus decided on, storing `certificate` (its
    /// encoded commit certificate) in the same atomic batch. The block is
    /// re-validated (without the clock check: it is already decided).
    pub fn bft_commit_block(
        &self,
        block: &Block,
        beneficiary: Address,
        certificate: &[u8],
    ) -> Result<Vec<Receipt>> {
        let _guard = self.inner.commit_lock.lock();
        let parent = self.head_block()?;
        let (st, receipts) =
            self.validate_stage(&parent, block, None, ProposerAuth::Bft { beneficiary })?;
        st.blocks
            .put_commit_certificate(block.header.number, certificate)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        let next_vset = self.commit_block(&st, block, &receipts, false)?;
        self.finalize(st, block, next_vset)?;
        tracing::info!(
            "BFT commit height={} hash={} txs={}",
            block.header.number,
            hex(&block.hash()),
            block.transactions.len()
        );
        Ok(receipts)
    }

    /// Encoded commit certificate of a BFT-decided block, if stored.
    pub fn commit_certificate(&self, number: u64) -> Result<Option<Vec<u8>>> {
        self.inner
            .blocks
            .get_commit_certificate(number)
            .map_err(|e| ConsensusError::Storage(e.to_string()))
    }

    /// Apply native staking actions to the staking layer. Called after the
    /// EVM overlay is persisted (the sender's balance was already debited in
    /// the executor), so this only credits/debits the staking records.
    fn apply_staking_events(
        &self,
        st: &Stage,
        events: &[unicrium_evm::StakingEvent],
        block_ts: u64,
    ) -> Result<()> {
        use unicrium_evm::StakingKind;
        let params = self.inner.params.read().clone();
        // Registered consensus keys, read once per block when first needed (a scan per event let a block of
        // cheap stake transactions take minutes to execute).
        let mut registered: Option<std::collections::HashSet<[u8; 32]>> = None;
        for ev in events {
            let mut info = st.state
                .get_stake(&ev.staker)
                .map_err(|e| ConsensusError::Storage(e.to_string()))?
                .unwrap_or_default();
            match ev.kind {
                StakingKind::Stake => {
                    // EVM balance was already debited in the executor.
                    info.staked = info.staked.saturating_add(ev.amount);
                    if let Some(pk) = ev.pubkey {
                        match info.consensus_pubkey {
                            // Pubkey is immutable: a different key in a later
                            // deposit is ignored (the stake still applies).
                            Some(existing) if existing != pk => {}
                            Some(_) => {}
                            None => {
                                // Uniqueness: one consensus pubkey maps to at
                                // most one staker. Duplicate registration is
                                // ignored (stake still applies).
                                // (This staker has no key yet, so any holder is another one.)
                                if registered.is_none() {
                                    let all = st.state
                                        .all_stakes()
                                        .map_err(|e| ConsensusError::Storage(e.to_string()))?;
                                    registered = Some(all.iter().filter_map(|(_, i)| i.consensus_pubkey).collect());
                                }
                                if registered.as_mut().is_some_and(|r| r.insert(pk)) {
                                    info.consensus_pubkey = Some(pk);
                                }
                            }
                        }
                    }
                }
                StakingKind::Unstake => {
                    // Only honor if the staker actually has enough staked.
                    // (The executor only bumped the nonce; the balance refund
                    // and the staked debit both happen here, atomically.)
                    if info.staked < ev.amount {
                        continue; // invalid unstake: ignore, nothing changes
                    }
                    // The stake stops counting at once but is only released
                    // after the unbonding period, so an infraction found
                    // later can still be slashed. A later unstake extends
                    // the release time of everything still unbonding.
                    info.staked -= ev.amount;
                    info.unbonding_amount = info.unbonding_amount.saturating_add(ev.amount);
                    info.unbonding_at = block_ts.saturating_add(params.unbonding_secs);
                }
                StakingKind::Unjail => {
                    // A tombstoned (double-signing) validator never returns;
                    // a jailed one only after the minimum jail time. Re-enters
                    // the active set at the next snapshot if it still meets
                    // the minimum stake.
                    if info.tombstoned || block_ts < info.jailed_until {
                        continue;
                    }
                    info.jailed = false;
                    info.jailed_until = 0;
                    info.missed_blocks = 0;
                    info.window_eligible = 0;
                    info.window_signed = 0;
                }
            }
            st.state
                .set_stake(&ev.staker, &info)
                .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        }
        Ok(())
    }

    /// Consensus side effects of `block`, applied identically by the proposer
    /// (build_stage) and every verifier (validate_stage) before the roots are
    /// computed, so the block's own state/staking roots commit to them:
    /// release matured unbonding; under BFT, count who signed the parent
    /// (from the block's last-commit signer list), jail/slash validators that
    /// were down for a liveness window, and slash/tombstone double-signers.
    fn apply_consensus_effects(&self, st: &Stage, block: &Block) -> Result<()> {
        let params = self.inner.params.read().clone();
        let ts = block.header.timestamp;
        let storage = |e: unicrium_storage::StorageError| ConsensusError::Storage(e.to_string());

        // 1. Unbonding that has matured goes back to the staker's balance.
        for (addr, mut info) in st.state.all_stakes().map_err(storage)? {
            if !info.unbonding_amount.is_zero() && info.unbonding_at <= ts {
                credit(st, &addr, info.unbonding_amount)?;
                info.unbonding_amount = U256::ZERO;
                info.unbonding_at = 0;
                st.state.set_stake(&addr, &info).map_err(storage)?;
            }
        }

        let Some(bft) = &block.bft else { return Ok(()) };
        let number = block.header.number;
        // FAIR-1: downtime is judged on a short window, so a validator that stopped signing leaves soon.
        let params = if number >= unicrium_types::FAIR_FORK_HEIGHT {
            let mut p = params;
            p.liveness_window = unicrium_types::FAIR_LIVENESS_WINDOW;
            p.min_eligible_blocks = unicrium_types::FAIR_MIN_ELIGIBLE_BLOCKS;
            p.min_signed_pct = unicrium_types::FAIR_MIN_SIGNED_PCT;
            p
        } else {
            params
        };

        // 2. Liveness: everyone in the parent's validator set was eligible to
        //    sign the parent; the certificate (verified by the consensus app)
        //    says who did.
        if number > 1 {
            if let Some(set) = st.state.get_validator_snapshot(number - 1).map_err(storage)? {
                for entry in set {
                    let Some(mut info) = st.state.get_stake(&entry.staker).map_err(storage)? else {
                        continue;
                    };
                    info.window_eligible += 1;
                    if bft.last_commit_signers.binary_search(&B256::from(entry.pubkey)).is_ok() {
                        info.window_signed += 1;
                    }
                    st.state.set_stake(&entry.staker, &info).map_err(storage)?;
                }
            }
        }
        if params.liveness_window > 0 && number % params.liveness_window == 0 {
            for (addr, mut info) in st.state.all_stakes().map_err(storage)? {
                if info.window_eligible == 0 && info.window_signed == 0 {
                    continue;
                }
                let judged = info.window_eligible >= params.min_eligible_blocks;
                let too_few = info.window_signed.saturating_mul(100)
                    < info.window_eligible.saturating_mul(params.min_signed_pct);
                if judged && too_few && !info.jailed {
                    let fine = info.staked * U256::from(params.downtime_slash_bps) / U256::from(10_000u64);
                    info.staked -= fine;
                    credit(st, &unicrium_types::ECOSYSTEM_FUND_ADDRESS, fine)?;
                    info.jailed = true;
                    info.jailed_until = ts.saturating_add(params.min_jail_secs);
                    tracing::warn!(
                        "jailed {addr} for downtime: signed {}/{} in window ending {number}",
                        info.window_signed, info.window_eligible
                    );
                }
                info.window_eligible = 0;
                info.window_signed = 0;
                st.state.set_stake(&addr, &info).map_err(storage)?;
            }
        }

        // 3. Double-sign evidence (verified by the consensus app): slash
        //    bonded + unbonding stake, tombstone, jail for good.
        for ev in &bft.evidence {
            if ev.height > number || number.saturating_sub(ev.height) > params.max_evidence_age {
                continue;
            }
            let pk: [u8; 32] = ev.pubkey.0;
            let found = st
                .state
                .all_stakes()
                .map_err(storage)?
                .into_iter()
                .find(|(_, i)| i.consensus_pubkey == Some(pk));
            let Some((addr, mut info)) = found else { continue };
            if info.tombstoned {
                continue; // already punished for this key
            }
            let bps = U256::from(params.double_sign_slash_bps);
            let mut fine = (info.staked + info.unbonding_amount) * bps / U256::from(10_000u64);
            let from_bonded = fine.min(info.staked);
            info.staked -= from_bonded;
            fine -= from_bonded;
            let from_unbonding = fine.min(info.unbonding_amount);
            info.unbonding_amount -= from_unbonding;
            credit(st, &unicrium_types::ECOSYSTEM_FUND_ADDRESS, from_bonded + from_unbonding)?;
            info.tombstoned = true;
            info.jailed = true;
            info.jailed_until = u64::MAX;
            tracing::warn!("slashed and tombstoned {addr} for double signing at height {}", ev.height);
            st.state.set_stake(&addr, &info).map_err(storage)?;
        }
        Ok(())
    }

    fn draft_header(
        &self,
        parent: &Block,
        proposer: Address,
        timestamp: u64,
        round: u64,
    ) -> Header {
        Header {
            parent_hash: parent.hash(),
            ommers_hash: B256::ZERO,
            beneficiary: proposer,
            state_root: B256::ZERO, // filled after execution
            transactions_root: alloy_trie::EMPTY_ROOT_HASH,
            receipts_root: alloy_trie::EMPTY_ROOT_HASH,
            logs_bloom: Bloom::ZERO,
            difficulty: U256::ZERO,
            number: parent.header.number + 1,
            gas_limit: BLOCK_GAS_LIMIT,
            gas_used: 0,
            timestamp,
            extra_data: Bytes::new(),
            mix_hash: B256::ZERO,
            nonce: round, // round number, for proposer-failover validation
            base_fee_per_gas: next_base_fee(parent),
        }
    }

    /// Write `block` and its side effects (jail accounting, validator
    /// snapshot) into the stage. Returns the validator set for the next
    /// height; nothing is visible outside the stage until [`Self::finalize`].
    fn commit_block(
        &self,
        st: &Stage,
        block: &Block,
        receipts: &[Receipt],
        pos_accounting: bool,
    ) -> Result<ValidatorSet> {
        let hash = block.hash();
        let number = block.header.number;
        st.blocks
            .put_block(block)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        st.blocks
            .put_receipts(&hash, receipts)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        st.blocks
            .set_canonical(number, &hash)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        st.blocks
            .set_head(number, &hash)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;

        // Jail accounting. A block at round R implies the scheduled proposers
        // for rounds 0..R failed to produce in time (failover took over). Bump
        // their miss counters and jail them past the threshold; reset the
        // actual producer's counter since it proved liveness. This mutates the
        // staking layer AFTER this block's mix_hash was computed, so the effect
        // lands in the NEXT block's staking root — identical on producer and
        // importer (both run commit_block), so it stays deterministic.
        // With one open round at a time, every live validator wins its own
        // windows and so resets its counter regularly; only a validator that
        // produces nothing for JAIL_THRESHOLD consecutive skips gets jailed.
        // TODO(scaling): fixed threshold. As the set grows each validator is
        // scheduled less often, so jailing gets slower. Revisit with an
        // uptime/sliding-window scheme when the set is large.
        const JAIL_THRESHOLD: u64 = 200;
        let round = block.header.nonce;
        let parent_hash = block.header.parent_hash;
        // PoS only: under BFT the header round is the consensus round, which
        // says nothing about who failed to propose.
        if pos_accounting && round > 0 {
            let vset = self.inner.validators.read().clone();
            // Collect the DISTINCT proposers that were skipped this block, so a
            // single high-round block adds at most +1 miss per validator.
            // Jailing then requires sustained misses across multiple blocks,
            // not one delayed block.
            let mut missed: std::collections::BTreeSet<Address> = std::collections::BTreeSet::new();
            for r in 0..round {
                if let Some(misser) = vset.proposer_for(number, &parent_hash, r) {
                    missed.insert(misser);
                }
            }
            // The actual producer is not a misser even if selected at a lower round.
            missed.remove(&block.header.beneficiary);
            for misser in missed {
                let mut info = st.state
                    .get_stake(&misser)
                    .map_err(|e| ConsensusError::Storage(e.to_string()))?
                    .unwrap_or_default();
                info.missed_blocks = info.missed_blocks.saturating_add(1);
                if info.missed_blocks >= JAIL_THRESHOLD {
                    info.jailed = true;
                }
                st.state
                    .set_stake(&misser, &info)
                    .map_err(|e| ConsensusError::Storage(e.to_string()))?;
            }
        }
        // Producer proved liveness: clear its miss counter.
        let producer = block.header.beneficiary;
        if pos_accounting && producer != Address::ZERO {
            let mut pinfo = st.state
                .get_stake(&producer)
                .map_err(|e| ConsensusError::Storage(e.to_string()))?
                .unwrap_or_default();
            if pinfo.missed_blocks > 0 {
                pinfo.missed_blocks = 0;
                st.state
                    .set_stake(&producer, &pinfo)
                    .map_err(|e| ConsensusError::Storage(e.to_string()))?;
            }
        }

        // The active validator set for the next block, from the staking
        // records as this block leaves them. Installed by finalize().
        let next_vset = compute_validator_set(&st.state)?;

        // Persist the staking-derived validator set snapshot that takes effect
        // SNAPSHOT_DELAY blocks later (BFT validator set; see unicrium-bft).
        // Only stakers with a registered consensus pubkey qualify.
        let max = self.inner.params.read().max_validators;
        let entries = staking_snapshot(&st.state, max)?;
        st.state
            .set_validator_snapshot(block.header.number + SNAPSHOT_DELAY, &entries)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        Ok(next_vset)
    }

    /// Staking-derived validator set snapshot effective at `height`, if one
    /// has been persisted (written at commit of `height - 1`).
    /// A consistent copy of the database at a block boundary (no commit runs meanwhile), for state
    /// snapshots. Returns the head number the copy holds.
    pub fn checkpoint(&self, path: &std::path::Path) -> Result<u64> {
        let _guard = self.inner.commit_lock.lock();
        let head = self.head_number()?;
        self.inner.blocks.database().checkpoint(path).map_err(|e| ConsensusError::Storage(e.to_string()))?;
        Ok(head)
    }

    /// Run `f` while no block can be committed, so it reads one consistent state (the head's).
    /// For the light validator gateway's witnesses; `f` must not call anything that commits or builds
    /// blocks (those take the same lock).
    pub fn with_commits_paused<R>(&self, f: impl FnOnce(&Chain) -> R) -> R {
        let _guard = self.inner.commit_lock.lock();
        f(self)
    }

    pub fn validator_snapshot(
        &self,
        height: u64,
    ) -> Result<Option<Vec<unicrium_types::ValidatorSnapshotEntry>>> {
        self.inner
            .state
            .get_validator_snapshot(height)
            .map_err(|e| ConsensusError::Storage(e.to_string()))
    }

    /// Recompute the active validator set from staking records. A staker is an
    /// active validator iff staked >= MIN_VALIDATOR_STAKE and not jailed. Stake
    /// amount becomes the proposer-selection weight.
    pub fn rebuild_validator_set(&self) -> Result<()> {
        *self.inner.validators.write() = compute_validator_set(&self.inner.state)?;
        Ok(())
    }

    /// A fresh stage over the committed state: reads see committed data plus
    /// the stage's own writes; other readers (RPC, mempool) see none of it.
    fn stage(&self) -> Stage {
        let db = self.inner.state.database().staged();
        Stage {
            state: StateDb::new(db.clone()),
            blocks: BlockStore::new(db.clone()),
            db,
        }
    }

    /// Make a fully validated block durable — every write of the stage in one
    /// RocksDB batch, so a crash can't leave state ahead of the head — and
    /// only then update the in-memory validator set and the mempool.
    fn finalize(&self, st: Stage, block: &Block, next_vset: ValidatorSet) -> Result<()> {
        st.db
            .commit_staged()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        *self.inner.validators.write() = next_vset;
        let hashes: Vec<B256> = block.transactions.iter().map(|t| t.hash()).collect();
        self.inner.mempool.remove(&hashes);
        // Txs whose nonce this block consumed through a *different* tx (e.g.
        // a peer's block) can never run; drop them too.
        self.inner.mempool.evict_stale();
        Ok(())
    }
}

/// How a block's proposer is authenticated on import.
#[derive(Clone, Copy, Debug)]
enum ProposerAuth {
    /// PoS: round derived from the timestamp, scheduled proposer, seal.
    Pos,
    /// BFT: consensus already authenticated the proposer; the block must
    /// credit exactly that proposer's staker.
    Bft { beneficiary: Address },
}

/// Blocks between the commit that changes staking records and the height at
/// which the resulting BFT validator set takes effect: the set for height H
/// is the snapshot written when H - SNAPSHOT_DELAY was committed. The delay
/// lets every node know H's validator set before H-1 is even decided.
pub const SNAPSHOT_DELAY: u64 = 2;

/// The BFT validator set implied by `state`'s staking records: stakers with
/// at least MIN_VALIDATOR_STAKE, not jailed, with a registered consensus
/// pubkey; power in whole UNM. Deterministic: sorted by pubkey.
pub fn staking_snapshot(
    state: &StateDb,
    max_validators: usize,
) -> Result<Vec<unicrium_types::ValidatorSnapshotEntry>> {
    use unicrium_types::{ValidatorSnapshotEntry, MIN_VALIDATOR_STAKE_UNM, WEI_PER_UNM};
    let min = U256::from(MIN_VALIDATOR_STAKE_UNM) * U256::from(WEI_PER_UNM);
    let wei = U256::from(WEI_PER_UNM);
    let mut entries: Vec<ValidatorSnapshotEntry> = Vec::new();
    for (addr, info) in state
        .all_stakes()
        .map_err(|e| ConsensusError::Storage(e.to_string()))?
    {
        if info.jailed || info.tombstoned || info.staked < min {
            continue;
        }
        let Some(pk) = info.consensus_pubkey else { continue };
        let power: u64 = (info.staked / wei).try_into().unwrap_or(u64::MAX);
        entries.push(ValidatorSnapshotEntry { pubkey: pk, power, staker: addr });
    }
    // Active set: the top `max_validators` by stake (ties: lower pubkey).
    if max_validators > 0 && entries.len() > max_validators {
        entries.sort_by(|a, b| b.power.cmp(&a.power).then_with(|| a.pubkey.cmp(&b.pubkey)));
        entries.truncate(max_validators);
    }
    entries.sort_by(|a, b| a.pubkey.cmp(&b.pubkey));
    Ok(entries)
}

/// Staged storage handles used while processing one block.
struct Stage {
    db: unicrium_storage::Database,
    state: StateDb,
    blocks: BlockStore,
}

/// The active validator set implied by `state`'s staking records: stakers
/// with at least MIN_VALIDATOR_STAKE who aren't jailed, weighted by stake.
fn compute_validator_set(state: &StateDb) -> Result<ValidatorSet> {
    use unicrium_types::{MIN_VALIDATOR_STAKE_UNM, WEI_PER_UNM};
    let min = alloy_primitives::U256::from(MIN_VALIDATOR_STAKE_UNM)
        * alloy_primitives::U256::from(WEI_PER_UNM);
    let mut vset = ValidatorSet::new();
    for (addr, info) in state
        .all_stakes()
        .map_err(|e| ConsensusError::Storage(e.to_string()))?
    {
        if !info.jailed && !info.tombstoned && info.staked >= min {
            vset.add(addr, info.staked);
        }
    }
    Ok(vset)
}

/// Add `amount` wei to `addr`'s EVM balance inside the stage.
fn credit(st: &Stage, addr: &Address, amount: U256) -> Result<()> {
    if amount.is_zero() {
        return Ok(());
    }
    let mut acct = st
        .state
        .get_account(addr)
        .map_err(|e| ConsensusError::Storage(e.to_string()))?
        .unwrap_or_default();
    acct.balance = acct.balance.saturating_add(amount);
    st.state
        .set_account(addr, &acct)
        .map_err(|e| ConsensusError::Storage(e.to_string()))
}

/// Longest `extra_data` accepted, as on Ethereum.
const MAX_EXTRA_DATA_BYTES: usize = 32;

fn check_header_field<T: PartialEq + std::fmt::Debug>(
    field: &'static str,
    header: T,
    expected: T,
) -> Result<()> {
    if header != expected {
        return Err(ConsensusError::InvalidHeader {
            field,
            header: format!("{header:?}"),
            expected: format!("{expected:?}"),
        });
    }
    Ok(())
}

/// Checks on an imported header that need only the parent and the block
/// itself (no execution). Previously none of these were checked: a proposer
/// could pick any base fee or gas limit, and since the transaction root wasn't
/// compared, anyone relaying a block could swap its transactions without
/// changing its hash.
fn validate_static_header(parent: &Block, block: &Block) -> Result<()> {
    let h = &block.header;
    check_header_field("gas_limit", h.gas_limit, BLOCK_GAS_LIMIT)?;
    if h.gas_used > h.gas_limit {
        return Err(ConsensusError::GasLimitExceeded {
            used: h.gas_used,
            limit: h.gas_limit,
        });
    }
    check_header_field("base_fee_per_gas", h.base_fee_per_gas, next_base_fee(parent))?;
    // BFT blocks commit to their consensus data here; PoS blocks carry none.
    check_header_field("ommers_hash", h.ommers_hash, block.bft_commitment())?;
    check_header_field("difficulty", h.difficulty, U256::ZERO)?;
    if h.extra_data.len() > MAX_EXTRA_DATA_BYTES {
        return Err(ConsensusError::InvalidHeader {
            field: "extra_data",
            header: format!("{} bytes", h.extra_data.len()),
            expected: format!("at most {MAX_EXTRA_DATA_BYTES} bytes"),
        });
    }
    check_header_field(
        "transactions_root",
        h.transactions_root,
        compute_transactions_root(&block.transactions),
    )?;
    Ok(())
}

/// EIP-1559-style base fee update based on parent gas usage.
pub fn next_base_fee(parent: &Block) -> u128 {
    let parent_base = if parent.header.base_fee_per_gas == 0 {
        INITIAL_BASE_FEE
    } else {
        parent.header.base_fee_per_gas
    };
    let target = BLOCK_GAS_LIMIT / 2;
    let used = parent.header.gas_used;

    if used == target {
        parent_base
    } else if used > target {
        let delta = parent_base
            .saturating_mul((used - target) as u128)
            / target as u128
            / 8;
        parent_base.saturating_add(delta.max(1))
    } else {
        let delta = parent_base
            .saturating_mul((target - used) as u128)
            / target as u128
            / 8;
        parent_base.saturating_sub(delta)
    }
}

/// Whether the body of a BFT block is the one its header commits to. The block hash (the consensus value id)
/// covers only the header, so a copy with a changed body has the same id and must be told apart here.
pub fn bft_body_matches_header(block: &Block) -> bool {
    block.seal.is_none()
        && block.header.ommers_hash == block.bft_commitment()
        && block.header.transactions_root == compute_transactions_root(&block.transactions)
}

fn compute_transactions_root(txs: &[Transaction]) -> B256 {
    if txs.is_empty() {
        return alloy_trie::EMPTY_ROOT_HASH;
    }
    // Hash the concatenation of tx hashes (order-preserving commitment).
    let mut buf = Vec::with_capacity(txs.len() * 32);
    for tx in txs {
        buf.extend_from_slice(tx.hash().as_slice());
    }
    alloy_primitives::keccak256(&buf)
}

fn compute_receipts_root(receipts: &[Receipt]) -> B256 {
    if receipts.is_empty() {
        return alloy_trie::EMPTY_ROOT_HASH;
    }
    let mut buf = Vec::with_capacity(receipts.len() * 32);
    for r in receipts {
        buf.extend_from_slice(r.tx_hash.as_slice());
        buf.push(r.success as u8);
    }
    alloy_primitives::keccak256(&buf)
}

fn compute_bloom(receipts: &[Receipt]) -> Bloom {
    let mut bloom = Bloom::ZERO;
    for r in receipts {
        for log in &r.logs {
            bloom.accrue(alloy_primitives::BloomInput::Raw(log.address.as_slice()));
            for topic in &log.topics {
                bloom.accrue(alloy_primitives::BloomInput::Raw(topic.as_slice()));
            }
        }
    }
    bloom
}

fn hex(h: &B256) -> String {
    format!("0x{}", alloy_primitives::hex::encode(h.as_slice()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genesis::{GenesisAccount, GenesisConfig};
    use std::collections::BTreeMap;
    use unicrium_storage::Database;

    fn chain_with_alloc(addr: Address, balance: U256) -> Chain {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.into_path()).unwrap();
        let state = StateDb::new(db.clone());
        let blocks = BlockStore::new(db.clone());
        let mempool = Arc::new(Mempool::new(state.clone()));

        let mut alloc = BTreeMap::new();
        alloc.insert(addr, GenesisAccount::Balance(balance));
        let cfg = GenesisConfig {
            alloc,
            ..Default::default()
        };
        cfg.initialize(&state, &blocks).unwrap();

        Chain::new(state, blocks, mempool, ValidatorSet::new())
    }

    #[test]
    fn genesis_then_empty_block() {
        let chain = chain_with_alloc(Address::repeat_byte(7), U256::from(1000u64));
        assert_eq!(chain.head_number().unwrap(), 0);

        let block = chain
            .produce_block(&key(9), 1_704_067_300, 0)
            .unwrap();
        assert_eq!(block.header.number, 1);
        assert_eq!(chain.head_number().unwrap(), 1);

        // State root must be non-zero and match a recompute.
        assert_eq!(
            block.header.state_root,
            chain.state().compute_state_root().unwrap()
        );
    }

    const GENESIS_TS: u64 = 1_704_067_200;

    /// A chain whose genesis registers `validators` with the minimum stake.
    fn chain_with_validators(validators: &[Address]) -> Chain {
        use crate::validator::Validator;
        use unicrium_types::{MIN_VALIDATOR_STAKE_UNM, WEI_PER_UNM};
        let stake = U256::from(MIN_VALIDATOR_STAKE_UNM) * U256::from(WEI_PER_UNM);

        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.into_path()).unwrap();
        let state = StateDb::new(db.clone());
        let blocks = BlockStore::new(db.clone());
        let mempool = Arc::new(Mempool::new(state.clone()));
        let list: Vec<Validator> = validators
            .iter()
            .map(|a| Validator { address: *a, stake })
            .collect();
        let cfg = GenesisConfig {
            timestamp: GENESIS_TS,
            validators: list.clone(),
            ..Default::default()
        };
        cfg.initialize(&state, &blocks).unwrap();
        let chain = Chain::new(state, blocks, mempool, ValidatorSet::from_validators(list));
        chain.rebuild_validator_set().unwrap();
        chain
    }

    fn key(n: u8) -> SigningKey {
        SigningKey::from_slice(&[n; 32]).unwrap()
    }

    fn val_keys() -> Vec<SigningKey> {
        vec![key(1), key(2), key(3)]
    }

    fn vals() -> Vec<Address> {
        val_keys().iter().map(address_of).collect()
    }

    fn key_for(addr: Address) -> SigningKey {
        val_keys().into_iter().find(|k| address_of(k) == addr).unwrap()
    }

    /// Produce on `chain` at `ts` as whoever owns that window.
    fn produce_at(chain: &Chain, ts: u64) -> Block {
        let parent_ts = chain.head_timestamp().unwrap();
        let round = round_at(parent_ts, ts).unwrap();
        let proposer = chain.proposer_at_round(round).unwrap().unwrap();
        chain.produce_block(&key_for(proposer), ts, round).unwrap()
    }

    #[test]
    fn peer_imports_block_from_window_owner() {
        let a = chain_with_validators(&vals());
        let b = chain_with_validators(&vals());
        // 10 minutes after genesis, like the heartbeat-driven chain.
        let ts = GENESIS_TS + 600;
        let block = produce_at(&a, ts);
        assert_eq!(block.header.nonce, 100);
        b.import_block_at(block.clone(), ts).unwrap();
        assert_eq!(b.head_block().unwrap().hash(), block.hash());
    }

    #[test]
    fn only_window_owner_may_produce() {
        let chain = chain_with_validators(&vals());
        let ts = GENESIS_TS + 600; // round 100
        let owner = chain.proposer_at_round(100).unwrap().unwrap();
        for k in val_keys() {
            let v = address_of(&k);
            for round in [0, 1, 99, 100, 101] {
                if v == owner && round == 100 {
                    continue; // the one valid combination; produced below
                }
                let res = chain.produce_block(&k, ts, round);
                assert!(res.is_err(), "{v} round {round} must be rejected");
            }
        }
        assert_eq!(chain.head_number().unwrap(), 0);
        chain.produce_block(&key_for(owner), ts, 100).unwrap();
        assert_eq!(chain.head_number().unwrap(), 1);
    }

    #[test]
    fn import_rejects_round_not_matching_timestamp() {
        // The old rule accepted any round R with ts >= parent + R*6, so after a
        // long gap a validator could pick a low round where it was proposer.
        let a = chain_with_validators(&vals());
        let b = chain_with_validators(&vals());
        let ts = GENESIS_TS + 600;
        let mut block = produce_at(&a, ts);
        // Find another round whose proposer differs and relabel the block.
        let genesis_hash = b.head_block().unwrap().hash();
        let vset = b.validators();
        let other_round = (0..100)
            .find(|r| vset.proposer_for(1, &genesis_hash, *r) == Some(block.header.beneficiary))
            .filter(|r| *r != 100);
        if let Some(r) = other_round {
            block.header.nonce = r;
            let err = b.import_block_at(block, ts).unwrap_err();
            assert!(matches!(err, ConsensusError::InvalidProposer(_)), "{err}");
        }
    }

    #[test]
    fn import_rejects_future_timestamp() {
        let a = chain_with_validators(&vals());
        let b = chain_with_validators(&vals());
        let ts = GENESIS_TS + 600;
        let block = produce_at(&a, ts);
        // Importer's clock is well behind the block's timestamp.
        let now = ts - crate::slot::MAX_FUTURE_DRIFT_SECS - 1;
        let err = b.import_block_at(block.clone(), now).unwrap_err();
        assert!(matches!(err, ConsensusError::InvalidProposer(_)), "{err}");
        // Within the drift it is accepted.
        b.import_block_at(block, ts - crate::slot::MAX_FUTURE_DRIFT_SECS).unwrap();
    }

    #[test]
    fn idle_gaps_do_not_jail_live_validators() {
        // Simulate ~2 days of 10-minute heartbeat blocks: every live validator
        // owns some windows, so no one's miss counter reaches the threshold.
        let chain = chain_with_validators(&vals());
        let mut ts = GENESIS_TS;
        for _ in 0..300 {
            ts += 600;
            produce_at(&chain, ts);
        }
        for v in vals() {
            let info = chain.state().get_stake(&v).unwrap().unwrap();
            assert!(!info.jailed, "{v} jailed");
            assert!(info.missed_blocks < 50, "{v} missed {}", info.missed_blocks);
        }
        assert_eq!(chain.validators().len(), 3);
    }

    #[test]
    fn import_requires_seal_by_beneficiary() {
        let a = chain_with_validators(&vals());
        let ts = GENESIS_TS + 600;
        let good = produce_at(&a, ts);

        // Unsealed: rejected.
        let mut unsealed = good.clone();
        unsealed.seal = None;
        let err = chain_with_validators(&vals()).import_block_at(unsealed, ts).unwrap_err();
        assert!(matches!(err, ConsensusError::InvalidSeal(_)), "{err}");

        // An outsider who knows the schedule names the right proposer as
        // beneficiary but can only sign with its own key: rejected. Before
        // seals this block was accepted.
        let mut forged = good.clone();
        forged.sign(&key(0x66)).unwrap();
        let b = chain_with_validators(&vals());
        let err = b.import_block_at(forged, ts).unwrap_err();
        assert!(matches!(err, ConsensusError::InvalidSeal(_)), "{err}");
        assert_eq!(b.head_number().unwrap(), 0);

        // Another validator's key isn't good enough either.
        let other = val_keys()
            .into_iter()
            .find(|k| address_of(k) != good.header.beneficiary)
            .unwrap();
        let mut wrong_validator = good.clone();
        wrong_validator.sign(&other).unwrap();
        let err = b.import_block_at(wrong_validator, ts).unwrap_err();
        assert!(matches!(err, ConsensusError::InvalidSeal(_)), "{err}");

        b.import_block_at(good, ts).unwrap();
        assert_eq!(b.head_number().unwrap(), 1);
    }

    #[test]
    fn block_mints_time_based_emission_split_70_20_10() {
        // Emission depends on elapsed time since the parent, not on block
        // count or contents: an empty block 100s after genesis mints
        // emission_between(genesis, genesis + 100), split 70/20/10.
        use unicrium_types::{
            emission_between_wei, ECOSYSTEM_FUND_ADDRESS, SERVICE_POOL_ADDRESS,
        };
        let chain = chain_with_alloc(Address::repeat_byte(7), U256::from(1000u64));
        let genesis_ts = chain.head_timestamp().unwrap();
        let signer = key(0x42);
        let proposer = address_of(&signer);
        chain.produce_block(&signer, genesis_ts + 100, 0).unwrap();
        let bal = |a: &Address| {
            chain.state().get_account(a).unwrap().map(|x| x.balance).unwrap_or_default()
        };
        let minted = emission_between_wei(genesis_ts, genesis_ts + 100);
        assert!(!minted.is_zero());
        assert_eq!(bal(&proposer), minted * U256::from(70) / U256::from(100));
        assert_eq!(bal(&SERVICE_POOL_ADDRESS), minted * U256::from(20) / U256::from(100));
        assert_eq!(
            bal(&proposer) + bal(&SERVICE_POOL_ADDRESS) + bal(&ECOSYSTEM_FUND_ADDRESS),
            minted
        );
    }

    // ---- BFT path ---------------------------------------------------------

    #[test]
    fn bft_build_verify_commit_roundtrip() {
        let a = chain_with_alloc(Address::repeat_byte(7), U256::from(1000u64));
        let b = chain_with_alloc(Address::repeat_byte(7), U256::from(1000u64));
        let ts = a.head_timestamp().unwrap() + 30;
        let staker = Address::repeat_byte(0x55);
        let block = a.bft_build_block(staker, ts, 3, BftData::default()).unwrap();
        // Fully executed: roots filled, nothing committed on the builder.
        assert_ne!(block.header.state_root, B256::ZERO);
        assert_eq!(a.head_number().unwrap(), 0);
        assert!(block.seal.is_none());
        // Another node verifies it exactly like an import, then commits it.
        b.bft_verify_block(&block, staker, Some(ts)).unwrap();
        assert_eq!(b.head_number().unwrap(), 0, "verify commits nothing");
        b.bft_commit_block(&block, staker, b"cert-1").unwrap();
        assert_eq!(b.head_block().unwrap().hash(), block.hash());
        assert_eq!(b.commit_certificate(1).unwrap().as_deref(), Some(&b"cert-1"[..]));
        // The proposer share of emission went to the staker.
        let bal = b.state().get_account(&staker).unwrap().map(|x| x.balance).unwrap_or_default();
        assert!(!bal.is_zero());
    }

    #[test]
    fn bft_verify_rejects_future_timestamp_and_wrong_beneficiary() {
        let a = chain_with_alloc(Address::repeat_byte(7), U256::from(1000u64));
        let b = chain_with_alloc(Address::repeat_byte(7), U256::from(1000u64));
        let ts = a.head_timestamp().unwrap() + 30;
        let staker = Address::repeat_byte(0x55);
        let block = a.bft_build_block(staker, ts, 0, BftData::default()).unwrap();
        // Proposer's clock far ahead of ours: minting ahead of schedule.
        let err = b
            .bft_verify_block(&block, staker, Some(ts - crate::slot::MAX_FUTURE_DRIFT_SECS - 1))
            .unwrap_err();
        assert!(matches!(err, ConsensusError::InvalidProposer(_)), "{err}");
        // Block credits someone other than the proposer's staker.
        let err = b
            .bft_verify_block(&block, Address::repeat_byte(0x66), Some(ts))
            .unwrap_err();
        assert!(matches!(err, ConsensusError::InvalidProposer(_)), "{err}");
        // A decided block is committed even if our clock is behind.
        b.bft_commit_block(&block, staker, b"c").unwrap();
    }

    #[test]
    fn bft_commit_does_no_pos_miss_accounting() {
        // A BFT block at a high consensus round must not charge "misses" to
        // PoS-scheduled proposers.
        let chain = chain_with_validators(&vals());
        let ts = chain.head_timestamp().unwrap() + 600;
        let staker = vals()[0];
        let block = chain.bft_build_block(staker, ts, 250, BftData::default()).unwrap();
        chain.bft_commit_block(&block, staker, b"c").unwrap();
        for v in vals() {
            let info = chain.state().get_stake(&v).unwrap().unwrap();
            assert_eq!(info.missed_blocks, 0, "{v}");
        }
    }

    #[test]
    fn snapshots_take_effect_two_blocks_later() {
        let chain = chain_with_alloc(Address::repeat_byte(7), U256::from(1000u64));
        // Genesis seeds heights 1..=SNAPSHOT_DELAY.
        for h in 1..=SNAPSHOT_DELAY {
            assert!(chain.validator_snapshot(h).unwrap().is_some(), "height {h}");
        }
        let ts = chain.head_timestamp().unwrap() + 10;
        let block = chain.bft_build_block(Address::repeat_byte(1), ts, 0, BftData::default()).unwrap();
        chain.bft_commit_block(&block, Address::repeat_byte(1), b"c").unwrap();
        assert!(chain.validator_snapshot(1 + SNAPSHOT_DELAY).unwrap().is_some());
    }

    // ---- Milestone B: liveness jail, double-sign slashing, unbonding --------

    use unicrium_types::{
        DoubleSignEvidence, Signature as TxSignature, StakeInfo, StakingParams, TxKind, TxRequest,
        ECOSYSTEM_FUND_ADDRESS, STAKING_ADDRESS, WEI_PER_UNM,
    };

    fn unm(n: u64) -> U256 {
        U256::from(n) * U256::from(WEI_PER_UNM)
    }

    fn pk(n: u8) -> [u8; 32] {
        [n; 32]
    }

    /// A BFT chain whose genesis stakes `stakes[i]` UNM for key(i+1) with
    /// consensus pubkey pk(i+1); each staker also gets 100 UNM for gas.
    fn bft_chain(stakes: &[u64], params: StakingParams) -> Chain {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.into_path()).unwrap();
        let state = StateDb::new(db.clone());
        let blocks = BlockStore::new(db.clone());
        let mempool = Arc::new(Mempool::new(state.clone()));
        let mut alloc = BTreeMap::new();
        let mut stake_map = BTreeMap::new();
        for (i, s) in stakes.iter().enumerate() {
            let k = key(i as u8 + 1);
            alloc.insert(address_of(&k), GenesisAccount::Balance(unm(100)));
            stake_map.insert(
                address_of(&k),
                StakeInfo { staked: unm(*s), consensus_pubkey: Some(pk(i as u8 + 1)), ..Default::default() },
            );
        }
        let cfg = GenesisConfig {
            alloc,
            stakes: stake_map,
            bft: Some(crate::genesis::BftGenesis { activation_height: 1, staking: params.clone(), ..Default::default() }),
            ..Default::default()
        };
        cfg.initialize(&state, &blocks).unwrap();
        let chain = Chain::new(state, blocks, mempool, ValidatorSet::new());
        chain.set_staking_params(params);
        chain.rebuild_validator_set().unwrap();
        chain
    }

    /// Build + commit one BFT block `dt` seconds after the head, whose
    /// last-commit signer list is `signers` (pubkey bytes) plus `evidence`.
    fn bft_step(chain: &Chain, dt: u64, signers: &[u8], evidence: Vec<DoubleSignEvidence>) -> Block {
        let mut list: Vec<B256> = signers.iter().map(|n| B256::from(pk(*n))).collect();
        list.sort();
        let number = chain.head_number().unwrap() + 1;
        let data = BftData {
            last_commit: if number > 1 { Bytes::from_static(b"cert") } else { Bytes::new() },
            last_commit_signers: if number > 1 { list } else { vec![] },
            evidence,
        };
        let ts = chain.head_timestamp().unwrap() + dt;
        let staker = address_of(&key(1));
        let block = chain.bft_build_block(staker, ts, 0, data).unwrap();
        chain.bft_commit_block(&block, staker, b"cert").unwrap();
        block
    }

    fn staking_tx(k: &SigningKey, nonce: u64, value: U256, input: Vec<u8>) -> Transaction {
        let req = TxRequest {
            kind: TxKind::Legacy { gas_price: 2_000_000_000 },
            chain_id: unicrium_types::chain_id(),
            nonce,
            gas_limit: 30_000,
            to: Some(STAKING_ADDRESS),
            value,
            input: Bytes::from(input),
        };
        let (sig, rec) = k.sign_prehash_recoverable(req.signing_hash().as_slice()).unwrap();
        Transaction {
            kind: req.kind.clone(),
            chain_id: req.chain_id,
            nonce,
            gas_limit: req.gas_limit,
            to: req.to,
            value,
            input: req.input.clone(),
            signature: TxSignature {
                r: U256::from_be_slice(&sig.r().to_bytes()),
                s: U256::from_be_slice(&sig.s().to_bytes()),
                y_parity: rec.is_y_odd(),
            },
        }
    }

    fn stake_of(chain: &Chain, n: u8) -> StakeInfo {
        chain.state().get_stake(&address_of(&key(n))).unwrap().unwrap()
    }

    fn snapshot_has(chain: &Chain, height: u64, n: u8) -> bool {
        chain.validator_snapshot(height).unwrap().unwrap().iter().any(|e| e.pubkey == pk(n))
    }

    fn test_params() -> StakingParams {
        StakingParams {
            liveness_window: 10,
            min_signed_pct: 5,
            min_eligible_blocks: 5,
            min_jail_secs: 100,
            unbonding_secs: 1_000,
            ..Default::default()
        }
    }

    #[test]
    fn offline_validator_is_jailed_slashed_and_can_unjail_after_min_time() {
        if unicrium_types::FAIR_FORK_HEIGHT <= 1 {
            return; // pre-FAIR-1 rule (genesis window); a FAIR-1-at-genesis devnet build uses the short window
        }
        let chain = bft_chain(&[1000, 1000, 1000, 1000], test_params());
        let eco_before = chain.state().get_account(&ECOSYSTEM_FUND_ADDRESS).unwrap().map(|a| a.balance).unwrap_or_default();
        // Validator 4 never signs; 1..3 always do.
        for _ in 0..9 {
            bft_step(&chain, 5, &[1, 2, 3], vec![]);
        }
        assert!(!stake_of(&chain, 4).jailed, "judged only at the window boundary");
        let b10 = bft_step(&chain, 5, &[1, 2, 3], vec![]);
        let v4 = stake_of(&chain, 4);
        assert!(v4.jailed);
        assert_eq!(v4.staked, unm(1000) - unm(1000) / U256::from(1000u64), "0.1% downtime slash");
        assert_eq!(v4.jailed_until, b10.header.timestamp + 100);
        assert!(!stake_of(&chain, 1).jailed && !stake_of(&chain, 2).jailed);
        assert_eq!(stake_of(&chain, 1).window_eligible, 0, "window counters reset");
        // Removed from the set SNAPSHOT_DELAY blocks later; others stay.
        assert!(!snapshot_has(&chain, 10 + SNAPSHOT_DELAY, 4));
        assert!(snapshot_has(&chain, 10 + SNAPSHOT_DELAY, 1));
        // Fine went to the ecosystem fund (on top of its emission share).
        let eco_after = chain.state().get_account(&ECOSYSTEM_FUND_ADDRESS).unwrap().unwrap().balance;
        assert!(eco_after >= eco_before + unm(1));

        // Unjail too early: ignored (nonce still consumed).
        chain.submit_transaction(staking_tx(&key(4), 0, U256::ZERO, b"UNJL".to_vec())).unwrap();
        bft_step(&chain, 5, &[1, 2, 3], vec![]);
        assert!(stake_of(&chain, 4).jailed, "min jail time not over");
        // After the minimum jail time it works.
        chain.submit_transaction(staking_tx(&key(4), 1, U256::ZERO, b"UNJL".to_vec())).unwrap();
        bft_step(&chain, 200, &[1, 2, 3], vec![]);
        assert!(!stake_of(&chain, 4).jailed);
        // Unjailed, but the slash left it below the 1,000 UNM minimum: it
        // stays out of the set until it tops up.
        let h = chain.head_number().unwrap();
        assert!(!snapshot_has(&chain, h + SNAPSHOT_DELAY, 4), "below minimum stake");
        chain.submit_transaction(staking_tx(&key(4), 2, unm(1), vec![])).unwrap();
        bft_step(&chain, 5, &[1, 2, 3], vec![]);
        let h = chain.head_number().unwrap();
        assert!(snapshot_has(&chain, h + SNAPSHOT_DELAY, 4), "back in the set after topping up");
    }

    /// FAIR-1 downtime rule (1,000-block window, 500 eligible, 10%). Runs in builds made with
    /// UNICRIUM_FAIR_FORK_HEIGHT_DEVNET=1; a mainnet build skips it (the fork height is far away).
    #[test]
    fn fair1_short_window_jails_dead_validators_but_not_slow_ones() {
        if unicrium_types::FAIR_FORK_HEIGHT > 1 {
            return;
        }
        let mut params = test_params();
        params.liveness_window = 10_000; // genesis rule would wait 10,000 blocks
        params.min_eligible_blocks = 5_000;
        let chain = bft_chain(&[1000, 1000, 1000, 1000, 1000], params);
        // 1, 2 always sign; 3 signs every 7th block (~14%); 4 never; 5 every 25th (4%)
        for n in 1..=999u64 {
            let mut signers = vec![1u8, 2];
            if n % 7 == 0 { signers.push(3); }
            if n % 25 == 0 { signers.push(5); }
            bft_step(&chain, 5, &signers, vec![]);
        }
        assert!(!stake_of(&chain, 4).jailed, "judged only at the window boundary");
        bft_step(&chain, 5, &[1, 2], vec![]);
        assert!(stake_of(&chain, 4).jailed, "dead validator jailed after 1,000 blocks");
        assert!(stake_of(&chain, 5).jailed, "4% signed is below 10%");
        assert!(!stake_of(&chain, 3).jailed, "a slow validator (14%) stays");
        assert!(!stake_of(&chain, 1).jailed && !stake_of(&chain, 2).jailed);
    }

    #[test]
    fn validator_above_the_threshold_is_not_jailed() {
        let chain = bft_chain(&[1000, 1000, 1000, 1000], test_params());
        // Validator 4 signs the first 7 blocks, then goes quiet.
        for i in 0..10 {
            let signers: &[u8] = if i < 7 { &[1, 2, 3, 4] } else { &[1, 2, 3] };
            bft_step(&chain, 5, signers, vec![]);
        }
        // It was eligible all 9 counted blocks and signed 6: above 5%.
        assert!(!stake_of(&chain, 4).jailed);
    }

    #[test]
    fn double_sign_slashes_tombstones_and_blocks_unjail() {
        let chain = bft_chain(&[1000, 1000, 1000, 1000], test_params());
        bft_step(&chain, 5, &[], vec![]);
        // Validator 2 unstakes 100 first: still slashable while unbonding.
        let mut amt = [0u8; 32];
        amt[..].copy_from_slice(&unm(100).to_be_bytes::<32>());
        chain.submit_transaction(staking_tx(&key(2), 0, U256::ZERO, amt.to_vec())).unwrap();
        bft_step(&chain, 5, &[1, 2, 3, 4], vec![]);
        let v2 = stake_of(&chain, 2);
        assert_eq!((v2.staked, v2.unbonding_amount), (unm(900), unm(100)));

        let ev = DoubleSignEvidence {
            pubkey: B256::from(pk(2)),
            height: 2,
            round: 0,
            vote_a: Bytes::from_static(b"a"),
            sig_a: Bytes::from_static(b"sa"),
            vote_b: Bytes::from_static(b"b"),
            sig_b: Bytes::from_static(b"sb"),
        };
        bft_step(&chain, 5, &[1, 2, 3, 4], vec![ev.clone()]);
        let v2 = stake_of(&chain, 2);
        assert!(v2.tombstoned && v2.jailed);
        // 5% of bonded + unbonding (1000) = 50, taken from bonded first.
        assert_eq!(v2.staked, unm(850));
        assert_eq!(v2.unbonding_amount, unm(100));
        let h = chain.head_number().unwrap();
        assert!(!snapshot_has(&chain, h + SNAPSHOT_DELAY, 2));
        // The same evidence again does nothing more.
        bft_step(&chain, 5, &[1, 3, 4], vec![ev]);
        assert_eq!(stake_of(&chain, 2).staked, unm(850));
        // Unjail never works for a tombstoned validator.
        chain.submit_transaction(staking_tx(&key(2), 1, U256::ZERO, b"UNJL".to_vec())).unwrap();
        bft_step(&chain, 10_000, &[1, 3, 4], vec![]);
        assert!(stake_of(&chain, 2).jailed);
    }

    #[test]
    fn unstake_unbonds_then_releases_after_the_period() {
        let chain = bft_chain(&[1000, 1000, 1000, 1000], test_params());
        bft_step(&chain, 5, &[], vec![]);
        let who = address_of(&key(3));
        let bal = |c: &Chain| c.state().get_account(&who).unwrap().unwrap().balance;
        let mut amt = [0u8; 32];
        amt[..].copy_from_slice(&unm(200).to_be_bytes::<32>());
        chain.submit_transaction(staking_tx(&key(3), 0, U256::ZERO, amt.to_vec())).unwrap();
        let b = bft_step(&chain, 5, &[1, 2, 3, 4], vec![]);
        let before = bal(&chain);
        let v3 = stake_of(&chain, 3);
        assert_eq!((v3.staked, v3.unbonding_amount), (unm(800), unm(200)));
        assert_eq!(v3.unbonding_at, b.header.timestamp + 1_000);
        // Not yet.
        bft_step(&chain, 500, &[1, 2, 3, 4], vec![]);
        assert_eq!(stake_of(&chain, 3).unbonding_amount, unm(200));
        assert_eq!(bal(&chain), before);
        // Matured: released to the balance.
        bft_step(&chain, 600, &[1, 2, 3, 4], vec![]);
        let v3 = stake_of(&chain, 3);
        assert!(v3.unbonding_amount.is_zero());
        assert_eq!(bal(&chain), before + unm(200));
    }

    #[test]
    fn active_set_is_top_n_by_stake() {
        let params = StakingParams { max_validators: 2, ..test_params() };
        let chain = bft_chain(&[1000, 3000, 2000], params);
        let set = chain.validator_snapshot(1).unwrap().unwrap();
        let mut keys: Vec<[u8; 32]> = set.iter().map(|e| e.pubkey).collect();
        keys.sort();
        assert_eq!(keys, vec![pk(2), pk(3)], "the two largest stakes");
    }

    #[test]
    fn bft_data_is_committed_by_the_header() {
        let a = bft_chain(&[1000, 1000, 1000, 1000], test_params());
        let b = bft_chain(&[1000, 1000, 1000, 1000], test_params());
        bft_step(&a, 5, &[], vec![]);
        let blk1 = a.blocks().get_block_by_number(1).unwrap().unwrap();
        b.bft_commit_block(&blk1, address_of(&key(1)), b"cert").unwrap();
        let staker = address_of(&key(1));
        let data = BftData {
            last_commit: Bytes::from_static(b"cert"),
            last_commit_signers: vec![B256::from(pk(1)), B256::from(pk(2)), B256::from(pk(3))],
            evidence: vec![],
        };
        let ts = a.head_timestamp().unwrap() + 5;
        let mut block = a.bft_build_block(staker, ts, 0, data).unwrap();
        b.bft_verify_block(&block, staker, Some(ts)).unwrap();
        // Dropping a signer (to dodge or frame liveness) breaks the commitment.
        block.bft.as_mut().unwrap().last_commit_signers.pop();
        let err = b.bft_verify_block(&block, staker, Some(ts)).unwrap_err();
        assert!(matches!(err, ConsensusError::InvalidHeader { field: "ommers_hash", .. }), "{err}");
        // A BFT block needs its data; a PoS import must not carry any.
        let mut bare = block.clone();
        bare.bft = None;
        assert!(b.bft_verify_block(&bare, staker, Some(ts)).is_err());
        assert!(b.import_block_at(block, ts).is_err());
    }
}

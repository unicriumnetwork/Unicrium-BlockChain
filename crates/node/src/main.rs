//! Unicrium node binary.

mod config;
mod keystore;
mod snapshot;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use unicrium_consensus::{Chain, GenesisConfig, ValidatorSet};
use unicrium_mempool::Mempool;
use unicrium_p2p::{Command as P2pCommand, Event as P2pEvent, GossipMessage};
use unicrium_storage::{BlockStore, Database, StateDb};

use crate::config::NodeConfig;
use crate::keystore::ValidatorKey;

#[derive(Parser)]
#[command(name = "unicrium", version, about = "Unicrium L1 node")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize the data dir and genesis state.
    Init {
        #[arg(long, default_value = "./config.toml")]
        config: PathBuf,
    },
    /// Run the node.
    Run {
        #[arg(long, default_value = "./config.toml")]
        config: PathBuf,
    },
    /// Print this node's validator address.
    Address {
        #[arg(long, default_value = "./config.toml")]
        config: PathBuf,
    },
    /// Print this node's BFT consensus key (Ed25519 pubkey + Malachite
    /// address), creating it if absent. The pubkey is what a staker
    /// registers in its stake transaction.
    ConsensusKey {
        #[arg(long, default_value = "./config.toml")]
        config: PathBuf,
    },
    /// Write a state snapshot of a stopped node's database (or a copy of one) to a file.
    Snapshot {
        #[arg(long, default_value = "./config.toml")]
        config: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Start a fresh node from a state snapshot (made with `snapshot` or downloaded), instead of
    /// replaying the chain from genesis. The data dir's db must be empty.
    StateSync {
        #[arg(long, default_value = "./config.toml")]
        config: PathBuf,
        /// The snapshot file.
        #[arg(long)]
        file: PathBuf,
        /// Hash of the snapshot's block from a source you trust (e.g. the explorer).
        #[arg(long)]
        trusted_hash: Option<String>,
        /// Import without a trusted hash (trusts whoever gave you the file).
        #[arg(long, default_value_t = false)]
        allow_untrusted: bool,
    },
    /// Export the full current world state as a snapshot genesis (BFT migration).
    ExportGenesis {
        #[arg(long, default_value = "./config.toml")]
        config: PathBuf,
        #[arg(long, default_value = "./snapshot-genesis.json")]
        out: PathBuf,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Init { config } => cmd_init(config),
        Commands::Run { config } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(cmd_run(config))
        }
        Commands::Address { config } => cmd_address(config),
        Commands::ConsensusKey { config } => cmd_consensus_key(config),
        Commands::ExportGenesis { config, out } => cmd_export_genesis(config, out),
        Commands::Snapshot { config, out } => {
            let cfg = load_config(&config)?;
            let g = load_genesis(&cfg)?;
            g.apply_chain_id();
            let h = snapshot::export(&cfg.data_dir.join("db"), &out)?;
            println!("snapshot of block {} ({}) written to {}: {:?}", h.height, h.block_hash, out.display(), h.counts);
            Ok(())
        }
        Commands::StateSync { config, file, trusted_hash, allow_untrusted } => {
            let cfg = load_config(&config)?;
            let g = load_genesis(&cfg)?;
            let trusted = trusted_hash.map(|h| h.parse::<alloy_primitives::B256>()).transpose().context("--trusted-hash must be a 32-byte hex hash")?;
            snapshot::import(&cfg.data_dir.join("db"), &g, &file, trusted, allow_untrusted)?;
            Ok(())
        }
    }
}

fn load_config(path: &PathBuf) -> Result<NodeConfig> {
    if path.exists() {
        NodeConfig::load(path)
    } else {
        tracing::warn!("config {} not found, using defaults", path.display());
        Ok(NodeConfig::default())
    }
}

fn load_genesis(cfg: &NodeConfig) -> Result<GenesisConfig> {
    Ok(if cfg.genesis.exists() {
        serde_json::from_str::<GenesisConfig>(&std::fs::read_to_string(&cfg.genesis)?)?
    } else {
        GenesisConfig::default()
    })
}

fn open_db(cfg: &NodeConfig) -> Result<(StateDb, BlockStore)> {
    let db = Database::open(cfg.data_dir.join("db"))
        .context("opening database")?;
    Ok((StateDb::new(db.clone()), BlockStore::new(db)))
}

fn cmd_init(config: PathBuf) -> Result<()> {
    let cfg = load_config(&config)?;
    std::fs::create_dir_all(&cfg.data_dir)?;

    let (state, blocks) = open_db(&cfg)?;

    // Validator key (creates one if absent).
    let key_path = ValidatorKey::default_path(&cfg.data_dir);
    let key = ValidatorKey::load_or_create(&key_path)?;
    tracing::info!("validator address: {}", key.address());

    // Genesis.
    let genesis_cfg = if cfg.genesis.exists() {
        let raw = std::fs::read_to_string(&cfg.genesis)?;
        serde_json::from_str::<GenesisConfig>(&raw)?
    } else {
        tracing::warn!("genesis file not found, using empty default genesis");
        GenesisConfig::default()
    };

    match genesis_cfg.initialize(&state, &blocks) {
        Ok(block) => tracing::info!("genesis initialized, hash = {:?}", block.hash()),
        Err(unicrium_consensus::ConsensusError::GenesisExists) => {
            tracing::info!("genesis already initialized")
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn cmd_address(config: PathBuf) -> Result<()> {
    let cfg = load_config(&config)?;
    let key_path = ValidatorKey::default_path(&cfg.data_dir);
    let key = ValidatorKey::load_or_create(&key_path)?;
    println!("{}", key.address());
    Ok(())
}

fn cmd_consensus_key(config: PathBuf) -> Result<()> {
    let cfg = load_config(&config)?;
    let path = unicrium_bft::node::consensus_key_path(&cfg.bft, &cfg.data_dir);
    let key = unicrium_bft::node::load_or_create_consensus_key(&path)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let pk = key.public_key();
    println!(
        "{}",
        serde_json::json!({
            "pubkey": format!("0x{}", hex::encode(pk.as_bytes())),
            "address": unicrium_bft::Address::from_public_key(&pk).to_string(),
            "key_file": path.display().to_string(),
        })
    );
    Ok(())
}

async fn cmd_run(config: PathBuf) -> Result<()> {
    let cfg = load_config(&config)?;
    std::fs::create_dir_all(&cfg.data_dir)?;

    let (state, blocks) = open_db(&cfg)?;

    // Always load genesis config to set the runtime chain id (genesis-driven).
    let genesis_cfg = if cfg.genesis.exists() {
        serde_json::from_str::<GenesisConfig>(&std::fs::read_to_string(&cfg.genesis)?)?
    } else {
        GenesisConfig::default()
    };
    genesis_cfg.apply_chain_id();

    // Ensure genesis exists.
    if blocks.genesis_hash().ok().flatten().is_none() {
        genesis_cfg.initialize(&state, &blocks)?;
        tracing::info!("genesis initialized at startup");
    }

    let key_path = ValidatorKey::default_path(&cfg.data_dir);
    let key = ValidatorKey::load_or_create(&key_path)?;
    if cfg.consensus == config::ConsensusMode::Bft {
        // Under BFT this secp256k1 key only seals legacy PoS blocks; the consensus key (consensus.key) votes.
        tracing::debug!("legacy PoS key address (unused under BFT): {}", key.address());
    } else {
        tracing::info!("node validator address: {}", key.address());
    }
    match unicrium_types::PQ_FORK_HEIGHT {
        u64::MAX => tracing::info!("hard fork PQ-1 (ML-DSA precompiles 0x0d01, EIP-8355 0x12-0x14): not scheduled"),
        h => tracing::info!("hard fork PQ-1 (ML-DSA precompiles 0x0d01, EIP-8355 0x12-0x14) activates at block {h}"),
    }
    match unicrium_types::FAIR_FORK_HEIGHT {
        u64::MAX => tracing::info!("hard fork FAIR-1 (stake-weighted proposer, 1,000-block downtime window): not scheduled"),
        h => tracing::info!("hard fork FAIR-1 (stake-weighted proposer, 1,000-block downtime window) activates at block {h}"),
    }
    match unicrium_types::FUND_FORK_HEIGHT {
        u64::MAX => tracing::info!("hard fork FUND-1 (protocol pools paid to the founder wallets): not scheduled"),
        h => tracing::info!("hard fork FUND-1 (protocol pools paid to the founder wallets) activates at block {h}"),
    }

    let mempool = Arc::new(Mempool::new(state.clone()));

    // Build the validator set from genesis (if present), then immediately
    // refresh it from the staking layer so the active set always reflects
    // current stake (genesis bootstrap stakes + any later stake/unstake).
    let validators = build_validator_set(&cfg)?;
    let chain = Chain::new(state, blocks, mempool.clone(), validators);
    // Consensus-critical: jail/slash/unbonding rules and active-set size.
    chain.set_staking_params(genesis_cfg.staking_params());
    chain
        .rebuild_validator_set()
        .context("rebuilding validator set from staking records")?;

    // Start p2p.
    let listen: unicrium_p2p::Multiaddr = cfg
        .p2p_addr
        .parse()
        .context("parsing p2p listen address")?;
    let mut net = unicrium_p2p::start(listen, cfg.data_dir.join("node.key")).context("starting p2p")?;
    tracing::info!("local peer id: {}", net.local_peer_id);

    for boot in &cfg.bootnodes {
        if let Ok(addr) = boot.parse::<unicrium_p2p::Multiaddr>() {
            let _ = net.commands.send(P2pCommand::Dial(addr)).await;
        }
    }

    // Periodic peer reconnection: every 30s, re-dial all configured bootnodes.
    // libp2p ignores dials to already-connected peers (no-op), but reconnects
    // any that have dropped. This keeps the mesh resilient across restarts and
    // transient network failures without manual intervention.
    {
        let reconnect_cmds = net.commands.clone();
        let bootnodes = cfg.bootnodes.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                for boot in &bootnodes {
                    if let Ok(addr) = boot.parse::<unicrium_p2p::Multiaddr>() {
                        let _ = reconnect_cmds.send(P2pCommand::Dial(addr)).await;
                    }
                }
            }
        });
    }

    // Start RPC.
    let rpc_chain = chain.clone();
    let rpc_handle = unicrium_rpc::serve(rpc_chain, cfg.rpc_addr)
        .await
        .context("starting rpc server")?;
    tracing::info!("JSON-RPC listening on {}", cfg.rpc_addr);

    // Block production timer (validators only).
    let producer_chain = chain.clone();
    let producer_cmds = net.commands.clone();
    let proposer_addr = key.address();
    // Seals every block this node produces.
    let signing_key = key.signing_key().clone();
    let bft_mode = cfg.consensus == config::ConsensusMode::Bft;
    // Under BFT, Malachite proposes, decides and syncs blocks; the PoS
    // producer and block gossip stay off (tx gossip keeps running).
    let is_validator = cfg.validator && !bft_mode;

    // Gossip locally-submitted transactions to peers so every validator's
    // mempool -- and thus its block producer -- sees them, not just the RPC node.
    {
        let (txg_tx, mut txg_rx) = tokio::sync::mpsc::unbounded_channel();
        chain.set_tx_gossip(txg_tx);
        let txg_cmds = net.commands.clone();
        tokio::spawn(async move {
            while let Some(tx) = txg_rx.recv().await {
                let _ = txg_cmds
                    .send(P2pCommand::Publish(GossipMessage::NewTransaction(Box::new(tx))))
                    .await;
            }
        });
    }

    // Highest head a peer reported, and when (unix secs). The producer won't
    // build on a head it knows is behind: a node that is still syncing (e.g.
    // after a restart or a fresh data dir) would otherwise produce its own
    // blocks at heights the network already has, and fork.
    let peer_head = Arc::new(PeerHead::default());

    let producer_peer_head = peer_head.clone();
    let producer = tokio::spawn(async move {
        // Periodic catch-up: every few seconds ask all peers for their head, so
        // a node that missed a gossiped block (or fell behind) re-syncs instead
        // of staying stuck. Gossip alone is best-effort; this is the backstop.
        let mut sync_tick = tokio::time::interval(Duration::from_secs(8));
        sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        if !is_validator {
            if !bft_mode {
                tracing::info!("node is not a validator; not producing blocks");
            }
            return;
        }
        let mut last_wait_logged: Option<u64> = None;
        loop {
            let interval = producer_chain
                .next_interval_ms()
                .unwrap_or(1000);
            // Sleep for the computed interval, but wake early if a transaction
            // arrives — so a tx submitted during an idle period is mined in
            // sub-second time instead of waiting out the full idle interval.
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(interval)) => {}
                _ = producer_chain.wait_for_work() => {
                    tracing::debug!("woken early by new transaction");
                }
                _ = sync_tick.tick() => {
                    // Periodic head probe to all peers; "peer ahead" handling
                    // in the gossip task will pull any missing blocks.
                    let _ = producer_cmds
                        .send(P2pCommand::SyncRequestAll {
                            request: unicrium_p2p::SyncRequest::GetHead,
                        })
                        .await;
                    continue;
                }
            }

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);

            // Don't extend a head we know is stale; let sync catch up first.
            let local_head = producer_chain.head_number().unwrap_or(0);
            if let Some(remote) = producer_peer_head.fresh_above(local_head, now) {
                if last_wait_logged != Some(remote) {
                    tracing::info!(
                        "not producing: peer head {remote} > local {local_head}, waiting for sync"
                    );
                    last_wait_logged = Some(remote);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }

            // Exactly one round is open at a time: the window `now` falls in
            // (see unicrium_consensus::slot). Round 0 is the primary; if it
            // doesn't produce within ROUND_TIMEOUT_SECS the next window's
            // proposer takes over, giving liveness when one is offline.
            let parent_ts = producer_chain.head_timestamp().unwrap_or(now);
            let round = match unicrium_consensus::slot::proposable_round(parent_ts, now) {
                Some(r) => r,
                None => {
                    // In the guard band at the end of a window: wait for the next.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
            };
            match producer_chain.proposer_at_round(round) {
                Ok(Some(p)) if p == proposer_addr => {}
                Ok(None) => {} // no validator set: anyone may produce
                _ => {
                    // Not our window; wait and recheck.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
            }

            match producer_chain.produce_block(&signing_key, now, round) {
                Ok(block) => {
                    tracing::info!(
                        "produced block #{} ({} txs)",
                        block.header.number,
                        block.transactions.len()
                    );
                    let msg = GossipMessage::NewBlock(Box::new(block));
                    let _ = producer_cmds.send(P2pCommand::Publish(msg)).await;
                }
                Err(e) => tracing::warn!("block production failed: {e}"),
            }
        }
    });

    // Gossip + sync event loop.
    let gossip_chain = chain.clone();
    let sync_cmds = net.commands.clone();
    let sync_peer_head = peer_head;
    let gossip = tokio::spawn(async move {
        while let Some(evt) = net.events.recv().await {
            match evt {
                P2pEvent::Message(GossipMessage::NewBlock(_)) if bft_mode => {}
                P2pEvent::Message(GossipMessage::NewBlock(block)) => {
                    let number = block.header.number;
                    match gossip_chain.import_block(*block) {
                        Ok(_) => tracing::info!("imported block #{number} from peer"),
                        Err(e) => {
                            log_rejected_block("rejected peer block", number, &e);
                            // A block from beyond our head (gossip can deliver
                            // N+1 before N during bursts) means a peer is ahead:
                            // record it so the producer stops building on our
                            // stale head, and fetch the gap right away instead of
                            // waiting for the 8 s sync tick. Producing in that
                            // gap is how blocks 105/106 forked on 2026-11-23.
                            let local = gossip_chain.head_number().unwrap_or(0);
                            if number > local + 1 {
                                sync_peer_head.record(number);
                                let _ = sync_cmds
                                    .send(P2pCommand::SyncRequestAll {
                                        request: unicrium_p2p::SyncRequest::GetHead,
                                    })
                                    .await;
                            }
                        }
                    }
                }
                P2pEvent::Message(GossipMessage::NewTransaction(tx)) => {
                    match gossip_chain.mempool().add_transaction(*tx) {
                        Ok(_) => gossip_chain.notify_wake(),
                        Err(e) => tracing::debug!("rejected peer tx: {e}"),
                    }
                }
                P2pEvent::PeerConnected(peer) if bft_mode => {
                    tracing::info!("peer connected: {peer}");
                }
                P2pEvent::PeerConnected(peer) => {
                    tracing::info!("peer connected: {peer}");
                    // Kick off sync: ask the new peer for its head.
                    let _ = sync_cmds
                        .send(P2pCommand::SyncRequest {
                            peer,
                            request: unicrium_p2p::SyncRequest::GetHead,
                        })
                        .await;
                }
                P2pEvent::Listening(addr) => {
                    tracing::info!("p2p listening on {addr}");
                }
                P2pEvent::SyncRequest { peer, request, channel } => {
                    use unicrium_p2p::{SyncRequest, SyncResponse};
                    let response = match request {
                        SyncRequest::GetHead => {
                            let n = gossip_chain.head_number().unwrap_or(0);
                            SyncResponse::Head { number: n }
                        }
                        // BFT nodes sync over the consensus network and ignore these blocks themselves
                        SyncRequest::GetBlocks { .. } if bft_mode => SyncResponse::Blocks(Vec::new()),
                        SyncRequest::GetBlocks { from, to } => {
                            let capped_to =
                                to.min(from.saturating_add(unicrium_p2p::MAX_BLOCKS_PER_RESPONSE - 1));
                            let blocks = gossip_chain.blocks_in_range(from, capped_to);
                            // Stay under the codec's response size limit.
                            SyncResponse::Blocks(unicrium_p2p::cap_sync_blocks(blocks))
                        }
                    };
                    let _ = sync_cmds
                        .send(P2pCommand::SyncReply { channel, response })
                        .await;
                    let _ = peer;
                }
                P2pEvent::SyncResponse { .. } if bft_mode => {}
                P2pEvent::SyncResponse { peer, response } => {
                    use unicrium_p2p::{SyncRequest, SyncResponse};
                    match response {
                        SyncResponse::Head { number } => {
                            sync_peer_head.record(number);
                            let local = gossip_chain.head_number().unwrap_or(0);
                            if number > local {
                                tracing::info!(
                                    "peer ahead ({number} > {local}), requesting blocks"
                                );
                                let _ = sync_cmds
                                    .send(P2pCommand::SyncRequest {
                                        peer,
                                        request: SyncRequest::GetBlocks {
                                            from: local + 1,
                                            to: number,
                                        },
                                    })
                                    .await;
                            }
                        }
                        SyncResponse::Blocks(blocks) => {
                            let mut applied = 0u64;
                            let mut last = gossip_chain.head_number().unwrap_or(0);
                            for b in blocks {
                                let number = b.header.number;
                                match gossip_chain.import_block(b) {
                                    Ok(_) => {
                                        applied += 1;
                                        last = gossip_chain.head_number().unwrap_or(last);
                                    }
                                    Err(e) => {
                                        log_rejected_block("sync import stopped", number, &e);
                                        break;
                                    }
                                }
                            }
                            if applied > 0 {
                                tracing::info!("synced {applied} blocks (head now {last})");
                                // Ask again in case the peer has even more.
                                let _ = sync_cmds
                                    .send(P2pCommand::SyncRequest {
                                        peer,
                                        request: SyncRequest::GetHead,
                                    })
                                    .await;
                            }
                        }
                    }
                }
            }
        }
    });

    // Periodic state snapshots for other nodes (`snapshot_interval` > 0 and `snapshot_dir` set).
    if let (true, Some(dir)) = (cfg.snapshot_interval > 0, cfg.snapshot_dir.clone()) {
        let (snap_chain, every, keep) = (chain.clone(), cfg.snapshot_interval, cfg.snapshot_keep);
        tokio::spawn(async move {
            let mut last = std::fs::read(dir.join("latest.json")).ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|j| j["height"].as_u64()).unwrap_or(0);
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let Ok(head) = snap_chain.head_number() else { continue };
                if head < last + every { continue; }
                let (c, d) = (snap_chain.clone(), dir.clone());
                match tokio::task::spawn_blocking(move || snapshot::make_periodic(&c, &d, keep)).await {
                    Ok(Ok(h)) => { last = h.height; tracing::info!(height = h.height, "state snapshot written"); }
                    Ok(Err(e)) => { last = head; tracing::warn!("state snapshot failed: {e:#}"); }
                    Err(e) => { last = head; tracing::warn!("state snapshot task failed: {e}"); }
                }
            }
        });
    }

    // BFT consensus engine + app.
    let bft = if bft_mode {
        let ck = unicrium_bft::node::consensus_key_path(&cfg.bft, &cfg.data_dir);
        match unicrium_bft::node::load_or_create_consensus_key(&ck) {
            Ok(k) => {
                let pk = format!("0x{}", hex::encode(k.public_key().as_bytes()));
                if cfg.bft.validator {
                    tracing::info!("BFT role: validator, signing with consensus key {pk} (votes count once this key is registered with a stake)");
                } else {
                    tracing::info!("BFT role: full node (not signing); consensus key {pk}");
                }
            }
            Err(e) => tracing::warn!("consensus key {}: {e}", ck.display()),
        }
        let (c, g, b, d) = (chain.clone(), genesis_cfg.clone(), cfg.bft.clone(), cfg.data_dir.clone());
        Some(tokio::spawn(async move { unicrium_bft::run(c, g, b, d).await }))
    } else {
        None
    };

    tracing::info!("Unicrium node running ({:?} consensus). Ctrl-C to stop.", cfg.consensus);
    match bft {
        Some(task) => {
            tokio::select! {
                r = tokio::signal::ctrl_c() => { r?; }
                r = task => {
                    // The consensus app stopped (e.g. repeated commit
                    // failures): exit non-zero so the supervisor restarts us.
                    producer.abort();
                    gossip.abort();
                    let _ = rpc_handle.stop();
                    return match r {
                        Ok(Ok(())) => Err(anyhow::anyhow!("BFT consensus stopped")),
                        Ok(Err(e)) => Err(anyhow::anyhow!("BFT consensus failed: {e}")),
                        Err(e) => Err(anyhow::anyhow!("BFT consensus task panicked: {e}")),
                    };
                }
            }
        }
        None => tokio::signal::ctrl_c().await?,
    }
    tracing::info!("shutting down");

    producer.abort();
    gossip.abort();
    let _ = rpc_handle.stop();
    Ok(())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Best head height reported by any peer, with the time it was reported.
#[derive(Default)]
struct PeerHead {
    number: AtomicU64,
    seen_at: AtomicU64,
}

impl PeerHead {
    /// Peer reports older than this are ignored, so a peer that went away
    /// (or reset) can't stall production forever.
    const FRESH_SECS: u64 = 20;

    fn record(&self, number: u64) {
        let now = unix_now();
        // Keep the highest fresh report; replace a stale one outright.
        if now.saturating_sub(self.seen_at.load(Ordering::Relaxed)) > Self::FRESH_SECS
            || number >= self.number.load(Ordering::Relaxed)
        {
            self.number.store(number, Ordering::Relaxed);
            self.seen_at.store(now, Ordering::Relaxed);
        }
    }

    /// The reported peer head if it is fresh and above `local`.
    fn fresh_above(&self, local: u64, now: u64) -> Option<u64> {
        let number = self.number.load(Ordering::Relaxed);
        let fresh = now.saturating_sub(self.seen_at.load(Ordering::Relaxed)) <= Self::FRESH_SECS;
        (fresh && number > local).then_some(number)
    }
}

/// A block that doesn't extend our head by one (an old block from an
/// overlapping sync batch, or one we already have) is routine; anything else
/// — wrong parent, wrong proposer, state mismatch — means a peer disagrees
/// with us about the chain, which is how a fork shows up, so make it visible.
fn log_rejected_block(what: &str, number: u64, e: &unicrium_consensus::ConsensusError) {
    if matches!(e, unicrium_consensus::ConsensusError::BadNumber { .. }) {
        tracing::debug!("{what} #{number}: {e}");
    } else {
        tracing::warn!("{what} #{number}: {e}");
    }
}

fn build_validator_set(cfg: &NodeConfig) -> Result<ValidatorSet> {
    if cfg.genesis.exists() {
        let genesis: GenesisConfig =
            serde_json::from_str(&std::fs::read_to_string(&cfg.genesis)?)?;
        Ok(ValidatorSet::from_validators(genesis.validators))
    } else {
        Ok(ValidatorSet::new())
    }
}


fn cmd_export_genesis(config: PathBuf, out: PathBuf) -> Result<()> {
    use alloy_primitives::{Address, Bytes, U256};
    use std::collections::BTreeMap;
    use unicrium_consensus::{GenesisAccount, GenesisAccountState, Validator};
    use unicrium_storage::cf;
    use unicrium_types::Account;

    let cfg = load_config(&config)?;
    let (state, blocks) = open_db(&cfg)?;
    let db = state.database();
    let head = blocks.head_number().context("reading head")?;
    let empty_code_hash = alloy_primitives::keccak256([]);

    let mut storage: BTreeMap<Address, BTreeMap<U256, U256>> = BTreeMap::new();
    for (k, v) in db.iter_cf(cf::STORAGE)? {
        if k.len() == 52 && v.len() == 32 {
            let addr = Address::from_slice(&k[..20]);
            let slot = U256::from_be_slice(&k[20..]);
            let val = U256::from_be_slice(&v);
            storage.entry(addr).or_default().insert(slot, val);
        }
    }

    let mut alloc: BTreeMap<Address, GenesisAccount> = BTreeMap::new();
    let mut n_contracts = 0usize;
    for (k, v) in db.iter_cf(cf::ACCOUNTS)? {
        if k.len() != 20 {
            continue;
        }
        let addr = Address::from_slice(&k[..]);
        let acct: Account = serde_json::from_slice(&v).context("decoding account")?;
        let code = if acct.code_hash != empty_code_hash {
            n_contracts += 1;
            state.get_code(&acct.code_hash)?
        } else {
            Bytes::new()
        };
        let st = GenesisAccountState {
            balance: acct.balance,
            nonce: acct.nonce,
            code,
            storage: storage.remove(&addr).unwrap_or_default(),
        };
        alloc.insert(addr, GenesisAccount::Full(st));
    }

    let validators: Vec<Validator> = state
        .all_stakes()?
        .into_iter()
        .filter(|(_, info)| !info.staked.is_zero() && !info.jailed)
        .map(|(address, info)| Validator { address, stake: info.staked })
        .collect();

    let base = if cfg.genesis.exists() {
        serde_json::from_str::<GenesisConfig>(&std::fs::read_to_string(&cfg.genesis)?)?
    } else {
        GenesisConfig::default()
    };

    let n_accounts = alloc.len();
    let n_validators = validators.len();
    let stakes: BTreeMap<Address, unicrium_types::StakeInfo> =
        state.all_stakes()?.into_iter().collect();
    let genesis = GenesisConfig {
        chain_id: base.chain_id,
        timestamp: base.timestamp,
        extra_data: base.extra_data,
        alloc,
        validators,
        stakes,
        bft: base.bft,
        // Keep the original emission origin across re-genesis.
        emission_start: Some(base.emission_start.unwrap_or(base.timestamp)),
    };

    std::fs::write(&out, serde_json::to_string_pretty(&genesis)?)?;
    println!(
        "snapshot-genesis: {} hesap ({} kontrat), {} validator, chain_id {} @ head {} -> {}",
        n_accounts, n_contracts, n_validators, genesis.chain_id, head, out.display()
    );
    Ok(())
}

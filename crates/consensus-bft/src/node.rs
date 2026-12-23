//! Start the Malachite engine for a Unicrium node and run the app on it.

use std::path::{Path, PathBuf};

use malachitebft_app_channel::app::types::codec::Codec;
use malachitebft_app_channel::app::types::Keypair;
use malachitebft_app_channel::{
    ConsensusContext, EngineBuilder, NetworkContext, NetworkIdentity, RequestContext, SyncContext,
    WalContext,
};
use malachitebft_signing::Signer;
use tracing::info;

use unicrium_consensus::{Chain, GenesisConfig};

use crate::app::{self, State};
use crate::codec::proto::ProtobufCodec;
use crate::config::{BftConfig, EngineConfig};
use crate::{Address, Ed25519Signer, Ed25519Verifier, PrivateKey, UnicriumContext};

/// Load the Ed25519 consensus key (32 raw bytes, hex) or create one.
pub fn load_or_create_consensus_key(path: &Path) -> eyre::Result<PrivateKey> {
    if path.exists() {
        let hex_str = std::fs::read_to_string(path)?;
        let bytes = hex::decode(hex_str.trim().trim_start_matches("0x"))?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| eyre::eyre!("consensus key {} is not 32 bytes", path.display()))?;
        return Ok(PrivateKey::from(arr));
    }
    let key = PrivateKey::generate(rand::thread_rng());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, hex::encode(key.inner().to_bytes()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(key)
}

/// Default location of the consensus key inside the node's data dir.
pub fn consensus_key_path(cfg: &BftConfig, data_dir: &Path) -> PathBuf {
    cfg.key_file
        .clone()
        .unwrap_or_else(|| data_dir.join("consensus.key"))
}

/// Run BFT consensus for `chain` until the engine stops or the app fails.
pub async fn run(chain: Chain, genesis: GenesisConfig, cfg: BftConfig, data_dir: PathBuf) -> eyre::Result<()> {
    let key = load_or_create_consensus_key(&consensus_key_path(&cfg, &data_dir))?;
    let public_key = key.public_key();
    let address = Address::from_public_key(&public_key);
    let moniker = cfg.moniker.clone().unwrap_or_else(|| address.to_string());
    info!(%address, pubkey = %hex::encode(public_key.as_bytes()), "BFT consensus identity");

    // The libp2p identity is derived from the consensus key so the peer id
    // stays stable across restarts.
    let keypair = Keypair::ed25519_from_bytes(key.inner().to_bytes())
        .map_err(|e| eyre::eyre!("network keypair: {e}"))?;
    let signer = Ed25519Signer::new(key.clone());

    let identity = if cfg.validator {
        let peer_id = keypair.public().to_peer_id().to_bytes();
        let proof = signer
            .sign_validator_proof(public_key.as_bytes().to_vec(), peer_id)
            .await
            .map_err(|e| eyre::eyre!("validator proof: {e:?}"))?;
        let proof_bytes = ProtobufCodec.encode(&proof)?;
        NetworkIdentity::new_validator(moniker.clone(), keypair, address.to_string(), proof_bytes)
    } else {
        NetworkIdentity::new(moniker.clone(), keypair, None)
    };

    let engine_cfg = EngineConfig::from_bft(&cfg, moniker)?;
    let wal_path = data_dir.join("bft").join("wal").join("consensus.wal");
    std::fs::create_dir_all(wal_path.parent().expect("has parent"))?;

    let consensus = if cfg.validator {
        ConsensusContext::new_validator(address, Box::new(Ed25519Verifier), Box::new(Ed25519Signer::new(key.clone())))
    } else {
        ConsensusContext::new_full_node(address, Box::new(Ed25519Verifier))
    };

    let (mut channels, _engine) = EngineBuilder::new(UnicriumContext::new(), engine_cfg)
        .with_default_wal(WalContext::new(wal_path, ProtobufCodec))
        .with_default_network(NetworkContext::new(identity, ProtobufCodec))
        .with_default_consensus(consensus)
        .with_default_sync(SyncContext::new(ProtobufCodec))
        .with_default_request(RequestContext::new(100))
        .build()
        .await?;

    if let Some(addr) = cfg.gateway_addr.as_deref() {
        let addr = addr.parse().map_err(|e| eyre::eyre!("gateway_addr {addr}: {e}"))?;
        crate::gateway::spawn(addr, chain.clone(), genesis.chain_id, channels.events.clone(), channels.network.clone());
    }

    let mut state = State::new(chain, genesis, signer, address, cfg.max_idle(), cfg.finalize_wait());
    app::run(&mut state, &mut channels).await
}

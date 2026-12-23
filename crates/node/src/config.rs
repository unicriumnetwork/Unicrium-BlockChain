//! Node configuration, loaded from a TOML file with sane defaults.

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConfig {
    /// Directory for the database and validator key.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,

    /// JSON-RPC listen address.
    #[serde(default = "default_rpc_addr")]
    pub rpc_addr: SocketAddr,

    /// libp2p listen multiaddress.
    #[serde(default = "default_p2p_addr")]
    pub p2p_addr: String,

    /// Bootstrap peers to dial on startup.
    #[serde(default)]
    pub bootnodes: Vec<String>,

    /// Whether this node should produce blocks (i.e. is a validator).
    #[serde(default)]
    pub validator: bool,

    /// Path to the genesis config JSON.
    #[serde(default = "default_genesis_path")]
    pub genesis: PathBuf,

    /// Consensus engine: "pos" (round-window proposer, default) or "bft"
    /// (Malachite; see the `[bft]` section).
    #[serde(default)]
    pub consensus: ConsensusMode,

    /// BFT consensus settings, used when `consensus = "bft"`.
    #[serde(default)]
    pub bft: unicrium_bft::BftConfig,

    /// Write a state snapshot every this many blocks (0 = off), for other nodes to start from
    /// (`unicrium state-sync`). Files go to `snapshot_dir`; the newest `snapshot_keep` are kept.
    #[serde(default)]
    pub snapshot_interval: u64,
    #[serde(default)]
    pub snapshot_dir: Option<PathBuf>,
    #[serde(default = "default_snapshot_keep")]
    pub snapshot_keep: usize,
}

fn default_snapshot_keep() -> usize {
    2
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsensusMode {
    #[default]
    Pos,
    Bft,
}

impl Default for NodeConfig {
    fn default() -> Self {
        NodeConfig {
            data_dir: default_data_dir(),
            rpc_addr: default_rpc_addr(),
            p2p_addr: default_p2p_addr(),
            bootnodes: Vec::new(),
            validator: false,
            genesis: default_genesis_path(),
            consensus: ConsensusMode::Pos,
            bft: unicrium_bft::BftConfig::default(),
            snapshot_interval: 0,
            snapshot_dir: None,
            snapshot_keep: default_snapshot_keep(),
        }
    }
}

impl NodeConfig {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let contents = std::fs::read_to_string(path)?;
        let cfg = toml::from_str(&contents)?;
        Ok(cfg)
    }
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("./unicrium-data")
}

fn default_rpc_addr() -> SocketAddr {
    "127.0.0.1:8545".parse().unwrap()
}

fn default_p2p_addr() -> String {
    "/ip4/0.0.0.0/tcp/30303".into()
}

fn default_genesis_path() -> PathBuf {
    PathBuf::from("./genesis.json")
}

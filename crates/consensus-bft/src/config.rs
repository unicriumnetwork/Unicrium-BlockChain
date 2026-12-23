// Derived from Malachite (https://github.com/circlefin/malachite, commit 8ee5d998), Copyright Circle Internet Group, Inc.,
// licensed under Apache-2.0 (third_party/malachite/LICENSE). Modified by Unicrium (2025-2026).

//! Node-level BFT settings (the `[bft]` section of the node config) and the
//! Malachite engine configuration built from them.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use malachitebft_app_channel::app::config::{
    ConsensusConfig, NodeConfig, P2pConfig, ValuePayload, ValueSyncConfig,
};

/// `[bft]` section of the Unicrium node config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BftConfig {
    /// libp2p listen address of the consensus network (separate from the
    /// node's tx/block gossip network).
    #[serde(default = "default_listen_addr")]
    pub listen_addr: String,
    /// Consensus peers to keep connected (multiaddrs).
    #[serde(default)]
    pub persistent_peers: Vec<String>,
    /// With an empty mempool, how long to wait before starting the next
    /// height (and so proposing an empty block). A transaction arriving
    /// earlier starts it immediately.
    #[serde(default = "default_max_idle_secs")]
    pub max_idle_secs: u64,
    /// Human-readable node name in consensus logs.
    #[serde(default)]
    pub moniker: Option<String>,
    /// Ed25519 consensus key file; default `<data_dir>/consensus.key`.
    #[serde(default)]
    pub key_file: Option<PathBuf>,
    /// Participate as a validator (sign votes/proposals). A node whose key is
    /// not in the validator set simply follows.
    #[serde(default = "default_true")]
    pub validator: bool,
    /// After a height is decided, keep collecting precommits until this many milliseconds after the
    /// height started, and put them in the commit certificate (Malachite's "target time"). Without it
    /// the certificate closes as soon as 2/3 have signed, so a validator that is slower than the
    /// others (a phone behind a sentry) is never in it and is jailed for downtime although it signs.
    /// Node-local: no consensus rule changes. 0 turns it off.
    #[serde(default = "default_finalize_wait_ms")]
    pub finalize_wait_ms: u64,
    /// Listen address (e.g. "0.0.0.0:27300") of the light validator gateway, through which a
    /// device that cannot run libp2p (an ESP32) votes with its own key. Off when unset.
    #[serde(default)]
    pub gateway_addr: Option<String>,
}

fn default_listen_addr() -> String {
    "/ip4/0.0.0.0/tcp/27000".into()
}
fn default_max_idle_secs() -> u64 {
    60
}
fn default_true() -> bool {
    true
}
fn default_finalize_wait_ms() -> u64 {
    2_000
}

impl Default for BftConfig {
    fn default() -> Self {
        Self {
            listen_addr: default_listen_addr(),
            persistent_peers: Vec::new(),
            max_idle_secs: default_max_idle_secs(),
            moniker: None,
            key_file: None,
            validator: true,
            finalize_wait_ms: default_finalize_wait_ms(),
            gateway_addr: None,
        }
    }
}

impl BftConfig {
    pub fn max_idle(&self) -> Duration {
        Duration::from_secs(self.max_idle_secs)
    }

    /// Malachite target time per height (see `finalize_wait_ms`).
    pub fn finalize_wait(&self) -> Option<Duration> {
        (self.finalize_wait_ms > 0).then(|| Duration::from_millis(self.finalize_wait_ms))
    }
}

/// Malachite engine configuration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineConfig {
    pub moniker: String,
    pub consensus: ConsensusConfig,
    pub value_sync: ValueSyncConfig,
}

impl NodeConfig for EngineConfig {
    fn moniker(&self) -> &str {
        &self.moniker
    }
    fn consensus(&self) -> &ConsensusConfig {
        &self.consensus
    }
    fn consensus_mut(&mut self) -> &mut ConsensusConfig {
        &mut self.consensus
    }
    fn value_sync(&self) -> &ValueSyncConfig {
        &self.value_sync
    }
    fn value_sync_mut(&mut self) -> &mut ValueSyncConfig {
        &mut self.value_sync
    }
}

impl EngineConfig {
    pub fn from_bft(cfg: &BftConfig, moniker: String) -> eyre::Result<Self> {
        let listen_addr = cfg
            .listen_addr
            .parse()
            .map_err(|e| eyre::eyre!("bft.listen_addr {}: {e}", cfg.listen_addr))?;
        let persistent_peers = cfg
            .persistent_peers
            .iter()
            .map(|p| p.parse().map_err(|e| eyre::eyre!("bft peer {p}: {e}")))
            .collect::<eyre::Result<Vec<_>>>()?;
        Ok(Self {
            moniker,
            consensus: ConsensusConfig {
                enabled: true,
                // The proposal carries the value id; the block itself travels
                // as proposal parts, which the app validates before voting.
                value_payload: ValuePayload::ProposalAndParts,
                queue_capacity: 100,
                p2p: P2pConfig {
                    listen_addr,
                    persistent_peers,
                    ..Default::default()
                },
                ..Default::default()
            },
            value_sync: ValueSyncConfig::default(),
        })
    }
}

#[cfg(test)]
mod finalize_wait_tests {
    use super::*;

    #[test]
    fn defaults_to_two_seconds_and_zero_turns_it_off() {
        assert_eq!(BftConfig::default().finalize_wait(), Some(Duration::from_secs(2)));
        let old: BftConfig = serde_json::from_str(r#"{"validator": true}"#).unwrap();
        assert_eq!(old.finalize_wait(), Some(Duration::from_secs(2)), "configs without the field get the default");
        let off: BftConfig = serde_json::from_str(r#"{"finalize_wait_ms": 0}"#).unwrap();
        assert_eq!(off.finalize_wait(), None);
    }
}

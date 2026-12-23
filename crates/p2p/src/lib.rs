//! libp2p-based networking for Unicrium.

pub mod message;
pub mod network;

pub use message::{
    cap_sync_blocks, topics, GossipMessage, SyncRequest, SyncResponse, MAX_BLOCKS_PER_RESPONSE,
    MAX_SYNC_RESPONSE_BYTES,
};
pub use network::{start, Command, Event, NetworkHandle, P2pError};

// Re-export Multiaddr/PeerId so the node crate doesn't depend on libp2p directly.
pub use libp2p::{Multiaddr, PeerId};

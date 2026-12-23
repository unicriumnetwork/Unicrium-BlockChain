//! libp2p networking: GossipSub for block/transaction propagation and
//! Kademlia for peer discovery.

use std::time::Duration;

use futures::StreamExt;
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::request_response::{self, ProtocolSupport, ResponseChannel};
use libp2p::{
    gossipsub, identify, kad,
    kad::store::MemoryStore,
    noise,
    swarm::Config as SwarmConfig,
    tcp, yamux, Multiaddr, PeerId, StreamProtocol, Swarm, SwarmBuilder,
};
use tokio::sync::mpsc;

use crate::message::{topics, GossipMessage, SyncRequest, SyncResponse};

/// Protocol name for the block-sync request-response protocol.
const SYNC_PROTOCOL: &str = "/unicrium/sync/1";

#[derive(Debug, thiserror::Error)]
pub enum P2pError {
    #[error("transport build error: {0}")]
    Transport(String),
    #[error("gossipsub error: {0}")]
    Gossipsub(String),
    #[error("dial error: {0}")]
    Dial(String),
}

/// Commands sent into the network task.
#[derive(Debug)]
pub enum Command {
    /// Publish a gossip message to its topic.
    Publish(GossipMessage),
    /// Dial a peer at the given multiaddress.
    Dial(Multiaddr),
    /// Send a sync request to a specific peer.
    SyncRequest { peer: PeerId, request: SyncRequest },
    /// Send a sync request to ALL currently-connected peers (periodic catch-up).
    SyncRequestAll { request: SyncRequest },
    /// Reply to an inbound sync request via its response channel.
    SyncReply {
        channel: ResponseChannel<SyncResponse>,
        response: SyncResponse,
    },
}

/// Events emitted by the network task to the application.
#[derive(Debug)]
pub enum Event {
    /// A gossip message received from a peer.
    Message(GossipMessage),
    /// A new peer connection was established.
    PeerConnected(PeerId),
    /// We started listening on an address.
    Listening(Multiaddr),
    /// An inbound sync request to answer (reply via Command::SyncReply).
    SyncRequest {
        peer: PeerId,
        request: SyncRequest,
        channel: ResponseChannel<SyncResponse>,
    },
    /// A sync response received from a peer.
    SyncResponse { peer: PeerId, response: SyncResponse },
}

/// Combined libp2p behaviour.
#[derive(NetworkBehaviour)]
pub struct Behaviour {
    /// Bounds on connections, so one host cannot use up the node's memory and sockets.
    pub limits: libp2p::connection_limits::Behaviour,
    pub gossipsub: gossipsub::Behaviour,
    pub kademlia: kad::Behaviour<MemoryStore>,
    pub identify: identify::Behaviour,
    pub sync: request_response::cbor::Behaviour<SyncRequest, SyncResponse>,
}

/// Handle for interacting with a running network task.
pub struct NetworkHandle {
    pub commands: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
    pub local_peer_id: PeerId,
}


/// Load the node's libp2p identity from `path`, or generate and persist a new
/// one. This keeps the PeerId stable across restarts so bootnode addresses
/// (which embed the PeerId) stay valid.
fn load_or_create_keypair(
    path: &std::path::Path,
) -> Result<libp2p::identity::Keypair, P2pError> {
    use libp2p::identity::Keypair;
    if path.exists() {
        let bytes = std::fs::read(path)
            .map_err(|e| P2pError::Transport(format!("read node key: {e}")))?;
        Keypair::from_protobuf_encoding(&bytes)
            .map_err(|e| P2pError::Transport(format!("decode node key: {e}")))
    } else {
        let kp = Keypair::generate_ed25519();
        let encoded = kp
            .to_protobuf_encoding()
            .map_err(|e| P2pError::Transport(format!("encode node key: {e}")))?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, &encoded)
            .map_err(|e| P2pError::Transport(format!("write node key: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(path) {
                let mut perms = meta.permissions();
                perms.set_mode(0o600);
                let _ = std::fs::set_permissions(path, perms);
            }
        }
        Ok(kp)
    }
}

/// Build the swarm and spawn the network event loop. Returns a handle for
/// sending commands and receiving events.
pub fn start(
    listen_addr: Multiaddr,
    node_key_path: std::path::PathBuf,
) -> Result<NetworkHandle, P2pError> {
    let keypair = load_or_create_keypair(&node_key_path)?;
    let mut swarm = build_swarm(keypair)?;
    let local_peer_id = *swarm.local_peer_id();

    swarm
        .listen_on(listen_addr)
        .map_err(|e| e.to_string())
        .map_err(P2pError::Transport)?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<Command>(256);
    let (evt_tx, evt_rx) = mpsc::channel::<Event>(256);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(Command::Publish(msg)) => {
                            let topic = gossipsub::IdentTopic::new(msg.topic());
                            if let Err(e) =
                                swarm.behaviour_mut().gossipsub.publish(topic, msg.encode())
                            {
                                tracing::debug!("publish failed: {e}");
                            }
                        }
                        Some(Command::Dial(addr)) => {
                            if let Err(e) = swarm.dial(dial_opts(addr)) {
                                tracing::debug!("dial failed: {e}");
                            }
                        }
                        Some(Command::SyncRequest { peer, request }) => {
                            swarm.behaviour_mut().sync.send_request(&peer, request);
                        }
                        Some(Command::SyncRequestAll { request }) => {
                            let peers: Vec<PeerId> =
                                swarm.connected_peers().copied().collect();
                            for peer in peers {
                                swarm
                                    .behaviour_mut()
                                    .sync
                                    .send_request(&peer, request.clone());
                            }
                        }
                        Some(Command::SyncReply { channel, response }) => {
                            let _ = swarm
                                .behaviour_mut()
                                .sync
                                .send_response(channel, response);
                        }
                        None => break, // command channel closed -> shut down
                    }
                }
                event = swarm.select_next_some() => {
                    handle_swarm_event(&mut swarm, event, &evt_tx).await;
                }
            }
        }
    });

    Ok(NetworkHandle {
        commands: cmd_tx,
        events: evt_rx,
        local_peer_id,
    })
}

/// Largest gossip message (one block or tx). The libp2p default of 64 KiB
/// silently dropped any block bigger than that (e.g. one deploying a
/// contract), so peers only got it via the next sync poll — by which time the
/// next proposer may already have built on the parent, forking.
pub const MAX_GOSSIP_MESSAGE_BYTES: usize = 10 * 1024 * 1024;

/// Dial options for `addr`. When the address names the peer (`/p2p/<id>`, as
/// bootnode addresses do), only dial if we aren't already connected: a plain
/// address dial opens a new connection every time, and the 30 s bootnode
/// re-dial loop produced ~360 redundant connections per hour.
fn dial_opts(addr: Multiaddr) -> libp2p::swarm::dial_opts::DialOpts {
    use libp2p::multiaddr::Protocol;
    use libp2p::swarm::dial_opts::{DialOpts, PeerCondition};
    match addr.iter().find_map(|p| match p {
        Protocol::P2p(id) => Some(id),
        _ => None,
    }) {
        Some(peer) => DialOpts::peer_id(peer)
            .addresses(vec![addr])
            .condition(PeerCondition::DisconnectedAndNotDialing)
            .build(),
        None => DialOpts::unknown_peer_id().address(addr).build(),
    }
}

fn build_swarm(keypair: libp2p::identity::Keypair) -> Result<Swarm<Behaviour>, P2pError> {
    let swarm = SwarmBuilder::with_existing_identity(keypair)
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )
        .map_err(|e| P2pError::Transport(e.to_string()))?
        .with_behaviour(|key| {
            // GossipSub with message-id based on content to dedupe.
            let gossip_config = gossipsub::ConfigBuilder::default()
                .heartbeat_interval(Duration::from_secs(1))
                .max_transmit_size(MAX_GOSSIP_MESSAGE_BYTES)
                .validation_mode(gossipsub::ValidationMode::Strict)
                .message_id_fn(|msg: &gossipsub::Message| {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    msg.data.hash(&mut h);
                    gossipsub::MessageId::from(h.finish().to_be_bytes().to_vec())
                })
                .build()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;

            let mut gossipsub = gossipsub::Behaviour::new(
                gossipsub::MessageAuthenticity::Signed(key.clone()),
                gossip_config,
            )
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;

            // Subscribe to both topics.
            for t in [topics::BLOCKS, topics::TRANSACTIONS] {
                let topic = gossipsub::IdentTopic::new(t);
                gossipsub
                    .subscribe(&topic)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, format!("{e:?}")))?;
            }

            let peer_id = key.public().to_peer_id();
            let kademlia = kad::Behaviour::new(peer_id, MemoryStore::new(peer_id));

            let identify = identify::Behaviour::new(identify::Config::new(
                "/unicrium/1.0.0".into(),
                key.public(),
            ));

            let sync = request_response::cbor::Behaviour::new(
                [(
                    StreamProtocol::new(SYNC_PROTOCOL),
                    ProtocolSupport::Full,
                )],
                request_response::Config::default(),
            );

            let limits = libp2p::connection_limits::Behaviour::new(
                libp2p::connection_limits::ConnectionLimits::default()
                    .with_max_pending_incoming(Some(64))
                    .with_max_established_incoming(Some(256))
                    .with_max_established_per_peer(Some(4)),
            );
            Ok(Behaviour {
                limits,
                gossipsub,
                kademlia,
                identify,
                sync,
            })
        })
        .map_err(|e| P2pError::Transport(e.to_string()))?
        .with_swarm_config(|c: SwarmConfig| c.with_idle_connection_timeout(Duration::from_secs(60)))
        .build();

    Ok(swarm)
}

async fn handle_swarm_event(
    swarm: &mut Swarm<Behaviour>,
    event: SwarmEvent<BehaviourEvent>,
    evt_tx: &mpsc::Sender<Event>,
) {
    match event {
        SwarmEvent::NewListenAddr { address, .. } => {
            let _ = evt_tx.send(Event::Listening(address)).await;
        }
        SwarmEvent::ConnectionEstablished { peer_id, .. } => {
            // Register the peer in Kademlia's routing table once connected.
            let _ = evt_tx.send(Event::PeerConnected(peer_id)).await;
        }
        SwarmEvent::Behaviour(BehaviourEvent::Gossipsub(gossipsub::Event::Message {
            message,
            ..
        })) => {
            if let Ok(msg) = GossipMessage::decode(&message.data) {
                let _ = evt_tx.send(Event::Message(msg)).await;
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Identify(identify::Event::Received {
            peer_id,
            info,
            ..
        })) => {
            // Feed discovered listen addresses into Kademlia.
            for addr in info.listen_addrs {
                swarm
                    .behaviour_mut()
                    .kademlia
                    .add_address(&peer_id, addr);
            }
        }
        SwarmEvent::Behaviour(BehaviourEvent::Sync(
            request_response::Event::Message { peer, message, .. },
        )) => match message {
            request_response::Message::Request {
                request, channel, ..
            } => {
                let _ = evt_tx
                    .send(Event::SyncRequest {
                        peer,
                        request,
                        channel,
                    })
                    .await;
            }
            request_response::Message::Response { response, .. } => {
                let _ = evt_tx
                    .send(Event::SyncResponse { peer, response })
                    .await;
            }
        },
        _ => {}
    }
}

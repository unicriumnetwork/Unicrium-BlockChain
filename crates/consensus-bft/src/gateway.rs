//! Light validator gateway.
//!
//! Lets a validator that cannot run libp2p or keep chain data (a microcontroller on Wi-Fi) take
//! part in consensus through this node. The node streams what the device needs to decide on its
//! own: each committed header with its commit certificate and the validator sets, the rounds, the
//! proposed values (header only) and every vote it receives. The device sends back votes it signed
//! itself; the node checks each one (known validator, valid Ed25519 signature, current height) and
//! publishes it on the consensus network unchanged.
//!
//! The node holds no key of the device and cannot alter or forge its votes: votes are signed over
//! their content. A dishonest gateway can only withhold or delay messages (liveness).
//!
//! Wire format: frames of `u32 length (big-endian) | u8 type | payload`, all integers big-endian.
//!
//! node -> device
//!   1 COMMIT    u64 height | u32 n | header RLP | u32 n | certificate (protobuf) |
//!               u16 n | n x (pubkey 32, power u64, staker 20)   the set of `height`
//!               u16 n | n x (pubkey 32, power u64, staker 20)   the set of `height + 1`
//!   2 ROUND     u64 height | u32 round | proposer 20
//!   4 PROPOSAL  u64 height | u32 round | i32 pol_round | proposer 20 | value id 32 | u8 valid |
//!               u32 n | header RLP | u32 n | block (JSON) | u32 n | witness (postcard, crates/stateless;
//!               empty if none could be built) — the device re-executes the block with it
//!   5 VOTE      u32 n | vote sign bytes (protobuf) | signature 64
//!   6 DECIDED   u64 height | u32 round | value id 32
//!   7 HELLO     u64 chain id | u64 head | u32 protocol version (4)
//!   8 RESULT    u8 ok | message (UTF-8)
//!  10 CODE      code hash 32 | bytecode — sent once per connection, before the first PROPOSAL or
//!               PROPOSE that needs it; witnesses carry no bytecode, the device keeps it.
//!   PROPOSAL and PROPOSE end with: n x code hash 32 | u16 n (the bytecode the block runs).
//!   9 PROPOSE   u64 height | u32 round | u8 dry | proposer 20 | value id 32 | u32 n | block (JSON) |
//!               u32 n | witness — the device is the proposer of this round: check the block (built by
//!               this node), sign it. dry = 1: a test run, the device signs a domain-separated hash
//!               that is no proposal signature, and nothing is published.
//! device -> node
//!  16 VOTE      u32 n | vote sign bytes | signature 64
//!  17 PING      (empty)
//!  18 GET       u64 height: answered with that height's COMMIT (the device's trusted anchor)
//!  20 FIN       u64 height | u32 round | u8 dry | value id 32 | signature 64 | signature 64
//!               The first signature is Ed25519 over F = keccak(height be8 | round be8 | block JSON) (the Fin
//!               part), the second over P = the protobuf `Proposal` { height, round, value = value id | block
//!               JSON, no pol_round, validator address }: validators need both (ProposalAndParts).
//!               dry = 1: over keccak(tag | F) and keccak(tag | keccak(P)), tag = "unicrium-gateway-dry-run",
//!               which are no proposal signatures.
//!               Protocol 3 devices send only the first signature; that is enough for dry runs only.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{BufMut, Bytes, BytesMut};
use malachitebft_app_channel::app::events::TxEvent;
use malachitebft_app_channel::app::types::SignedConsensusMsg;
use malachitebft_app_channel::NetworkMsg;
use malachitebft_core_types::{Round, SignedProposal, SignedVote};
use malachitebft_engine::util::events::Event;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

use unicrium_consensus::Chain;

use alloy_primitives::B256;

use crate::block_codec::{BlockCodec, CODEC};
use crate::{Address, PublicKey, Signature, UnicriumContext, Vote};

const COMMIT: u8 = 1;
const ROUND: u8 = 2;
const PROPOSAL: u8 = 4;
const VOTE: u8 = 5;
const DECIDED: u8 = 6;
const HELLO: u8 = 7;
const RESULT: u8 = 8;
const DEV_VOTE: u8 = 16;
const DEV_PING: u8 = 17;
const DEV_GET: u8 = 18;
const PROPOSE: u8 = 9;
const CODE: u8 = 10;
const DEV_FIN: u8 = 20;
/// Every this many heights the gateway runs a dry proposal round with a connected device.
const DRY_EVERY: u64 = 50;

const MAX_CLIENTS: usize = 32;
/// Connections from one address (devices behind one home router share it).
const MAX_CLIENTS_PER_IP: usize = 4;
/// Votes kept for the height being decided; forged ones must not crowd out the rounds and proposals.
const MAX_REPLAY_VOTES: usize = 2048;
/// A client that takes longer than this to accept a frame is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
const PROTOCOL: u32 = 4;
const MAX_IN_FRAME: usize = 4096;

/// Frames for the height being decided, replayed to a device that connects mid-height.
struct Replay {
    /// next height (head + 1); frames for lower heights are dropped
    height: u64,
    commit: Option<Bytes>,
    frames: Vec<(u64, Bytes)>,
}

struct Hub {
    chain: Chain,
    chain_id: u64,
    replay: Mutex<Replay>,
    live: broadcast::Sender<Bytes>,
    net: mpsc::Sender<NetworkMsg<UnicriumContext>>,
    clients: Mutex<std::collections::HashMap<std::net::IpAddr, usize>>,
    /// validator addresses of devices whose votes this gateway relayed
    devices: Mutex<std::collections::HashSet<[u8; 20]>>,
    /// bytecode named by recent witnesses, by keccak
    codes: Mutex<std::collections::HashMap<[u8; 32], alloy_primitives::Bytes>>,
    /// proposals built for a device, waiting for its signature: (height, round) -> block JSON
    pending: Mutex<std::collections::HashMap<(u64, u32), (Bytes, [u8; 20], bool)>>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Fin signature preimage: keccak(height | round | data), as app.rs proposal_hash.
fn proposal_hash(height: u64, round: u32, data: &[u8]) -> [u8; 32] {
    use sha3::Digest;
    let mut h = sha3::Keccak256::new();
    h.update(height.to_be_bytes());
    h.update((round as i64).to_be_bytes());
    h.update(data);
    h.finalize().into()
}

fn dry_hash(h: &[u8; 32]) -> [u8; 32] {
    use sha3::Digest;
    let mut k = sha3::Keccak256::new();
    k.update(b"unicrium-gateway-dry-run");
    k.update(h);
    k.finalize().into()
}

fn frame(kind: u8, payload: &[u8]) -> Bytes {
    let mut b = BytesMut::with_capacity(5 + payload.len());
    b.put_u32(payload.len() as u32 + 1);
    b.put_u8(kind);
    b.put_slice(payload);
    b.freeze()
}

/// Append the code-hash tail of PROPOSAL / PROPOSE frames, remembering the code.
fn put_codes(b: &mut BytesMut, codes: &[(B256, alloy_primitives::Bytes)], store: &Mutex<std::collections::HashMap<[u8; 32], alloy_primitives::Bytes>>) {
    let mut st = store.lock().unwrap();
    if st.len() > 512 {
        st.clear();
    }
    for (h, c) in codes {
        b.put_slice(h.as_slice());
        st.insert(h.0, c.clone());
    }
    b.put_u16(codes.len() as u16);
}

/// The code hashes a PROPOSAL / PROPOSE frame names (its tail), if it is one.
fn frame_codes(f: &[u8]) -> Vec<[u8; 32]> {
    if f.len() < 7 || (f[4] != PROPOSAL && f[4] != PROPOSE) {
        return Vec::new();
    }
    let n = u16::from_be_bytes([f[f.len() - 2], f[f.len() - 1]]) as usize;
    if f.len() < 7 + 32 * n {
        return Vec::new();
    }
    let start = f.len() - 2 - 32 * n;
    (0..n).map(|i| f[start + 32 * i..start + 32 * i + 32].try_into().unwrap()).collect()
}

fn put_set(b: &mut BytesMut, set: &[unicrium_types::ValidatorSnapshotEntry]) {
    b.put_u16(set.len() as u16);
    for e in set {
        b.put_slice(&e.pubkey);
        b.put_u64(e.power);
        b.put_slice(e.staker.as_slice());
    }
}

/// Write one frame; false if the client is gone or does not read.
async fn send(wr: &mut tokio::net::tcp::OwnedWriteHalf, f: &[u8]) -> bool {
    matches!(tokio::time::timeout(WRITE_TIMEOUT, wr.write_all(f)).await, Ok(Ok(())))
}

impl Hub {
    fn push(&self, height: u64, f: Bytes) {
        {
            let mut r = self.replay.lock().unwrap();
            // the height being decided, or the next one while the last commit is still being noticed
            if height < r.height || (r.height > 0 && height > r.height + 1) {
                return;
            }
            if f[4] == VOTE && r.frames.iter().any(|(_, x)| *x == f) {
                return;
            }
            let votes = if f[4] == VOTE { r.frames.iter().filter(|(_, x)| x[4] == VOTE).count() } else { 0 };
            if votes < MAX_REPLAY_VOTES && r.frames.len() < 4096 {
                r.frames.push((height, f.clone()));
            }
        }
        let _ = self.live.send(f);
    }

    fn set(&self, height: u64) -> Vec<unicrium_types::ValidatorSnapshotEntry> {
        self.chain.validator_snapshot(height).ok().flatten().unwrap_or_default()
    }

    fn commit_frame(&self, h: u64) -> Option<Bytes> {
        let block = self.chain.blocks().get_block_by_number(h).ok()??;
        let cert = self.chain.commit_certificate(h).ok()??;
        let rlp = block.header.rlp();
        let mut b = BytesMut::new();
        b.put_u64(h);
        b.put_u32(rlp.len() as u32);
        b.put_slice(&rlp);
        b.put_u32(cert.len() as u32);
        b.put_slice(&cert);
        put_set(&mut b, &self.set(h));
        put_set(&mut b, &self.set(h + 1));
        Some(frame(COMMIT, &b))
    }

    /// Follow the chain head: on each new committed block, start a new replay with its COMMIT.
    async fn watch_head(self: Arc<Self>) {
        let mut last = 0u64;
        loop {
            if let Ok(head) = self.chain.head_number() {
                if head > last {
                    if let Some(f) = self.commit_frame(head) {
                        {
                            let mut r = self.replay.lock().unwrap();
                            r.height = head + 1;
                            r.commit = Some(f.clone());
                            r.frames.retain(|(h, _)| *h > head);
                        }
                        self.pending.lock().unwrap().retain(|(h, _), _| *h > head);
                        let _ = self.live.send(f);
                        last = head;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Turn consensus events into frames.
    async fn watch_events(self: Arc<Self>, events: TxEvent<UnicriumContext>) {
        let mut rx = events.subscribe();
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!(n, "gateway: missed consensus events");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            };
            match ev {
                // (Published: this node's own votes, if it is a validator itself)
                Event::Received(SignedConsensusMsg::Vote(sv)) | Event::Published(SignedConsensusMsg::Vote(sv)) => {
                    let h = sv.message.height.as_u64();
                    // The engine reports votes before checking them: pass on only real validators' votes.
                    let addr = sv.message.validator_address.into_inner();
                    let next = self.replay.lock().unwrap().height;
                    if next > 0 && !(next..=next + 1).contains(&h) {
                        continue;
                    }
                    let known = self
                        .set(h)
                        .into_iter()
                        .filter_map(|e| PublicKey::from_bytes(e.pubkey).ok())
                        .find(|pk| Address::from_public_key(pk).into_inner() == addr);
                    if !known.is_some_and(|pk| pk.verify(&sv.message.to_sign_bytes(), &sv.signature).is_ok()) {
                        continue;
                    }
                    let sb = sv.message.to_sign_bytes();
                    let mut b = BytesMut::with_capacity(4 + sb.len() + 64);
                    b.put_u32(sb.len() as u32);
                    b.put_slice(&sb);
                    b.put_slice(&sv.signature.to_bytes());
                    self.push(h, frame(VOTE, &b));
                }
                Event::ReceivedProposedValue(pv, _) => {
                    // the witness takes some milliseconds: build it off the event loop
                    let hub = self.clone();
                    tokio::task::spawn_blocking(move || hub.proposal_frame(pv));
                }
                Event::StartedRound(height, round, proposer, _) => {
                    let (h, r, p) = (height.as_u64(), round.as_u32().unwrap_or(0), proposer.into_inner());
                    let devices: Vec<[u8; 20]> = self.devices.lock().unwrap().iter().copied().collect();
                    let target = if devices.contains(&p) {
                        Some((p, false))
                    } else if r == 0 && h % DRY_EVERY == 0 {
                        devices.first().map(|d| (*d, true))
                    } else {
                        None
                    };
                    if let Some((dev, dry)) = target {
                        let hub = self.clone();
                        tokio::task::spawn_blocking(move || hub.build_for_device(h, r, dev, dry));
                    }
                    let mut b = BytesMut::new();
                    b.put_u64(height.as_u64());
                    b.put_u32(round.as_u32().unwrap_or(0));
                    b.put_slice(&proposer.into_inner());
                    self.push(height.as_u64(), frame(ROUND, &b));
                }
                Event::Decided { commit_certificate: c } => {
                    let mut b = BytesMut::new();
                    b.put_u64(c.height.as_u64());
                    b.put_u32(c.round.as_u32().unwrap_or(0));
                    b.put_slice(c.value_id.as_bytes());
                    self.push(c.height.as_u64(), frame(DECIDED, &b));
                }
                _ => {}
            }
        }
    }

    /// The device `dev` proposes in round `r` of height `h` (or a dry run): build the block as the node's
    /// own proposer would, with a witness, and ask the device to check and sign it.
    fn build_for_device(&self, h: u64, r: u32, dev: [u8; 20], dry: bool) {
        let t0 = Instant::now();
        let res = (|| -> Result<(Bytes, Vec<u8>, [u8; 32], Vec<(B256, alloy_primitives::Bytes)>), String> {
            if self.chain.head_number().map_err(|e| e.to_string())? + 1 != h {
                return Err("head is not the parent".into());
            }
            let entries = self.chain.validator_snapshot(h).map_err(|e| e.to_string())?.unwrap_or_default();
            let me = entries
                .iter()
                .find(|e| PublicKey::from_bytes(e.pubkey).map(|pk| Address::from_public_key(&pk).into_inner() == dev).unwrap_or(false))
                .ok_or("device not in the set")?;
            let parent_entries = self.chain.validator_snapshot(h - 1).map_err(|e| e.to_string())?.unwrap_or_default();
            let vset = crate::app::vset_from_snapshot(&parent_entries).ok_or("no parent set")?;
            let cert = self.chain.commit_certificate(h - 1).map_err(|e| e.to_string())?;
            let bft = crate::bft_data::build(h, cert.as_deref(), Some(&vset), Vec::new()).map_err(|e| e.to_string())?;
            let block = self.chain.bft_build_block(me.staker, unix_now(), r as u64, bft).map_err(|e| e.to_string())?;
            if block.header.number != h {
                return Err("built on another head".into());
            }
            let value = crate::block_codec::value_from_block(&block);
            let w = self.chain.with_commits_paused(|c| crate::witness::build(c, &value.block))?;
            Ok((value.block.clone(), w.witness, value.id.as_bytes().to_owned(), w.codes))
        })();
        let (json, witness, vid, codes) = match res {
            Ok(x) => x,
            Err(e) => {
                warn!(height = h, round = r, dry, "gateway: cannot build a proposal for the device: {e}");
                return;
            }
        };
        let mut b = BytesMut::new();
        b.put_u64(h);
        b.put_u32(r);
        b.put_u8(dry as u8);
        b.put_slice(&dev);
        b.put_slice(&vid);
        b.put_u32(json.len() as u32);
        b.put_slice(&json);
        b.put_u32(witness.len() as u32);
        b.put_slice(&witness);
        put_codes(&mut b, &codes, &self.codes);
        self.pending.lock().unwrap().insert((h, r), (json, dev, dry));
        info!(height = h, round = r, dry, ms = t0.elapsed().as_millis() as u64, "gateway: proposal built for the device");
        self.push(h, frame(PROPOSE, &b));
    }

    /// A device signed the proposal we built for it: check the signature, publish the parts.
    async fn device_fin(&self, payload: &[u8]) -> Result<String, String> {
        const V3: usize = 8 + 4 + 1 + 32 + 64;
        if payload.len() != V3 && payload.len() != V3 + 64 {
            return Err("bad FIN frame".into());
        }
        let h = u64::from_be_bytes(payload[..8].try_into().unwrap());
        let r = u32::from_be_bytes(payload[8..12].try_into().unwrap());
        let dry = payload[12] == 1;
        let vid: [u8; 32] = payload[13..45].try_into().unwrap();
        let sig: [u8; 64] = payload[45..V3].try_into().unwrap();
        let prop_sig: Option<[u8; 64]> = payload[V3..].try_into().ok();
        // Taken out only once the signature is right: every client sees PROPOSE, so a stranger could
        // otherwise answer first and make the device's own answer fail.
        let (json, dev, was_dry) = self.pending.lock().unwrap().get(&(h, r)).cloned().ok_or("no proposal pending for that round")?;
        if dry != was_dry {
            return Err("dry flag does not match".into());
        }
        let entries = self.chain.validator_snapshot(h).map_err(|e| e.to_string())?.unwrap_or_default();
        let pk = entries
            .iter()
            .filter_map(|e| PublicKey::from_bytes(e.pubkey).ok())
            .find(|pk| Address::from_public_key(pk).into_inner() == dev)
            .ok_or("device not in the set")?;
        let ph = proposal_hash(h, r, &json);
        let msg = if dry { dry_hash(&ph) } else { ph };
        let signature = Signature::from_bytes(sig);
        if pk.verify(&msg, &signature).is_err() {
            return Err("bad proposal signature".into());
        }
        let addr = Address::from_public_key(&pk);
        let height = crate::Height::new(h);
        let round = Round::new(r);
        let value = CODEC
            .decode(&json)
            .map(|b| crate::Value::new(crate::ValueId::new(b.hash().0), json.clone()))
            .ok_or("undecodable block")?;
        if value.id.as_bytes() != &vid {
            return Err("the device signed another value".into());
        }
        let proposal = crate::Proposal::new(height, round, value, Round::Nil, addr);
        let proposal_signature = match prop_sig {
            Some(s) => {
                let sb = proposal.to_sign_bytes();
                let s = Signature::from_bytes(s);
                let ok = if dry { pk.verify(&dry_hash(&alloy_primitives::keccak256(&sb).0), &s) } else { pk.verify(&sb, &s) };
                if ok.is_err() {
                    return Err("bad signature on the Proposal message".into());
                }
                Some(s)
            }
            None if dry => None,
            None => return Err("this firmware does not sign the Proposal message: update it".into()),
        };
        if self.pending.lock().unwrap().remove(&(h, r)).is_none() {
            return Err("that proposal was already answered".into());
        }
        if dry {
            let both = if proposal_signature.is_some() { "both signatures" } else { "Fin signature only" };
            return Ok(format!("dry-run proposal h={h} r={r} signed correctly ({both}, not published)"));
        }
        let Some(proposal_signature) = proposal_signature else { return Err("no Proposal signature".into()) };
        let parts = [
            crate::ProposalPart::Init(crate::ProposalInit::new(height, round, Round::Nil, addr)),
            crate::ProposalPart::Data(crate::ProposalData::new(json)),
            crate::ProposalPart::Fin(crate::ProposalFin::new(signature)),
        ];
        use malachitebft_app_channel::app::streaming::{StreamContent, StreamId, StreamMessage};
        let mut id = Vec::with_capacity(12);
        id.extend_from_slice(&h.to_be_bytes());
        id.extend_from_slice(&r.to_be_bytes());
        let stream_id = StreamId::new(id.into());
        let mut messages: Vec<_> = parts
            .into_iter()
            .enumerate()
            .map(|(i, p)| StreamMessage::new(stream_id.clone(), i as u64, StreamContent::Data(p)))
            .collect();
        messages.push(StreamMessage::new(stream_id, messages.len() as u64, StreamContent::Fin));
        self.net
            .send(NetworkMsg::RelayProposal(SignedProposal::new(proposal, proposal_signature), messages))
            .await
            .map_err(|_| "network closed".to_string())?;
        Ok(format!("published the device's proposal h={h} r={r} 0x{}", hex::encode(&vid[..6])))
    }

    /// PROPOSAL frame with the block and a witness for re-executing it (see the module docs).
    fn proposal_frame(&self, pv: malachitebft_app_channel::app::types::ProposedValue<UnicriumContext>) {
        let Some(block) = CODEC.decode(&pv.value.block) else { return };
        let rlp = block.header.rlp();
        let h = pv.height.as_u64();
        let t0 = Instant::now();
        // without a connected device nobody needs the witness, and building it pauses commits
        let wanted = !self.clients.lock().unwrap().is_empty();
        let (witness, codes) = if wanted && pv.validity.is_valid() {
            match self.chain.with_commits_paused(|c| crate::witness::build(c, &pv.value.block)) {
                Ok(w) => {
                    info!(height = h, nodes = w.nodes, codes = w.codes.len(), rounds = w.rounds, bytes = w.witness.len(), ms = t0.elapsed().as_millis() as u64, "gateway: witness");
                    (w.witness, w.codes)
                }
                Err(e) => {
                    warn!(height = h, "gateway: no witness: {e}");
                    (Vec::new(), Vec::new())
                }
            }
        } else {
            (Vec::new(), Vec::new())
        };
        let mut b = BytesMut::new();
        b.put_u64(h);
        b.put_u32(pv.round.as_u32().unwrap_or(0));
        b.put_i32(pv.valid_round.as_i64() as i32);
        b.put_slice(&pv.proposer.into_inner());
        b.put_slice(pv.value.id.as_bytes());
        b.put_u8(pv.validity.is_valid() as u8);
        b.put_u32(rlp.len() as u32);
        b.put_slice(&rlp);
        b.put_u32(pv.value.block.len() as u32);
        b.put_slice(&pv.value.block);
        b.put_u32(witness.len() as u32);
        b.put_slice(&witness);
        put_codes(&mut b, &codes, &self.codes);
        self.push(h, frame(PROPOSAL, &b));
    }

    /// Check a vote signed by a device and publish it.
    async fn relay_vote(&self, payload: &[u8]) -> Result<String, String> {
        if payload.len() < 4 {
            return Err("short vote frame".into());
        }
        let n = u32::from_be_bytes(payload[..4].try_into().unwrap()) as usize;
        if payload.len() != 4 + n + 64 {
            return Err("bad vote frame length".into());
        }
        let sb = &payload[4..4 + n];
        let sig: [u8; 64] = payload[4 + n..].try_into().unwrap();
        let vote = Vote::from_sign_bytes(sb).map_err(|e| format!("undecodable vote: {e}"))?;
        if vote.to_sign_bytes().as_ref() != sb {
            return Err("vote is not in canonical encoding".into());
        }
        let h = vote.height.as_u64();
        let head = self.chain.head_number().map_err(|e| e.to_string())?;
        // The head height itself is still useful: validators keep collecting precommits for the
        // commit certificate for a while after deciding (finalize_wait), so a late one gets in.
        if h < head || h > head + 2 {
            return Err(format!("vote for height {h}, head is {head}"));
        }
        if vote.round == Round::Nil {
            return Err("vote without a round".into());
        }
        let addr = vote.validator_address.into_inner();
        let pk = self
            .set(h)
            .into_iter()
            .filter_map(|e| PublicKey::from_bytes(e.pubkey).ok())
            .find(|pk| Address::from_public_key(pk).into_inner() == addr)
            .ok_or_else(|| format!("{} is not a validator at height {h}", hex::encode(addr)))?;
        let signature = Signature::from_bytes(sig);
        if pk.verify(sb, &signature).is_err() {
            return Err("bad signature".into());
        }
        let desc_only = format!("{:?} h={h} r={}", vote.typ, vote.round);
        // A client that merely repeats a vote it was sent is no device of ours, and the vote is already out.
        let vf = frame(VOTE, payload);
        if self.replay.lock().unwrap().frames.iter().any(|(_, f)| *f == vf) {
            return Ok(format!("{desc_only} already known"));
        }
        if h > head {
            self.devices.lock().unwrap().insert(addr);
        }
        let desc = format!("{:?} h={h} r={} {}", vote.typ, vote.round, match &vote.value {
            malachitebft_core_types::NilOrVal::Nil => "nil".to_string(),
            malachitebft_core_types::NilOrVal::Val(v) => format!("0x{v}"),
        });
        self.net
            .send(NetworkMsg::RelayVote(SignedVote::new(vote, signature)))
            .await
            .map_err(|_| "network closed".to_string())?;
        Ok(desc)
    }

    async fn serve(self: Arc<Self>, sock: TcpStream, peer: SocketAddr) {
        let mut live = self.live.subscribe();
        let (head, snapshot) = {
            let r = self.replay.lock().unwrap();
            let mut v: Vec<Bytes> = r.commit.iter().cloned().collect();
            v.extend(r.frames.iter().map(|(_, f)| f.clone()));
            (r.height.saturating_sub(1), v)
        };
        let mut hello = BytesMut::new();
        hello.put_u64(self.chain_id);
        hello.put_u64(head);
        hello.put_u32(PROTOCOL);
        let _ = sock.set_nodelay(true);
        let (mut rd, mut wr) = sock.into_split();
        if !send(&mut wr, &frame(HELLO, &hello)).await {
            return;
        }
        // bytecode goes once per connection, just before the first frame that needs it
        let mut sent: std::collections::HashSet<[u8; 32]> = Default::default();
        let codes_for = |f: &[u8], sent: &mut std::collections::HashSet<[u8; 32]>| -> Vec<Bytes> {
            let store = self.codes.lock().unwrap();
            frame_codes(f)
                .into_iter()
                .filter(|h| sent.insert(*h))
                .filter_map(|h| store.get(&h).map(|c| {
                    let mut b = BytesMut::with_capacity(32 + c.len());
                    b.put_slice(&h);
                    b.put_slice(c);
                    frame(CODE, &b)
                }))
                .collect()
        };
        for f in snapshot {
            for c in codes_for(&f, &mut sent) {
                if !send(&mut wr, &c).await {
                    return;
                }
            }
            if !send(&mut wr, &f).await {
                return;
            }
        }
        let hub = self.clone();
        let (tx_out, mut rx_out) = mpsc::channel::<Bytes>(64);
        let writer = tokio::spawn(async move {
            let codes_for = |f: &[u8], sent: &mut std::collections::HashSet<[u8; 32]>| -> Vec<Bytes> {
                let store = hub.codes.lock().unwrap();
                frame_codes(f)
                    .into_iter()
                    .filter(|h| sent.insert(*h))
                    .filter_map(|h| store.get(&h).map(|c| {
                        let mut b = BytesMut::with_capacity(32 + c.len());
                        b.put_slice(&h);
                        b.put_slice(c);
                        frame(CODE, &b)
                    }))
                    .collect()
            };
            loop {
                let f = tokio::select! {
                    f = rx_out.recv() => match f { Some(f) => f, None => return },
                    f = live.recv() => match f {
                        Ok(f) => f,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => return,
                    },
                };
                for c in codes_for(&f, &mut sent) {
                    if !send(&mut wr, &c).await {
                        return;
                    }
                }
                if !send(&mut wr, &f).await {
                    return;
                }
            }
        });
        let mut window = Instant::now();
        let mut count = 0u32;
        loop {
            let mut len = [0u8; 4];
            let r = tokio::time::timeout(Duration::from_secs(120), rd.read_exact(&mut len)).await;
            if !matches!(r, Ok(Ok(_))) || writer.is_finished() {
                break;
            }
            let n = u32::from_be_bytes(len) as usize;
            if n == 0 || n > MAX_IN_FRAME {
                break;
            }
            let mut buf = vec![0u8; n];
            if !matches!(tokio::time::timeout(WRITE_TIMEOUT, rd.read_exact(&mut buf)).await, Ok(Ok(_))) {
                break;
            }
            if window.elapsed() > Duration::from_secs(1) {
                window = Instant::now();
                count = 0;
            }
            count += 1;
            if count > 40 {
                continue; // a device sends a few votes per second at most
            }
            match buf[0] {
                DEV_VOTE => {
                    let res = self.relay_vote(&buf[1..]).await;
                    let (ok, msg) = match res {
                        Ok(d) => {
                            info!(%peer, vote = %d, "gateway: published a device vote");
                            (1u8, d)
                        }
                        Err(e) => {
                            warn!(%peer, "gateway: refused a device vote: {e}");
                            (0u8, e)
                        }
                    };
                    let mut b = BytesMut::new();
                    b.put_u8(ok);
                    b.put_slice(msg.as_bytes());
                    if tx_out.send(frame(RESULT, &b)).await.is_err() {
                        break;
                    }
                }
                DEV_PING => {}
                DEV_FIN => {
                    let (ok, msg) = match self.device_fin(&buf[1..]).await {
                        Ok(d) => {
                            info!(%peer, "gateway: {d}");
                            (1u8, d)
                        }
                        Err(e) => {
                            warn!(%peer, "gateway: refused a device proposal: {e}");
                            (0u8, e)
                        }
                    };
                    let mut b = BytesMut::new();
                    b.put_u8(ok);
                    b.put_slice(msg.as_bytes());
                    if tx_out.send(frame(RESULT, &b)).await.is_err() {
                        break;
                    }
                }
                DEV_GET if buf.len() == 9 => {
                    let h = u64::from_be_bytes(buf[1..9].try_into().unwrap());
                    let f = self.commit_frame(h).unwrap_or_else(|| {
                        let mut b = BytesMut::new();
                        b.put_u8(0);
                        b.put_slice(format!("no block {h} here").as_bytes());
                        frame(RESULT, &b)
                    });
                    if tx_out.send(f).await.is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        writer.abort();
    }
}

/// Start the gateway on `addr`. Runs until the process ends.
pub fn spawn(
    addr: SocketAddr,
    chain: Chain,
    chain_id: u64,
    events: TxEvent<UnicriumContext>,
    net: mpsc::Sender<NetworkMsg<UnicriumContext>>,
) {
    let (live, _) = broadcast::channel(1024);
    let hub = Arc::new(Hub {
        chain,
        chain_id,
        replay: Mutex::new(Replay { height: 0, commit: None, frames: Vec::new() }),
        live,
        net,
        clients: Mutex::new(Default::default()),
        devices: Mutex::new(Default::default()),
        codes: Mutex::new(Default::default()),
        pending: Mutex::new(Default::default()),
    });
    tokio::spawn(hub.clone().watch_head());
    tokio::spawn(hub.clone().watch_events(events));
    tokio::spawn(async move {
        let listener = match TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                warn!(%addr, "gateway: cannot listen: {e}");
                return;
            }
        };
        info!(%addr, "light validator gateway listening");
        loop {
            let Ok((sock, peer)) = listener.accept().await else { continue };
            {
                let mut c = hub.clients.lock().unwrap();
                let ip = peer.ip();
                if c.values().sum::<usize>() >= MAX_CLIENTS || c.get(&ip).is_some_and(|n| *n >= MAX_CLIENTS_PER_IP) {
                    continue;
                }
                *c.entry(ip).or_default() += 1;
            }
            info!(%peer, "gateway: device connected");
            let h = hub.clone();
            tokio::spawn(async move {
                h.clone().serve(sock, peer).await;
                {
                    let mut c = h.clients.lock().unwrap();
                    if let Some(n) = c.get_mut(&peer.ip()) {
                        *n -= 1;
                        if *n == 0 {
                            c.remove(&peer.ip());
                        }
                    }
                }
                info!(%peer, "gateway: device disconnected");
            });
        }
    });
}

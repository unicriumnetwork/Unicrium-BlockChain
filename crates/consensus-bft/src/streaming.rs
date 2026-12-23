// Derived from Malachite (https://github.com/circlefin/malachite, commit 8ee5d998), Copyright Circle Internet Group, Inc.,
// licensed under Apache-2.0 (third_party/malachite/LICENSE). Modified by Unicrium (2025-2026).

//! Reassembly of streamed proposal parts (from Malachite's test app).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashSet};

use malachitebft_app_channel::app::consensus::PeerId;
use malachitebft_app_channel::app::streaming::{Sequence, StreamId, StreamMessage};
use malachitebft_app_channel::app::types::core::Round;
use crate::{Address, Height, ProposalFin, ProposalInit, ProposalPart};

struct MinSeq<T>(StreamMessage<T>);

impl<T> PartialEq for MinSeq<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0.sequence == other.0.sequence
    }
}

impl<T> Eq for MinSeq<T> {}

impl<T> Ord for MinSeq<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.sequence.cmp(&self.0.sequence)
    }
}

impl<T> PartialOrd for MinSeq<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct MinHeap<T>(BinaryHeap<MinSeq<T>>);

impl<T> Default for MinHeap<T> {
    fn default() -> Self {
        Self(BinaryHeap::new())
    }
}

impl<T> MinHeap<T> {
    fn push(&mut self, msg: StreamMessage<T>) {
        self.0.push(MinSeq(msg));
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn drain(&mut self) -> Vec<T> {
        let mut vec = Vec::with_capacity(self.0.len());
        while let Some(MinSeq(msg)) = self.0.pop() {
            if let Some(data) = msg.content.into_data() {
                vec.push(data);
            }
        }
        vec
    }
}

#[derive(Default)]
struct StreamState {
    buffer: MinHeap<ProposalPart>,
    init_info: Option<ProposalInit>,
    seen_sequences: HashSet<Sequence>,
    total_messages: usize,
    fin_received: bool,
    /// Insertion order, to evict the oldest unfinished stream first.
    order: u64,
    /// Block data buffered in this stream.
    bytes: usize,
}

impl StreamState {
    fn is_done(&self) -> bool {
        self.init_info.is_some() && self.fin_received && self.buffer.len() == self.total_messages
    }

    fn insert(&mut self, msg: StreamMessage<ProposalPart>) -> Option<ProposalParts> {
        if msg.is_first() {
            self.init_info = msg.content.as_data().and_then(|p| p.as_init()).cloned();
        }

        if msg.is_fin() {
            self.fin_received = true;
            self.total_messages = msg.sequence as usize + 1;
        }

        self.buffer.push(msg);

        if self.is_done() {
            let init_info = self.init_info.take()?;

            Some(ProposalParts {
                height: init_info.height,
                round: init_info.round,
                proposer: init_info.proposer,
                parts: self.buffer.drain(),
            })
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProposalParts {
    pub height: Height,
    pub round: Round,
    pub proposer: Address,
    pub parts: Vec<ProposalPart>,
}

impl ProposalParts {
    pub fn init(&self) -> Option<&ProposalInit> {
        self.parts.iter().find_map(|p| p.as_init())
    }

    pub fn fin(&self) -> Option<&ProposalFin> {
        self.parts.iter().find_map(|p| p.as_fin())
    }
}

#[derive(Default)]
pub struct PartStreamsMap {
    streams: BTreeMap<(PeerId, StreamId), StreamState>,
    next_order: u64,
}

/// Unfinished streams kept at once (they used to be kept forever), and messages per stream
/// (an honest proposal has 4: Init, Data, Fin and the end marker).
const MAX_STREAMS: usize = 64;
const MAX_MESSAGES_PER_STREAM: usize = 4;
/// Block data held in unfinished streams (an honest proposal is at most about 2 MB). Anyone can send parts,
/// so without this a stranger could fill the memory of every node.
const MAX_BUFFERED_BYTES: usize = 24 * 1024 * 1024;

impl PartStreamsMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &mut self,
        peer_id: PeerId,
        msg: StreamMessage<ProposalPart>,
    ) -> Option<ProposalParts> {
        let stream_id = msg.stream_id.clone();
        let key = (peer_id, stream_id.clone());
        if !self.streams.contains_key(&key) {
            while self.streams.len() >= MAX_STREAMS {
                let oldest = self.streams.iter().min_by_key(|(_, s)| s.order).map(|(k, _)| k.clone());
                match oldest { Some(k) => { self.streams.remove(&k); } None => break }
            }
            self.next_order += 1;
        }
        let order = self.next_order;
        let state = self.streams.entry(key.clone()).or_insert_with(|| StreamState { order, ..Default::default() });
        if state.seen_sequences.len() >= MAX_MESSAGES_PER_STREAM || msg.sequence as usize >= MAX_MESSAGES_PER_STREAM {
            self.streams.remove(&key);
            return None;
        }

        if !state.seen_sequences.insert(msg.sequence) {
            // We have already seen a message with this sequence number.
            return None;
        }

        let size = msg.content.as_data().and_then(|p| p.as_data()).map_or(0, |d| d.data.len());
        state.bytes += size;
        let result = state.insert(msg);

        if state.is_done() {
            self.streams.remove(&(peer_id, stream_id));
        }
        while self.streams.values().map(|s| s.bytes).sum::<usize>() > MAX_BUFFERED_BYTES {
            let oldest = self.streams.iter().filter(|(_, s)| s.bytes > 0).min_by_key(|(_, s)| s.order).map(|(k, _)| k.clone());
            match oldest { Some(k) => { self.streams.remove(&k); } None => break }
        }

        result
    }
}

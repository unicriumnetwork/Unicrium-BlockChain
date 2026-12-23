//! WebSocket subscriptions: `eth_subscribe` / `eth_unsubscribe` with
//! `newHeads`, `logs` and `newPendingTransactions`.
//!
//! One background task follows the committed chain (and, while someone listens
//! for pending transactions, the pool) and broadcasts events; each subscription
//! filters what it receives. Nothing here touches consensus: it only reads
//! stored blocks and receipts, as the HTTP methods do. Blocks are final (BFT),
//! so logs are never `removed`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use alloy_primitives::{Address, B256};
use jsonrpsee::core::server::SubscriptionMessage;
use jsonrpsee::types::ErrorObjectOwned;
use jsonrpsee::{PendingSubscriptionSink, RpcModule};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use unicrium_consensus::Chain;

use crate::hexfmt::b256;
use crate::logs::Filter;
use crate::serialize::block_to_json;

/// How often the follower looks for new blocks and pooled transactions.
const POLL: Duration = Duration::from_millis(250);
/// Most blocks the follower publishes per poll (a node catching up sends the rest later).
const MAX_BLOCKS_PER_POLL: u64 = 50;
/// Events a slow subscriber may fall behind by before it is dropped.
const CHANNEL: usize = 4096;

/// One log with the fields a filter needs, plus its JSON as sent to clients.
pub struct LogItem {
    pub address: Address,
    pub topics: Vec<B256>,
    pub json: Value,
}

#[derive(Clone)]
pub enum Event {
    Head(Arc<Value>),
    Logs(Arc<Vec<LogItem>>),
    Pending(B256),
}

pub type Hub = broadcast::Sender<Event>;

/// Start the follower task and return the hub subscriptions listen on.
pub fn start(chain: Chain) -> Hub {
    let (tx, _) = broadcast::channel(CHANNEL);
    let hub = tx.clone();
    tokio::spawn(async move {
        let mut last = chain.head_number().unwrap_or(0);
        let mut seen: HashSet<B256> = HashSet::new();
        let mut tick = tokio::time::interval(POLL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if tx.receiver_count() == 0 {
                // Nobody listening: just keep up with the head.
                last = chain.head_number().unwrap_or(last);
                seen.clear();
                continue;
            }
            if let Ok(head) = chain.head_number() {
                let to = head.min(last + MAX_BLOCKS_PER_POLL);
                for n in last + 1..=to {
                    let Ok(Some(block)) = chain.blocks().get_block_by_number(n) else { break };
                    let hash = block.hash();
                    let _ = tx.send(Event::Head(Arc::new(block_to_json(&block, false))));
                    if let Ok(receipts) = chain.blocks().get_receipts(&hash) {
                        let items = crate::logs::block_log_items(&receipts, &hash, n);
                        if !items.is_empty() {
                            let _ = tx.send(Event::Logs(Arc::new(items)));
                        }
                    }
                    last = n;
                }
            }
            // Pending transactions: newly pooled hashes since the last poll.
            let now: HashSet<B256> = chain.mempool().hashes().into_iter().collect();
            for h in now.difference(&seen) {
                let _ = tx.send(Event::Pending(*h));
            }
            seen = now;
        }
    });
    hub
}

enum Kind {
    Heads,
    Logs(Filter),
    Pending,
}

fn bad(msg: impl Into<String>) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32602, msg.into(), None::<()>)
}

/// Register `eth_subscribe` / `eth_unsubscribe` on the module.
pub fn register(module: &mut RpcModule<Chain>, hub: Hub) {
    module
        .register_subscription("eth_subscribe", "eth_subscription", "eth_unsubscribe", move |params, pending, _chain, _| {
            let hub = hub.clone();
            async move { run(params.parse::<Vec<Value>>(), pending, hub).await }
        })
        .unwrap();
}

async fn run(params: Result<Vec<Value>, ErrorObjectOwned>, pending: PendingSubscriptionSink, hub: Hub) {
    let kind = match params {
        Ok(p) => match p.first().and_then(|v| v.as_str()) {
            Some("newHeads") => Ok(Kind::Heads),
            Some("newPendingTransactions") => Ok(Kind::Pending),
            Some("logs") => Filter::parse(p.get(1).unwrap_or(&json!({}))).map(Kind::Logs).map_err(bad),
            Some(other) => Err(bad(format!("unsupported subscription: {other} (use newHeads, logs or newPendingTransactions)"))),
            None => Err(bad("expected [\"newHeads\" | \"logs\" | \"newPendingTransactions\", filter?]")),
        },
        Err(e) => Err(e),
    };
    let kind = match kind {
        Ok(k) => k,
        Err(e) => {
            pending.reject(e).await;
            return;
        }
    };
    let mut rx = hub.subscribe();
    let Ok(sink) = pending.accept().await else { return };
    loop {
        let ev = tokio::select! {
            _ = sink.closed() => return,
            ev = rx.recv() => ev,
        };
        let msgs: Vec<Value> = match (ev, &kind) {
            (Ok(Event::Head(h)), Kind::Heads) => vec![(*h).clone()],
            (Ok(Event::Logs(items)), Kind::Logs(f)) => {
                items.iter().filter(|l| f.matches(&l.address, &l.topics)).map(|l| l.json.clone()).collect()
            }
            (Ok(Event::Pending(h)), Kind::Pending) => vec![json!(b256(&h))],
            (Ok(_), _) => continue,
            // Too slow to keep up: end the subscription rather than skip events silently.
            (Err(broadcast::error::RecvError::Lagged(_)), _) | (Err(broadcast::error::RecvError::Closed), _) => return,
        };
        for m in msgs {
            let Ok(msg) = SubscriptionMessage::from_json(&m) else { continue };
            if sink.send(msg).await.is_err() {
                return;
            }
        }
    }
}

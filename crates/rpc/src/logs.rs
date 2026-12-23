//! `eth_getLogs`: logs read from the stored block receipts.
//!
//! There is no log index or bloom filter, so a query scans the receipts of
//! every block in its range. Ranges and result sizes are capped to keep one
//! request from occupying the node.

use alloy_primitives::{Address, B256};
use serde_json::{json, Value};
use unicrium_types::Receipt;

use crate::hexfmt::*;

/// Largest block range one query may scan.
pub const MAX_RANGE: u64 = 10_000;
/// Largest number of logs one query may return.
pub const MAX_LOGS: usize = 10_000;
/// Most log data one query may return, in bytes (hex doubles it in the response).
pub const MAX_LOG_BYTES: usize = 6 * 1024 * 1024;
/// Largest address list, and largest set of values per topic position, in one filter.
pub const MAX_FILTER_ITEMS: usize = 100;

/// A parsed filter. Empty `addresses` matches every address; each topic
/// position is `None` (any) or a set of accepted values.
#[derive(Debug, Default, PartialEq)]
pub struct Filter {
    pub addresses: Vec<Address>,
    pub topics: Vec<Option<Vec<B256>>>,
}

fn one_or_many<T>(v: &Value, f: impl Fn(&str) -> Result<T, String>) -> Result<Vec<T>, String> {
    match v {
        Value::Null => Ok(vec![]),
        Value::String(s) => Ok(vec![f(s)?]),
        Value::Array(a) => a.iter().map(|x| x.as_str().ok_or("expected a string".to_string()).and_then(&f)).collect(),
        _ => Err("expected a string or an array".into()),
    }
}

impl Filter {
    pub fn parse(obj: &Value) -> Result<Self, String> {
        let addresses = one_or_many(obj.get("address").unwrap_or(&Value::Null), |s| s.parse::<Address>().map_err(|e| format!("address: {e}")))?;
        if addresses.len() > MAX_FILTER_ITEMS {
            return Err(format!("at most {MAX_FILTER_ITEMS} addresses per filter"));
        }
        let mut topics = vec![];
        if let Some(t) = obj.get("topics") {
            let arr = t.as_array().ok_or("topics must be an array")?;
            if arr.len() > 4 {
                return Err("at most 4 topics".into());
            }
            for x in arr {
                let set = one_or_many(x, |s| s.parse::<B256>().map_err(|e| format!("topic: {e}")))?;
                if set.len() > MAX_FILTER_ITEMS {
                    return Err(format!("at most {MAX_FILTER_ITEMS} values per topic position"));
                }
                topics.push(if x.is_null() { None } else { Some(set) });
            }
        }
        Ok(Filter { addresses, topics })
    }

    pub fn matches(&self, address: &Address, log_topics: &[B256]) -> bool {
        if !self.addresses.is_empty() && !self.addresses.contains(address) {
            return false;
        }
        for (i, want) in self.topics.iter().enumerate() {
            if let Some(set) = want {
                match log_topics.get(i) {
                    Some(t) if set.contains(t) => {}
                    _ => return false,
                }
            }
        }
        true
    }
}

/// Logs of one block that match, with block-wide log indexes (as Ethereum numbers them).
pub fn block_logs(filter: &Filter, receipts: &[Receipt], block_hash: &B256, block_number: u64, out: &mut Vec<Value>, size: &mut usize) -> Result<(), String> {
    let mut log_index = 0u64;
    for (tx_index, r) in receipts.iter().enumerate() {
        for log in &r.logs {
            if filter.matches(&log.address, &log.topics) {
                if out.len() >= MAX_LOGS {
                    return Err(format!("query returned more than {MAX_LOGS} results; narrow the block range or the filter"));
                }
                *size += log.data.len();
                if *size > MAX_LOG_BYTES {
                    return Err(format!("query returned more than {MAX_LOG_BYTES} bytes of log data; narrow the block range or the filter"));
                }
                out.push(json!({
                    "address": address(&log.address),
                    "topics": log.topics.iter().map(b256).collect::<Vec<_>>(),
                    "data": bytes_to_data(&log.data),
                    "blockHash": b256(block_hash),
                    "blockNumber": quantity(block_number),
                    "transactionHash": b256(&r.tx_hash),
                    "transactionIndex": quantity(tx_index as u64),
                    "logIndex": quantity(log_index),
                    "removed": false,
                }));
            }
            log_index += 1;
        }
    }
    Ok(())
}

/// Every log of one block, for subscriptions (which filter per subscriber).
pub fn block_log_items(receipts: &[Receipt], block_hash: &B256, block_number: u64) -> Vec<crate::subs::LogItem> {
    let mut out = Vec::new();
    let mut log_index = 0u64;
    for (tx_index, r) in receipts.iter().enumerate() {
        for log in &r.logs {
            out.push(crate::subs::LogItem {
                address: log.address,
                topics: log.topics.clone(),
                json: json!({
                    "address": address(&log.address),
                    "topics": log.topics.iter().map(b256).collect::<Vec<_>>(),
                    "data": bytes_to_data(&log.data),
                    "blockHash": b256(block_hash),
                    "blockNumber": quantity(block_number),
                    "transactionHash": b256(&r.tx_hash),
                    "transactionIndex": quantity(tx_index as u64),
                    "logIndex": quantity(log_index),
                    "removed": false,
                }),
            });
            log_index += 1;
        }
    }
    out
}

/// Number of logs in the receipts before `tx_index` (the first block-wide index of that transaction).
pub fn first_log_index(receipts: &[Receipt], tx_index: usize) -> u64 {
    receipts[..tx_index].iter().map(|r| r.logs.len() as u64).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::Bytes;
    use unicrium_types::Log;

    fn rcpt(logs: Vec<(Address, Vec<B256>)>) -> Receipt {
        Receipt {
            tx_hash: B256::repeat_byte(9), tx_type: 2, success: true, cumulative_gas_used: 0, gas_used: 0, contract_address: None,
            logs: logs.into_iter().map(|(address, topics)| Log { address, topics, data: Bytes::from_static(b"\x01") }).collect(),
        }
    }

    #[test]
    fn parse_and_match() {
        let a = Address::repeat_byte(1);
        let b = Address::repeat_byte(2);
        let t1 = B256::repeat_byte(0x11);
        let t2 = B256::repeat_byte(0x22);
        let f = Filter::parse(&json!({"address": format!("{a}"), "topics": [format!("{t1}"), null, [format!("{t2}"), format!("{t1}")]]})).unwrap();
        assert!(f.matches(&a, &[t1, t2, t2]));
        assert!(f.matches(&a, &[t1, t1, t1]));
        assert!(!f.matches(&b, &[t1, t2, t2]), "other address");
        assert!(!f.matches(&a, &[t2, t2, t2]), "first topic differs");
        assert!(!f.matches(&a, &[t1, t2]), "missing third topic");
        let any = Filter::parse(&json!({})).unwrap();
        assert!(any.matches(&b, &[]));
        let two = Filter::parse(&json!({"address": [format!("{a}"), format!("{b}")]})).unwrap();
        assert!(two.matches(&b, &[]));
        assert!(Filter::parse(&json!({"topics": [null, null, null, null, null]})).is_err());
        assert!(Filter::parse(&json!({"address": "0x12"})).is_err());
        assert!(Filter::parse(&json!({"topics": "x"})).is_err());
    }

    #[test]
    fn block_wide_log_index() {
        let a = Address::repeat_byte(1);
        let t = B256::repeat_byte(0x11);
        let rs = vec![rcpt(vec![(a, vec![]), (a, vec![t])]), rcpt(vec![]), rcpt(vec![(a, vec![t])])];
        let f = Filter::parse(&json!({"topics": [format!("{t}")]})).unwrap();
        let mut out = vec![];
        block_logs(&f, &rs, &B256::ZERO, 7, &mut out, &mut 0).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["logIndex"], "0x1");
        assert_eq!(out[1]["logIndex"], "0x2");
        assert_eq!(out[1]["transactionIndex"], "0x2");
        assert_eq!(first_log_index(&rs, 2), 2);
    }
}

// ---- polling filters (eth_newFilter, eth_newBlockFilter, eth_getFilterChanges) ----
// Kept in memory on this node; a filter not polled for 5 minutes is dropped.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub enum Kind {
    Logs { filter: Filter, from: Option<u64>, to: Option<u64> },
    Blocks,
}

pub struct Installed {
    pub kind: Kind,
    /// Next block to report.
    pub next: u64,
    pub touched: Instant,
}

const FILTER_TTL: Duration = Duration::from_secs(300);
const MAX_FILTERS: usize = 1000;

pub fn filters() -> &'static Mutex<HashMap<u64, Installed>> {
    static F: OnceLock<Mutex<HashMap<u64, Installed>>> = OnceLock::new();
    F.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Installs a filter starting after `head`; returns its id or an error when full.
pub fn install(kind: Kind, head: u64) -> Result<u64, String> {
    let mut m = filters().lock().unwrap();
    m.retain(|_, f| f.touched.elapsed() < FILTER_TTL);
    // Full: drop the filter polled longest ago instead of refusing new ones (one client
    // re-installing filters used to lock everyone else out).
    while m.len() >= MAX_FILTERS {
        let oldest = m.iter().min_by_key(|(_, f)| f.touched).map(|(k, _)| *k);
        match oldest { Some(k) => { m.remove(&k); } None => break }
    }
    let mut id = rand_id();
    while m.contains_key(&id) {
        id = rand_id();
    }
    let next = match &kind { Kind::Logs { from: Some(f), .. } => *f, _ => head + 1 };
    m.insert(id, Installed { kind, next, touched: Instant::now() });
    Ok(id)
}

fn rand_id() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish() >> 1
}

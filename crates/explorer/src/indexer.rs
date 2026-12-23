//! Indexer: polls the node RPC, walks blocks, writes them + their txs into
//! SQLite. Resumes from the last indexed height. Catches up fast, then tails
//! the chain head. Receipts are fetched for status/gas_used.

#[path = "db.rs"]
mod db;

use anyhow::Context;
use serde_json::{json, Value};
use std::time::Duration;

const RPC_URL: &str = "http://127.0.0.1:8545";
const DB_PATH: &str = "/var/lib/unicrium-explorer/explorer.db";

fn hex_to_i64(v: &Value) -> i64 {
    v.as_str()
        .and_then(|s| i64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
        .unwrap_or(0)
}
fn hex_to_dec_string(v: &Value) -> String {
    // u256-safe: keep as decimal string via u128 when it fits, else keep hex.
    match v.as_str() {
        Some(s) => {
            let h = s.trim_start_matches("0x");
            match u128::from_str_radix(h, 16) {
                Ok(n) => n.to_string(),
                Err(_) => s.to_string(),
            }
        }
        None => "0".into(),
    }
}

async fn rpc(client: &reqwest::Client, method: &str, params: Value) -> anyhow::Result<Value> {
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let resp: Value = client.post(RPC_URL).json(&body).send().await?.json().await?;
    if let Some(err) = resp.get("error") {
        anyhow::bail!("rpc {method} error: {err}");
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

async fn index_block(
    client: &reqwest::Client,
    conn: &rusqlite::Connection,
    n: i64,
) -> anyhow::Result<()> {
    let b = rpc(client, "eth_getBlockByNumber", json!([format!("0x{:x}", n), true]))
        .await
        .with_context(|| format!("getBlock {n}"))?;
    if b.is_null() {
        anyhow::bail!("block {n} null");
    }
    let ts = hex_to_i64(&b["timestamp"]);
    let txs = b["transactions"].as_array().cloned().unwrap_or_default();

    let block = db::Block {
        number: n,
        hash: b["hash"].as_str().unwrap_or("").to_string(),
        parent_hash: b["parentHash"].as_str().unwrap_or("").to_string(),
        miner: b["miner"].as_str().unwrap_or("").to_lowercase(),
        timestamp: ts,
        tx_count: txs.len() as i64,
        gas_used: hex_to_i64(&b["gasUsed"]),
        gas_limit: hex_to_i64(&b["gasLimit"]),
        base_fee: hex_to_dec_string(&b["baseFeePerGas"]),
        round: hex_to_i64(&b["nonce"]), // header.nonce = consensus round
    };
    db::insert_block(conn, &block)?;

    for (i, t) in txs.iter().enumerate() {
        // receipt for status + gas_used
        let hash = t["hash"].as_str().unwrap_or("").to_string();
        let (status, gas_used) = match rpc(client, "eth_getTransactionReceipt", json!([hash])).await {
            Ok(r) if !r.is_null() => (Some(hex_to_i64(&r["status"])), Some(hex_to_i64(&r["gasUsed"]))),
            _ => (None, None),
        };
        let tx = db::Tx {
            hash: hash.clone(),
            block_number: n,
            block_hash: block.hash.clone(),
            tx_index: i as i64,
            from_addr: t["from"].as_str().unwrap_or("").to_lowercase(),
            to_addr: t["to"].as_str().map(|s| s.to_lowercase()),
            value: hex_to_dec_string(&t["value"]),
            gas: hex_to_i64(&t["gas"]),
            gas_used,
            gas_price: t.get("gasPrice").map(hex_to_dec_string),
            nonce: hex_to_i64(&t["nonce"]),
            status,
            input_len: t["input"].as_str().map(|s| (s.len().saturating_sub(2)) / 2).unwrap_or(0) as i64,
            timestamp: ts,
        };
        db::insert_tx(conn, &tx)?;

        // Contract creation? (to == null). Record the contract + probe for ERC-20.
        if t["to"].is_null() {
            if let Ok(rcpt) = rpc(client, "eth_getTransactionReceipt", json!([hash])).await {
                if let Some(caddr) = rcpt.get("contractAddress").and_then(|v| v.as_str()) {
                    let caddr = caddr.to_lowercase();
                    let _ = db::upsert_contract_creation(conn, &caddr, &tx.from_addr, &hash, n);
                    probe_erc20(client, conn, &caddr).await;
                }
            }
        }
    }
    Ok(())
}

/// eth_call a function selector on a contract; returns hex result or None.
async fn eth_call(client: &reqwest::Client, to: &str, data: &str) -> Option<String> {
    let r = rpc(client, "eth_call", json!([{"to": to, "data": data}, "latest"])).await.ok()?;
    r.as_str().map(|s| s.to_string())
}

/// Decode an ABI-encoded string return (offset+len+bytes) into UTF-8.
fn decode_abi_string(hex: &str) -> Option<String> {
    let h = hex.trim_start_matches("0x");
    if h.len() < 128 { return None; }
    let bytes = (0..h.len()).step_by(2).filter_map(|i| u8::from_str_radix(h.get(i..i+2)?, 16).ok()).collect::<Vec<u8>>();
    if bytes.len() < 64 { return None; }
    let len = u64::from_be_bytes(bytes[56..64].try_into().ok()?) as usize;
    // `len` comes from the contract: a huge value must not overflow
    if len > bytes.len() - 64 {
        // maybe a bytes32-style string (no offset); try trimming nulls
        let s = String::from_utf8_lossy(&bytes).trim_end_matches('\0').trim().to_string();
        return if s.is_empty() { None } else { Some(s) };
    }
    let s = String::from_utf8_lossy(&bytes[64..64+len]).trim_end_matches('\0').to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Probe a contract for ERC-20 (name/symbol/decimals/totalSupply). Best-effort.
async fn probe_erc20(client: &reqwest::Client, conn: &rusqlite::Connection, addr: &str) {
    // selectors: name() 0x06fdde03, symbol() 0x95d89b41, decimals() 0x313ce567, totalSupply() 0x18160ddd
    let name = eth_call(client, addr, "0x06fdde03").await.and_then(|h| decode_abi_string(&h));
    let symbol = eth_call(client, addr, "0x95d89b41").await.and_then(|h| decode_abi_string(&h));
    let supply_hex = eth_call(client, addr, "0x18160ddd").await;
    // must have at least symbol + totalSupply to be considered a token
    if let (Some(sym), Some(sup)) = (symbol.clone(), supply_hex.clone()) {
        if sup != "0x" && !sup.is_empty() {
            let decimals = eth_call(client, addr, "0x313ce567").await
                .and_then(|h| i64::from_str_radix(h.trim_start_matches("0x"), 16).ok())
                .unwrap_or(18);
            let supply_dec = {
                let hh = sup.trim_start_matches("0x");
                u128::from_str_radix(hh, 16).map(|x| x.to_string()).unwrap_or(sup.clone())
            };
            let nm = name.unwrap_or_else(|| sym.clone());
            let _ = db::set_token_info(conn, addr, &nm, &sym, decimals, &supply_dec);
            tracing::info!("ERC-20 detected: {} ({})", nm, sym);
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()))
        .init();

    // ensure data dir exists (install.sh also does this)
    if let Some(parent) = std::path::Path::new(DB_PATH).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = db::open(DB_PATH)?;
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?;

    let mut next: i64 = db::get_meta(&conn, "last_indexed")
        .and_then(|s| s.parse().ok())
        .map(|x: i64| x + 1)
        .unwrap_or(0);

    tracing::info!("indexer starting at block {next}");

    loop {
        let head_hex = match rpc(&client, "eth_blockNumber", json!([])).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("blockNumber failed: {e}; retrying");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let head = hex_to_i64(&head_hex);

        if next > head {
            // caught up; tail
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }

        let mut indexed_any = false;
        while next <= head {
            match index_block(&client, &conn, next).await {
                Ok(()) => {
                    db::set_meta(&conn, "last_indexed", &next.to_string())?;
                    if next % 100 == 0 || next == head {
                        tracing::info!("indexed block {next}/{head}");
                    }
                    next += 1;
                    indexed_any = true;
                }
                Err(e) => {
                    tracing::warn!("index block {next} failed: {e}; retry in 2s");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    break;
                }
            }
        }
        if !indexed_any {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

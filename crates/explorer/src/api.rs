//! Explorer API: serves indexed data from SQLite + live data from the node RPC.
//! All endpoints return JSON. CORS open (read-only public explorer).

#[path = "db.rs"]
mod db;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use tower_http::cors::{Any, CorsLayer};

const RPC_URL: &str = "http://127.0.0.1:8545";
const DB_PATH: &str = "/var/lib/unicrium-explorer/explorer.db";
const LISTEN: &str = "127.0.0.1:8600";

struct AppState {
    conn: Mutex<rusqlite::Connection>,
    http: reqwest::Client,
}

type Shared = Arc<AppState>;

async fn rpc(client: &reqwest::Client, method: &str, params: Value) -> anyhow::Result<Value> {
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let resp: Value = client.post(RPC_URL).json(&body).send().await?.json().await?;
    if let Some(err) = resp.get("error") {
        anyhow::bail!("rpc error: {err}");
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

#[derive(Deserialize)]
struct Page {
    limit: Option<i64>,
    offset: Option<i64>,
}
fn page(p: &Page) -> (i64, i64) {
    (p.limit.unwrap_or(25).clamp(1, 100), p.offset.unwrap_or(0).max(0))
}

fn err(e: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()})))
}

// GET /api/stats  -> network overview (indexed + live)

/// Bir adresin belirli token'daki bakiyesini hex string olarak dondurur (balanceOf).
async fn token_balance_of(client: &reqwest::Client, token: &str, holder: &str) -> Option<String> {
    // balanceOf(address) selector = 0x70a08231, sonra 32-byte padded adres
    let h = holder.trim_start_matches("0x");
    let data = format!("0x70a08231{:0>64}", h);
    let res = rpc(client, "eth_call", serde_json::json!([{"to": token, "data": data}, "latest"])).await.ok()?;
    res.as_str().map(|x| x.to_string())
}

async fn stats(State(s): State<Shared>) -> impl IntoResponse {
    let conn = s.conn.lock().await;
    let total_blocks = db::total_blocks(&conn).unwrap_or(0);
    let total_txs = db::total_txs(&conn).unwrap_or(0);
    let token_count = db::count_tokens(&conn).unwrap_or(0);
    let verified_count = db::count_verified(&conn).unwrap_or(0);
    drop(conn);

    let head = rpc(&s.http, "eth_blockNumber", json!([])).await.ok();
    let chain = rpc(&s.http, "eth_chainId", json!([])).await.ok();
    let vals = rpc(&s.http, "unicrium_getValidators", json!([])).await.unwrap_or(json!([]));
    let staking = rpc(&s.http, "unicrium_stakingInfo", json!([])).await.ok();
    let gas = rpc(&s.http, "eth_gasPrice", json!([])).await.ok();

    Json(json!({
        "head": head,
        "chainId": chain,
        "totalBlocks": total_blocks,
        "totalTxs": total_txs,
        "tokenCount": token_count,
        "verifiedCount": verified_count,
        "validatorCount": vals.as_array().map(|a| a.len()).unwrap_or(0),
        "validators": vals,
        "staking": staking,
        "gasPrice": gas,
    })).into_response()
}

async fn latest_blocks(State(s): State<Shared>, Query(p): Query<Page>) -> impl IntoResponse {
    let (limit, offset) = page(&p);
    let conn = s.conn.lock().await;
    match db::latest_blocks(&conn, limit, offset) {
        Ok(b) => Json(json!({"blocks": b})).into_response(),
        Err(e) => err(e).into_response(),
    }
}

async fn latest_txs(State(s): State<Shared>, Query(p): Query<Page>) -> impl IntoResponse {
    let (limit, offset) = page(&p);
    let conn = s.conn.lock().await;
    match db::latest_txs(&conn, limit, offset) {
        Ok(t) => Json(json!({"txs": t})).into_response(),
        Err(e) => err(e).into_response(),
    }
}

async fn block_detail(State(s): State<Shared>, Path(id): Path<String>) -> impl IntoResponse {
    let conn = s.conn.lock().await;
    let block = if id.starts_with("0x") && id.len() > 20 {
        db::block_by_hash(&conn, &id.to_lowercase())
    } else if let Ok(n) = id.parse::<i64>() {
        db::block_by_number(&conn, n)
    } else {
        Ok(None)
    };
    match block {
        Ok(Some(b)) => {
            let txs = db::txs_for_block(&conn, b.number).unwrap_or_default();
            Json(json!({"block": b, "txs": txs})).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"error":"block not found"}))).into_response(),
        Err(e) => err(e).into_response(),
    }
}

async fn tx_detail(State(s): State<Shared>, Path(hash): Path<String>) -> impl IntoResponse {
    let conn = s.conn.lock().await;
    match db::tx_by_hash(&conn, &hash.to_lowercase()) {
        Ok(Some(t)) => Json(json!({"tx": t})).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"error":"tx not found"}))).into_response(),
        Err(e) => err(e).into_response(),
    }
}

async fn address_detail(State(s): State<Shared>, Path(addr): Path<String>, Query(p): Query<Page>) -> impl IntoResponse {
    let addr = addr.to_lowercase();
    let (limit, offset) = page(&p);
    let conn = s.conn.lock().await;
    let txs = db::txs_for_address(&conn, &addr, limit, offset).unwrap_or_default();
    let tx_count = db::count_txs_for_address(&conn, &addr).unwrap_or(0);
    drop(conn);

    let balance = rpc(&s.http, "eth_getBalance", json!([addr, "latest"])).await.ok();
    let nonce = rpc(&s.http, "eth_getTransactionCount", json!([addr, "latest"])).await.ok();
    let code = rpc(&s.http, "eth_getCode", json!([addr, "latest"])).await.ok();
    let stake = rpc(&s.http, "unicrium_getStake", json!([addr])).await.ok();
    let is_contract = code.as_ref().and_then(|c| c.as_str()).map(|c| c.len() > 2).unwrap_or(false);

    // Token holdings: bilinen tum ERC-20'ler icin balanceOf cagir, sifir olmayanlari topla.
    let conn2 = s.conn.lock().await;
    let mut tokens = db::all_token_meta(&conn2).unwrap_or_default();
    drop(conn2);
    // One RPC call per token: with many tokens a single page view would hammer
    // the node. The transfer indexer (/dex-api) serves balances instead.
    if tokens.len() > 50 {
        tokens.clear();
    }
    let mut holdings = vec![];
    for (taddr, tsym, tdec) in tokens {
        if let Some(bal_hex) = token_balance_of(&s.http, &taddr, &addr).await {
            // bal_hex = "0x...." ; sifir mi kontrol et
            let clean = bal_hex.trim_start_matches("0x").trim_start_matches('0');
            if !clean.is_empty() {
                holdings.push(json!({
                    "token": taddr,
                    "symbol": tsym,
                    "decimals": tdec,
                    "balance": bal_hex,
                }));
            }
        }
    }

    Json(json!({
        "address": addr,
        "balance": balance,
        "nonce": nonce,
        "isContract": is_contract,
        "stake": stake,
        "txCount": tx_count,
        "txs": txs,
        "tokenHoldings": holdings,
    })).into_response()
}

async fn validators(State(s): State<Shared>) -> impl IntoResponse {
    let vals = rpc(&s.http, "unicrium_getValidators", json!([])).await.unwrap_or(json!([]));
    let staking = rpc(&s.http, "unicrium_stakingInfo", json!([])).await.ok();
    // enrich each validator with full stake info (jailed, missedBlocks)
    let mut enriched = vec![];
    if let Some(arr) = vals.as_array() {
        for v in arr {
            if let Some(addr) = v["address"].as_str() {
                let info = rpc(&s.http, "unicrium_getStake", json!([addr])).await.ok();
                enriched.push(json!({"address": addr, "stake": v["stake"], "info": info}));
            }
        }
    }
    Json(json!({"validators": enriched, "staking": staking})).into_response()
}

// ---------- tokens & contracts ----------
async fn tokens(State(s): State<Shared>, Query(p): Query<Page>) -> impl IntoResponse {
    let (limit, offset) = page(&p);
    let conn = s.conn.lock().await;
    let list = db::list_tokens(&conn, limit, offset).unwrap_or_default();
    let count = db::count_tokens(&conn).unwrap_or(0);
    Json(json!({"tokens": list, "count": count})).into_response()
}

async fn verified_contracts(State(s): State<Shared>, Query(p): Query<Page>) -> impl IntoResponse {
    let (limit, offset) = page(&p);
    let conn = s.conn.lock().await;
    let list = db::list_verified(&conn, limit, offset).unwrap_or_default();
    let count = db::count_verified(&conn).unwrap_or(0);
    Json(json!({"contracts": list, "count": count})).into_response()
}

async fn contract_detail(State(s): State<Shared>, Path(addr): Path<String>) -> impl IntoResponse {
    let addr = addr.to_lowercase();
    let conn = s.conn.lock().await;
    match db::get_contract(&conn, &addr) {
        Ok(Some(c)) => Json(json!({"contract": c})).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"error":"not a known contract"}))).into_response(),
        Err(e) => err(e).into_response(),
    }
}

// ---------- contract verification ----------
#[derive(Deserialize)]
struct VerifyReq {
    address: String,
    source: String,
    contract_name: String,
    compiler_version: Option<String>, // e.g. "0.8.30"; if None, use system solc
    optimization: Option<bool>,
    runs: Option<u32>,
}

fn strip0x(s: &str) -> &str { s.trim_start_matches("0x") }

/// Normalize deployed bytecode for comparison: lowercase, strip 0x, and remove
/// the trailing CBOR metadata (last ~43 bytes after 0xa264... ipfs marker) which
/// varies by compiler/build path. We compare the runtime code prefix.
fn normalize_bytecode(hex: &str) -> String {
    let h = strip0x(hex).to_lowercase();
    // metadata starts with "a264" (ipfs) or "a265"; cut there if present near the end
    if let Some(pos) = h.rfind("a264") {
        // only treat as metadata if it's in the last 120 chars
        if h.len().saturating_sub(pos) < 120 { return h[..pos].to_string(); }
    }
    if let Some(pos) = h.rfind("a265") {
        if h.len().saturating_sub(pos) < 120 { return h[..pos].to_string(); }
    }
    h
}

/// Source verification runs solc on source code sent by strangers, with this process's file access (an
/// `import` can read local files). Off unless UNICRIUM_EXPLORER_VERIFY=1; only turn it on in a sandbox.
async fn verify_contract_gate(state: State<Shared>, req: Json<VerifyReq>) -> axum::response::Response {
    if std::env::var("UNICRIUM_EXPLORER_VERIFY").as_deref() != Ok("1") {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"error":"contract verification is switched off on this server"}))).into_response();
    }
    verify_contract(state, req).await.into_response()
}

async fn verify_contract(State(s): State<Shared>, Json(req): Json<VerifyReq>) -> impl IntoResponse {
    let addr = req.address.to_lowercase();

    // 1. fetch deployed bytecode from chain
    let onchain = match rpc(&s.http, "eth_getCode", json!([addr, "latest"])).await {
        Ok(v) => v.as_str().unwrap_or("0x").to_string(),
        Err(e) => return err(e).into_response(),
    };
    if onchain == "0x" || onchain.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":"No contract code at this address"}))).into_response();
    }

    // 2. compile source with solc (standard JSON input)
    let opt = req.optimization.unwrap_or(false);
    let runs = req.runs.unwrap_or(200);
    let input = json!({
        "language": "Solidity",
        "sources": { "input.sol": { "content": req.source } },
        "settings": {
            "optimizer": { "enabled": opt, "runs": runs },
            "evmVersion": "shanghai",
            "outputSelection": { "*": { "*": ["evm.deployedBytecode.object", "abi"] } }
        }
    });

    let compiled = match compile_with_solc(&input.to_string(), req.compiler_version.as_deref()).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":format!("compile failed: {e}")}))).into_response(),
    };

    // 3. extract deployedBytecode for the named contract
    let contracts = &compiled["contracts"]["input.sol"];
    let target = &contracts[&req.contract_name];
    if target.is_null() {
        let avail: Vec<&str> = contracts.as_object().map(|o| o.keys().map(|k| k.as_str()).collect()).unwrap_or_default();
        return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":format!("contract '{}' not found in source. available: {:?}", req.contract_name, avail)}))).into_response();
    }
    let compiled_bc = target["evm"]["deployedBytecode"]["object"].as_str().unwrap_or("");
    let abi = target["abi"].to_string();

    // 4. compare (normalized)
    let a = normalize_bytecode(&onchain);
    let b = normalize_bytecode(compiled_bc);
    let matched = !b.is_empty() && (a == b || a.starts_with(&b) || b.starts_with(&a));

    if !matched {
        return (StatusCode::OK, Json(json!({
            "ok": false,
            "error": "Bytecode mismatch. Check compiler version, optimization settings, and contract name.",
            "onchainLen": a.len(), "compiledLen": b.len()
        }))).into_response();
    }

    // 5. store verification
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let ver = req.compiler_version.clone().unwrap_or_else(|| "system".into());
    {
        let conn = s.conn.lock().await;
        if let Err(e) = db::set_verified(&conn, &addr, &req.source, &req.contract_name, &ver, opt as i64, &abi, ts) {
            return err(e).into_response();
        }
    }
    Json(json!({"ok": true, "address": addr, "contractName": req.contract_name})).into_response()
}

/// Compile using solc. If a specific version is requested and differs from the
/// system solc, download that solc binary from binaries.soliditylang.org.
async fn compile_with_solc(standard_json: &str, version: Option<&str>) -> anyhow::Result<Value> {
    use tokio::process::Command;
    use std::io::Write;

    // resolve solc path (system, or download requested version)
    let solc_path = match version {
        None => "solc".to_string(),
        Some(v) => ensure_solc(v).await.unwrap_or_else(|_| "solc".to_string()),
    };

    // write input to temp file
    let mut tmp = tempfile_path();
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(standard_json.as_bytes())?;
    drop(f);

    let out = Command::new(&solc_path)
        .arg("--standard-json")
        .arg(&tmp)
        .output()
        .await?;
    let _ = std::fs::remove_file(&std::mem::take(&mut tmp));

    if !out.status.success() {
        anyhow::bail!("solc exit {}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    }
    let parsed: Value = serde_json::from_slice(&out.stdout)?;
    // surface solc errors
    if let Some(errs) = parsed.get("errors").and_then(|e| e.as_array()) {
        let fatal: Vec<String> = errs.iter()
            .filter(|e| e["severity"].as_str() == Some("error"))
            .filter_map(|e| e["formattedMessage"].as_str().map(|s| s.to_string()))
            .collect();
        if !fatal.is_empty() {
            anyhow::bail!("{}", fatal.join("\n"));
        }
    }
    Ok(parsed)
}

fn tempfile_path() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("/tmp/unicrium-verify-{nanos}.json")
}

/// Ensure a specific solc version binary exists locally; download if missing.
/// Returns the path to the solc binary.
async fn ensure_solc(version: &str) -> anyhow::Result<String> {
    let v = version.trim_start_matches('v');
    let dir = "/var/lib/unicrium-explorer/solc";
    let path = format!("{dir}/solc-{v}");
    if std::path::Path::new(&path).exists() {
        return Ok(path);
    }
    std::fs::create_dir_all(dir)?;
    // download from binaries.soliditylang.org (linux-amd64 list -> exact build)
    // we fetch the "solc-linux-amd64-vX.Y.Z+commit..." via the version's static binary
    let url = format!("https://binaries.soliditylang.org/linux-amd64/solc-linux-amd64-v{v}");
    // try common pattern; if commit suffix needed, fall back to system solc
    let client = reqwest::Client::new();
    let resp = client.get(&url).send().await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let bytes = r.bytes().await?;
            std::fs::write(&path, &bytes)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            Ok(path)
        }
        _ => anyhow::bail!("could not download solc {v}; using system solc"),
    }
}
async fn search(State(s): State<Shared>, Path(q): Path<String>) -> impl IntoResponse {
    let q = q.trim().to_lowercase();
    // address
    if q.starts_with("0x") && q.len() == 42 {
        return Json(json!({"type":"address","value":q})).into_response();
    }
    // 0x..64 -> tx hash or block hash
    if q.starts_with("0x") && q.len() == 66 {
        let conn = s.conn.lock().await;
        if db::tx_by_hash(&conn, &q).ok().flatten().is_some() {
            return Json(json!({"type":"tx","value":q})).into_response();
        }
        if db::block_by_hash(&conn, &q).ok().flatten().is_some() {
            return Json(json!({"type":"block","value":q})).into_response();
        }
        return Json(json!({"type":"unknown","value":q})).into_response();
    }
    // number -> block
    if q.chars().all(|c| c.is_ascii_digit()) && !q.is_empty() {
        return Json(json!({"type":"block","value":q})).into_response();
    }
    Json(json!({"type":"unknown","value":q})).into_response()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()))
        .init();

    let conn = db::open(DB_PATH)?;
    let state = Arc::new(AppState {
        conn: Mutex::new(conn),
        http: reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build()?,
    });

    let cors = CorsLayer::new().allow_origin(Any).allow_methods(Any).allow_headers(Any);

    let app = Router::new()
        .route("/api/stats", get(stats))
        .route("/api/blocks", get(latest_blocks))
        .route("/api/txs", get(latest_txs))
        .route("/api/block/:id", get(block_detail))
        .route("/api/tx/:hash", get(tx_detail))
        .route("/api/address/:addr", get(address_detail))
        .route("/api/validators", get(validators))
        .route("/api/tokens", get(tokens))
        .route("/api/contracts/verified", get(verified_contracts))
        .route("/api/contract/:addr", get(contract_detail))
        .route("/api/verify", post(verify_contract_gate))
        .route("/api/search/:q", get(search))
        .layer(cors)
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(LISTEN).await?;
    tracing::info!("explorer API listening on {LISTEN}");
    axum::serve(listener, app).await?;
    Ok(())
}

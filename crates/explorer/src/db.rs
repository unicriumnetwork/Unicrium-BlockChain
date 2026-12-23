//! SQLite schema + queries for the Unicrium explorer.
//! Indexed data: blocks, transactions, and an address->tx mapping so we can
//! show an address's full history (the thing plain RPC can't do).

use rusqlite::{params, Connection};
use serde::Serialize;

pub fn open(path: &str) -> anyhow::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        r#"
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;

        CREATE TABLE IF NOT EXISTS blocks (
            number      INTEGER PRIMARY KEY,
            hash        TEXT NOT NULL,
            parent_hash TEXT NOT NULL,
            miner       TEXT NOT NULL,
            timestamp   INTEGER NOT NULL,
            tx_count    INTEGER NOT NULL,
            gas_used    INTEGER NOT NULL,
            gas_limit   INTEGER NOT NULL,
            base_fee    TEXT NOT NULL,
            round       INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_blocks_hash ON blocks(hash);
        CREATE INDEX IF NOT EXISTS idx_blocks_miner ON blocks(miner);

        CREATE TABLE IF NOT EXISTS txs (
            hash         TEXT PRIMARY KEY,
            block_number INTEGER NOT NULL,
            block_hash   TEXT NOT NULL,
            tx_index     INTEGER NOT NULL,
            from_addr    TEXT NOT NULL,
            to_addr      TEXT,
            value        TEXT NOT NULL,
            gas          INTEGER NOT NULL,
            gas_used     INTEGER,
            gas_price    TEXT,
            nonce        INTEGER NOT NULL,
            status       INTEGER,
            input_len    INTEGER NOT NULL,
            timestamp    INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_txs_block ON txs(block_number);
        CREATE INDEX IF NOT EXISTS idx_txs_from ON txs(from_addr);
        CREATE INDEX IF NOT EXISTS idx_txs_to ON txs(to_addr);

        CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            val TEXT NOT NULL
        );

        -- Deployed contracts (any address with code). Verification info lives here too.
        CREATE TABLE IF NOT EXISTS contracts (
            address       TEXT PRIMARY KEY,
            creator       TEXT,
            creation_tx   TEXT,
            block_number  INTEGER,
            is_token      INTEGER NOT NULL DEFAULT 0,
            token_name    TEXT,
            token_symbol  TEXT,
            token_decimals INTEGER,
            token_supply  TEXT,
            verified      INTEGER NOT NULL DEFAULT 0,
            source_code   TEXT,
            contract_name TEXT,
            compiler      TEXT,
            optimization  INTEGER,
            abi           TEXT,
            verified_at   INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_contracts_token ON contracts(is_token);
        CREATE INDEX IF NOT EXISTS idx_contracts_verified ON contracts(verified);
        "#,
    )?;
    Ok(conn)
}

#[derive(Serialize, Clone)]
pub struct Block {
    pub number: i64,
    pub hash: String,
    pub parent_hash: String,
    pub miner: String,
    pub timestamp: i64,
    pub tx_count: i64,
    pub gas_used: i64,
    pub gas_limit: i64,
    pub base_fee: String,
    pub round: i64,
}

#[derive(Serialize, Clone)]
pub struct Tx {
    pub hash: String,
    pub block_number: i64,
    pub block_hash: String,
    pub tx_index: i64,
    pub from_addr: String,
    pub to_addr: Option<String>,
    pub value: String,
    pub gas: i64,
    pub gas_used: Option<i64>,
    pub gas_price: Option<String>,
    pub nonce: i64,
    pub status: Option<i64>,
    pub input_len: i64,
    pub timestamp: i64,
}

pub fn insert_block(conn: &Connection, b: &Block) -> anyhow::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO blocks
         (number,hash,parent_hash,miner,timestamp,tx_count,gas_used,gas_limit,base_fee,round)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![b.number,b.hash,b.parent_hash,b.miner,b.timestamp,b.tx_count,b.gas_used,b.gas_limit,b.base_fee,b.round],
    )?;
    Ok(())
}

pub fn insert_tx(conn: &Connection, t: &Tx) -> anyhow::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO txs
         (hash,block_number,block_hash,tx_index,from_addr,to_addr,value,gas,gas_used,gas_price,nonce,status,input_len,timestamp)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![t.hash,t.block_number,t.block_hash,t.tx_index,t.from_addr,t.to_addr,t.value,t.gas,t.gas_used,t.gas_price,t.nonce,t.status,t.input_len,t.timestamp],
    )?;
    Ok(())
}

pub fn get_meta(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT val FROM meta WHERE key=?1", params![key], |r| r.get(0)).ok()
}

pub fn set_meta(conn: &Connection, key: &str, val: &str) -> anyhow::Result<()> {
    conn.execute("INSERT OR REPLACE INTO meta (key,val) VALUES (?1,?2)", params![key, val])?;
    Ok(())
}

fn row_to_block(r: &rusqlite::Row) -> rusqlite::Result<Block> {
    Ok(Block {
        number: r.get(0)?, hash: r.get(1)?, parent_hash: r.get(2)?, miner: r.get(3)?,
        timestamp: r.get(4)?, tx_count: r.get(5)?, gas_used: r.get(6)?, gas_limit: r.get(7)?,
        base_fee: r.get(8)?, round: r.get(9)?,
    })
}
const BLOCK_COLS: &str = "number,hash,parent_hash,miner,timestamp,tx_count,gas_used,gas_limit,base_fee,round";

fn row_to_tx(r: &rusqlite::Row) -> rusqlite::Result<Tx> {
    Ok(Tx {
        hash: r.get(0)?, block_number: r.get(1)?, block_hash: r.get(2)?, tx_index: r.get(3)?,
        from_addr: r.get(4)?, to_addr: r.get(5)?, value: r.get(6)?, gas: r.get(7)?,
        gas_used: r.get(8)?, gas_price: r.get(9)?, nonce: r.get(10)?, status: r.get(11)?,
        input_len: r.get(12)?, timestamp: r.get(13)?,
    })
}
const TX_COLS: &str = "hash,block_number,block_hash,tx_index,from_addr,to_addr,value,gas,gas_used,gas_price,nonce,status,input_len,timestamp";

pub fn latest_blocks(conn: &Connection, limit: i64, offset: i64) -> anyhow::Result<Vec<Block>> {
    let sql = format!("SELECT {BLOCK_COLS} FROM blocks ORDER BY number DESC LIMIT ?1 OFFSET ?2");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit, offset], row_to_block)?;
    Ok(rows.collect::<Result<_,_>>()?)
}

pub fn block_by_number(conn: &Connection, n: i64) -> anyhow::Result<Option<Block>> {
    let sql = format!("SELECT {BLOCK_COLS} FROM blocks WHERE number=?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query_map(params![n], row_to_block)?;
    Ok(rows.next().transpose()?)
}

pub fn block_by_hash(conn: &Connection, h: &str) -> anyhow::Result<Option<Block>> {
    let sql = format!("SELECT {BLOCK_COLS} FROM blocks WHERE hash=?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query_map(params![h], row_to_block)?;
    Ok(rows.next().transpose()?)
}

pub fn latest_txs(conn: &Connection, limit: i64, offset: i64) -> anyhow::Result<Vec<Tx>> {
    let sql = format!("SELECT {TX_COLS} FROM txs ORDER BY block_number DESC, tx_index DESC LIMIT ?1 OFFSET ?2");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit, offset], row_to_tx)?;
    Ok(rows.collect::<Result<_,_>>()?)
}

pub fn tx_by_hash(conn: &Connection, h: &str) -> anyhow::Result<Option<Tx>> {
    let sql = format!("SELECT {TX_COLS} FROM txs WHERE hash=?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query_map(params![h], row_to_tx)?;
    Ok(rows.next().transpose()?)
}

pub fn txs_for_block(conn: &Connection, n: i64) -> anyhow::Result<Vec<Tx>> {
    let sql = format!("SELECT {TX_COLS} FROM txs WHERE block_number=?1 ORDER BY tx_index ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![n], row_to_tx)?;
    Ok(rows.collect::<Result<_,_>>()?)
}

pub fn txs_for_address(conn: &Connection, addr: &str, limit: i64, offset: i64) -> anyhow::Result<Vec<Tx>> {
    let sql = format!(
        "SELECT {TX_COLS} FROM txs WHERE from_addr=?1 OR to_addr=?1 \
         ORDER BY block_number DESC, tx_index DESC LIMIT ?2 OFFSET ?3"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![addr, limit, offset], row_to_tx)?;
    Ok(rows.collect::<Result<_,_>>()?)
}

pub fn count_txs_for_address(conn: &Connection, addr: &str) -> anyhow::Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM txs WHERE from_addr=?1 OR to_addr=?1",
        params![addr], |r| r.get(0))?)
}

pub fn total_txs(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM txs", [], |r| r.get(0))?)
}

pub fn total_blocks(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM blocks", [], |r| r.get(0))?)
}

#[derive(Serialize, Clone)]
pub struct Contract {
    pub address: String,
    pub creator: Option<String>,
    pub creation_tx: Option<String>,
    pub block_number: Option<i64>,
    pub is_token: bool,
    pub token_name: Option<String>,
    pub token_symbol: Option<String>,
    pub token_decimals: Option<i64>,
    pub token_supply: Option<String>,
    pub verified: bool,
    pub source_code: Option<String>,
    pub contract_name: Option<String>,
    pub compiler: Option<String>,
    pub optimization: Option<i64>,
    pub abi: Option<String>,
    pub verified_at: Option<i64>,
}

fn row_to_contract(r: &rusqlite::Row) -> rusqlite::Result<Contract> {
    Ok(Contract {
        address: r.get(0)?, creator: r.get(1)?, creation_tx: r.get(2)?, block_number: r.get(3)?,
        is_token: r.get::<_, i64>(4)? != 0,
        token_name: r.get(5)?, token_symbol: r.get(6)?, token_decimals: r.get(7)?, token_supply: r.get(8)?,
        verified: r.get::<_, i64>(9)? != 0,
        source_code: r.get(10)?, contract_name: r.get(11)?, compiler: r.get(12)?,
        optimization: r.get(13)?, abi: r.get(14)?, verified_at: r.get(15)?,
    })
}
const CONTRACT_COLS: &str = "address,creator,creation_tx,block_number,is_token,token_name,token_symbol,token_decimals,token_supply,verified,source_code,contract_name,compiler,optimization,abi,verified_at";

pub fn upsert_contract_creation(conn: &Connection, address: &str, creator: &str, tx: &str, block: i64) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO contracts (address,creator,creation_tx,block_number)
         VALUES (?1,?2,?3,?4)
         ON CONFLICT(address) DO UPDATE SET creator=?2, creation_tx=?3, block_number=?4",
        params![address, creator, tx, block],
    )?;
    Ok(())
}

pub fn set_token_info(conn: &Connection, address: &str, name: &str, symbol: &str, decimals: i64, supply: &str) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE contracts SET is_token=1, token_name=?2, token_symbol=?3, token_decimals=?4, token_supply=?5 WHERE address=?1",
        params![address, name, symbol, decimals, supply],
    )?;
    Ok(())
}

pub fn get_contract(conn: &Connection, address: &str) -> anyhow::Result<Option<Contract>> {
    let sql = format!("SELECT {CONTRACT_COLS} FROM contracts WHERE address=?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query_map(params![address], row_to_contract)?;
    Ok(rows.next().transpose()?)
}

pub fn list_tokens(conn: &Connection, limit: i64, offset: i64) -> anyhow::Result<Vec<Contract>> {
    let sql = format!("SELECT {CONTRACT_COLS} FROM contracts WHERE is_token=1 ORDER BY block_number DESC LIMIT ?1 OFFSET ?2");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit, offset], row_to_contract)?;
    Ok(rows.collect::<Result<_,_>>()?)
}

pub fn list_verified(conn: &Connection, limit: i64, offset: i64) -> anyhow::Result<Vec<Contract>> {
    let sql = format!("SELECT {CONTRACT_COLS} FROM contracts WHERE verified=1 ORDER BY verified_at DESC LIMIT ?1 OFFSET ?2");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit, offset], row_to_contract)?;
    Ok(rows.collect::<Result<_,_>>()?)
}

pub fn count_tokens(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM contracts WHERE is_token=1", [], |r| r.get(0))?)
}
pub fn count_verified(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM contracts WHERE verified=1", [], |r| r.get(0))?)
}

#[allow(clippy::too_many_arguments)]
pub fn set_verified(conn: &Connection, address: &str, source: &str, name: &str, compiler: &str, opt: i64, abi: &str, ts: i64) -> anyhow::Result<()> {
    // ensure row exists (contract may not have been indexed via creation tx)
    conn.execute("INSERT OR IGNORE INTO contracts (address) VALUES (?1)", params![address])?;
    conn.execute(
        "UPDATE contracts SET verified=1, source_code=?2, contract_name=?3, compiler=?4, optimization=?5, abi=?6, verified_at=?7 WHERE address=?1",
        params![address, source, name, compiler, opt, abi, ts],
    )?;
    Ok(())
}

/// Tum ERC-20 tokenlarin (adres, symbol, decimals) listesi - token holdings icin.
pub fn all_token_meta(conn: &Connection) -> anyhow::Result<Vec<(String, Option<String>, Option<i64>)>> {
    let mut stmt = conn.prepare(
        "SELECT address, token_symbol, token_decimals FROM contracts WHERE is_token=1"
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?))
    })?;
    let mut out = vec![];
    for r in rows { out.push(r?); }
    Ok(out)
}

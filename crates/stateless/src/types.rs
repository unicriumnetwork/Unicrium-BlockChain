//! The node's block, transaction, receipt and staking types (crates/types), no_std.
//!
//! Field layout, serde and encodings are copied verbatim from the node: blocks travel as JSON and
//! the BFT data commitment and the staking root hash JSON, so any difference here would show up as
//! a hash mismatch (the gateway checks every block against the node and reports such a mismatch).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use alloy_primitives::{address, keccak256, Address, Bloom, Bytes, B256, U256};
use alloy_rlp::{BufMut, Encodable, Header as RlpHeader};
use k256::ecdsa::{RecoveryId, Signature as EcdsaSignature, VerifyingKey};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- constants (types/src/constants.rs)

pub const STAKING_ADDRESS: Address = address!("00000000000000000000000000000000000000ff");
pub const SERVICE_POOL_ADDRESS: Address = address!("00000000000000000000000000000000000000fd");
pub const ECOSYSTEM_FUND_ADDRESS: Address = address!("00000000000000000000000000000000000000fc");
pub const PQ_FORK_HEIGHT: u64 = 1_070_000;
pub const FAIR_FORK_HEIGHT: u64 = 1_100_000;
pub const FAIR_LIVENESS_WINDOW: u64 = 1_000;
pub const FAIR_MIN_ELIGIBLE_BLOCKS: u64 = 500;
pub const FAIR_MIN_SIGNED_PCT: u64 = 10;
pub const FUND_FORK_HEIGHT: u64 = 1_117_000;
pub const FUND_RECIPIENTS: [Address; 3] = [
    address!("f1b7DC13ee8aa4239C90c2cFFc1c4d23268e5DBc"),
    address!("5cC653964450eC237a585b066bbbd9e7C78d1442"),
    address!("d33210f5AA2E93C9842cc02Ad5A37F29dC5C12ED"),
];
pub const BLOCK_GAS_LIMIT: u64 = 30_000_000;
pub const INITIAL_BASE_FEE: u128 = 1_000_000_000;
pub const WEI_PER_UNM: u128 = 1_000_000_000_000_000_000;
pub const EMISSION_YEAR_SECS: u64 = 31_557_600;
pub const EMISSION_ERA_SECS: u64 = 4 * EMISSION_YEAR_SECS;
pub const INITIAL_YEARLY_EMISSION_UNM: u128 = 10_000_000;
pub const VALIDATOR_SHARE_PCT: u64 = 70;
pub const SERVICE_POOL_SHARE_PCT: u64 = 20;
pub const MAX_EXTRA_DATA_BYTES: usize = 32;
/// The node's executor: CANCUN rules.
pub const SPEC_ID: revm::primitives::SpecId = revm::primitives::SpecId::CANCUN;

pub fn cumulative_emission_wei(elapsed: u64) -> U256 {
    let era_total_first = U256::from(INITIAL_YEARLY_EMISSION_UNM * 4) * U256::from(WEI_PER_UNM);
    let full_eras = elapsed / EMISSION_ERA_SECS;
    let mut total = U256::ZERO;
    for k in 0..full_eras.min(64) {
        total += era_total_first >> (k as usize);
    }
    if full_eras < 64 {
        let rem = elapsed % EMISSION_ERA_SECS;
        let era_total = era_total_first >> (full_eras as usize);
        total += era_total * U256::from(rem) / U256::from(EMISSION_ERA_SECS);
    }
    total
}

pub fn emission_between_wei(genesis_ts: u64, parent_ts: u64, timestamp: u64) -> U256 {
    let a = cumulative_emission_wei(parent_ts.saturating_sub(genesis_ts));
    let b = cumulative_emission_wei(timestamp.saturating_sub(genesis_ts));
    b.saturating_sub(a)
}

pub fn split_emission(total: U256) -> (U256, U256, U256) {
    let validator = total * U256::from(VALIDATOR_SHARE_PCT) / U256::from(100);
    let service = total * U256::from(SERVICE_POOL_SHARE_PCT) / U256::from(100);
    let ecosystem = total - validator - service;
    (validator, service, ecosystem)
}

// ---------------------------------------------------------------- block (types/src/block.rs)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub parent_hash: B256,
    pub ommers_hash: B256,
    pub beneficiary: Address,
    pub state_root: B256,
    pub transactions_root: B256,
    pub receipts_root: B256,
    pub logs_bloom: Bloom,
    pub difficulty: U256,
    pub number: u64,
    pub gas_limit: u64,
    pub gas_used: u64,
    pub timestamp: u64,
    pub extra_data: Bytes,
    pub mix_hash: B256,
    pub nonce: u64,
    pub base_fee_per_gas: u128,
}

impl Header {
    pub fn hash(&self) -> B256 {
        keccak256(self.rlp())
    }

    pub fn rlp(&self) -> Vec<u8> {
        let mut list = Vec::new();
        self.parent_hash.encode(&mut list);
        self.ommers_hash.encode(&mut list);
        self.beneficiary.encode(&mut list);
        self.state_root.encode(&mut list);
        self.transactions_root.encode(&mut list);
        self.receipts_root.encode(&mut list);
        self.logs_bloom.encode(&mut list);
        self.difficulty.encode(&mut list);
        self.number.encode(&mut list);
        self.gas_limit.encode(&mut list);
        self.gas_used.encode(&mut list);
        self.timestamp.encode(&mut list);
        self.extra_data.encode(&mut list);
        self.mix_hash.encode(&mut list);
        self.nonce.to_be_bytes().encode(&mut list);
        self.base_fee_per_gas.encode(&mut list);
        let mut out = Vec::with_capacity(list.len() + 4);
        RlpHeader { list: true, payload_length: list.len() }.encode(&mut out);
        out.extend_from_slice(&list);
        out
    }

    /// Decode the RLP [`Self::rlp`] produces (the device keeps the parent header as RLP).
    pub fn decode_rlp(buf: &[u8]) -> Option<Header> {
        use alloy_rlp::Decodable;
        let mut b = buf;
        let h = RlpHeader::decode(&mut b).ok()?;
        if !h.list || b.len() != h.payload_length {
            return None;
        }
        let parent_hash = B256::decode(&mut b).ok()?;
        let ommers_hash = B256::decode(&mut b).ok()?;
        let beneficiary = Address::decode(&mut b).ok()?;
        let state_root = B256::decode(&mut b).ok()?;
        let transactions_root = B256::decode(&mut b).ok()?;
        let receipts_root = B256::decode(&mut b).ok()?;
        let logs_bloom = Bloom::decode(&mut b).ok()?;
        let difficulty = U256::decode(&mut b).ok()?;
        let number = u64::decode(&mut b).ok()?;
        let gas_limit = u64::decode(&mut b).ok()?;
        let gas_used = u64::decode(&mut b).ok()?;
        let timestamp = u64::decode(&mut b).ok()?;
        let extra_data = Bytes::decode(&mut b).ok()?;
        let mix_hash = B256::decode(&mut b).ok()?;
        let nonce_bytes: [u8; 8] = <[u8; 8]>::decode(&mut b).ok()?;
        let base_fee_per_gas = u128::decode(&mut b).ok()?;
        if !b.is_empty() {
            return None;
        }
        let h = Header {
            parent_hash,
            ommers_hash,
            beneficiary,
            state_root,
            transactions_root,
            receipts_root,
            logs_bloom,
            difficulty,
            number,
            gas_limit,
            gas_used,
            timestamp,
            extra_data,
            mix_hash,
            nonce: u64::from_be_bytes(nonce_bytes),
            base_fee_per_gas,
        };
        // only the canonical encoding
        (h.rlp() == buf).then_some(h)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub header: Header,
    pub transactions: Vec<Transaction>,
    #[serde(default)]
    pub seal: Option<Signature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bft: Option<BftData>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BftData {
    #[serde(default)]
    pub last_commit: Bytes,
    #[serde(default)]
    pub last_commit_signers: Vec<B256>,
    #[serde(default)]
    pub evidence: Vec<DoubleSignEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoubleSignEvidence {
    pub pubkey: B256,
    pub height: u64,
    pub round: u32,
    pub vote_a: Bytes,
    pub sig_a: Bytes,
    pub vote_b: Bytes,
    pub sig_b: Bytes,
}

impl BftData {
    pub fn commitment(&self) -> B256 {
        keccak256(serde_json::to_vec(self).expect("BftData serializes"))
    }
}

impl Block {
    pub fn bft_commitment(&self) -> B256 {
        self.bft.as_ref().map(BftData::commitment).unwrap_or(B256::ZERO)
    }
    pub fn hash(&self) -> B256 {
        self.header.hash()
    }
}

// ---------------------------------------------------------------- transactions (types/src/transaction.rs)

pub const TX_TYPE_LEGACY: u8 = 0x00;
pub const TX_TYPE_EIP1559: u8 = 0x02;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub r: U256,
    pub s: U256,
    pub y_parity: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TxKind {
    Legacy { gas_price: u128 },
    Eip1559 { max_fee_per_gas: u128, max_priority_fee_per_gas: u128 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    pub kind: TxKind,
    pub chain_id: u64,
    pub nonce: u64,
    pub gas_limit: u64,
    pub to: Option<Address>,
    pub value: U256,
    pub input: Bytes,
    pub signature: Signature,
}

impl Transaction {
    pub fn tx_type(&self) -> u8 {
        match self.kind {
            TxKind::Legacy { .. } => TX_TYPE_LEGACY,
            TxKind::Eip1559 { .. } => TX_TYPE_EIP1559,
        }
    }

    pub fn effective_gas_price(&self, base_fee: u128) -> u128 {
        match self.kind {
            TxKind::Legacy { gas_price } => gas_price,
            TxKind::Eip1559 { max_fee_per_gas, max_priority_fee_per_gas } => {
                max_fee_per_gas.min(base_fee.saturating_add(max_priority_fee_per_gas))
            }
        }
    }

    pub fn max_fee_per_gas(&self) -> u128 {
        match self.kind {
            TxKind::Legacy { gas_price } => gas_price,
            TxKind::Eip1559 { max_fee_per_gas, .. } => max_fee_per_gas,
        }
    }

    pub fn hash(&self) -> B256 {
        let mut buf = Vec::new();
        self.encode_enveloped(&mut buf);
        keccak256(&buf)
    }

    pub fn recover_signer(&self) -> Result<Address, String> {
        recover_address(&self.signing_hash(), &self.signature)
    }

    pub fn encode_enveloped(&self, out: &mut Vec<u8>) {
        match self.kind {
            TxKind::Legacy { gas_price } => {
                let v = self.signature.y_parity as u64 + self.chain_id * 2 + 35;
                let mut list = Vec::new();
                self.nonce.encode(&mut list);
                gas_price.encode(&mut list);
                self.gas_limit.encode(&mut list);
                encode_optional_to(&self.to, &mut list);
                self.value.encode(&mut list);
                self.input.encode(&mut list);
                v.encode(&mut list);
                self.signature.r.encode(&mut list);
                self.signature.s.encode(&mut list);
                write_list_header(out, list.len());
                out.extend_from_slice(&list);
            }
            TxKind::Eip1559 { max_fee_per_gas, max_priority_fee_per_gas } => {
                out.put_u8(TX_TYPE_EIP1559);
                let mut list = Vec::new();
                self.chain_id.encode(&mut list);
                self.nonce.encode(&mut list);
                max_priority_fee_per_gas.encode(&mut list);
                max_fee_per_gas.encode(&mut list);
                self.gas_limit.encode(&mut list);
                encode_optional_to(&self.to, &mut list);
                self.value.encode(&mut list);
                self.input.encode(&mut list);
                write_list_header(&mut list, 0);
                (self.signature.y_parity as u8).encode(&mut list);
                self.signature.r.encode(&mut list);
                self.signature.s.encode(&mut list);
                write_list_header(out, list.len());
                out.extend_from_slice(&list);
            }
        }
    }

    /// TxRequest::signing_hash of the node.
    pub fn signing_hash(&self) -> B256 {
        let mut buf = Vec::new();
        match self.kind {
            TxKind::Legacy { gas_price } => {
                let mut list = Vec::new();
                self.nonce.encode(&mut list);
                gas_price.encode(&mut list);
                self.gas_limit.encode(&mut list);
                encode_optional_to(&self.to, &mut list);
                self.value.encode(&mut list);
                self.input.encode(&mut list);
                self.chain_id.encode(&mut list);
                0u8.encode(&mut list);
                0u8.encode(&mut list);
                write_list_header(&mut buf, list.len());
                buf.extend_from_slice(&list);
            }
            TxKind::Eip1559 { max_fee_per_gas, max_priority_fee_per_gas } => {
                buf.put_u8(TX_TYPE_EIP1559);
                let mut list = Vec::new();
                self.chain_id.encode(&mut list);
                self.nonce.encode(&mut list);
                max_priority_fee_per_gas.encode(&mut list);
                max_fee_per_gas.encode(&mut list);
                self.gas_limit.encode(&mut list);
                encode_optional_to(&self.to, &mut list);
                self.value.encode(&mut list);
                self.input.encode(&mut list);
                write_list_header(&mut list, 0);
                write_list_header(&mut buf, list.len());
                buf.extend_from_slice(&list);
            }
        }
        keccak256(&buf)
    }
}

fn encode_optional_to(to: &Option<Address>, out: &mut Vec<u8>) {
    match to {
        Some(addr) => addr.encode(out),
        None => out.put_u8(alloy_rlp::EMPTY_STRING_CODE),
    }
}

fn write_list_header(out: &mut Vec<u8>, payload_len: usize) {
    RlpHeader { list: true, payload_length: payload_len }.encode(out);
}

pub fn recover_address(msg_hash: &B256, sig: &Signature) -> Result<Address, String> {
    let mut sig_bytes = [0u8; 64];
    sig_bytes[..32].copy_from_slice(&sig.r.to_be_bytes::<32>());
    sig_bytes[32..].copy_from_slice(&sig.s.to_be_bytes::<32>());
    let signature = EcdsaSignature::from_slice(&sig_bytes).map_err(|e| e.to_string())?;
    let recid = RecoveryId::from_byte(sig.y_parity as u8).ok_or_else(|| String::from("bad recovery id"))?;
    let vk = VerifyingKey::recover_from_prehash(msg_hash.as_slice(), &signature, recid)
        .map_err(|_| String::from("failed to recover signer from signature"))?;
    let encoded = vk.to_encoded_point(false);
    let hash = keccak256(&encoded.as_bytes()[1..]);
    Ok(Address::from_slice(&hash[12..]))
}

// ---------------------------------------------------------------- receipts and accounts (types/src/receipt.rs)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    pub address: Address,
    pub topics: Vec<B256>,
    pub data: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub tx_hash: B256,
    pub tx_type: u8,
    pub success: bool,
    pub cumulative_gas_used: u64,
    pub gas_used: u64,
    pub logs: Vec<Log>,
    pub contract_address: Option<Address>,
}

pub const EMPTY_ROOT_HASH: B256 =
    alloy_primitives::b256!("56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421");
pub const KECCAK_EMPTY: B256 =
    alloy_primitives::b256!("c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub nonce: u64,
    pub balance: U256,
    pub code_hash: B256,
    pub storage_root: B256,
}

impl Default for Account {
    fn default() -> Self {
        Account { nonce: 0, balance: U256::ZERO, code_hash: KECCAK_EMPTY, storage_root: EMPTY_ROOT_HASH }
    }
}

impl Account {
    pub fn is_empty(&self) -> bool {
        self.nonce == 0 && self.balance.is_zero() && self.code_hash == KECCAK_EMPTY
    }
}

// ---------------------------------------------------------------- staking (types/src/staking.rs)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StakeInfo {
    pub staked: U256,
    pub jailed: bool,
    pub unbonding_amount: U256,
    pub unbonding_at: u64,
    #[serde(default)]
    pub missed_blocks: u64,
    #[serde(default)]
    pub consensus_pubkey: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub tombstoned: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub jailed_until: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub window_eligible: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub window_signed: u64,
}

fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Default for StakeInfo {
    fn default() -> Self {
        StakeInfo {
            staked: U256::ZERO,
            jailed: false,
            unbonding_amount: U256::ZERO,
            unbonding_at: 0,
            missed_blocks: 0,
            consensus_pubkey: None,
            tombstoned: false,
            jailed_until: 0,
            window_eligible: 0,
            window_signed: 0,
        }
    }
}

impl StakeInfo {
    pub fn is_empty(&self) -> bool {
        self.staked.is_zero()
            && !self.jailed
            && self.unbonding_amount.is_zero()
            && self.unbonding_at == 0
            && self.missed_blocks == 0
            && self.consensus_pubkey.is_none()
            && !self.tombstoned
            && self.jailed_until == 0
            && self.window_eligible == 0
            && self.window_signed == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorSnapshotEntry {
    pub pubkey: [u8; 32],
    pub power: u64,
    #[serde(default)]
    pub staker: Address,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StakingParams {
    pub liveness_window: u64,
    pub min_signed_pct: u64,
    pub min_eligible_blocks: u64,
    pub downtime_slash_bps: u64,
    pub double_sign_slash_bps: u64,
    pub min_jail_secs: u64,
    pub unbonding_secs: u64,
    pub max_evidence_age: u64,
    pub max_validators: usize,
}

impl Default for StakingParams {
    fn default() -> Self {
        StakingParams {
            liveness_window: 10_000,
            min_signed_pct: 5,
            min_eligible_blocks: 5_000,
            downtime_slash_bps: 10,
            double_sign_slash_bps: 500,
            min_jail_secs: 600,
            unbonding_secs: 14 * 24 * 3600,
            max_evidence_age: 100_000,
            max_validators: 20,
        }
    }
}

//! Receipts, logs, and account state types.

use alloy_primitives::{Address, Bytes, B256, U256};
use serde::{Deserialize, Serialize};

/// A single EVM log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    pub address: Address,
    pub topics: Vec<B256>,
    pub data: Bytes,
}

/// Transaction execution receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub tx_hash: B256,
    pub tx_type: u8,
    /// `true` if the transaction succeeded (post-Byzantium status semantics).
    pub success: bool,
    pub cumulative_gas_used: u64,
    pub gas_used: u64,
    pub logs: Vec<Log>,
    /// Set for contract-creation transactions.
    pub contract_address: Option<Address>,
}

/// On-chain account state (Ethereum account model).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub nonce: u64,
    pub balance: U256,
    pub code_hash: B256,
    pub storage_root: B256,
}

impl Default for Account {
    fn default() -> Self {
        Account {
            nonce: 0,
            balance: U256::ZERO,
            // keccak256("") — the empty-code hash.
            code_hash: alloy_primitives::keccak256([]),
            storage_root: alloy_trie::EMPTY_ROOT_HASH,
        }
    }
}

impl Account {
    pub fn is_empty(&self) -> bool {
        self.nonce == 0
            && self.balance.is_zero()
            && self.code_hash == alloy_primitives::keccak256([])
    }
}

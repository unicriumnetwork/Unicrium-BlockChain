//! Genesis block configuration and chain initialization.

use std::collections::BTreeMap;

use alloy_primitives::{Address, Bloom, Bytes, B256, U256};
use serde::{Deserialize, Serialize};

use unicrium_storage::{BlockStore, StateDb};
use unicrium_types::{
    Account, Block, Header, StakeInfo, CHAIN_ID, INITIAL_BASE_FEE, BLOCK_GAS_LIMIT,
};

use crate::error::{ConsensusError, Result};
use crate::validator::Validator;

/// Genesis configuration: initial balances and validator set.
/// A genesis account entry. Backward-compatible: a bare hex string parses as a
/// balance; an object carries full state (balance + nonce + code + storage),
/// used by the mainnet state-snapshot migration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GenesisAccount {
    Balance(U256),
    Full(GenesisAccountState),
}

/// Full account state for a snapshot-genesis migration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenesisAccountState {
    pub balance: U256,
    #[serde(default)]
    pub nonce: u64,
    #[serde(default)]
    pub code: Bytes,
    #[serde(default)]
    pub storage: BTreeMap<U256, U256>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenesisConfig {
    pub chain_id: u64,
    pub timestamp: u64,
    /// Address -> initial balance in wei.
    #[serde(default)]
    pub alloc: BTreeMap<Address, GenesisAccount>,
    #[serde(default)]
    pub validators: Vec<Validator>,
    /// Full staking records (faithful migration). If empty, derived from `validators`.
    #[serde(default)]
    pub stakes: BTreeMap<Address, StakeInfo>,
    #[serde(default)]
    pub extra_data: Bytes,
    /// BFT consensus parameters (unicrium-bft). Absent on PoS chains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bft: Option<BftGenesis>,
    /// Origin of the time-based emission schedule (unix seconds). Defaults to
    /// `timestamp`. A chain re-genesised from a state export (e.g. the PoS→BFT
    /// cut-over) keeps the ORIGINAL chain's start here, so emission continues
    /// along the same curve instead of restarting or re-minting the gap — the
    /// 80M cap stays exact. Consensus-critical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emission_start: Option<u64>,
}

/// Genesis parameters for BFT (Malachite) consensus.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BftGenesis {
    /// First height whose validator set comes from staking snapshots. Below
    /// it, `validators` is used. 0 or 1: staking from the first block (the
    /// genesis staking records seed the first heights' snapshots).
    /// Consensus-critical: identical on every node.
    #[serde(default)]
    pub activation_height: u64,
    /// Static validator set used below `activation_height`.
    #[serde(default)]
    pub validators: Vec<BftGenesisValidator>,
    /// Staking / slashing parameters (liveness window, slash rates, jail and
    /// unbonding times, active-set size). Consensus-critical.
    #[serde(default)]
    pub staking: unicrium_types::StakingParams,
}

/// A validator of the static (pre-activation) BFT set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BftGenesisValidator {
    /// Ed25519 consensus public key (32 bytes, hex).
    pub pubkey: B256,
    pub power: u64,
    /// EVM address credited as proposer.
    pub staker: Address,
}

impl Default for GenesisConfig {
    fn default() -> Self {
        GenesisConfig {
            chain_id: CHAIN_ID,
            timestamp: 1_704_067_200, // 2024-01-01T00:00:00Z
            alloc: BTreeMap::new(),
            validators: Vec::new(),
            stakes: BTreeMap::new(),
            extra_data: Bytes::from_static(b"Unicrium Genesis"),
            bft: None,
            emission_start: None,
        }
    }
}

impl GenesisConfig {
    /// Build (but do not persist) the genesis block for this config, writing
    /// allocations into `state` so the state root can be computed.
    pub fn build_genesis_block(&self, state: &StateDb) -> Result<Block> {
        for (addr, ga) in &self.alloc {
            let mut acct = Account::default();
            match ga {
                GenesisAccount::Balance(bal) => acct.balance = *bal,
                GenesisAccount::Full(st) => {
                    acct.balance = st.balance;
                    acct.nonce = st.nonce;
                    for (slot, val) in &st.storage {
                        state
                            .set_storage(addr, slot, val)
                            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
                    }
                    if !st.code.is_empty() {
                        acct.code_hash = state
                            .set_code(&st.code)
                            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
                    }
                }
            }
            state
                .set_account(addr, &acct)
                .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        }

        // Bootstrap validators: write each genesis validator's stake into the
        // staking layer so the chain is born with an active validator set.
        // (Solves the chicken-and-egg: no validator exists to process the
        // first stake tx, so the initial set must be seeded at genesis.)
        if !self.stakes.is_empty() {
            for (addr, info) in &self.stakes {
                state
                    .set_stake(addr, info)
                    .map_err(|e| ConsensusError::Storage(e.to_string()))?;
            }
        } else {
            for v in &self.validators {
                let info = StakeInfo {
                    consensus_pubkey: None,
                    staked: v.stake,
                    jailed: false,
                    unbonding_amount: U256::ZERO,
                    unbonding_at: 0,
                    missed_blocks: 0,
                    ..Default::default()
                };
                state
                    .set_stake(&v.address, &info)
                    .map_err(|e| ConsensusError::Storage(e.to_string()))?;
            }
        }

        let state_root = state
            .compute_state_root()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        let staking_root = state
            .compute_staking_root()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;

        let header = Header {
            parent_hash: B256::ZERO,
            ommers_hash: B256::ZERO,
            beneficiary: Address::ZERO,
            state_root,
            transactions_root: alloy_trie::EMPTY_ROOT_HASH,
            receipts_root: alloy_trie::EMPTY_ROOT_HASH,
            logs_bloom: Bloom::ZERO,
            difficulty: U256::ZERO,
            number: 0,
            gas_limit: BLOCK_GAS_LIMIT,
            gas_used: 0,
            timestamp: self.timestamp,
            extra_data: self.extra_data.clone(),
            mix_hash: staking_root,
            nonce: 0,
            base_fee_per_gas: INITIAL_BASE_FEE,
        };

        Ok(Block {
            header,
            transactions: Vec::new(),
            seal: None,
            bft: None,
        })
    }

    /// Initialize the chain: write genesis state, store the genesis block, and
    /// set it as head. Idempotency is the caller's responsibility (checks that
    /// no genesis exists yet).
    /// Set the runtime chain id from this genesis. Call at every node startup.
    /// Staking parameters this genesis prescribes (defaults without a `bft`
    /// section).
    pub fn staking_params(&self) -> unicrium_types::StakingParams {
        self.bft.as_ref().map(|b| b.staking.clone()).unwrap_or_default()
    }

    pub fn apply_chain_id(&self) {
        unicrium_types::set_chain_id(self.chain_id);
        // Emission is measured from the schedule's origin; every node must agree.
        unicrium_types::set_genesis_timestamp(self.emission_start.unwrap_or(self.timestamp));
    }

    pub fn initialize(&self, state: &StateDb, blocks: &BlockStore) -> Result<Block> {
        if blocks
            .genesis_hash()
            .map_err(|e| ConsensusError::Storage(e.to_string()))?
            .is_some()
        {
            return Err(ConsensusError::GenesisExists);
        }

        let genesis = self.build_genesis_block(state)?;
        let hash = genesis.hash();

        // BFT validator sets for the first heights, which no committed block
        // precedes by SNAPSHOT_DELAY: taken from the genesis staking records.
        let max = self.staking_params().max_validators;
        let entries = crate::chain::staking_snapshot(state, max)?;
        for height in 1..=crate::chain::SNAPSHOT_DELAY {
            state
                .set_validator_snapshot(height, &entries)
                .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        }

        blocks
            .put_block(&genesis)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        blocks
            .set_canonical(0, &hash)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        blocks
            .set_genesis_hash(&hash)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;
        blocks
            .set_head(0, &hash)
            .map_err(|e| ConsensusError::Storage(e.to_string()))?;

        Ok(genesis)
    }
}

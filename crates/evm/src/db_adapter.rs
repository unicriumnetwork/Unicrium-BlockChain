//! Adapter exposing the persistent [`StateDb`] to revm via its `Database`
//! traits, plus an in-memory overlay so a block can be executed and only
//! committed atomically on success.

use std::collections::HashMap;

use revm::primitives::{AccountInfo, Address as RevmAddress, Bytecode, HashMap as RevmHashMap, B256 as RevmB256, U256 as RevmU256};
use revm::{Database, DatabaseCommit};

use alloy_primitives::{Address, B256, U256};
use unicrium_storage::StateDb;
use unicrium_types::Account;

use crate::convert::{
    addr_to_alloy, b256_to_alloy, b256_to_revm, u256_to_alloy, u256_to_revm,
};

/// Wraps [`StateDb`] and buffers pending changes from EVM execution.
///
/// Reads fall through to the persistent store; writes are captured in the
/// overlay and flushed by [`StateOverlay::persist`] only when the caller
/// decides the block is valid.
pub struct StateOverlay {
    state: StateDb,
    /// Pending account updates (`None` = account marked for deletion).
    accounts: HashMap<Address, Option<Account>>,
    /// Pending storage slot updates.
    storage: HashMap<(Address, U256), U256>,
    /// Pending new contract code, keyed by code hash.
    code: HashMap<B256, alloy_primitives::Bytes>,
}

impl StateOverlay {
    pub fn new(state: StateDb) -> Self {
        StateOverlay {
            state,
            accounts: HashMap::new(),
            storage: HashMap::new(),
            code: HashMap::new(),
        }
    }

    fn load_account(&self, address: &Address) -> Account {
        if let Some(pending) = self.accounts.get(address) {
            return pending.clone().unwrap_or_default();
        }
        self.state
            .get_account(address)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// Code by hash, preferring code deployed earlier in this block (still in
    /// the overlay) over persisted code.
    fn load_code(&self, code_hash: &B256) -> alloy_primitives::Bytes {
        if let Some(code) = self.code.get(code_hash) {
            return code.clone();
        }
        self.state.get_code(code_hash).unwrap_or_default()
    }

    fn load_storage(&self, address: &Address, slot: &U256) -> U256 {
        if let Some(v) = self.storage.get(&(*address, *slot)) {
            return *v;
        }
        self.state.get_storage(address, slot).unwrap_or(U256::ZERO)
    }

    /// Flush all buffered changes to the persistent store.
    pub fn persist(self) -> unicrium_storage::Result<()> {
        for (hash, code) in &self.code {
            // set_code recomputes the hash; we trust revm's hash here but
            // re-store under the canonical keccak to stay consistent.
            let _ = hash;
            self.state.set_code(code)?;
        }
        for ((address, slot), value) in &self.storage {
            self.state.set_storage(address, slot, value)?;
        }
        for (address, maybe_acct) in &self.accounts {
            match maybe_acct {
                Some(acct) => self.state.set_account(address, acct)?,
                None => self.state.delete_account(address)?,
            }
        }
        Ok(())
    }

    pub fn state_db(&self) -> &StateDb {
        &self.state
    }
}

impl Database for StateOverlay {
    type Error = std::convert::Infallible;

    fn basic(&mut self, address: RevmAddress) -> Result<Option<AccountInfo>, Self::Error> {
        let addr = addr_to_alloy(address);
        let acct = self.load_account(&addr);
        if acct.is_empty() {
            return Ok(None);
        }
        let code = self.load_code(&acct.code_hash);
        let bytecode = if code.is_empty() {
            None
        } else {
            Some(Bytecode::new_raw(code.0.clone().into()))
        };
        Ok(Some(AccountInfo {
            balance: u256_to_revm(acct.balance),
            nonce: acct.nonce,
            code_hash: b256_to_revm(acct.code_hash),
            code: bytecode,
        }))
    }

    fn code_by_hash(&mut self, code_hash: RevmB256) -> Result<Bytecode, Self::Error> {
        let hash = b256_to_alloy(code_hash);
        let code = self.load_code(&hash);
        Ok(Bytecode::new_raw(code.0.clone().into()))
    }

    fn storage(
        &mut self,
        address: RevmAddress,
        index: RevmU256,
    ) -> Result<RevmU256, Self::Error> {
        let addr = addr_to_alloy(address);
        let slot = u256_to_alloy(index);
        Ok(u256_to_revm(self.load_storage(&addr, &slot)))
    }

    fn block_hash(&mut self, _number: u64) -> Result<RevmB256, Self::Error> {
        // BLOCKHASH support can be wired to the block store later; return zero
        // for now (matches behaviour for out-of-range queries).
        Ok(RevmB256::ZERO)
    }
}

impl DatabaseCommit for StateOverlay {
    fn commit(&mut self, changes: RevmHashMap<RevmAddress, revm::primitives::Account>) {
        for (revm_addr, revm_acct) in changes {
            if !revm_acct.is_touched() {
                continue;
            }
            let address = addr_to_alloy(revm_addr);

            if revm_acct.is_selfdestructed() {
                self.accounts.insert(address, None);
                continue;
            }

            let info = &revm_acct.info;
            let mut acct = self.load_account(&address);
            acct.nonce = info.nonce;
            acct.balance = u256_to_alloy(info.balance);
            acct.code_hash = b256_to_alloy(info.code_hash);

            // Persist any new bytecode.
            if let Some(code) = &info.code {
                if !code.is_empty() {
                    let bytes = alloy_primitives::Bytes::from(code.original_bytes().to_vec());
                    self.code.insert(acct.code_hash, bytes);
                }
            }

            // Apply storage changes.
            for (slot, value) in revm_acct.storage.iter() {
                if value.is_changed() {
                    self.storage.insert(
                        (address, u256_to_alloy(*slot)),
                        u256_to_alloy(value.present_value()),
                    );
                }
            }

            self.accounts.insert(address, Some(acct));
        }
    }
}

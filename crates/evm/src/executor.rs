//! Block execution: runs each transaction through revm against a
//! [`StateOverlay`], collects receipts, applies the block reward, and reports
//! the resulting state root.

use revm::primitives::{
    BlockEnv, CfgEnv, CfgEnvWithHandlerCfg, EnvWithHandlerCfg, ExecutionResult, Output, SpecId,
    TxEnv, TxKind as RevmTxKind,
};
use revm::Evm;

use alloy_primitives::{Address, B256, U256};
use unicrium_types::{
    emission_between_wei, split_emission, Block, Log, Receipt, Transaction, TxKind,
    ECOSYSTEM_FUND_ADDRESS, SERVICE_POOL_ADDRESS, STAKING_ADDRESS,
};

use crate::convert::{addr_to_revm, u256_to_alloy as u256_to_alloy_local, u256_to_revm};

/// Gas charged for a native staking tx (stake / unstake / unjail): the same
/// as a plain transfer.
pub const STAKING_TX_GAS: u64 = 21_000;
use crate::db_adapter::StateOverlay;
use crate::error::{EvmError, Result};

fn hex_encode(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// Why a single tx couldn't run.
enum TxError {
    /// The tx is invalid for this block; nothing was executed.
    Invalid(String),
    /// Something is wrong with the node itself (e.g. storage).
    Fatal(EvmError),
}

/// PREVRANDAO for a block: its parent hash. It must be known before the
/// block executes and identical for the producer and every importer.
/// (`mix_hash` can't be used: it carries the post-execution staking root, so
/// the producer saw zero while importers saw the root — a guaranteed split
/// for any contract reading `block.prevrandao`.) Not unpredictable, like
/// PREVRANDAO on Ethereum isn't fully either; don't use it for value-bearing
/// randomness.
fn prevrandao_for(block: &Block) -> revm::primitives::B256 {
    revm::primitives::B256::from(block.header.parent_hash.0)
}

/// Block context for a read-only `eth_call`: the block the call is
/// simulated in (normally "the one after head").
#[derive(Debug, Clone, Copy)]
pub struct CallEnv {
    pub number: u64,
    pub timestamp: u64,
    /// Same derivation as real blocks: the parent's (i.e. head's) hash.
    pub prevrandao: B256,
}

/// How to treat a transaction that is invalid for this block (bad signature,
/// wrong nonce, can't pay for gas, fee below base fee, over the block's
/// remaining gas, ...). Such a tx can't be executed at all, so it never gets a
/// receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecMode {
    /// Building a block: drop the tx and carry on with the rest. The mempool
    /// only validates txs one by one, so a pair that is affordable separately
    /// but not together used to fail the whole block — and since the txs
    /// stayed in the pool, every later block too (chain halt).
    Produce,
    /// Checking someone else's block: an invalid tx makes the block invalid.
    Import,
}

/// Outcome of executing a full block.
pub struct ExecutionOutcome {
    /// The transactions that were executed, in order. Equal to the block's
    /// transactions in [`ExecMode::Import`]; in [`ExecMode::Produce`] the
    /// invalid ones are left out.
    pub transactions: Vec<Transaction>,
    pub receipts: Vec<Receipt>,
    pub gas_used: u64,
    /// Native staking actions found in this block (transfers to STAKING_ADDRESS).
    /// Applied to the staking layer by the consensus layer at commit time.
    pub staking_events: Vec<StakingEvent>,
    /// Hashes of txs dropped as invalid (Produce mode), with the reason, so
    /// the caller can evict them from the mempool.
    pub rejected: Vec<(B256, String)>,
}

/// A native staking action extracted from a block. `stake` deposits move value
/// from the sender's EVM balance into the staking layer; the EVM never sees
/// STAKING_ADDRESS gain balance (no double-counting).
#[derive(Debug, Clone)]
pub struct StakingEvent {
    pub staker: Address,
    pub amount: U256,
    pub kind: StakingKind,
    /// Ed25519 consensus pubkey carried in stake-deposit calldata (32 bytes).
    pub pubkey: Option<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StakingKind {
    Stake,
    Unstake,
    Unjail,
}

/// Executes blocks against persistent state.
pub struct Executor {
    spec_id: SpecId,
    /// First block with the post-quantum precompiles (hard fork PQ-1); tests may lower it.
    pq_height: u64,
}

impl Default for Executor {
    fn default() -> Self {
        // Shanghai gives us the modern fee market + PUSH0 without needing
        // post-Cancun blob plumbing.
        Executor {
            spec_id: SpecId::CANCUN,
            pq_height: unicrium_types::PQ_FORK_HEIGHT,
        }
    }
}

impl Executor {
    pub fn new(spec_id: SpecId) -> Self {
        Executor { spec_id, pq_height: unicrium_types::PQ_FORK_HEIGHT }
    }

    /// Activate the post-quantum precompiles from `height` on (tests and devnets).
    pub fn with_pq_height(mut self, height: u64) -> Self {
        self.pq_height = height;
        self
    }

    fn pq_active(&self, block_env: &BlockEnv) -> bool {
        block_env.number >= revm::primitives::U256::from(self.pq_height)
    }

    /// Execute `block` against `overlay`. On success the overlay holds all
    /// state changes (caller decides whether to persist). See [`ExecMode`]
    /// for how invalid transactions are handled. `parent_timestamp` sets how
    /// much the block mints (emission is time-based).
    pub fn execute_block(
        &self,
        overlay: &mut StateOverlay,
        block: &Block,
        mode: ExecMode,
        parent_timestamp: u64,
    ) -> Result<ExecutionOutcome> {
        let mut receipts = Vec::with_capacity(block.transactions.len());
        let mut included = Vec::with_capacity(block.transactions.len());
        let mut rejected = Vec::new();
        let mut cumulative_gas: u64 = 0;

        let block_env = self.block_env(block);

        let mut staking_events: Vec<StakingEvent> = Vec::new();

        // An invalid tx is dropped (Produce) or fails the block (Import).
        macro_rules! invalid {
            ($tx:expr, $why:expr) => {{
                let why: String = $why;
                match mode {
                    ExecMode::Produce => {
                        rejected.push(($tx.hash(), why));
                        continue;
                    }
                    ExecMode::Import => {
                        return Err(EvmError::InvalidTransaction(format!(
                            "tx {}: {why}",
                            $tx.hash()
                        )))
                    }
                }
            }};
        }

        // Produce mode: senders whose next tx did not fit this block; their later txs wait too.
        let mut deferred: std::collections::HashSet<alloy_primitives::Address> = std::collections::HashSet::new();
        for tx in &block.transactions {
            let signer = match tx.recover_signer() {
                Ok(s) => s,
                Err(e) => invalid!(tx, format!("signer recovery: {e}")),
            };
            if matches!(mode, ExecMode::Produce) && deferred.contains(&signer) {
                continue;
            }
            // A tx may not claim more gas than the block has left. When producing, it simply
            // waits for a later block (it is valid, so it must not be dropped from the pool).
            if matches!(mode, ExecMode::Produce) && cumulative_gas.saturating_add(tx.gas_limit) > block.header.gas_limit {
                deferred.insert(signer);
                continue;
            }
            if cumulative_gas.saturating_add(tx.gas_limit) > block.header.gas_limit {
                invalid!(
                    tx,
                    format!(
                        "gas limit {} exceeds block gas remaining {}",
                        tx.gas_limit,
                        block.header.gas_limit.saturating_sub(cumulative_gas)
                    )
                );
            }

            // Native staking: transfers to STAKING_ADDRESS bypass the EVM.
            // Value moves out of the sender's EVM balance into the staking
            // layer (STAKING_ADDRESS never accrues EVM balance — no double
            // counting), mirroring Ethereum's deposit-contract semantics.
            if tx.to == Some(STAKING_ADDRESS) {
                // Validity mirrors what revm checks for an ordinary tx: right
                // chain, fee at least the base fee, enough gas, matching nonce,
                // and the balance covers fee + value. An invalid staking tx is
                // handled like any invalid tx (dropped / block rejected). A
                // valid one always pays STAKING_TX_GAS and bumps the nonce, even
                // if the staking action itself is malformed — it used to be
                // free and, when it failed, left the nonce alone, so the same
                // tx could be replayed into blocks forever at no cost.
                let base_fee = block.header.base_fee_per_gas;
                if tx.chain_id != unicrium_types::chain_id() {
                    invalid!(tx, format!("wrong chain id {}", tx.chain_id));
                }
                if tx.max_fee_per_gas() < base_fee {
                    invalid!(tx, format!("max fee {} below base fee {base_fee}", tx.max_fee_per_gas()));
                }
                if tx.gas_limit < STAKING_TX_GAS {
                    invalid!(tx, format!("gas limit {} below {STAKING_TX_GAS}", tx.gas_limit));
                }
                let mut info = self.account_info(overlay, &signer);
                if info.nonce != tx.nonce {
                    invalid!(tx, format!("nonce {} but account is at {}", tx.nonce, info.nonce));
                }
                let price = tx.effective_gas_price(base_fee);
                let fee = U256::from(STAKING_TX_GAS) * U256::from(price);
                let stake_value = tx.value;
                let cost = fee.saturating_add(stake_value);
                if u256_to_alloy_local(info.balance) < cost {
                    invalid!(tx, "insufficient funds for fee + value".into());
                }

                // Charge the fee and bump the nonce (the tx is valid).
                info.balance -= u256_to_revm(fee);
                info.nonce += 1;

                // value > 0           -> STAKE (optional 32-byte calldata =
                //                        Ed25519 consensus pubkey)
                // "UNJL"              -> UNJAIL
                // value == 0, data>=32 -> UNSTAKE amount in the first 32 bytes
                //   (staked-balance check and refund happen in consensus)
                let event = if stake_value > U256::ZERO {
                    info.balance -= u256_to_revm(stake_value);
                    let pubkey = (tx.input.len() == 32).then(|| {
                        let mut pk = [0u8; 32];
                        pk.copy_from_slice(&tx.input[0..32]);
                        pk
                    });
                    Some(StakingEvent {
                        staker: signer,
                        amount: stake_value,
                        kind: StakingKind::Stake,
                        pubkey,
                    })
                } else if tx.input.as_ref() == b"UNJL" {
                    Some(StakingEvent {
                        staker: signer,
                        amount: U256::ZERO,
                        kind: StakingKind::Unjail,
                        pubkey: None,
                    })
                } else if tx.input.len() >= 32 {
                    let amount = U256::from_be_slice(&tx.input[0..32]);
                    (amount > U256::ZERO).then_some(StakingEvent {
                        staker: signer,
                        amount,
                        kind: StakingKind::Unstake,
                        pubkey: None,
                    })
                } else {
                    None
                };
                let success = event.is_some();
                staking_events.extend(event);
                self.put_account_info(overlay, &signer, info);

                // Fee split like EIP-1559: the base fee is burned, the tip
                // goes to the block's beneficiary.
                let tip = U256::from(STAKING_TX_GAS) * U256::from(price.saturating_sub(base_fee));
                if !tip.is_zero() {
                    let mut coinbase = self.account_info(overlay, &block.header.beneficiary);
                    coinbase.balance += u256_to_revm(tip);
                    self.put_account_info(overlay, &block.header.beneficiary, coinbase);
                }

                cumulative_gas = cumulative_gas.saturating_add(STAKING_TX_GAS);
                receipts.push(Receipt {
                    tx_hash: tx.hash(),
                    tx_type: tx.tx_type(),
                    success,
                    cumulative_gas_used: cumulative_gas,
                    gas_used: STAKING_TX_GAS,
                    logs: Vec::new(),
                    contract_address: None,
                });
                included.push(tx.clone());
                continue;
            }

            let tx_env = self.tx_env(tx, signer, block.header.base_fee_per_gas);
            let result = match self.run_tx(overlay, block_env.clone(), tx_env) {
                Ok(r) => r,
                // revm rejected the tx before executing it (nonce, funds,
                // base fee, intrinsic gas, chain id, ...). State is untouched.
                Err(TxError::Invalid(why)) => invalid!(tx, why),
                Err(TxError::Fatal(e)) => return Err(e),
            };

            cumulative_gas = cumulative_gas.saturating_add(result.gas_used());

            let (success, contract_address, logs) = match &result {
                ExecutionResult::Success { output, logs, .. } => {
                    let addr = match output {
                        Output::Create(_, Some(a)) => Some(Address::from(a.0 .0)),
                        _ => None,
                    };
                    (true, addr, convert_logs(logs))
                }
                ExecutionResult::Revert { .. } => (false, None, Vec::new()),
                ExecutionResult::Halt { .. } => (false, None, Vec::new()),
            };

            receipts.push(Receipt {
                tx_hash: tx.hash(),
                tx_type: tx.tx_type(),
                success,
                cumulative_gas_used: cumulative_gas,
                gas_used: result.gas_used(),
                logs,
                contract_address,
            });
            included.push(tx.clone());
        }

        // Mint this block's share of the time-based emission schedule: 70% to
        // the proposer, 20% to the service pool, 10% to the ecosystem fund.
        // Empty blocks mint too — the amount depends only on elapsed time, so
        // producing more blocks never creates more UNM.
        let minted = emission_between_wei(parent_timestamp, block.header.timestamp);
        if !minted.is_zero() {
            let (to_validator, to_service, to_ecosystem) = split_emission(minted);
            self.credit(overlay, &block.header.beneficiary, to_validator)?;
            self.credit(overlay, &SERVICE_POOL_ADDRESS, to_service)?;
            self.credit(overlay, &ECOSYSTEM_FUND_ADDRESS, to_ecosystem)?;
        }

        // Hard fork FUND-1: the pools have no key, so at the fork block their whole balance (this
        // block's emission included) goes to the founder wallets in equal thirds.
        if block.header.number == unicrium_types::FUND_FORK_HEIGHT {
            self.pay_out_pools(overlay);
        }

        // (The state root is computed by the caller once the overlay and the
        // staking changes are in place; computing it here as well only cost a
        // full state scan per block.)
        Ok(ExecutionOutcome {
            transactions: included,
            receipts,
            gas_used: cumulative_gas,
            staking_events,
            rejected,
        })
    }

    /// Read-only EVM call (eth_call): runs a message against the given state
    /// WITHOUT committing. Returns the raw output bytes. State is unchanged.
    /// Run a message against current state without committing anything and
    /// return the raw revm result (success/revert/halt + gas used). `to` of
    /// `None` simulates a contract creation. Gas is priced at zero, so only
    /// `value` must be covered by the sender's balance.
    #[allow(clippy::too_many_arguments)]
    pub fn simulate(
        &self,
        overlay: &mut StateOverlay,
        ctx: CallEnv,
        from: Address,
        to: Option<Address>,
        data: Vec<u8>,
        value: U256,
        gas_limit: u64,
    ) -> Result<ExecutionResult> {
        let mut block_env = BlockEnv::default();
        block_env.gas_limit = u256_to_revm(U256::from(unicrium_types::BLOCK_GAS_LIMIT));
        block_env.basefee = u256_to_revm(U256::ZERO);
        block_env.number = u256_to_revm(U256::from(ctx.number));
        block_env.timestamp = u256_to_revm(U256::from(ctx.timestamp));
        block_env.prevrandao = Some(revm::primitives::B256::from(ctx.prevrandao.0));

        let mut tx = TxEnv::default();
        tx.caller = addr_to_revm(from);
        tx.transact_to = match to {
            Some(to) => RevmTxKind::Call(addr_to_revm(to)),
            None => RevmTxKind::Create,
        };
        tx.data = data.into();
        tx.value = u256_to_revm(value);
        tx.gas_limit = gas_limit;
        tx.gas_price = u256_to_revm(U256::ZERO);

        let mut cfg = CfgEnv::default();
        cfg.chain_id = unicrium_types::chain_id();
        let cfg = CfgEnvWithHandlerCfg::new_with_spec_id(cfg, self.spec_id);
        let pq = self.pq_active(&block_env);
        let env = EnvWithHandlerCfg::new_with_cfg_env(cfg, block_env, tx);

        let builder = Evm::builder().with_db(overlay).with_env_with_handler_cfg(env);
        let mut evm = if pq { builder.append_handler_register(crate::pq::register).build() } else { builder.build() };

        let result = evm
            .transact()
            .map_err(|e| EvmError::Execution(format!("{e:?}")))?;
        Ok(result.result)
    }

    pub fn call(
        &self,
        overlay: &mut StateOverlay,
        ctx: CallEnv,
        from: Address,
        to: Address,
        data: Vec<u8>,
        value: U256,
    ) -> Result<Vec<u8>> {
        let result = self.simulate(
            overlay,
            ctx,
            from,
            Some(to),
            data,
            value,
            unicrium_types::BLOCK_GAS_LIMIT,
        )?;
        match result {
            ExecutionResult::Success { output, .. } => Ok(match output {
                Output::Call(b) => b.to_vec(),
                Output::Create(b, _) => b.to_vec(),
            }),
            ExecutionResult::Revert { output, .. } => {
                Err(EvmError::Execution(format!("reverted: 0x{}", hex_encode(&output))))
            }
            ExecutionResult::Halt { reason, .. } => {
                Err(EvmError::Execution(format!("halted: {reason:?}")))
            }
        }
    }

    fn run_tx(
        &self,
        overlay: &mut StateOverlay,
        block_env: BlockEnv,
        tx_env: TxEnv,
    ) -> std::result::Result<ExecutionResult, TxError> {
        let mut cfg = CfgEnv::default();
        cfg.chain_id = unicrium_types::chain_id();
        let cfg = CfgEnvWithHandlerCfg::new_with_spec_id(cfg, self.spec_id);
        let pq = self.pq_active(&block_env);
        let env = EnvWithHandlerCfg::new_with_cfg_env(cfg, block_env, tx_env);

        let builder = Evm::builder().with_db(overlay).with_env_with_handler_cfg(env);
        let mut evm = if pq { builder.append_handler_register(crate::pq::register).build() } else { builder.build() };

        evm.transact_commit().map_err(|e| match e {
            // Validation failures: the tx can't be included in this block.
            revm::primitives::EVMError::Transaction(t) => TxError::Invalid(format!("{t:?}")),
            revm::primitives::EVMError::Header(h) => TxError::Invalid(format!("{h:?}")),
            other => TxError::Fatal(EvmError::Execution(format!("{other:?}"))),
        })
    }

    fn block_env(&self, block: &Block) -> BlockEnv {
        let mut env = BlockEnv::default();
        env.number = u256_to_revm(U256::from(block.header.number));
        env.timestamp = u256_to_revm(U256::from(block.header.timestamp));
        env.gas_limit = u256_to_revm(U256::from(block.header.gas_limit));
        env.basefee = u256_to_revm(U256::from(block.header.base_fee_per_gas));
        env.coinbase = addr_to_revm(block.header.beneficiary);
        env.difficulty = u256_to_revm(block.header.difficulty);
        env.prevrandao = Some(prevrandao_for(block));
        env
    }

    fn tx_env(&self, tx: &Transaction, signer: Address, base_fee: u128) -> TxEnv {
        let mut env = TxEnv::default();
        env.caller = addr_to_revm(signer);
        env.gas_limit = tx.gas_limit;
        env.value = u256_to_revm(tx.value);
        env.data = tx.input.0.clone().into();
        env.nonce = Some(tx.nonce);
        env.chain_id = Some(tx.chain_id);
        env.transact_to = match tx.to {
            Some(to) => RevmTxKind::Call(addr_to_revm(to)),
            None => RevmTxKind::Create,
        };
        match tx.kind {
            TxKind::Legacy { gas_price } => {
                env.gas_price = u256_to_revm(U256::from(gas_price));
                env.gas_priority_fee = None;
            }
            TxKind::Eip1559 {
                max_fee_per_gas,
                max_priority_fee_per_gas,
            } => {
                let _ = base_fee;
                env.gas_price = u256_to_revm(U256::from(max_fee_per_gas));
                env.gas_priority_fee = Some(u256_to_revm(U256::from(max_priority_fee_per_gas)));
            }
        }
        env
    }

    /// Current account info as seen through the overlay (default if absent).
    fn account_info(&self, overlay: &mut StateOverlay, address: &Address) -> revm::primitives::AccountInfo {
        use revm::Database as _;
        match overlay.basic(addr_to_revm(*address)) {
            Ok(Some(info)) => info,
            _ => revm::primitives::AccountInfo::default(),
        }
    }

    /// Write `info` back through the same commit path revm uses.
    fn put_account_info(
        &self,
        overlay: &mut StateOverlay,
        address: &Address,
        info: revm::primitives::AccountInfo,
    ) {
        use revm::primitives::Account as RevmAccount;
        use revm::primitives::HashMap as RevmHashMap;
        use revm::DatabaseCommit as _;
        let mut acct = RevmAccount::from(info);
        acct.mark_touch();
        let mut changes: RevmHashMap<revm::primitives::Address, RevmAccount> =
            RevmHashMap::default();
        changes.insert(addr_to_revm(*address), acct);
        overlay.commit(changes);
    }

    /// FUND-1: empty the ecosystem fund and the service pool into FUND_RECIPIENTS, equal shares; the
    /// wei left over by the division goes to the first recipient, so no UNM is created or lost.
    fn pay_out_pools(&self, overlay: &mut StateOverlay) {
        use revm::primitives::U256 as RU256;
        let mut total = RU256::ZERO;
        for pool in [ECOSYSTEM_FUND_ADDRESS, SERVICE_POOL_ADDRESS] {
            let mut info = self.account_info(overlay, &pool);
            total += info.balance;
            info.balance = RU256::ZERO;
            self.put_account_info(overlay, &pool, info);
        }
        let n = RU256::from(unicrium_types::FUND_RECIPIENTS.len());
        let share = total / n;
        let rest = total - share * n;
        for (i, to) in unicrium_types::FUND_RECIPIENTS.iter().enumerate() {
            let mut info = self.account_info(overlay, to);
            info.balance += if i == 0 { share + rest } else { share };
            self.put_account_info(overlay, to, info);
        }
        tracing::warn!("hard fork FUND-1: paid {total} wei from the ecosystem fund and the service pool to the founder wallets");
    }

    /// Add `reward` wei to `beneficiary`'s balance.
    fn credit(
        &self,
        overlay: &mut StateOverlay,
        beneficiary: &Address,
        reward: U256,
    ) -> Result<()> {
        use revm::primitives::Account as RevmAccount;
        use revm::primitives::HashMap as RevmHashMap;

        if reward.is_zero() {
            return Ok(());
        }

        // Read current info, bump balance, commit via the same path as txs.
        use revm::Database as _;
        let revm_addr = addr_to_revm(*beneficiary);
        let mut info = overlay
            .basic(revm_addr)
            .map_err(|_| EvmError::Execution("infallible".into()))?
            .unwrap_or_default();
        info.balance += u256_to_revm(reward);

        let mut acct = RevmAccount::from(info);
        acct.mark_touch();

        use revm::DatabaseCommit as _;
        let mut changes: RevmHashMap<revm::primitives::Address, RevmAccount> = RevmHashMap::default();
        changes.insert(revm_addr, acct);
        overlay.commit(changes);
        Ok(())
    }
}

fn convert_logs(logs: &[revm::primitives::Log]) -> Vec<Log> {
    logs.iter()
        .map(|l| Log {
            address: Address::from(l.address.0 .0),
            topics: l
                .data
                .topics()
                .iter()
                .map(|t| B256::from(t.0))
                .collect(),
            data: alloy_primitives::Bytes::from(l.data.data.to_vec()),
        })
        .collect()
}

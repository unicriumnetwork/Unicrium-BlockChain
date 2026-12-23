//! The node's block executor (evm/src/executor.rs, Import mode), line for line, on [`Overlay`].

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use alloy_primitives::{Address, B256, U256};
use revm::primitives::{
    BlockEnv, CfgEnv, CfgEnvWithHandlerCfg, EnvWithHandlerCfg, ExecutionResult, Output, TxEnv, TxKind as RevmTxKind,
};
use revm::Evm;

use crate::state::{Missing, Overlay};
use crate::types::*;

pub const STAKING_TX_GAS: u64 = 21_000;

#[derive(Debug, Clone)]
pub struct StakingEvent {
    pub staker: Address,
    pub amount: U256,
    pub kind: StakingKind,
    pub pubkey: Option<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StakingKind {
    Stake,
    Unstake,
    Unjail,
}

pub struct ExecutionOutcome {
    pub receipts: Vec<Receipt>,
    pub gas_used: u64,
    pub staking_events: Vec<StakingEvent>,
}

/// Why a block cannot be checked or is invalid.
#[derive(Debug, Clone)]
pub enum ExecError {
    /// The witness lacks something (on the gateway: add it and retry).
    Missing(Missing),
    /// The block is invalid.
    Invalid(String),
}

enum TxError {
    Invalid(String),
    Fatal(ExecError),
}

fn ru(v: U256) -> revm::primitives::U256 {
    revm::primitives::U256::from_be_bytes(v.to_be_bytes::<32>())
}
fn au(v: revm::primitives::U256) -> U256 {
    U256::from_be_bytes(v.to_be_bytes::<32>())
}
fn ra(a: Address) -> revm::primitives::Address {
    revm::primitives::Address::from(a.0 .0)
}

pub struct Executor {
    pub chain_id: u64,
    pub genesis_ts: u64,
}

impl Executor {
    fn pq_active(&self, env: &BlockEnv) -> bool {
        env.number >= revm::primitives::U256::from(PQ_FORK_HEIGHT)
    }

    pub fn execute_block(&self, overlay: &mut Overlay<'_, '_>, block: &Block, parent_timestamp: u64) -> Result<ExecutionOutcome, ExecError> {
        let mut receipts = Vec::with_capacity(block.transactions.len());
        let mut cumulative_gas: u64 = 0;
        let block_env = self.block_env(block);
        let mut staking_events: Vec<StakingEvent> = Vec::new();

        macro_rules! invalid {
            ($tx:expr, $why:expr) => {{
                let why: String = $why;
                return Err(ExecError::Invalid(format!("tx {}: {why}", $tx.hash())));
            }};
        }

        for tx in &block.transactions {
            let signer = match tx.recover_signer() {
                Ok(s) => s,
                Err(e) => invalid!(tx, format!("signer recovery: {e}")),
            };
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

            if tx.to == Some(STAKING_ADDRESS) {
                let base_fee = block.header.base_fee_per_gas;
                if tx.chain_id != self.chain_id {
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
                if au(info.balance) < cost {
                    invalid!(tx, "insufficient funds for fee + value".into());
                }
                info.balance -= ru(fee);
                info.nonce += 1;
                let event = if stake_value > U256::ZERO {
                    info.balance -= ru(stake_value);
                    let pubkey = (tx.input.len() == 32).then(|| {
                        let mut pk = [0u8; 32];
                        pk.copy_from_slice(&tx.input[0..32]);
                        pk
                    });
                    Some(StakingEvent { staker: signer, amount: stake_value, kind: StakingKind::Stake, pubkey })
                } else if tx.input.as_ref() == b"UNJL" {
                    Some(StakingEvent { staker: signer, amount: U256::ZERO, kind: StakingKind::Unjail, pubkey: None })
                } else if tx.input.len() >= 32 {
                    let amount = U256::from_be_slice(&tx.input[0..32]);
                    (amount > U256::ZERO).then_some(StakingEvent { staker: signer, amount, kind: StakingKind::Unstake, pubkey: None })
                } else {
                    None
                };
                let success = event.is_some();
                staking_events.extend(event);
                self.put_account_info(overlay, &signer, info);
                let tip = U256::from(STAKING_TX_GAS) * U256::from(price.saturating_sub(base_fee));
                if !tip.is_zero() {
                    let mut coinbase = self.account_info(overlay, &block.header.beneficiary);
                    coinbase.balance += ru(tip);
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
                continue;
            }

            let tx_env = self.tx_env(tx, signer);
            let result = match self.run_tx(overlay, block_env.clone(), tx_env) {
                Ok(r) => r,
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
        }

        let minted = emission_between_wei(self.genesis_ts, parent_timestamp, block.header.timestamp);
        if !minted.is_zero() {
            let (to_validator, to_service, to_ecosystem) = split_emission(minted);
            self.credit(overlay, &block.header.beneficiary, to_validator);
            self.credit(overlay, &SERVICE_POOL_ADDRESS, to_service);
            self.credit(overlay, &ECOSYSTEM_FUND_ADDRESS, to_ecosystem);
        }
        if block.header.number == FUND_FORK_HEIGHT {
            self.pay_out_pools(overlay);
        }
        if let Some(m) = &overlay.state.missing {
            return Err(ExecError::Missing(m.clone()));
        }
        Ok(ExecutionOutcome { receipts, gas_used: cumulative_gas, staking_events })
    }

    fn run_tx(&self, overlay: &mut Overlay<'_, '_>, block_env: BlockEnv, tx_env: TxEnv) -> Result<ExecutionResult, TxError> {
        let mut cfg = CfgEnv::default();
        cfg.chain_id = self.chain_id;
        let cfg = CfgEnvWithHandlerCfg::new_with_spec_id(cfg, SPEC_ID);
        let pq = self.pq_active(&block_env);
        let env = EnvWithHandlerCfg::new_with_cfg_env(cfg, block_env, tx_env);
        let builder = Evm::builder().with_db(&mut *overlay).with_env_with_handler_cfg(env);
        let mut evm = if pq { builder.append_handler_register(crate::pq::register).build() } else { builder.build() };
        let r = evm.transact_commit();
        drop(evm);
        r.map_err(|e| match e {
            revm::primitives::EVMError::Transaction(t) => TxError::Invalid(format!("{t:?}")),
            revm::primitives::EVMError::Header(h) => TxError::Invalid(format!("{h:?}")),
            revm::primitives::EVMError::Database(m) => TxError::Fatal(ExecError::Missing(m)),
            other => TxError::Fatal(ExecError::Invalid(format!("{other:?}"))),
        })
    }

    fn block_env(&self, block: &Block) -> BlockEnv {
        let mut env = BlockEnv::default();
        env.number = ru(U256::from(block.header.number));
        env.timestamp = ru(U256::from(block.header.timestamp));
        env.gas_limit = ru(U256::from(block.header.gas_limit));
        env.basefee = ru(U256::from(block.header.base_fee_per_gas));
        env.coinbase = ra(block.header.beneficiary);
        env.difficulty = ru(block.header.difficulty);
        env.prevrandao = Some(revm::primitives::B256::from(block.header.parent_hash.0));
        env
    }

    fn tx_env(&self, tx: &Transaction, signer: Address) -> TxEnv {
        let mut env = TxEnv::default();
        env.caller = ra(signer);
        env.gas_limit = tx.gas_limit;
        env.value = ru(tx.value);
        env.data = tx.input.0.clone().into();
        env.nonce = Some(tx.nonce);
        env.chain_id = Some(tx.chain_id);
        env.transact_to = match tx.to {
            Some(to) => RevmTxKind::Call(ra(to)),
            None => RevmTxKind::Create,
        };
        match tx.kind {
            TxKind::Legacy { gas_price } => {
                env.gas_price = ru(U256::from(gas_price));
                env.gas_priority_fee = None;
            }
            TxKind::Eip1559 { max_fee_per_gas, max_priority_fee_per_gas } => {
                env.gas_price = ru(U256::from(max_fee_per_gas));
                env.gas_priority_fee = Some(ru(U256::from(max_priority_fee_per_gas)));
            }
        }
        env
    }

    fn account_info(&self, overlay: &mut Overlay<'_, '_>, address: &Address) -> revm::primitives::AccountInfo {
        use revm::Database as _;
        match overlay.basic(ra(*address)) {
            Ok(Some(info)) => info,
            _ => revm::primitives::AccountInfo::default(),
        }
    }

    fn put_account_info(&self, overlay: &mut Overlay<'_, '_>, address: &Address, info: revm::primitives::AccountInfo) {
        use revm::primitives::Account as RevmAccount;
        use revm::DatabaseCommit as _;
        let mut acct = RevmAccount::from(info);
        acct.mark_touch();
        let mut changes: revm::primitives::HashMap<revm::primitives::Address, RevmAccount> = Default::default();
        changes.insert(ra(*address), acct);
        overlay.commit(changes);
    }

    fn pay_out_pools(&self, overlay: &mut Overlay<'_, '_>) {
        use revm::primitives::U256 as RU256;
        let mut total = RU256::ZERO;
        for pool in [ECOSYSTEM_FUND_ADDRESS, SERVICE_POOL_ADDRESS] {
            let mut info = self.account_info(overlay, &pool);
            total += info.balance;
            info.balance = RU256::ZERO;
            self.put_account_info(overlay, &pool, info);
        }
        let n = RU256::from(FUND_RECIPIENTS.len());
        let share = total / n;
        let rest = total - share * n;
        for (i, to) in FUND_RECIPIENTS.iter().enumerate() {
            let mut info = self.account_info(overlay, to);
            info.balance += if i == 0 { share + rest } else { share };
            self.put_account_info(overlay, to, info);
        }
    }

    fn credit(&self, overlay: &mut Overlay<'_, '_>, beneficiary: &Address, reward: U256) {
        if reward.is_zero() {
            return;
        }
        use revm::Database as _;
        let mut info = overlay.basic(ra(*beneficiary)).ok().flatten().unwrap_or_default();
        info.balance += ru(reward);
        self.put_account_info(overlay, beneficiary, info);
    }
}

fn convert_logs(logs: &[revm::primitives::Log]) -> Vec<Log> {
    logs.iter()
        .map(|l| Log {
            address: Address::from(l.address.0 .0),
            topics: l.data.topics().iter().map(|t| B256::from(t.0)).collect(),
            data: alloy_primitives::Bytes::from(l.data.data.to_vec()),
        })
        .collect()
}

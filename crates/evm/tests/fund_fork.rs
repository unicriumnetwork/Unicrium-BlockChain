//! Hard fork FUND-1: at the fork block the ecosystem fund and the service pool are paid out in equal
//! thirds to the founder wallets (remainder to the first); before and after it nothing moves.
use alloy_primitives::{Address, Bloom, Bytes, B256, U256};
use revm::Database as _;
use unicrium_evm::{ExecMode, Executor, StateOverlay};
use unicrium_storage::{Database, StateDb};
use unicrium_types::{Account, Block, Header, ECOSYSTEM_FUND_ADDRESS, FUND_FORK_HEIGHT, FUND_RECIPIENTS, SERVICE_POOL_ADDRESS};

fn block(number: u64, ts: u64) -> Block {
    Block {
        header: Header {
            parent_hash: B256::ZERO,
            ommers_hash: B256::ZERO,
            beneficiary: Address::repeat_byte(0xbb),
            state_root: B256::ZERO,
            transactions_root: B256::ZERO,
            receipts_root: B256::ZERO,
            logs_bloom: Bloom::ZERO,
            difficulty: U256::ZERO,
            number,
            gas_limit: 30_000_000,
            gas_used: 0,
            timestamp: ts,
            extra_data: Bytes::new(),
            mix_hash: B256::ZERO,
            nonce: 0,
            base_fee_per_gas: 1_000_000_000,
        },
        transactions: vec![],
        seal: None,
        bft: None,
    }
}

/// Balances after executing one empty block at `number` (no emission: same timestamp as the parent).
fn run(number: u64) -> Vec<U256> {
    let dir = tempfile::tempdir().unwrap();
    let state = StateDb::new(Database::open(dir.path()).unwrap());
    let set = |a: &Address, wei: u64| state.set_account(a, &Account { balance: U256::from(wei), ..Default::default() }).unwrap();
    set(&ECOSYSTEM_FUND_ADDRESS, 1_000);
    set(&SERVICE_POOL_ADDRESS, 2_002);
    set(&FUND_RECIPIENTS[1], 5);
    let mut overlay = StateOverlay::new(state);
    Executor::default().execute_block(&mut overlay, &block(number, 1_800_000_000), ExecMode::Import, 1_800_000_000).unwrap();
    let mut bal = |a: &Address| {
        overlay
            .basic(revm::primitives::Address::from(a.0 .0))
            .unwrap()
            .map(|i| U256::from_be_bytes(i.balance.to_be_bytes::<32>()))
            .unwrap_or_default()
    };
    vec![
        bal(&ECOSYSTEM_FUND_ADDRESS),
        bal(&SERVICE_POOL_ADDRESS),
        bal(&FUND_RECIPIENTS[0]),
        bal(&FUND_RECIPIENTS[1]),
        bal(&FUND_RECIPIENTS[2]),
    ]
}

#[test]
fn pools_paid_out_only_at_the_fork_block() {
    let u = |n: u64| U256::from(n);
    // 3,002 wei in the pools: 1,000 each, the 2 left over to the first recipient
    assert_eq!(run(FUND_FORK_HEIGHT), vec![u(0), u(0), u(1_002), u(1_005), u(1_000)]);
    let untouched = vec![u(1_000), u(2_002), u(0), u(5), u(0)];
    assert_eq!(run(FUND_FORK_HEIGHT - 1), untouched);
    assert_eq!(run(FUND_FORK_HEIGHT + 1), untouched);
}

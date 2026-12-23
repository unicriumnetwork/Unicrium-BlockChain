//! Hard fork PQ-1: the ML-DSA-65 precompile at 0x…0d01 exists from the fork height on, not before.
use alloy_primitives::{Address, B256, U256};
use unicrium_evm::pq::{EIP8355_MLDSA65, MLDSA65_VERIFY};
use unicrium_evm::{CallEnv, ExecutionResult, Executor, StateOverlay};
use unicrium_storage::{Database, StateDb};

include!("../src/pq_vectors.rs");

fn call_at(height: u64, fork: u64, input: Vec<u8>) -> ExecutionResult {
    call_at_to(height, fork, MLDSA65_VERIFY, input)
}

fn call_at_to(height: u64, fork: u64, to: Address, input: Vec<u8>) -> ExecutionResult {
    let dir = tempfile::tempdir().unwrap();
    let mut overlay = StateOverlay::new(StateDb::new(Database::open(dir.path()).unwrap()));
    let ctx = CallEnv { number: height, timestamp: 1_800_000_000, prevrandao: B256::ZERO };
    Executor::default()
        .with_pq_height(fork)
        .simulate(&mut overlay, ctx, Address::repeat_byte(0x11), Some(to), input, U256::ZERO, 1_000_000)
        .unwrap()
}

fn output(r: &ExecutionResult) -> (Vec<u8>, u64) {
    match r {
        ExecutionResult::Success { output, gas_used, .. } => (output.data().to_vec(), *gas_used),
        other => panic!("call failed: {other:?}"),
    }
}

#[test]
fn precompile_only_from_the_fork_height() {
    let input = [hex(PK), hex(SIG), hex(MSG)].concat();
    let mut one = vec![0u8; 32];
    one[31] = 1;
    // before the fork the address is an empty account: the call succeeds with no output
    let (before, gas_before) = output(&call_at(99, 100, input.clone()));
    assert!(before.is_empty());
    // from the fork on it verifies the signature
    let (at, gas_at) = output(&call_at(100, 100, input.clone()));
    assert_eq!(at, one);
    assert!(gas_at > gas_before + 8_900, "precompile gas charged ({gas_before} -> {gas_at})");
    // the EIP-8355 address does the same from the fork on, at its own (lower) gas
    let (eth_before, _) = output(&call_at_to(99, 100, EIP8355_MLDSA65, input.clone()));
    assert!(eth_before.is_empty());
    let (eth_at, gas_eth) = output(&call_at_to(100, 100, EIP8355_MLDSA65, input.clone()));
    assert_eq!(eth_at, one);
    assert_eq!(gas_at, gas_eth); // both charge 9000 + 6 per message word
    let mut bad = input.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert_eq!(output(&call_at(101, 100, bad)).0, vec![0u8; 32]);
    // the default executor follows the mainnet height: nothing one block before it, verification from it on
    let at_mainnet = |n: u64| {
        let dir = tempfile::tempdir().unwrap();
        let mut overlay = StateOverlay::new(StateDb::new(Database::open(dir.path()).unwrap()));
        let r = Executor::default()
            .simulate(&mut overlay, CallEnv { number: n, timestamp: 1, prevrandao: B256::ZERO }, Address::repeat_byte(1), Some(MLDSA65_VERIFY), input.clone(), U256::ZERO, 1_000_000)
            .unwrap();
        output(&r).0
    };
    assert!(at_mainnet(unicrium_types::PQ_FORK_HEIGHT - 1).is_empty());
    assert_eq!(at_mainnet(unicrium_types::PQ_FORK_HEIGHT), one);
}

//! The node's post-quantum precompiles (evm/src/pq.rs), verbatim apart from `alloc::sync::Arc`.

use alloy_primitives::{address, Address};
use fips204::traits::{SerDes, Verifier};
use fips204::{ml_dsa_44, ml_dsa_65, ml_dsa_87};
use revm::precompile::{Precompile, PrecompileError, PrecompileErrors, PrecompileOutput, PrecompileResult};
use revm::primitives::Bytes;
use revm::{ContextPrecompile, Database};
use alloc::sync::Arc;

/// 0x…0d01 ("D" for Dilithium, the name ML-DSA came from).
pub const MLDSA65_VERIFY: Address = address!("0000000000000000000000000000000000000d01");
/// Ethereum draft EIP-8355 addresses.
pub const EIP8355_MLDSA44: Address = address!("0000000000000000000000000000000000000012");
pub const EIP8355_MLDSA65: Address = address!("0000000000000000000000000000000000000013");
pub const EIP8355_MLDSA87: Address = address!("0000000000000000000000000000000000000014");

pub const MLDSA65_PK_LEN: usize = ml_dsa_65::PK_LEN; // 1952
pub const MLDSA65_SIG_LEN: usize = ml_dsa_65::SIG_LEN; // 3309
pub const MLDSA65_BASE_GAS: u64 = 9_000; // 0x…0d01, same as EIP-8355 (benchmarked: cheaper per ns than ecrecover)
pub const MLDSA_WORD_GAS: u64 = 6;
pub const EIP8355_BASE_GAS: [u64; 3] = [6_500, 9_000, 13_500]; // 44, 65, 87

fn word(ok: bool) -> Bytes {
    let mut out = [0u8; 32];
    out[31] = ok as u8;
    Bytes::copy_from_slice(&out)
}

macro_rules! verifier {
    ($name:ident, $m:ident) => {
        /// Pure and deterministic: the same input gives the same output and gas on every node.
        fn $name(input: &[u8], base_gas: u64, gas_limit: u64) -> PrecompileResult {
            const PK: usize = $m::PK_LEN;
            const SIG: usize = $m::SIG_LEN;
            let msg_len = input.len().saturating_sub(PK + SIG) as u64;
            let gas = base_gas + MLDSA_WORD_GAS * msg_len.div_ceil(32);
            if gas > gas_limit {
                return Err(PrecompileErrors::Error(PrecompileError::OutOfGas));
            }
            if input.len() < PK + SIG {
                return Ok(PrecompileOutput::new(gas, word(false)));
            }
            let (pk, rest) = input.split_at(PK);
            let (sig, msg) = rest.split_at(SIG);
            let ok = (|| {
                let pk = $m::PublicKey::try_from_bytes(pk.try_into().ok()?).ok()?;
                let sig: [u8; SIG] = sig.try_into().ok()?;
                Some(pk.verify(msg, &sig, &[]))
            })()
            .unwrap_or(false);
            Ok(PrecompileOutput::new(gas, word(ok)))
        }
    };
}
verifier!(verify44, ml_dsa_44);
verifier!(verify65, ml_dsa_65);
verifier!(verify87, ml_dsa_87);

/// 0x…0d01: ML-DSA-65, base gas 9000.
pub fn mldsa65_verify(input: &Bytes, gas_limit: u64) -> PrecompileResult {
    verify65(input, MLDSA65_BASE_GAS, gas_limit)
}
/// 0x12: ML-DSA-44 (EIP-8355).
pub fn eip8355_mldsa44(input: &Bytes, gas_limit: u64) -> PrecompileResult {
    verify44(input, EIP8355_BASE_GAS[0], gas_limit)
}
/// 0x13: ML-DSA-65 (EIP-8355).
pub fn eip8355_mldsa65(input: &Bytes, gas_limit: u64) -> PrecompileResult {
    verify65(input, EIP8355_BASE_GAS[1], gas_limit)
}
/// 0x14: ML-DSA-87 (EIP-8355).
pub fn eip8355_mldsa87(input: &Bytes, gas_limit: u64) -> PrecompileResult {
    verify87(input, EIP8355_BASE_GAS[2], gas_limit)
}

/// revm handler register that adds the post-quantum precompiles to the mainnet set.
pub fn register<EXT, DB: Database>(handler: &mut revm::handler::register::EvmHandler<'_, EXT, DB>) {
    let precompiles = handler.pre_execution.load_precompiles();
    handler.pre_execution.load_precompiles = Arc::new(move || {
        let mut p = precompiles.clone();
        p.extend([
            (MLDSA65_VERIFY, ContextPrecompile::Ordinary(Precompile::Standard(mldsa65_verify))),
            (EIP8355_MLDSA44, ContextPrecompile::Ordinary(Precompile::Standard(eip8355_mldsa44))),
            (EIP8355_MLDSA65, ContextPrecompile::Ordinary(Precompile::Standard(eip8355_mldsa65))),
            (EIP8355_MLDSA87, ContextPrecompile::Ordinary(Precompile::Standard(eip8355_mldsa87))),
        ]);
        p
    });
}

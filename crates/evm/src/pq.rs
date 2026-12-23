//! Post-quantum signature verification precompiles (Unicrium hard fork "PQ-1").
//!
//! ML-DSA (FIPS 204), pure mode with an empty context string, the same as `ml_dsa{44,65,87}.verify(sig, msg, pk)`
//! in @noble/post-quantum. Contracts call them like ecrecover:
//!
//!   input  = publicKey || signature || message (any length, zero allowed)
//!   output = 32 bytes: 0x…01 when the signature is valid, 0x…00 otherwise (wrong signature, malformed encoding or
//!            an input shorter than publicKey + signature). They never revert; only running out of gas fails the call.
//!   gas    = BASE + 6 per 32-byte word of the message, charged before any verification work
//!
//! Addresses:
//!   0x12 / 0x13 / 0x14  ML-DSA-44 / -65 / -87, as in Ethereum's draft EIP-8355 (same layout, output and gas:
//!                       BASE 6500 / 9000 / 13500), so contracts written for it run here unchanged.
//!   0x…0d01             ML-DSA-65, Unicrium's own address (BASE 9000), kept stable whatever Ethereum finalizes.
//!
//! They exist only from [`unicrium_types::PQ_FORK_HEIGHT`] on; below it these addresses are empty accounts.

use alloy_primitives::{address, Address};
use fips204::traits::{SerDes, Verifier};
use fips204::{ml_dsa_44, ml_dsa_65, ml_dsa_87};
use revm::precompile::{Precompile, PrecompileError, PrecompileErrors, PrecompileOutput, PrecompileResult};
use revm::primitives::Bytes;
use revm::{ContextPrecompile, Database};
use std::sync::Arc;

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

#[cfg(test)]
mod tests {
    use super::*;

    // Generated with @noble/post-quantum 0.5.2 (keygen seed 0x07*32) — see tools/pq-vectors.mjs
    include!("pq_vectors.rs");

    fn input(pk: &[u8], sig: &[u8], msg: &[u8]) -> Bytes {
        Bytes::from([pk, sig, msg].concat())
    }
    type Pre = fn(&Bytes, u64) -> PrecompileResult;
    fn all() -> [(Pre, &'static str, &'static str, u64); 4] {
        [
            (mldsa65_verify, PK, SIG, 9_000),
            (eip8355_mldsa44, PK_44, SIG_44, 6_500),
            (eip8355_mldsa65, PK, SIG, 9_000),
            (eip8355_mldsa87, PK_87, SIG_87, 13_500),
        ]
    }

    #[test]
    fn verifies_noble_signatures() {
        for (f, pk, sig, base) in all() {
            let out = f(&input(&hex(pk), &hex(sig), &hex(MSG)), 1_000_000).unwrap();
            assert_eq!(out.bytes, word(true));
            assert_eq!(out.gas_used, base + MLDSA_WORD_GAS);
        }
    }

    #[test]
    fn rejects_tampering_without_reverting() {
        for (f, pk, sig, _) in all() {
            let (pk, sig, msg) = (hex(pk), hex(sig), hex(MSG));
            let mut m2 = msg.clone();
            m2[0] ^= 1;
            let mut s2 = sig.clone();
            s2[100] ^= 1;
            let mut p2 = pk.clone();
            p2[40] ^= 1;
            for i in [input(&pk, &sig, &m2), input(&pk, &s2, &msg), input(&p2, &sig, &msg), Bytes::from(vec![0u8; 10]), Bytes::new()] {
                assert_eq!(f(&i, 1_000_000).unwrap().bytes, word(false));
            }
            let garbage = Bytes::from(vec![0xffu8; pk.len() + sig.len() + 32]);
            assert_eq!(f(&garbage, 1_000_000).unwrap().bytes, word(false));
        }
        // a signature of another level is not accepted at the wrong address
        assert_eq!(eip8355_mldsa44(&input(&hex(PK), &hex(SIG), &hex(MSG)), 1_000_000).unwrap().bytes, word(false));
    }

    #[test]
    fn charges_gas_first_and_short_input_costs_base() {
        for (f, pk, sig, base) in all() {
            let i = input(&hex(pk), &hex(sig), &hex(MSG));
            assert!(matches!(f(&i, base + 5), Err(PrecompileErrors::Error(PrecompileError::OutOfGas))));
            assert_eq!(f(&input(&hex(pk), &hex(sig), &[0u8; 100]), 1_000_000).unwrap().gas_used, base + 4 * MLDSA_WORD_GAS);
            // an empty message is a valid input (the vectors sign a 32-byte message, so this one is false)
            assert_eq!(f(&input(&hex(pk), &hex(sig), &[]), 1_000_000).unwrap(), PrecompileOutput::new(base, word(false)));
            assert_eq!(f(&Bytes::from(vec![1u8; 7]), 1_000_000).unwrap().gas_used, base);
        }
    }

    /// cargo test --release -p unicrium-evm bench_vs_ecrecover -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_vs_ecrecover() {
        use std::time::Instant;
        let n = 300;
        let ec_in = Bytes::from(hex("18c547e4f7b0f325ad1e56f57e26c745b09a3e503d86e00e5255ff7f715d3d1c000000000000000000000000000000000000000000000000000000000000001c73b1693892219d736caba55bdb67216e485557ea6b6af75f37096c9aa6a5a75feeb940b1d03b21e36b0e47e79769f095fe2ab855bd91e3a38756b7d75a9c4549"));
        let t = Instant::now();
        for _ in 0..n {
            revm::precompile::secp256k1::ec_recover_run(&ec_in, 10_000).unwrap();
        }
        let ec = t.elapsed().as_nanos() as f64 / n as f64;
        println!("ecrecover            {:>8.1} us  (3000 gas -> {:.1} ns/gas)", ec / 1000.0, ec / 3000.0);
        for (f, pk, sig, base) in all() {
            let i = input(&hex(pk), &hex(sig), &hex(MSG));
            let t = Instant::now();
            for _ in 0..n {
                f(&i, 1_000_000).unwrap();
            }
            let ns = t.elapsed().as_nanos() as f64 / n as f64;
            println!("base {base:>6} gas      {:>8.1} us  ({:.1} ns/gas, {:.1}x ecrecover time)", ns / 1000.0, ns / base as f64, ns / ec);
        }
    }
}

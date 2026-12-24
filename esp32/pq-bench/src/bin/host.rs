//! The same inputs on a PC: prints the digests the board must print too.
//!   cargo run --release --features host --bin host -- 1000 200
use pqb::*;
fn fold(d: &mut [u8; 32], sig: &[u8]) {
    // a small rolling digest that both sides can compute without a library: FNV-1a over 4 lanes
    let mut h: [u64; 4] = core::array::from_fn(|i| u64::from_le_bytes(d[8 * i..8 * i + 8].try_into().unwrap()));
    for (i, b) in sig.iter().enumerate() {
        h[i & 3] = (h[i & 3] ^ *b as u64).wrapping_mul(0x100000001b3);
    }
    for i in 0..4 { d[8 * i..8 * i + 8].copy_from_slice(&h[i].to_le_bytes()); }
}
fn main() {
    let a: Vec<usize> = std::env::args().skip(1).map(|x| x.parse().unwrap()).collect();
    let seed: [u8; 32] = core::array::from_fn(|i| i as u8 + 1);
    macro_rules! run { ($n:expr, $name:expr, $size:ident, $kg:ident, $sg:ident, $vf:ident, $vc:ident, $pk:expr, $sl:expr) => { unsafe {
        let mut mem = vec![0u64; $size() / 8 + 1]; let m = mem.as_mut_ptr() as *mut u8; let mut pk = vec![0u8; $pk]; $kg(seed.as_ptr(), m, pk.as_mut_ptr());
        let mut d = [0u8; 32]; fold(&mut d, &pk);
        for i in 0..$n { let mut msg = [0x5au8; 100]; msg[..4].copy_from_slice(&(i as u32).to_le_bytes()); let mut s = vec![0u8; $sl];
            assert_eq!($sg(m, msg.as_ptr(), 100, s.as_mut_ptr()), 0); assert_eq!($vf(m, msg.as_ptr(), 100, s.as_ptr()), 0); assert_eq!($vc(pk.as_ptr(), msg.as_ptr(), 100, s.as_ptr()), 0);
            s[7] ^= 1; assert_eq!($vf(m, msg.as_ptr(), 100, s.as_ptr()), 1); s[7] ^= 1; fold(&mut d, &s); }
        println!("{} n={} key {} bytes digest {}", $name, $n, $size(), d.iter().map(|b| format!("{b:02x}")).collect::<String>()); } } }
    run!(a[0], "ML-DSA-44", pqb44_size, pqb44_keygen, pqb44_sign, pqb44_verify, pqb44_verify_cold, 1312, 2420);
    run!(a[1], "ML-DSA-65", pqb65_size, pqb65_keygen, pqb65_sign, pqb65_verify, pqb65_verify_cold, 1952, 3309);
}

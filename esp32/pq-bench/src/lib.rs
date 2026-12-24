//! ML-DSA functions for the ESP32 speed test. Same crate and options as the node and the firmware.
#![cfg_attr(not(feature = "host"), no_std)]
use fips204::traits::{KeyGen, SerDes, Signer, Verifier};

#[cfg(not(feature = "host"))]
extern "C" {
    fn abort() -> !;
}
#[cfg(not(feature = "host"))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

pub const CTX: &[u8] = b"unicrium/bft/v1";

macro_rules! type_alias {
    ($m:ident, $size:ident) => {
        #[no_mangle]
        pub extern "C" fn $size() -> usize {
            core::mem::size_of::<(fips204::$m::PublicKey, fips204::$m::PrivateKey)>()
        }
    };
}
macro_rules! scheme {
    ($m:ident, $size:ident, $keygen:ident, $sign:ident, $verify:ident, $verify_cold:ident) => {
        type_alias!($m, $size);
        /// Writes the key pair into `mem` (`$size()` bytes, 8-byte aligned) and the public key bytes to `pk`.
        #[no_mangle]
        pub unsafe extern "C" fn $keygen(seed: *const u8, mem: *mut u8, pk: *mut u8) {
            let kp = fips204::$m::KG::keygen_from_seed(&*(seed as *const [u8; 32]));
            let b = kp.0.clone().into_bytes();
            core::ptr::copy_nonoverlapping(b.as_ptr(), pk, b.len());
            core::ptr::write(mem as *mut (fips204::$m::PublicKey, fips204::$m::PrivateKey), kp);
        }
        /// Deterministic signature (zero seed). 0 = ok.
        #[no_mangle]
        pub unsafe extern "C" fn $sign(mem: *const u8, msg: *const u8, n: usize, sig: *mut u8) -> i32 {
            let kp = &*(mem as *const (fips204::$m::PublicKey, fips204::$m::PrivateKey));
            match kp.1.try_sign_with_seed(&[0; 32], core::slice::from_raw_parts(msg, n), CTX) {
                Ok(s) => { core::ptr::copy_nonoverlapping(s.as_ptr(), sig, s.len()); 0 }
                Err(_) => 1,
            }
        }
        /// 0 = valid; the public key is already expanded.
        #[no_mangle]
        pub unsafe extern "C" fn $verify(mem: *const u8, msg: *const u8, n: usize, sig: *const u8) -> i32 {
            let kp = &*(mem as *const (fips204::$m::PublicKey, fips204::$m::PrivateKey));
            !kp.0.verify(core::slice::from_raw_parts(msg, n), &*(sig as *const [u8; fips204::$m::SIG_LEN]), CTX) as i32
        }
        /// 0 = valid; from the public key's bytes.
        #[no_mangle]
        pub unsafe extern "C" fn $verify_cold(pk: *const u8, msg: *const u8, n: usize, sig: *const u8) -> i32 {
            let Ok(k) = fips204::$m::PublicKey::try_from_bytes(*(pk as *const [u8; fips204::$m::PK_LEN])) else { return 2 };
            !k.verify(core::slice::from_raw_parts(msg, n), &*(sig as *const [u8; fips204::$m::SIG_LEN]), CTX) as i32
        }
    };
}
scheme!(ml_dsa_44, pqb44_size, pqb44_keygen, pqb44_sign, pqb44_verify, pqb44_verify_cold);
scheme!(ml_dsa_65, pqb65_size, pqb65_keygen, pqb65_sign, pqb65_verify, pqb65_verify_cold);

/// The firmware's block verifier is not part of this test build.
#[cfg(not(feature = "host"))]
#[no_mangle]
pub extern "C" fn ucs_verify() -> i32 {
    3
}

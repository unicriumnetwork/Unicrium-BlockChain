//! C interface of unicrium-stateless for the ESP32-S3 firmware (Rust allocations go to PSRAM).
#![no_std]
extern crate alloc;

use alloc::format;
use core::alloc::{GlobalAlloc, Layout};
use unicrium_stateless::types::{Block, Header};
use unicrium_stateless::{verify_block, Missing, VerifyError, Witness};

extern "C" {
    fn heap_caps_aligned_alloc(alignment: usize, size: usize, caps: u32) -> *mut u8;
    fn heap_caps_free(p: *mut u8);
    fn abort() -> !;
}
const MALLOC_CAP_8BIT: u32 = 1 << 2;
const MALLOC_CAP_SPIRAM: u32 = 1 << 10;
struct EspAlloc;
unsafe impl GlobalAlloc for EspAlloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let a = l.align().max(4);
        let p = heap_caps_aligned_alloc(a, l.size(), MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
        if p.is_null() { heap_caps_aligned_alloc(a, l.size(), MALLOC_CAP_8BIT) } else { p }
    }
    unsafe fn dealloc(&self, p: *mut u8, _l: Layout) {
        heap_caps_free(p)
    }
}
#[global_allocator]
static A: EspAlloc = EspAlloc;
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

unsafe fn slice<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if n == 0 { &[] } else { core::slice::from_raw_parts(p, n) }
}

fn put_err(err: *mut u8, cap: usize, msg: &str) {
    if err.is_null() || cap == 0 { return; }
    let n = msg.len().min(cap - 1);
    unsafe {
        core::ptr::copy_nonoverlapping(msg.as_ptr(), err, n);
        *err.add(n) = 0;
    }
}

/// Re-execute a proposed block. Returns 0 = valid, 1 = invalid, 2 = witness incomplete, 3 = undecodable.
/// On success: `out_hash` = block hash, plus the BFT data's last commit (certificate bytes) and its
/// signer list (`n` x 32-byte pubkeys) for the caller to check against the parent's validator set.
#[no_mangle]
pub unsafe extern "C" fn ucs_verify(
    parent_rlp: *const u8, parent_len: usize,
    block_json: *const u8, block_len: usize,
    witness: *const u8, witness_len: usize,
    codes: *const *const u8, code_lens: *const usize, n_codes: usize,
    beneficiary: *const u8,
    out_hash: *mut u8,
    last_commit: *mut u8, lc_cap: usize, lc_len: *mut usize,
    signers: *mut u8, signers_cap: usize, n_signers: *mut usize,
    err: *mut u8, err_cap: usize,
) -> i32 {
    let Some(parent) = Header::decode_rlp(slice(parent_rlp, parent_len)) else { put_err(err, err_cap, "parent header"); return 3 };
    let block: Block = match serde_json::from_slice(slice(block_json, block_len)) {
        Ok(b) => b,
        Err(e) => { put_err(err, err_cap, &format!("block JSON: {e}")); return 3 }
    };
    let Some(mut w) = Witness::decode(slice(witness, witness_len)) else { put_err(err, err_cap, "witness"); return 3 };
    for i in 0..n_codes {
        let c = slice(*codes.add(i), *code_lens.add(i));
        w.codes.push(alloy_primitives::Bytes::copy_from_slice(c));
    }
    let ben = if beneficiary.is_null() { None } else { Some(alloy_primitives::Address::from_slice(slice(beneficiary, 20))) };
    match verify_block(&parent, &block, &w, ben) {
        Ok(v) => {
            core::ptr::copy_nonoverlapping(v.hash.as_ptr(), out_hash, 32);
            let bft = block.bft.as_ref().expect("checked");
            let lc = &bft.last_commit;
            if lc.len() > lc_cap || bft.last_commit_signers.len() > signers_cap { put_err(err, err_cap, "certificate too big"); return 1 }
            core::ptr::copy_nonoverlapping(lc.as_ptr(), last_commit, lc.len());
            *lc_len = lc.len();
            for (i, s) in bft.last_commit_signers.iter().enumerate() {
                core::ptr::copy_nonoverlapping(s.as_ptr(), signers.add(32 * i), 32);
            }
            *n_signers = bft.last_commit_signers.len();
            put_err(err, err_cap, "");
            0
        }
        Err(VerifyError::Invalid(why)) => { put_err(err, err_cap, &why); 1 }
        Err(VerifyError::Missing(m)) => {
            let s = match m {
                Missing::Node { hash, .. } => format!("witness lacks node {hash}"),
                Missing::Code(h) => format!("witness lacks code {h}"),
                Missing::BadWitness => format!("bad witness node"),
            };
            put_err(err, err_cap, &s);
            2
        }
    }
}

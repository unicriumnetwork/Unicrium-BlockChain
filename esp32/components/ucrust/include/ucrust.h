#pragma once
#include <stddef.h>
#include <stdint.h>

/* crates/stateless: re-execute a proposed block from a witness on top of the parent header (RLP).
 * `codes`: bytecode the device keeps (the witness carries none).
 * Returns 0 = valid (out_hash = block hash; the BFT data's last commit and its signer list are
 * returned for the caller to check), 1 = invalid, 2 = witness incomplete, 3 = undecodable. */
int ucs_verify(const uint8_t *parent_rlp, size_t parent_len, const uint8_t *block_json, size_t block_len,
               const uint8_t *witness, size_t witness_len, const uint8_t *const *codes, const size_t *code_lens,
               size_t n_codes, const uint8_t *beneficiary, uint8_t *out_hash,
               uint8_t *last_commit, size_t lc_cap, size_t *lc_len, uint8_t *signers, size_t signers_cap,
               size_t *n_signers, uint8_t *err, size_t err_cap);

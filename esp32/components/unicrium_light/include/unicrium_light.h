/*
 * Unicrium light client core (C).
 *
 * Checks a block against a validator set the caller trusts (this code does not prove the set itself):
 *  1. the block hash is keccak256 of the header's RLP (ul_decode_header);
 *  2. the commit certificate carries Ed25519 precommits for that hash from validators holding more
 *     than 2/3 of the voting power (ul_verify_block); the signed bytes are rebuilt here, the same
 *     protobuf Vote the validators sign, and a validator address is keccak256(pubkey)[0..20];
 *  3. account balances come with Merkle-Patricia proofs against the header's state root
 *     (ul_verify_account, ul_verify_storage).
 *
 * Following the chain from a trusted checkpoint uses the Tendermint rule (ul_verify_skip): a new
 * validator set is accepted only if validators of the already trusted set holding more than 1/3 of
 * its power also signed.
 *
 * A line-by-line port of crates/light in the Unicrium node (Rust). No allocation; Ed25519 from libsodium.
 */
#pragma once

#include <stddef.h>
#include <stdint.h>

#define UL_MAX_SIGS 64
#define UL_MAX_VALIDATORS 64

typedef enum {
    UL_OK = 0,
    UL_ERR_RLP = -1,
    UL_ERR_PROTO = -2,
    UL_ERR_HEADER_SHAPE = -3,
    UL_ERR_CERT_MISMATCH = -4,   /* certificate for another height or value than the header */
    UL_ERR_BAD_SIGNATURE = -5,   /* a signature from a set member does not verify */
    UL_ERR_NOT_ENOUGH_POWER = -6,   /* signers hold 2/3 of the power or less */
    UL_ERR_NOT_ENOUGH_TRUSTED = -7, /* new set not signed by more than 1/3 of the trusted one */
    UL_ERR_PROOF_HASH = -8,      /* a proof node does not hash to what its parent references */
    UL_ERR_PROOF_INCOMPLETE = -9,
    UL_ERR_PROOF_SHAPE = -10,
    UL_ERR_TOO_MANY = -11,       /* more signatures / validators than this build holds */
    UL_ERR_OVERFLOW = -12,
} ul_err;

const char *ul_strerror(int err);

void ul_keccak(const uint8_t *data, size_t len, uint8_t out[32]);
void ul_address_of(const uint8_t pubkey[32], uint8_t out[20]);

typedef struct {
    uint8_t hash[32];
    uint8_t parent_hash[32];
    uint8_t state_root[32];
    uint64_t number;
    uint64_t timestamp;
    uint8_t mix_hash[32]; /* post-execution staking root */
} ul_header;

typedef struct {
    uint64_t height;
    uint32_t round;
    uint8_t value_id[32];
    size_t n;
    uint8_t addr[UL_MAX_SIGS][20];
    uint8_t sig[UL_MAX_SIGS][64];
} ul_cert;

typedef struct {
    uint8_t pubkey[32];
    uint64_t power;
} ul_validator;

typedef struct {
    uint64_t signed_power;
    uint64_t total_power;
    size_t signers;
    /* filled by ul_verify_skip/ul_verify_block failures: the numbers behind the refusal */
} ul_verified;

typedef struct {
    uint64_t nonce;
    uint8_t balance[32]; /* big-endian */
    uint8_t storage_root[32];
    uint8_t code_hash[32];
} ul_account;

/* Header from the RLP its hash is taken over (unicrium_getLightBlock -> headerRlp). */
int ul_decode_header(const uint8_t *rlp, size_t len, ul_header *out);

/* Commit certificate as stored by the node (unicrium_getLightBlock -> certificate). */
int ul_decode_certificate(const uint8_t *buf, size_t len, ul_cert *out);

/* The bytes a validator signs for a precommit; returns the length (<= 80). */
size_t ul_precommit_sign_bytes(uint64_t height, uint32_t round, const uint8_t value_id[32], const uint8_t address[20],
                               uint8_t out[80]);

/* A consensus vote (protobuf Vote without extension). type 0 = prevote, 1 = precommit. */
typedef struct {
    int type;
    uint64_t height;
    uint32_t round;
    int has_value; /* 0 = nil */
    uint8_t value[32];
    uint8_t addr[20];
} ul_vote;

/* The bytes a validator signs for a vote; returns the length (<= 80). */
size_t ul_vote_sign_bytes(const ul_vote *v, uint8_t out[80]);

/* The bytes a proposer signs for a new value (no proof-of-lock round): protobuf Proposal { height, round,
 * value = value id | block, validator address }. out needs block_len + UL_PROPOSAL_OVERHEAD bytes. */
#define UL_PROPOSAL_OVERHEAD 96
size_t ul_proposal_sign_bytes(uint64_t height, uint32_t round, const uint8_t value_id[32], const uint8_t *block,
                              size_t block_len, const uint8_t address[20], uint8_t *out);

/* Decode vote sign bytes; fails unless buf is exactly the canonical encoding of the result. */
int ul_decode_vote(const uint8_t *buf, size_t len, ul_vote *v);

/* cert commits header, and validators of set (this height's set) with > 2/3 of its power signed. */
int ul_verify_block(const ul_header *h, const ul_cert *c, const ul_validator *set, size_t n_set, ul_verified *out);

/* ul_verify_block plus: validators of the trusted set with > 1/3 of its power signed too. */
int ul_verify_skip(const ul_header *h, const ul_cert *c, const ul_validator *set, size_t n_set,
                   const ul_validator *trusted, size_t n_trusted, ul_verified *out);

/* Walk a Merkle-Patricia proof (nodes from the root down) for key (already keccak-hashed).
 * Returns 1 and points (*val, *val_len) into a proof node if present, 0 if the proof shows absence, <0 on error. */
int ul_verify_proof(const uint8_t root[32], const uint8_t key[32], const uint8_t *const *nodes, const size_t *lens,
                    size_t n, const uint8_t **val, size_t *val_len);

/* eth_getProof account proof against a trusted state root. 1 = present (out filled), 0 = no such account. */
int ul_verify_account(const uint8_t state_root[32], const uint8_t address[20], const uint8_t *const *nodes,
                      const size_t *lens, size_t n, ul_account *out);

/* Storage slot proof against an account's storage root; out = 32-byte value (zero if absent). */
int ul_verify_storage(const uint8_t storage_root[32], const uint8_t slot[32], const uint8_t *const *nodes,
                      const size_t *lens, size_t n, uint8_t out[32]);

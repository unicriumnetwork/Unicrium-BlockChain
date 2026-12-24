/* Unicrium light client core: port of crates/light (Rust). See unicrium_light.h. */
#include "unicrium_light.h"

#include <string.h>
#include <sodium.h>

const char *ul_strerror(int e) {
    switch (e) {
    case UL_OK: return "ok";
    case UL_ERR_RLP: return "bad RLP";
    case UL_ERR_PROTO: return "bad protobuf";
    case UL_ERR_HEADER_SHAPE: return "bad header shape";
    case UL_ERR_CERT_MISMATCH: return "certificate is for another block";
    case UL_ERR_BAD_SIGNATURE: return "bad signature";
    case UL_ERR_NOT_ENOUGH_POWER: return "signers hold 2/3 of the power or less";
    case UL_ERR_NOT_ENOUGH_TRUSTED: return "not signed by more than 1/3 of the trusted set";
    case UL_ERR_PROOF_HASH: return "proof node hash mismatch";
    case UL_ERR_PROOF_INCOMPLETE: return "proof incomplete";
    case UL_ERR_PROOF_SHAPE: return "bad proof shape";
    case UL_ERR_TOO_MANY: return "too many signatures or validators";
    case UL_ERR_OVERFLOW: return "power overflow";
    default: return "unknown error";
    }
}

/* ------------------------------------------------------------------ keccak256 (Ethereum, pad 0x01) */

static const uint64_t RC[24] = {
    0x0000000000000001ULL, 0x0000000000008082ULL, 0x800000000000808aULL, 0x8000000080008000ULL,
    0x000000000000808bULL, 0x0000000080000001ULL, 0x8000000080008081ULL, 0x8000000000008009ULL,
    0x000000000000008aULL, 0x0000000000000088ULL, 0x0000000080008009ULL, 0x000000008000000aULL,
    0x000000008000808bULL, 0x800000000000008bULL, 0x8000000000008089ULL, 0x8000000000008003ULL,
    0x8000000000008002ULL, 0x8000000000000080ULL, 0x000000000000800aULL, 0x800000008000000aULL,
    0x8000000080008081ULL, 0x8000000000008080ULL, 0x0000000080000001ULL, 0x8000000080008008ULL,
};
static const int ROTC[24] = {1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44};
static const int PILN[24] = {10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1};

#define ROTL64(x, y) (((x) << (y)) | ((x) >> (64 - (y))))

static void keccakf(uint64_t st[25]) {
    uint64_t t, bc[5];
    for (int r = 0; r < 24; r++) {
        for (int i = 0; i < 5; i++) bc[i] = st[i] ^ st[i + 5] ^ st[i + 10] ^ st[i + 15] ^ st[i + 20];
        for (int i = 0; i < 5; i++) {
            t = bc[(i + 4) % 5] ^ ROTL64(bc[(i + 1) % 5], 1);
            for (int j = 0; j < 25; j += 5) st[j + i] ^= t;
        }
        t = st[1];
        for (int i = 0; i < 24; i++) {
            int j = PILN[i];
            bc[0] = st[j];
            st[j] = ROTL64(t, ROTC[i]);
            t = bc[0];
        }
        for (int j = 0; j < 25; j += 5) {
            for (int i = 0; i < 5; i++) bc[i] = st[j + i];
            for (int i = 0; i < 5; i++) st[j + i] ^= (~bc[(i + 1) % 5]) & bc[(i + 2) % 5];
        }
        st[0] ^= RC[r];
    }
}

void ul_keccak(const uint8_t *in, size_t len, uint8_t out[32]) {
    enum { RATE = 136 };
    uint64_t st[25] = {0};
    uint8_t block[RATE];
    for (;;) {
        size_t take = len < RATE ? len : RATE;
        memset(block, 0, RATE);
        memcpy(block, in, take);
        if (take < RATE) {
            block[take] ^= 0x01;
            block[RATE - 1] ^= 0x80;
        }
        for (int i = 0; i < RATE / 8; i++) {
            uint64_t lane = 0;
            for (int b = 7; b >= 0; b--) lane = (lane << 8) | block[8 * i + b];
            st[i] ^= lane;
        }
        keccakf(st);
        if (take < RATE) break;
        in += RATE;
        len -= RATE;
    }
    for (int i = 0; i < 4; i++)
        for (int b = 0; b < 8; b++) out[8 * i + b] = (uint8_t)(st[i] >> (8 * b));
}

void ul_address_of(const uint8_t pubkey[32], uint8_t out[20]) {
    uint8_t h[32];
    ul_keccak(pubkey, 32, h);
    memcpy(out, h, 20);
}

/* ------------------------------------------------------------------ RLP (decode only) */

typedef struct {
    const uint8_t *p;
    size_t len;
} span;

/* One RLP item at buf: list flag, payload, total encoded length. */
static int rlp_item(span buf, int *list, span *payload, size_t *total) {
    if (buf.len < 1) return UL_ERR_RLP;
    size_t b0 = buf.p[0], off, len;
    if (b0 <= 0x7f) {
        *list = 0;
        payload->p = buf.p;
        payload->len = 1;
        *total = 1;
        return UL_OK;
    } else if (b0 <= 0xb7) {
        *list = 0, off = 1, len = b0 - 0x80;
    } else if (b0 <= 0xbf || b0 >= 0xf8) {
        size_t n = b0 <= 0xbf ? b0 - 0xb7 : b0 - 0xf7;
        if (n > 4 || buf.len < 1 + n) return UL_ERR_RLP;
        len = 0;
        for (size_t i = 0; i < n; i++) len = (len << 8) | buf.p[1 + i];
        *list = b0 >= 0xf8, off = 1 + n;
    } else {
        *list = 1, off = 1, len = b0 - 0xc0;
    }
    if (len > buf.len || off > buf.len - len) return UL_ERR_RLP;
    payload->p = buf.p + off;
    payload->len = len;
    *total = off + len;
    return UL_OK;
}

/* The items of an RLP list (each as its full encoding). Fails if more than max. */
static int rlp_list(span buf, span *items, size_t max, size_t *count) {
    int list, e;
    span pl;
    size_t total;
    if ((e = rlp_item(buf, &list, &pl, &total))) return e;
    if (!list || total != buf.len) return UL_ERR_RLP;
    size_t n = 0;
    while (pl.len) {
        int l2;
        span p2;
        size_t t2;
        if ((e = rlp_item(pl, &l2, &p2, &t2))) return e;
        if (n == max) return UL_ERR_RLP;
        items[n].p = pl.p;
        items[n].len = t2;
        n++;
        pl.p += t2;
        pl.len -= t2;
    }
    *count = n;
    return UL_OK;
}

static int rlp_bytes(span item, span *out) {
    int list, e;
    size_t total;
    if ((e = rlp_item(item, &list, out, &total))) return e;
    return list ? UL_ERR_RLP : UL_OK;
}

static int rlp_u64(span item, uint64_t *v) {
    span b;
    int e;
    if ((e = rlp_bytes(item, &b))) return e;
    if (b.len > 8) return UL_ERR_RLP;
    *v = 0;
    for (size_t i = 0; i < b.len; i++) *v = (*v << 8) | b.p[i];
    return UL_OK;
}

static int rlp_fixed32(span item, uint8_t out[32], int err) {
    span b;
    if (rlp_bytes(item, &b) || b.len != 32) return err;
    memcpy(out, b.p, 32);
    return UL_OK;
}

/* ------------------------------------------------------------------ header */

int ul_decode_header(const uint8_t *rlp, size_t len, ul_header *h) {
    span f[17];
    size_t n;
    int e;
    if ((e = rlp_list((span){rlp, len}, f, 17, &n))) return e;
    if (n != 16) return UL_ERR_HEADER_SHAPE;
    ul_keccak(rlp, len, h->hash);
    if ((e = rlp_fixed32(f[0], h->parent_hash, UL_ERR_HEADER_SHAPE))) return e;
    if ((e = rlp_fixed32(f[3], h->state_root, UL_ERR_HEADER_SHAPE))) return e;
    if ((e = rlp_u64(f[8], &h->number))) return e;
    if ((e = rlp_u64(f[11], &h->timestamp))) return e;
    return rlp_fixed32(f[13], h->mix_hash, UL_ERR_HEADER_SHAPE);
}

/* ------------------------------------------------------------------ protobuf (just enough) */

static int varint(span b, size_t *pos, uint64_t *v) {
    *v = 0;
    for (int shift = 0; shift < 64; shift += 7) {
        if (*pos >= b.len) return UL_ERR_PROTO;
        uint8_t x = b.p[(*pos)++];
        *v |= (uint64_t)(x & 0x7f) << shift;
        if (!(x & 0x80)) return UL_OK;
    }
    return UL_ERR_PROTO;
}

/* Next field: number, wire type (0 or 2), varint value or length-delimited bytes. 1 = got one, 0 = end. */
static int proto_next(span b, size_t *pos, uint64_t *field, int *wire, uint64_t *v, span *bytes) {
    if (*pos >= b.len) return 0;
    uint64_t key, len;
    if (varint(b, pos, &key)) return UL_ERR_PROTO;
    *field = key >> 3;
    *wire = (int)(key & 7);
    if (*wire == 0) return varint(b, pos, v) ? UL_ERR_PROTO : 1;
    if (*wire != 2) return UL_ERR_PROTO;
    if (varint(b, pos, &len) || len > b.len - *pos) return UL_ERR_PROTO;
    bytes->p = b.p + *pos;
    bytes->len = (size_t)len;
    *pos += (size_t)len;
    return 1;
}

/* message X { bytes value = 1; } (Address, ValueId, Signature all have this shape), exact length. */
static int proto_inner(span b, uint8_t *out, size_t want) {
    size_t pos = 0;
    uint64_t f, v;
    int w, r;
    span bytes;
    while ((r = proto_next(b, &pos, &f, &w, &v, &bytes)) == 1)
        if (f == 1 && w == 2) {
            if (bytes.len != want) return UL_ERR_PROTO;
            memcpy(out, bytes.p, want);
            return UL_OK;
        }
    return UL_ERR_PROTO;
}

int ul_decode_certificate(const uint8_t *buf, size_t len, ul_cert *c) {
    memset(c, 0, sizeof *c);
    span b = {buf, len};
    size_t pos = 0;
    uint64_t f, v;
    int w, r;
    span bytes;
    while ((r = proto_next(b, &pos, &f, &w, &v, &bytes)) == 1) {
        if (f == 1 && w == 0) {
            c->height = v;
        } else if (f == 2 && w == 0) {
            if (v > 0xffffffffULL) return UL_ERR_PROTO;
            c->round = (uint32_t)v;
        } else if (f == 3 && w == 2) {
            if (proto_inner(bytes, c->value_id, 32)) return UL_ERR_PROTO;
        } else if (f == 4 && w == 2) {
            if (c->n == UL_MAX_SIGS) return UL_ERR_TOO_MANY;
            size_t p2 = 0;
            uint64_t f2, v2;
            int w2, r2, got_a = 0, got_s = 0;
            span b2;
            while ((r2 = proto_next(bytes, &p2, &f2, &w2, &v2, &b2)) == 1) {
                if (f2 == 1 && w2 == 2) {
                    if (proto_inner(b2, c->addr[c->n], 20)) return UL_ERR_PROTO;
                    got_a = 1;
                } else if (f2 == 2 && w2 == 2) {
                    if (proto_inner(b2, c->sig[c->n], 64)) return UL_ERR_PROTO;
                    got_s = 1;
                }
            }
            if (r2 < 0 || !got_a || !got_s) return UL_ERR_PROTO;
            c->n++;
        }
    }
    return r < 0 ? UL_ERR_PROTO : UL_OK;
}

static size_t push_varint(uint8_t *out, uint64_t v) {
    size_t n = 0;
    while (v >= 0x80) {
        out[n++] = (uint8_t)v | 0x80;
        v >>= 7;
    }
    out[n++] = (uint8_t)v;
    return n;
}

size_t ul_vote_sign_bytes(const ul_vote *v, uint8_t out[80]) {
    size_t n = 0;
    if (v->type) out[n++] = 0x08, out[n++] = 0x01; /* vote_type = PRECOMMIT (PREVOTE = 0 is omitted) */
    if (v->height) {
        out[n++] = 0x10;
        n += push_varint(out + n, v->height);
    }
    if (v->round) {
        out[n++] = 0x18;
        n += push_varint(out + n, v->round);
    }
    if (v->has_value) {
        out[n++] = 0x22, out[n++] = 34, out[n++] = 0x0a, out[n++] = 32; /* value: ValueId { value } */
        memcpy(out + n, v->value, 32);
        n += 32;
    }
    out[n++] = 0x2a, out[n++] = 22, out[n++] = 0x0a, out[n++] = 20; /* validator_address: Address { value } */
    memcpy(out + n, v->addr, 20);
    return n + 20;
}

size_t ul_proposal_sign_bytes(uint64_t height, uint32_t round, const uint8_t value_id[32], const uint8_t *block,
                              size_t block_len, const uint8_t address[20], uint8_t *out) {
    uint8_t lenbuf[10];
    size_t inner = 32 + block_len, n = 0;
    if (height) {
        out[n++] = 0x08;
        n += push_varint(out + n, height);
    }
    if (round) {
        out[n++] = 0x10;
        n += push_varint(out + n, round);
    }
    out[n++] = 0x1a; /* value: Value { value = id | block } */
    n += push_varint(out + n, 1 + push_varint(lenbuf, inner) + inner);
    out[n++] = 0x0a;
    n += push_varint(out + n, inner);
    memcpy(out + n, value_id, 32);
    n += 32;
    memcpy(out + n, block, block_len);
    n += block_len;
    /* pol_round (field 4) is left out: a new value has none */
    out[n++] = 0x2a, out[n++] = 22, out[n++] = 0x0a, out[n++] = 20; /* validator_address: Address { value } */
    memcpy(out + n, address, 20);
    return n + 20;
}

size_t ul_precommit_sign_bytes(uint64_t height, uint32_t round, const uint8_t value_id[32], const uint8_t address[20],
                               uint8_t out[80]) {
    ul_vote v = {.type = 1, .height = height, .round = round, .has_value = 1};
    memcpy(v.value, value_id, 32);
    memcpy(v.addr, address, 20);
    return ul_vote_sign_bytes(&v, out);
}

int ul_decode_vote(const uint8_t *buf, size_t len, ul_vote *v) {
    memset(v, 0, sizeof *v);
    span b = {buf, len};
    size_t pos = 0;
    uint64_t f, x;
    int w, r, got_addr = 0;
    span bytes;
    while ((r = proto_next(b, &pos, &f, &w, &x, &bytes)) == 1) {
        if (f == 1 && w == 0 && x <= 1) v->type = (int)x;
        else if (f == 2 && w == 0) v->height = x;
        else if (f == 3 && w == 0 && x <= 0xffffffffULL) v->round = (uint32_t)x;
        else if (f == 4 && w == 2) {
            if (proto_inner(bytes, v->value, 32)) return UL_ERR_PROTO;
            v->has_value = 1;
        } else if (f == 5 && w == 2) {
            if (proto_inner(bytes, v->addr, 20)) return UL_ERR_PROTO;
            got_addr = 1;
        } else return UL_ERR_PROTO;
    }
    if (r < 0 || !got_addr) return UL_ERR_PROTO;
    uint8_t again[80];
    size_t n = ul_vote_sign_bytes(v, again);
    return (n == len && !memcmp(again, buf, n)) ? UL_OK : UL_ERR_PROTO;
}

/* ------------------------------------------------------------------ block verification */

/* Signers of c (verified precommits for its height/round/value) among set, with their power. */
static int signed_power(const ul_cert *c, const ul_validator *set, size_t n_set, uint64_t *power, size_t *signers) {
    uint8_t addrs[UL_MAX_VALIDATORS][20];
    uint8_t seen[UL_MAX_SIGS][20];
    size_t n_seen = 0;
    if (n_set > UL_MAX_VALIDATORS) return UL_ERR_TOO_MANY;
    for (size_t i = 0; i < n_set; i++) ul_address_of(set[i].pubkey, addrs[i]);
    *power = 0;
    for (size_t s = 0; s < c->n; s++) {
        int dup = 0;
        for (size_t k = 0; k < n_seen; k++) dup |= !memcmp(seen[k], c->addr[s], 20);
        if (dup) continue; /* a validator counts once */
        size_t v = n_set;
        for (size_t i = 0; i < n_set; i++)
            if (!memcmp(addrs[i], c->addr[s], 20)) {
                v = i;
                break;
            }
        if (v == n_set) continue; /* not in this set: ignore (it may be in another) */
        uint8_t msg[80];
        size_t mlen = ul_precommit_sign_bytes(c->height, c->round, c->value_id, c->addr[s], msg);
        if (crypto_sign_verify_detached(c->sig[s], msg, mlen, set[v].pubkey) != 0) return UL_ERR_BAD_SIGNATURE;
        memcpy(seen[n_seen++], c->addr[s], 20);
        if (*power + set[v].power < *power) return UL_ERR_OVERFLOW;
        *power += set[v].power;
    }
    *signers = n_seen;
    return UL_OK;
}

static int total_power(const ul_validator *set, size_t n, uint64_t *total) {
    *total = 0;
    for (size_t i = 0; i < n; i++) {
        if (*total + set[i].power < *total) return UL_ERR_OVERFLOW;
        *total += set[i].power;
    }
    return *total > (UINT64_MAX / 3) ? UL_ERR_OVERFLOW : UL_OK; /* signed*3 must not wrap */
}

int ul_verify_block(const ul_header *h, const ul_cert *c, const ul_validator *set, size_t n_set, ul_verified *out) {
    int e;
    if (c->height != h->number || memcmp(c->value_id, h->hash, 32)) return UL_ERR_CERT_MISMATCH;
    if ((e = total_power(set, n_set, &out->total_power))) return e;
    if ((e = signed_power(c, set, n_set, &out->signed_power, &out->signers))) return e;
    if (out->total_power == 0 || out->signed_power * 3 <= out->total_power * 2) return UL_ERR_NOT_ENOUGH_POWER;
    return UL_OK;
}

int ul_verify_skip(const ul_header *h, const ul_cert *c, const ul_validator *set, size_t n_set,
                   const ul_validator *trusted, size_t n_trusted, ul_verified *out) {
    int e;
    if ((e = ul_verify_block(h, c, set, n_set, out))) return e;
    uint64_t total, sig;
    size_t signers;
    if ((e = total_power(trusted, n_trusted, &total))) return e;
    if ((e = signed_power(c, trusted, n_trusted, &sig, &signers))) return e;
    if (total == 0 || sig * 3 <= total) return UL_ERR_NOT_ENOUGH_TRUSTED;
    return UL_OK;
}

/* ------------------------------------------------------------------ Merkle-Patricia proofs */

static const uint8_t EMPTY_ROOT[32] = {0x56, 0xe8, 0x1f, 0x17, 0x1b, 0xcc, 0x55, 0xa6, 0xff, 0x83, 0x45,
                                       0xe6, 0x92, 0xc0, 0xf8, 0x6e, 0x5b, 0x48, 0xe0, 0x1b, 0x99, 0x6c,
                                       0xad, 0xc0, 0x01, 0x62, 0x2f, 0xb5, 0xe3, 0x63, 0xb4, 0x21};

int ul_verify_proof(const uint8_t root[32], const uint8_t key[32], const uint8_t *const *nodes, const size_t *lens,
                    size_t n, const uint8_t **val, size_t *val_len) {
    if (!memcmp(root, EMPTY_ROOT, 32) && n == 0) return 0;
    uint8_t path[64];
    for (int i = 0; i < 32; i++) path[2 * i] = key[i] >> 4, path[2 * i + 1] = key[i] & 0x0f;
    size_t at = 0, idx = 0;
    int inline_next = 0;
    uint8_t want[32];
    span node = {0, 0};
    memcpy(want, root, 32);
    for (;;) {
        if (!inline_next) {
            if (idx >= n) return UL_ERR_PROOF_INCOMPLETE;
            uint8_t h[32];
            ul_keccak(nodes[idx], lens[idx], h);
            if (memcmp(h, want, 32)) return UL_ERR_PROOF_HASH;
            node.p = nodes[idx];
            node.len = lens[idx];
            idx++;
        }
        if (node.len == 1 && node.p[0] == 0x80) return 0; /* the empty node: absent */
        span items[17], child, b;
        size_t cnt;
        int e, in_branch;
        if ((e = rlp_list(node, items, 17, &cnt))) return e;
        if (cnt == 17) {
            if (at == 64) {
                if ((e = rlp_bytes(items[16], &b))) return e;
                if (!b.len) return 0;
                *val = b.p, *val_len = b.len;
                return 1;
            }
            child = items[path[at++]];
            in_branch = 1;
        } else if (cnt == 2) {
            if ((e = rlp_bytes(items[0], &b))) return e;
            if (!b.len) return UL_ERR_PROOF_SHAPE;
            /* hex-prefix path */
            uint8_t p[65];
            size_t pn = 0;
            int flag = b.p[0] >> 4, leaf = flag & 2;
            if (flag & 1) p[pn++] = b.p[0] & 0x0f;
            for (size_t i = 1; i < b.len; i++) {
                if (pn + 2 > sizeof p) return UL_ERR_PROOF_SHAPE;
                p[pn++] = b.p[i] >> 4;
                p[pn++] = b.p[i] & 0x0f;
            }
            size_t rest = 64 - at;
            if (leaf) {
                if (rest != pn || memcmp(path + at, p, pn)) return 0;
                if ((e = rlp_bytes(items[1], &b))) return e;
                *val = b.p, *val_len = b.len;
                return 1;
            }
            if (pn > rest || memcmp(path + at, p, pn)) return 0; /* the path leaves the trie: absent */
            at += pn;
            child = items[1];
            in_branch = 0;
        } else {
            return UL_ERR_PROOF_SHAPE;
        }
        /* a child reference is a 32-byte hash, empty, or an embedded node (an RLP list under 32 bytes) */
        int list;
        span pl;
        size_t total;
        if ((e = rlp_item(child, &list, &pl, &total))) return e;
        if (list) {
            node = child;
            inline_next = 1;
        } else if (pl.len == 0) {
            return in_branch ? 0 : UL_ERR_PROOF_SHAPE;
        } else {
            if (pl.len != 32) return UL_ERR_PROOF_SHAPE;
            memcpy(want, pl.p, 32);
            inline_next = 0;
        }
    }
}

static int be32(span b, uint8_t out[32]) {
    if (b.len > 32) return UL_ERR_RLP;
    memset(out, 0, 32);
    memcpy(out + 32 - b.len, b.p, b.len);
    return UL_OK;
}

int ul_verify_account(const uint8_t state_root[32], const uint8_t address[20], const uint8_t *const *nodes,
                      const size_t *lens, size_t n, ul_account *out) {
    uint8_t key[32];
    const uint8_t *v;
    size_t vl;
    ul_keccak(address, 20, key);
    int r = ul_verify_proof(state_root, key, nodes, lens, n, &v, &vl);
    if (r <= 0) return r;
    span f[5], b;
    size_t cnt;
    int e;
    if ((e = rlp_list((span){v, vl}, f, 5, &cnt))) return e;
    if (cnt != 4) return UL_ERR_PROOF_SHAPE;
    if ((e = rlp_u64(f[0], &out->nonce))) return e;
    if ((e = rlp_bytes(f[1], &b)) || (e = be32(b, out->balance))) return e;
    if ((e = rlp_fixed32(f[2], out->storage_root, UL_ERR_PROOF_SHAPE))) return e;
    if ((e = rlp_fixed32(f[3], out->code_hash, UL_ERR_PROOF_SHAPE))) return e;
    return 1;
}

int ul_verify_storage(const uint8_t storage_root[32], const uint8_t slot[32], const uint8_t *const *nodes,
                      const size_t *lens, size_t n, uint8_t out[32]) {
    uint8_t key[32];
    const uint8_t *v;
    size_t vl;
    ul_keccak(slot, 32, key);
    int r = ul_verify_proof(storage_root, key, nodes, lens, n, &v, &vl);
    if (r < 0) return r;
    if (r == 0) {
        memset(out, 0, 32);
        return UL_OK;
    }
    span b;
    int e;
    if ((e = rlp_bytes((span){v, vl}, &b))) return e;
    return be32(b, out);
}

/* Host test of the C light client against live vectors (fetch_vectors.py) plus tampered variants.
 *   cc -O2 -I../components/unicrium_light/include host_test.c ../components/unicrium_light/unicrium_light.c -lsodium
 *   ./a.out vectors.txt
 */
#include <sodium.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "unicrium_light.h"

#define MAXN 32
typedef struct {
    uint8_t *b;
    size_t n;
} buf;

static int fails;
#define CHECK(cond, ...)                                    \
    do {                                                    \
        if (cond) {                                         \
            printf("ok   ");                                \
        } else {                                            \
            printf("FAIL ");                                \
            fails++;                                        \
        }                                                   \
        printf(__VA_ARGS__);                                \
        printf("\n");                                       \
    } while (0)

static buf unhex(const char *s) {
    size_t n = strlen(s) / 2;
    buf r = {malloc(n ? n : 1), n};
    for (size_t i = 0; i < n; i++) sscanf(s + 2 * i, "%2hhx", &r.b[i]);
    return r;
}

static void hexs(const uint8_t *b, size_t n, char *out) {
    for (size_t i = 0; i < n; i++) sprintf(out + 2 * i, "%02x", b[i]);
}

static int eqhex(const uint8_t *b, size_t n, const char *hex) {
    char s[200];
    hexs(b, n, s);
    return !strcmp(s, hex);
}

static buf ah, acert, hh, hcert, addr, sproof_unused;
static ul_validator aset[UL_MAX_VALIDATORS], hset[UL_MAX_VALIDATORS];
static size_t na, nh, np, nsp, nabs;
static buf proof[MAXN], sproof[MAXN], absent[MAXN];
static char anchor_hash[80], reported[80];

int main(int argc, char **argv) {
    if (sodium_init() < 0) return 1;
    uint8_t k[32];
    ul_keccak((const uint8_t *)"", 0, k);
    CHECK(eqhex(k, 32, "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"), "keccak(\"\")");
    ul_keccak((const uint8_t *)"abc", 3, k);
    CHECK(eqhex(k, 32, "4e03657aea45a94fc7d47ba826c8d667c0d1e6e33a64a036ec44f58fa12d6c45"), "keccak(\"abc\")");
    static uint8_t big[1000];
    memset(big, 'a', sizeof big);
    ul_keccak(big, 136, k); /* exactly one rate block: padding goes into a second block */
    char kh[65];
    hexs(k, 32, kh);
    printf("     keccak(136 x 'a') = %s\n", kh);

    FILE *f = fopen(argv[1], "r");
    char key[64];
    static char val[200000];
    while (fscanf(f, "%63s %199999s", key, val) == 2) {
        if (!strcmp(key, "anchor_header")) ah = unhex(val);
        else if (!strcmp(key, "anchor_cert")) acert = unhex(val);
        else if (!strcmp(key, "head_header")) hh = unhex(val);
        else if (!strcmp(key, "head_cert")) hcert = unhex(val);
        else if (!strcmp(key, "anchor_hash")) strcpy(anchor_hash, val);
        else if (!strcmp(key, "address")) addr = unhex(val);
        else if (!strcmp(key, "reported_balance")) strcpy(reported, val);
        else if (!strcmp(key, "proof")) proof[np++] = unhex(val);
        else if (!strcmp(key, "sproof")) sproof[nsp++] = unhex(val);
        else if (!strcmp(key, "absent_proof")) absent[nabs++] = unhex(val);
        else if (!strcmp(key, "anchor_val") || !strcmp(key, "head_val")) {
            ul_validator *v = key[0] == 'a' ? &aset[na++] : &hset[nh++];
            buf pk = unhex(val);
            memcpy(v->pubkey, pk.b, 32);
            if (fscanf(f, "%llu", (unsigned long long *)&v->power) != 1) return 2;
        }
    }
    (void)sproof_unused;

    ul_header A, H;
    static ul_cert CA, CH;
    ul_verified vr;
    CHECK(ul_decode_header(ah.b, ah.n, &A) == 0 && eqhex(A.hash, 32, anchor_hash), "anchor header decodes, hash = %s",
          anchor_hash);
    CHECK(ul_decode_certificate(acert.b, acert.n, &CA) == 0, "anchor certificate decodes (%zu signatures)", CA.n);
    int e = ul_verify_block(&A, &CA, aset, na, &vr);
    CHECK(e == 0, "anchor %llu verified: %llu/%llu power, %zu signers (%s)", (unsigned long long)A.number,
          (unsigned long long)vr.signed_power, (unsigned long long)vr.total_power, vr.signers, ul_strerror(e));

    CHECK(ul_decode_header(hh.b, hh.n, &H) == 0 && ul_decode_certificate(hcert.b, hcert.n, &CH) == 0, "head decodes");
    e = ul_verify_skip(&H, &CH, hset, nh, aset, na, &vr);
    CHECK(e == 0, "head %llu verified by skipping from the anchor: %llu/%llu power (%s)", (unsigned long long)H.number,
          (unsigned long long)vr.signed_power, (unsigned long long)vr.total_power, ul_strerror(e));

    const uint8_t *nodes[MAXN];
    size_t lens[MAXN];
    for (size_t i = 0; i < np; i++) nodes[i] = proof[i].b, lens[i] = proof[i].n;
    ul_account acct;
    e = ul_verify_account(H.state_root, addr.b, nodes, lens, np, &acct);
    char bal[65];
    hexs(acct.balance, 32, bal);
    const char *b = bal;
    while (*b == '0' && b[1]) b++;
    CHECK(e == 1 && !strcmp(b, reported), "account proof (%zu nodes) verified, balance 0x%s = reported 0x%s", np, b,
          reported);

    const uint8_t *snodes[MAXN];
    size_t slens[MAXN];
    for (size_t i = 0; i < nsp; i++) snodes[i] = sproof[i].b, slens[i] = sproof[i].n;
    uint8_t slot[32] = {0}, sv[32];
    e = ul_verify_storage(acct.storage_root, slot, snodes, slens, nsp, sv);
    int zero = 1;
    for (int i = 0; i < 32; i++) zero &= !sv[i];
    CHECK(e == 0 && zero, "storage slot 0 of an EOA proven zero (%zu nodes, %s)", nsp, ul_strerror(e));

    if (nabs) {
        const uint8_t *an[MAXN];
        size_t al[MAXN];
        for (size_t i = 0; i < nabs; i++) an[i] = absent[i].b, al[i] = absent[i].n;
        uint8_t ee[20] = {0};
        ee[19] = 0xee;
        CHECK(ul_verify_account(H.state_root, ee, an, al, nabs, &acct) == 0, "absent account proven absent");
    }

    /* ---- attacks */
    ul_cert bad = CH;
    bad.sig[0][10] ^= 1;
    CHECK(ul_verify_skip(&H, &bad, hset, nh, aset, na, &vr) == UL_ERR_BAD_SIGNATURE, "forged signature rejected");
    CHECK(ul_verify_block(&H, &CA, hset, nh, &vr) == UL_ERR_CERT_MISMATCH, "certificate of another block rejected");
    ul_validator fake[UL_MAX_VALIDATORS];
    memcpy(fake, hset, sizeof fake);
    for (size_t i = 0; i < nh; i++) fake[i].pubkey[0] ^= 0x55;
    CHECK(ul_verify_block(&H, &CH, fake, nh, &vr) == UL_ERR_NOT_ENOUGH_POWER, "unknown validator set: not enough power");
    CHECK(ul_verify_skip(&H, &CH, hset, nh, fake, nh, &vr) == UL_ERR_NOT_ENOUGH_TRUSTED,
          "set not signed by the trusted validators rejected");
    ul_cert weak = CH;
    weak.n = 1;
    CHECK(ul_verify_block(&H, &weak, hset, nh, &vr) == UL_ERR_NOT_ENOUGH_POWER, "certificate with one signature rejected");
    for (size_t t = 0; t < np; t++) {
        buf c = {malloc(proof[t].n), proof[t].n};
        memcpy(c.b, proof[t].b, c.n);
        c.b[c.n - 1] ^= 1;
        const uint8_t *tn[MAXN];
        for (size_t i = 0; i < np; i++) tn[i] = i == t ? c.b : proof[i].b;
        e = ul_verify_account(H.state_root, addr.b, tn, lens, np, &acct);
        CHECK(e < 0, "tampered proof node %zu rejected (%s)", t, ul_strerror(e));
        free(c.b);
    }
    uint8_t wrong_root[32];
    memcpy(wrong_root, H.state_root, 32);
    wrong_root[5] ^= 1;
    CHECK(ul_verify_account(wrong_root, addr.b, nodes, lens, np, &acct) == UL_ERR_PROOF_HASH,
          "proof against another state root rejected");
    CHECK(ul_verify_account(H.state_root, addr.b, nodes, lens, np - 1, &acct) == UL_ERR_PROOF_INCOMPLETE,
          "truncated proof rejected");

    printf(fails ? "\n%d FAILED\n" : "\nall passed\n", fails);
    return fails != 0;
}

/* Checks ul_proposal_sign_bytes against the node's encoding (the same hashes as the test in
 * crates/consensus-bft/src/proposal.rs).
 *   cc -O2 -Icomponents/unicrium_light/include test/proposal_bytes.c components/unicrium_light/unicrium_light.c -lsodium -o /tmp/pb && /tmp/pb */
#include <sodium.h>
#include <stdio.h>
#include <string.h>

#include "unicrium_light.h"

int main(void) {
    static uint8_t blk[5000], out[5000 + UL_PROPOSAL_OVERHEAD];
    uint8_t vid[32], addr[20], h[32];
    char hex[65];
    for (int i = 0; i < 5000; i++) blk[i] = (uint8_t)(i * 7);
    memset(vid, 0xab, 32);
    for (int i = 0; i < 20; i++) addr[i] = (uint8_t)i;
    const struct { uint32_t r; size_t n; const char *want; } t[] = {
        {3, 5068, "9e8fd4b62f4b179f6b90d41f61cc1dcbf5cbef3a27385df6c5c97db339728851"},
        {0, 5066, "bd9b5b9684e96693c1628eb92f6685e51de48bdc01d5ef46bb0986cc3fc7e7ff"},
    };
    int bad = 0;
    for (int i = 0; i < 2; i++) {
        size_t n = ul_proposal_sign_bytes(1226242, t[i].r, vid, blk, sizeof blk, addr, out);
        crypto_hash_sha256(h, out, n);
        sodium_bin2hex(hex, sizeof hex, h, 32);
        int ok = n == t[i].n && !strcmp(hex, t[i].want);
        printf("%s round %u: %zu bytes %s\n", ok ? "ok  " : "FAIL", (unsigned)t[i].r, n, hex);
        bad |= !ok;
    }
    return bad;
}

/*
 * Unicrium validator on an ESP32-S3: Tendermint voting with the device's own consensus key and no
 * chain data.
 *
 * A node with the light validator gateway (crates/consensus-bft/src/gateway.rs) streams the committed
 * headers with their certificates and validator sets, the rounds, the proposed values (header only)
 * and the other validators' votes. The device:
 *   - follows the chain from its built-in anchor block, checking every commit certificate itself
 *     (Ed25519, > 2/3 of the power, > 1/3 of the last trusted set when the set changes);
 *   - checks each proposal's header (hash = value id, height, parent = the last committed block);
 *   - checks every vote signature before counting it;
 *   - prevotes and precommits by the Tendermint rules (locking, POL rounds, timeouts) and signs with a
 *     key that never leaves it. In its own rounds it executes and signs a block built by the gateway;
 *   - never signs two different votes for the same height/round/step, never goes back, and keeps a
 *     height mark in flash so a reboot cannot make it sign again at a height it may have signed.
 * The gateway relays the device's votes unchanged; it cannot forge or alter them, only withhold.
 * Every proposed block is executed again on the device from a witness (components/ucrust).
 *
 * Known limits: the validator sets come from the gateway and are not proven against the chain state, so
 * the device trusts its gateway for them.
 */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "esp_heap_caps.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/task.h"
#include "lwip/netdb.h"
#include "lwip/sockets.h"
#include <fcntl.h>
#include "nvs_flash.h"
#include "sodium.h"
#include "unicrium_light.h"
#include "validator.h"
#include "ucrust.h"
#include "freertos/semphr.h"

#define MAXR 8
#define MAXV 32
#define RBUF (512 * 1024)
#define MAX_FUTURE 96

enum { F_COMMIT = 1, F_ROUND = 2, F_PROPOSAL = 4, F_VOTE = 5, F_DECIDED = 6, F_HELLO = 7, F_RESULT = 8, F_PROPOSE = 9, F_CODE = 10 };
enum { D_VOTE = 16, D_PING = 17, D_GET = 18, D_FIN = 20 };

/* A vote from the stream. Its signature is checked only when it is needed for a decision (a
 * check takes ~60 ms here; validators decide in ~100 ms, so checking every vote on arrival would
 * leave the device behind). A vote that fails the check is dropped. */
typedef struct {
    uint8_t has, is_val, checked;
    uint8_t val[32];
    uint8_t sig[64];
    uint8_t sb[80];
    uint8_t sblen;
} slot_t;

static uint8_t cons_sk[crypto_sign_SECRETKEYBYTES];
static uint8_t my_pk[32], my_addr[20];

static struct {
    int synced; /* the anchor (and so a trusted set) is verified */
    uint64_t tip;
    uint8_t tip_hash[32];
    ul_validator trusted[UL_MAX_VALIDATORS];
    size_t n_trusted;

    /* the height being decided */
    uint64_t H;
    uint32_t R;
    int step; /* 0 = waiting for a proposal, 1 = prevoted, 2 = precommitted */
    int64_t round_start, any_quorum_at;
    /* the lock belongs to lock_h; it survives a reconnect to the same or another gateway */
    uint64_t lock_h;
    int32_t lock_r;
    int32_t locked_round;
    uint8_t locked[32];
    ul_validator vset[MAXV];
    uint8_t vaddr[MAXV][20];
    size_t nv;
    uint64_t vtotal;
    int me, can_vote;
    struct {
        uint8_t has, ok;
        uint8_t vid[32];
        int32_t pol;
    } prop[MAXR];
    slot_t pv[MAXR][MAXV], pc[MAXR][MAXV];

    /* signing guard: the last (height, round, step) signed; step 1 = prevote, 2 = precommit */
    uint64_t sH;
    uint32_t sR;
    int sS, s_is_val;
    uint8_t s_val[32];
    uint64_t hmark; /* in flash: nothing is signed at or below this height after a reboot */

    unsigned commits, rejected, signed_pv, signed_pc, late_pc, published, refused, in_cert, abstain;
    unsigned executed, exec_failed, proposed, dry_proposals;
    /* proposal guard: the last (height, round) this device proposed in, and what. Never cleared: another
     * gateway builds another block, and two signed proposals for one round would be double signing. */
    uint64_t pH;
    uint32_t pR;
    uint8_t p_vid[32], p_hash[32]; /* the block's hash, and the hash of the exact bytes signed */

    /* what the gateway says was decided at H */
    int dec_has;
    uint32_t dec_r;
    uint8_t dec_vid[32];
    int exec_ms;
    uint8_t vstaker[MAXV][20];
    uint8_t taddr[UL_MAX_VALIDATORS][20]; /* addresses of the trusted (tip) set */
    uint64_t last_signed, last_power, last_total;
    unsigned last_signers;
    int last_ms;
    char last_refusal[80];
} S;

static uint8_t *future[MAX_FUTURE];
static size_t future_len[MAX_FUTURE];
static int n_future;
static uint8_t *pending_commit; /* the live COMMIT that arrived before the anchor was verified */
static size_t pending_commit_len;
static int sock = -1;
static uint8_t tip_rlp[1024]; /* the verified tip header: the parent of the block being decided */
static size_t tip_rlp_len;
static struct {
    uint8_t addr[20], sig[64];
} tip_sigs[UL_MAX_SIGS]; /* signatures of the tip's certificate, already checked */
static size_t n_tip_sigs;
static uint8_t commit_checked[UL_MAX_SIGS]; /* which signatures of the last verified certificate were checked */
static int64_t prop_rx[MAXR]; /* when each round's proposal arrived (latency logs) */
static int gw_old;           /* the connected gateway speaks an older protocol */
static uint32_t gw_proto;    /* its protocol version: from 4 on it takes the signed Proposal message */

/* contract bytecode by keccak: the gateway sends each code once per connection, witnesses carry none */
#define MAX_CODES 96
static struct {
    uint8_t hash[32];
    uint8_t *code;
    size_t len;
} codes[MAX_CODES];
static size_t n_codes;
static const uint8_t *code_ptrs[MAX_CODES];
static size_t code_lens[MAX_CODES];

static void keep_code(const uint8_t *hash, const uint8_t *code, size_t len) {
    uint8_t h[32];
    ul_keccak(code, len, h);
    if (memcmp(h, hash, 32)) return;
    for (size_t i = 0; i < n_codes; i++)
        if (!memcmp(codes[i].hash, hash, 32)) return;
    if (n_codes == MAX_CODES) { /* drop the oldest */
        free(codes[0].code);
        memmove(codes, codes + 1, (MAX_CODES - 1) * sizeof codes[0]);
        n_codes--;
    }
    uint8_t *c = heap_caps_malloc(len ? len : 1, MALLOC_CAP_SPIRAM);
    if (!c) return;
    memcpy(c, code, len);
    memcpy(codes[n_codes].hash, hash, 32);
    codes[n_codes].code = c;
    codes[n_codes++].len = len;
}
static QueueHandle_t reports;

/* ------------------------------------------------------------------ helpers */

static uint64_t be64(const uint8_t *p) {
    uint64_t v = 0;
    for (int i = 0; i < 8; i++) v = (v << 8) | p[i];
    return v;
}
static uint32_t be32(const uint8_t *p) {
    return (uint32_t)p[0] << 24 | (uint32_t)p[1] << 16 | (uint32_t)p[2] << 8 | p[3];
}
static void put32(uint8_t *p, uint32_t v) {
    p[0] = v >> 24, p[1] = v >> 16, p[2] = v >> 8, p[3] = v;
}
static int64_t now_ms(void) {
    return esp_timer_get_time() / 1000;
}

static int send_frame(uint8_t type, const uint8_t *p, size_t n) {
    uint8_t hdr[5];
    put32(hdr, (uint32_t)n + 1);
    hdr[4] = type;
    if (sock < 0 || send(sock, hdr, 5, 0) != 5) return -1;
    if (n && send(sock, p, n, 0) != (int)n) return -1;
    return 0;
}

/* a set of (pubkey 32, power 8, staker 20) entries */
static int read_set(const uint8_t **p, const uint8_t *end, ul_validator *out, size_t max, size_t *n, uint8_t (*stakers)[20]) {
    if (end - *p < 2) return -1;
    size_t k = (size_t)(*p)[0] << 8 | (*p)[1];
    *p += 2;
    if (k > max || (size_t)(end - *p) < k * 60) return -1;
    for (size_t i = 0; i < k; i++) {
        memcpy(out[i].pubkey, *p, 32);
        out[i].power = be64(*p + 32);
        if (stakers) memcpy(stakers[i], *p + 40, 20);
        *p += 60;
    }
    *n = k;
    return 0;
}

static int same_set(const ul_validator *a, size_t na, const ul_validator *b, size_t nb) {
    if (na != nb) return 0;
    for (size_t i = 0; i < na; i++)
        if (memcmp(a[i].pubkey, b[i].pubkey, 32) || a[i].power != b[i].power) return 0;
    return 1;
}

/* ------------------------------------------------------------------ keys and the height mark */

static void load_keys(void) {
    nvs_handle_t h;
    size_t n = sizeof cons_sk;
    char hex[65];
    ESP_ERROR_CHECK(nvs_open("unicrium", NVS_READWRITE, &h));
    if (nvs_get_blob(h, "conskey", cons_sk, &n) != ESP_OK || n != sizeof cons_sk) {
        crypto_sign_keypair(my_pk, cons_sk);
        ESP_ERROR_CHECK(nvs_set_blob(h, "conskey", cons_sk, sizeof cons_sk));
        ESP_ERROR_CHECK(nvs_commit(h));
        printf("new consensus key made\n");
    }
    if (nvs_get_u64(h, "hmark", &S.hmark) != ESP_OK) S.hmark = 0;
    nvs_close(h);
    memcpy(my_pk, cons_sk + 32, 32);
    ul_address_of(my_pk, my_addr);
    tohex(my_pk, 32, hex);
    printf("consensus key 0x%s\n", hex);
    tohex(my_addr, 20, hex);
    printf("validator address 0x%s, height mark %llu\n", hex, (unsigned long long)S.hmark);
    /* after a reboot nothing at or below the mark may be signed */
    S.sH = S.hmark;
    S.sR = UINT32_MAX;
    S.sS = 3;
    S.pH = S.hmark;
    S.pR = UINT32_MAX;
}

static int raise_hmark(uint64_t h) {
    if (h <= S.hmark) return 0;
    nvs_handle_t n;
    if (nvs_open("unicrium", NVS_READWRITE, &n) != ESP_OK) return -1;
    esp_err_t e = nvs_set_u64(n, "hmark", h);
    if (e == ESP_OK) e = nvs_commit(n);
    nvs_close(n);
    if (e != ESP_OK) return -1;
    S.hmark = h;
    return 0;
}

/* ------------------------------------------------------------------ signing */

/* Sign and send a vote for the current height. type 0 = prevote, 1 = precommit; val NULL = nil. */
static int sign_vote(int type, uint32_t r, const uint8_t *val) {
    int step = type + 1;
    int cmp = S.H != S.sH ? (S.H > S.sH ? 1 : -1) : r != S.sR ? (r > S.sR ? 1 : -1) : step != S.sS ? (step > S.sS ? 1 : -1) : 0;
    if (cmp < 0) {
        printf("guard: not signing %s h=%llu r=%u (already signed h=%llu r=%u step %d)\n", type ? "precommit" : "prevote",
               (unsigned long long)S.H, (unsigned)r, (unsigned long long)S.sH, (unsigned)S.sR, S.sS);
        return -1;
    }
    if (cmp == 0) {
        if (S.s_is_val == (val != NULL) && (!val || !memcmp(S.s_val, val, 32))) return 0; /* already sent */
        printf("guard: refusing a second, different %s at h=%llu r=%u\n", type ? "precommit" : "prevote",
               (unsigned long long)S.H, (unsigned)r);
        return -1;
    }
    if (raise_hmark(S.H)) {
        printf("guard: cannot write the height mark, not signing\n");
        return -1;
    }
    ul_vote v = {.type = type, .height = S.H, .round = r, .has_value = val != NULL};
    if (val) memcpy(v.value, val, 32);
    memcpy(v.addr, my_addr, 20);
    uint8_t buf[4 + 80 + 64];
    size_t n = ul_vote_sign_bytes(&v, buf + 4);
    put32(buf, (uint32_t)n);
    crypto_sign_detached(buf + 4 + n, NULL, buf + 4, n, cons_sk);
    S.sH = S.H, S.sR = r, S.sS = step, S.s_is_val = val != NULL;
    if (val) memcpy(S.s_val, val, 32);
    if (r < MAXR && S.me >= 0) {
        slot_t *s = type ? &S.pc[r][S.me] : &S.pv[r][S.me];
        s->has = 1, s->checked = 1, s->is_val = val != NULL;
        if (val) memcpy(s->val, val, 32);
    }
    type ? S.signed_pc++ : S.signed_pv++;
    char vh[9] = "nil";
    if (val) tohex(val, 4, vh);
    printf("[%lld] signed %s h=%llu r=%u %s (+%lld ms after the proposal)\n", (long long)now_ms(), type ? "precommit" : "prevote",
           (unsigned long long)S.H, (unsigned)r, vh, r < MAXR && prop_rx[r] ? (long long)(now_ms() - prop_rx[r]) : -1LL);
    return send_frame(D_VOTE, buf, 4 + n + 64);
}

/* ------------------------------------------------------------------ tallies */

static int quorum(uint64_t p) {
    return S.vtotal && p * 3 > S.vtotal * 2;
}

/* Do the votes in (kind, round) for want (1 = val, 0 = nil, -1 = any) hold > 2/3 of the power?
 * Signatures are checked here, biggest power first, only until the answer is known. */
static int has_quorum(slot_t (*v)[MAXV], uint32_t r, int want, const uint8_t *val) {
    uint64_t sure = 0, maybe = 0;
    for (size_t i = 0; i < S.nv; i++) {
        slot_t *s = &v[r][i];
        if (!s->has || !(want < 0 || (want == 0 && !s->is_val) || (want == 1 && s->is_val && !memcmp(s->val, val, 32))))
            continue;
        if (s->checked) sure += S.vset[i].power;
        else maybe += S.vset[i].power;
    }
    if (!quorum(sure + maybe)) return 0;
    while (!quorum(sure)) {
        int best = -1;
        for (size_t i = 0; i < S.nv; i++) {
            slot_t *s = &v[r][i];
            if (s->has && !s->checked &&
                (want < 0 || (want == 0 && !s->is_val) || (want == 1 && s->is_val && !memcmp(s->val, val, 32))) &&
                (best < 0 || S.vset[i].power > S.vset[best].power))
                best = (int)i;
        }
        if (best < 0) return 0;
        slot_t *s = &v[r][best];
        if (crypto_sign_verify_detached(s->sig, s->sb, s->sblen, S.vset[best].pubkey) == 0) {
            s->checked = 1;
            sure += S.vset[best].power;
        } else {
            printf("vote with a bad signature dropped\n");
            memset(s, 0, sizeof *s);
        }
    }
    return 1;
}

/* ------------------------------------------------------------------ the state machine */

/* The lock only moves forward: old votes replayed after a reconnect must not undo it. */
static void set_lock(uint32_t r, const uint8_t *vid) {
    if (S.H < S.lock_h || (S.H == S.lock_h && (int32_t)r < S.lock_r)) return;
    memcpy(S.locked, vid, 32);
    S.locked_round = (int32_t)r;
    S.lock_h = S.H, S.lock_r = (int32_t)r;
}

static void tick(void) {
    if (!S.synced || !S.can_vote || !S.H) return;
    if (S.H < S.sH) return; /* a gateway that is behind: we have already signed at a later height */
    /* decided before we precommitted (we are slower): sign the decided value's precommit, so the
     * certificate can still include us, but only when the validators' own precommits prove the decision */
    if (S.dec_has && !(S.me >= 0 && S.pc[S.dec_r][S.me].has)) {
        int known = 0;
        for (int k = 0; k < MAXR; k++) known |= S.prop[k].has && S.prop[k].ok && !memcmp(S.prop[k].vid, S.dec_vid, 32);
        if (known && has_quorum(S.pc, S.dec_r, 1, S.dec_vid)) {
            S.dec_has = 0;
            set_lock(S.dec_r, S.dec_vid);
            if (sign_vote(1, S.dec_r, S.dec_vid) == 0) S.late_pc++;
        }
    }
    uint32_t r = S.R;
    if (r >= MAXR) return;
    /* The round clock starts with the first sign that the validators are in this round (a vote
     * or the proposal): with an empty mempool they wait before proposing, and a clock started at
     * the gateway's round start would time out and prevote nil every time. */
    int64_t t = S.round_start ? now_ms() - S.round_start : 0;
    int64_t t_propose = 3000 + 500 * (int64_t)r, t_prevote = 1000 + 500 * (int64_t)r;

    if (S.step == 0) {
        const uint8_t *val = NULL;
        int decided = 0;
        if (S.prop[r].has) {
            const uint8_t *vid = S.prop[r].vid;
            int32_t pol = S.prop[r].pol;
            int unlocked_or_same = S.locked_round < 0 || !memcmp(S.locked, vid, 32);
            if (!S.prop[r].ok) {
                decided = 1; /* invalid proposal: prevote nil */
            } else if (pol < 0) {
                decided = 1;
                if (unlocked_or_same) val = vid;
            } else if (pol < (int32_t)r && pol < MAXR && has_quorum(S.pv, pol, 1, vid)) {
                decided = 1;
                if (S.locked_round <= pol || unlocked_or_same) val = vid;
            }
        }
        if (decided || t > t_propose) {
            sign_vote(0, r, val);
            S.step = 1;
        }
    }
    if (S.step == 1) {
        if (S.prop[r].has && S.prop[r].ok && has_quorum(S.pv, r, 1, S.prop[r].vid)) {
            set_lock(r, S.prop[r].vid);
            sign_vote(1, r, S.prop[r].vid);
            S.step = 2;
        } else if (has_quorum(S.pv, r, 0, NULL)) {
            sign_vote(1, r, NULL);
            S.step = 2;
        } else if (has_quorum(S.pv, r, -1, NULL)) {
            if (!S.any_quorum_at) S.any_quorum_at = now_ms();
            else if (now_ms() - S.any_quorum_at > t_prevote) {
                sign_vote(1, r, NULL);
                S.step = 2;
            }
        }
    }
}

static void handle_frame(uint8_t type, const uint8_t *p, size_t n);

static void start_height(uint64_t h, const ul_validator *next, size_t n_next, uint8_t (*stakers)[20]) {
    S.H = h;
    S.R = 0;
    S.step = 0;
    S.round_start = 0;
    S.any_quorum_at = 0;
    S.locked_round = h == S.lock_h && h ? S.lock_r : -1; /* same height again (reconnect): the lock holds */
    S.dec_has = 0;
    memset(S.prop, 0, sizeof S.prop);
    memset(prop_rx, 0, sizeof prop_rx);
    memset(S.pv, 0, sizeof S.pv);
    memset(S.pc, 0, sizeof S.pc);
    S.nv = n_next > MAXV ? MAXV : n_next;
    memcpy(S.vset, next, S.nv * sizeof *next);
    memcpy(S.vstaker, stakers, S.nv * 20);
    S.vtotal = 0;
    S.me = -1;
    for (size_t i = 0; i < S.nv; i++) {
        ul_address_of(S.vset[i].pubkey, S.vaddr[i]);
        S.vtotal += S.vset[i].power;
        if (!memcmp(S.vset[i].pubkey, my_pk, 32)) S.me = (int)i;
    }
    /* vote only with a set the device has verified: the next set must equal the trusted one */
    int same = n_next <= MAXV && same_set(next, n_next, S.trusted, S.n_trusted);
#if CONFIG_UNICRIUM_SHADOW
    S.can_vote = same; /* not registered yet: run the rules anyway, the gateway refuses the votes */
#else
    S.can_vote = S.me >= 0 && same;
#endif
    if (S.me >= 0 && !same) {
        S.abstain++;
        printf("validator set changes at height %llu: not voting until it is committed\n", (unsigned long long)h);
    }
    /* frames for this height that came early */
    int k = n_future;
    n_future = 0;
    for (int i = 0; i < k; i++) {
        /* take it out first: handling it may keep it again (still early), in this slot or a lower one */
        uint8_t *f = future[i];
        size_t l = future_len[i];
        future[i] = NULL;
        handle_frame(f[0], f + 1, l - 1);
        free(f);
    }
}

static void keep_future(uint8_t type, const uint8_t *p, size_t n) {
    if (n_future >= MAX_FUTURE) return;
    uint8_t *c = heap_caps_malloc(n + 1, MALLOC_CAP_SPIRAM);
    if (!c) return;
    c[0] = type;
    memcpy(c + 1, p, n);
    future[n_future] = c;
    future_len[n_future++] = n + 1;
}

static void queue_report(void);

static void keep_tip(const uint8_t *hdr, size_t lh, const ul_cert *cert) {
    tip_rlp_len = lh <= sizeof tip_rlp ? lh : 0;
    if (tip_rlp_len) memcpy(tip_rlp, hdr, lh);
    for (size_t i = 0; i < S.n_trusted; i++) ul_address_of(S.trusted[i].pubkey, S.taddr[i]);
    n_tip_sigs = 0;
    for (size_t i = 0; i < cert->n; i++)
        if (commit_checked[i]) memcpy(tip_sigs[n_tip_sigs].addr, cert->addr[i], 20), memcpy(tip_sigs[n_tip_sigs++].sig, cert->sig[i], 64);
}

static int cmp32(const void *a, const void *b) {
    return memcmp(a, b, 32);
}

/* bft_data::verify_last_commit: the block's certificate of its parent (our tip) is valid — every
 * signer in the tip's set, no duplicates, signatures good, > 2/3 power — and the signer list the
 * block carries (used for liveness) is exactly its signers' keys, sorted. */
static int check_last_commit(const uint8_t *lc, size_t lc_len, const uint8_t *signers, size_t n_signers) {
    static ul_cert c;
    static uint8_t pks[UL_MAX_SIGS][32];
    if (ul_decode_certificate(lc, lc_len, &c) || c.height != S.tip || memcmp(c.value_id, S.tip_hash, 32)) return -1;
    uint64_t power = 0, total = 0;
    for (size_t i = 0; i < S.n_trusted; i++) total += S.trusted[i].power;
    for (size_t k = 0; k < c.n; k++) {
        size_t i;
        for (i = 0; i < S.n_trusted; i++)
            if (!memcmp(S.taddr[i], c.addr[k], 20)) break;
        if (i == S.n_trusted) return -2;
        for (size_t j = 0; j < k; j++)
            if (!memcmp(c.addr[j], c.addr[k], 20)) return -3;
        int known = 0;
        for (size_t j = 0; j < n_tip_sigs && !known; j++)
            known = !memcmp(tip_sigs[j].addr, c.addr[k], 20) && !memcmp(tip_sigs[j].sig, c.sig[k], 64);
        if (!known) {
            uint8_t msg[80];
            size_t ml = ul_precommit_sign_bytes(c.height, c.round, c.value_id, c.addr[k], msg);
            if (crypto_sign_verify_detached(c.sig[k], msg, ml, S.trusted[i].pubkey) != 0) return -4;
        }
        power += S.trusted[i].power;
        memcpy(pks[k], S.trusted[i].pubkey, 32);
    }
    if (!total || power * 3 <= total * 2) return -5;
    qsort(pks, c.n, 32, cmp32);
    if (n_signers != c.n || (c.n && memcmp(pks, signers, 32 * c.n))) return -6;
    return 0;
}

/* ---- re-executing a proposal (Rust, crates/stateless) in a task whose stack is in PSRAM */

static struct {
    const uint8_t *block, *witness, *beneficiary;
    size_t block_len, witness_len;
    uint8_t hash[32];
    uint8_t lc[4096];
    size_t lc_len;
    uint8_t signers[UL_MAX_SIGS * 32];
    size_t n_signers;
    char err[160];
    int rc;
} job;
static SemaphoreHandle_t job_go, job_done;
#define EXEC_STACK (320 * 1024)
static size_t exec_stack_used; /* the most the exec task has needed so far */

static void exec_task(void *arg) {
    for (;;) {
        xSemaphoreTake(job_go, portMAX_DELAY);
        for (size_t i = 0; i < n_codes; i++) code_ptrs[i] = codes[i].code, code_lens[i] = codes[i].len;
        job.rc = ucs_verify(tip_rlp, tip_rlp_len, job.block, job.block_len, job.witness, job.witness_len, code_ptrs, code_lens,
                            n_codes, job.beneficiary,
                            job.hash, job.lc, sizeof job.lc, &job.lc_len, job.signers, UL_MAX_SIGS, &job.n_signers,
                            (uint8_t *)job.err, sizeof job.err);
        size_t used = EXEC_STACK - uxTaskGetStackHighWaterMark(NULL);
        if (used > exec_stack_used) {
            exec_stack_used = used;
            printf("exec stack: %u of %u bytes used\n", (unsigned)used, (unsigned)EXEC_STACK);
        }
        xSemaphoreGive(job_done);
    }
}

/* 1 = the block re-executed to the header's roots and its BFT data checks out */
static int execute_proposal(uint64_t h, uint32_t r, const uint8_t *vid, const uint8_t *proposer, const uint8_t *block,
                            size_t block_len, const uint8_t *witness, size_t witness_len) {
    if (!witness_len || !tip_rlp_len) {
        printf("proposal h=%llu r=%u: no witness, cannot re-execute it\n", (unsigned long long)h, (unsigned)r);
        return 0;
    }
    const uint8_t *staker = NULL;
    for (size_t i = 0; i < S.nv; i++)
        if (!memcmp(S.vaddr[i], proposer, 20)) staker = S.vstaker[i];
    if (!staker) {
        printf("proposal h=%llu r=%u: proposer not in the set\n", (unsigned long long)h, (unsigned)r);
        return 0;
    }
    int64_t t0 = esp_timer_get_time();
    printf("[%lld] proposal h=%llu r=%u: %u-byte block, %u-byte witness, executing\n", (long long)(t0 / 1000),
           (unsigned long long)h, (unsigned)r, (unsigned)block_len, (unsigned)witness_len);
    job.block = block, job.block_len = block_len, job.witness = witness, job.witness_len = witness_len, job.beneficiary = staker;
    xSemaphoreGive(job_go);
    xSemaphoreTake(job_done, portMAX_DELAY);
    S.exec_ms = (int)((esp_timer_get_time() - t0) / 1000);
    int ok = job.rc == 0 && !memcmp(job.hash, vid, 32);
    int lcr = ok ? check_last_commit(job.lc, job.lc_len, job.signers, job.n_signers) : 0;
    if (ok && lcr) {
        snprintf(job.err, sizeof job.err, "last commit certificate rejected (%d)", lcr);
        ok = 0;
    }
    if (ok) {
        S.executed++;
        printf("block %llu re-executed: roots match (%u-byte witness, %d ms)\n", (unsigned long long)h, (unsigned)witness_len,
               S.exec_ms);
    } else {
        S.exec_failed++;
        printf("block %llu NOT accepted: rc %d, %s (%d ms)\n", (unsigned long long)h, job.rc, job.err, S.exec_ms);
    }
    return ok;
}

/* ul_verify_skip, faster: biggest signers first, and only until both answers are known (> 2/3 of the
 * block's set, > 1/3 of the trusted set). A signature already checked as a precommit vote of this
 * height is not checked again. Same verdict as ul_verify_skip for a valid certificate; an invalid one
 * can only fail later or not at all here if the remaining signatures are not needed for the quorum,
 * which is what the light-client rule asks anyway. */
static int verify_commit_fast(const ul_header *hd, const ul_cert *c, const ul_validator *set, size_t ns, ul_verified *out) {
    if (c->height != hd->number || memcmp(c->value_id, hd->hash, 32)) return UL_ERR_CERT_MISMATCH;
    static uint8_t saddr[UL_MAX_VALIDATORS][20];
    uint64_t total = 0, ttotal = 0, sp = 0, tp = 0;
    for (size_t i = 0; i < ns; i++) total += set[i].power, ul_address_of(set[i].pubkey, saddr[i]);
    for (size_t i = 0; i < S.n_trusted; i++) ttotal += S.trusted[i].power;
    uint8_t used[UL_MAX_SIGS] = {0};
    size_t signers = 0;
    memset(commit_checked, 0, sizeof commit_checked);
    for (;;) {
        if (total && sp * 3 > total * 2 && ttotal && tp * 3 > ttotal) break;
        int best = -1, bi = -1;
        for (size_t k = 0; k < c->n; k++) {
            if (used[k]) continue;
            for (size_t i = 0; i < ns; i++)
                if (!memcmp(saddr[i], c->addr[k], 20) && (best < 0 || set[i].power > set[bi].power)) best = (int)k, bi = (int)i;
        }
        if (best < 0) return (sp * 3 > total * 2) ? UL_ERR_NOT_ENOUGH_TRUSTED : UL_ERR_NOT_ENOUGH_POWER;
        used[best] = 1;
        for (size_t k = 0; k < c->n; k++) /* duplicates count once */
            if (k != (size_t)best && !memcmp(c->addr[k], c->addr[best], 20)) used[k] = 1;
        int seen = 0;
        if (c->height == S.H) {
            for (size_t i = 0; i < S.nv && !seen; i++)
                if (!memcmp(S.vaddr[i], c->addr[best], 20) && c->round < MAXR) {
                    slot_t *v = &S.pc[c->round][i];
                    seen = v->has && v->checked && v->is_val && !memcmp(v->val, c->value_id, 32) && !memcmp(v->sig, c->sig[best], 64);
                }
        }
        if (!seen) {
            uint8_t msg[80];
            size_t ml = ul_precommit_sign_bytes(c->height, c->round, c->value_id, c->addr[best], msg);
            if (crypto_sign_verify_detached(c->sig[best], msg, ml, set[bi].pubkey) != 0) return UL_ERR_BAD_SIGNATURE;
        }
        commit_checked[best] = 1;
        sp += set[bi].power;
        signers++;
        for (size_t i = 0; i < S.n_trusted; i++)
            if (!memcmp(S.trusted[i].pubkey, set[bi].pubkey, 32)) tp += S.trusted[i].power;
    }
    out->signed_power = sp, out->total_power = total, out->signers = signers;
    return UL_OK;
}

static void handle_commit(const uint8_t *p, size_t n) {
    const uint8_t *end = p + n, *q = p;
    static ul_cert cert;
    static ul_validator set[UL_MAX_VALIDATORS], next[UL_MAX_VALIDATORS];
    ul_header hd;
    ul_verified vr;
    size_t ns, nn;
    if (n < 12) return;
    uint64_t h = be64(q);
    q += 8;
    uint32_t lh = be32(q);
    q += 4;
    if (end - q < 4 || lh > (size_t)(end - q) - 4) return; /* subtract: a sum could wrap around */
    const uint8_t *hdr = q;
    q += lh;
    uint32_t lc = be32(q);
    q += 4;
    if ((size_t)(end - q) < lc) return;
    const uint8_t *cb = q;
    q += lc;
    static uint8_t next_stakers[UL_MAX_VALIDATORS][20];
    if (read_set(&q, end, set, UL_MAX_VALIDATORS, &ns, NULL) || read_set(&q, end, next, UL_MAX_VALIDATORS, &nn, next_stakers)) return;
    if (ul_decode_header(hdr, lh, &hd) || ul_decode_certificate(cb, lc, &cert) || hd.number != h) {
        printf("commit %llu: undecodable\n", (unsigned long long)h);
        return;
    }
    int64_t t0 = esp_timer_get_time();
    int e;
    if (!S.synced) {
        uint8_t anchor[32];
        unhex(CONFIG_UNICRIUM_ANCHOR_HASH, anchor, 32);
        if (h != CONFIG_UNICRIUM_ANCHOR_HEIGHT) {
            /* the live head came before the anchor: keep the newest, use it once the anchor is in */
            free(pending_commit);
            pending_commit = heap_caps_malloc(n, MALLOC_CAP_SPIRAM);
            if (pending_commit) memcpy(pending_commit, p, n), pending_commit_len = n;
            return;
        }
        if (memcmp(hd.hash, anchor, 32)) {
            printf("REJECTED: the gateway's block %llu is not the trusted anchor\n", (unsigned long long)h);
            return;
        }
        if ((e = ul_verify_block(&hd, &cert, set, ns, &vr))) {
            printf("anchor certificate REJECTED: %s\n", ul_strerror(e));
            return;
        }
        memset(commit_checked, 0, sizeof commit_checked); /* signers outside the set were not checked */
        for (size_t k = 0; k < cert.n; k++)
            for (size_t i = 0; i < ns; i++) {
                uint8_t a[20];
                ul_address_of(set[i].pubkey, a);
                if (!memcmp(a, cert.addr[k], 20)) commit_checked[k] = 1;
            }
        memcpy(S.trusted, set, ns * sizeof *set);
        S.n_trusted = ns;
        S.tip = h;
        memcpy(S.tip_hash, hd.hash, 32);
        S.synced = 1;
        keep_tip(hdr, lh, &cert);
        printf("anchor %llu verified: %llu/%llu power, %u signatures\n", (unsigned long long)h,
               (unsigned long long)vr.signed_power, (unsigned long long)vr.total_power, (unsigned)vr.signers);
        if (pending_commit) {
            uint8_t *pc = pending_commit;
            pending_commit = NULL;
            handle_commit(pc, pending_commit_len);
            free(pc);
        }
        return;
    }
    if (h <= S.tip) return;
    if (h == S.tip + 1 && memcmp(hd.parent_hash, S.tip_hash, 32)) {
        printf("commit %llu REJECTED: parent is not block %llu\n", (unsigned long long)h, (unsigned long long)S.tip);
        S.rejected++;
        return;
    }
    if ((e = verify_commit_fast(&hd, &cert, set, ns, &vr))) {
        printf("commit %llu REJECTED: %s\n", (unsigned long long)h, ul_strerror(e));
        S.rejected++;
        return;
    }
    int mine = 0;
    for (size_t i = 0; i < cert.n; i++) mine |= !memcmp(cert.addr[i], my_addr, 20);
    if (mine) S.in_cert++;
    memcpy(S.trusted, set, ns * sizeof *set);
    S.n_trusted = ns;
    S.tip = h;
    memcpy(S.tip_hash, hd.hash, 32);
    keep_tip(hdr, lh, &cert);
    S.commits++;
    S.last_signed = vr.signed_power;
    S.last_total = vr.total_power;
    S.last_signers = (unsigned)vr.signers;
    S.last_ms = (int)((esp_timer_get_time() - t0) / 1000);
    printf("[%lld] block %llu committed: %u signatures, %llu/%llu power%s | %d ms\n", (long long)now_ms(), (unsigned long long)h,
           (unsigned)vr.signers, (unsigned long long)vr.signed_power, (unsigned long long)vr.total_power,
           mine ? " | our precommit is in the certificate" : "", S.last_ms);
    led_set(0, mine ? 24 : 6, mine ? 0 : 6);
    start_height(h + 1, next, nn, next_stakers);
    queue_report();
}

static void handle_frame(uint8_t type, const uint8_t *p, size_t n) {
    switch (type) {
    case F_HELLO:
        if (n >= 20 && be32(p + 16) >= 3) {
            gw_proto = be32(p + 16);
            printf("gateway: chain %llu, head %llu, protocol %u\n", (unsigned long long)be64(p), (unsigned long long)be64(p + 8),
                   (unsigned)be32(p + 16));
        } else {
            printf("gateway speaks an old protocol: next one\n");
            gw_old = 1;
        }
        break;
    case F_COMMIT:
        handle_commit(p, n);
        break;
    case F_ROUND: {
        if (n < 32) return;
        uint64_t h = be64(p);
        uint32_t r = be32(p + 8);
        if (S.synced && h == S.H + 1) return keep_future(type, p, n);
        if (!S.synced || h != S.H) return;
        if (r > S.R) {
            S.R = r;
            S.step = 0;
            S.any_quorum_at = 0;
            S.round_start = 0;
        }
        break;
    }
    case F_PROPOSAL: {
        if (n < 8 + 4 + 4 + 20 + 32 + 1 + 4) return;
        uint64_t h = be64(p);
        uint32_t r = be32(p + 8);
        int32_t pol = (int32_t)be32(p + 12);
        const uint8_t *vid = p + 36;
        uint8_t valid = p[68];
        uint32_t lh = be32(p + 69);
        if (n < 81 || lh > n - 81) return; /* subtract: a sum could wrap around */
        const uint8_t *q = p + 73 + lh;
        uint32_t lb = be32(q);
        if (lb > (size_t)(p + n - q) - 8) return;
        const uint8_t *blk = q + 4;
        uint32_t lw = be32(blk + lb);
        if ((size_t)(p + n - (blk + lb + 4)) < lw) return;
        const uint8_t *wit = blk + lb + 4;
        if (S.synced && h == S.H + 1) return keep_future(type, p, n);
        if (!S.synced || h != S.H || r >= MAXR) return;
        if (S.pH == h && S.pR == r && S.prop[r].has && !memcmp(S.p_vid, vid, 32)) return; /* our own: already executed */
        ul_header hd;
        int ok = valid && !ul_decode_header(p + 73, lh, &hd) && !memcmp(hd.hash, vid, 32) && hd.number == S.H &&
                 !memcmp(hd.parent_hash, S.tip_hash, 32);
        if (ok && S.can_vote) ok = execute_proposal(h, r, vid, p + 16, blk, lb, wit, lw);
        S.prop[r].has = 1;
        prop_rx[r] = now_ms();
        if (r == S.R && !S.round_start) S.round_start = now_ms();
        S.prop[r].ok = ok;
        S.prop[r].pol = pol;
        memcpy(S.prop[r].vid, vid, 32);
        if (!ok) printf("proposal h=%llu r=%u REJECTED (header check)\n", (unsigned long long)h, (unsigned)r);
        break;
    }
    case F_VOTE: {
        if (n < 4) return;
        uint32_t l = be32(p);
        if (n < 68 || l != n - 68) return;
        ul_vote v;
        if (ul_decode_vote(p + 4, l, &v)) return;
        if (S.synced && v.height == S.H + 1) return keep_future(type, p, n);
        if (!S.synced || v.height != S.H || v.round >= MAXR) return;
        int i;
        for (i = 0; i < (int)S.nv; i++)
            if (!memcmp(S.vaddr[i], v.addr, 20)) break;
        if (i == (int)S.nv || i == S.me) return;
        slot_t *s = v.type ? &S.pc[v.round][i] : &S.pv[v.round][i];
        if (s->has || l > sizeof s->sb) return;
        if (v.round == S.R && !S.round_start) S.round_start = now_ms();
        s->has = 1;
        s->checked = 0;
        s->is_val = v.has_value;
        if (v.has_value) memcpy(s->val, v.value, 32);
        memcpy(s->sig, p + 4 + l, 64);
        memcpy(s->sb, p + 4, l);
        s->sblen = (uint8_t)l;
        break;
    }
    case F_DECIDED: {
        if (n < 44) return;
        uint64_t h = be64(p);
        uint32_t r = be32(p + 8);
        const uint8_t *vid = p + 12;
        if (!S.synced || h != S.H || r >= MAXR) return;
        S.dec_has = 1, S.dec_r = r; /* tick() checks it against the precommits */
        memcpy(S.dec_vid, vid, 32);
        break;
    }
    case F_PROPOSE: {
        /* our turn to propose (or a dry run): the gateway built the block; re-execute it, then sign the Fin */
        if (n < 8 + 4 + 1 + 20 + 32 + 8) return;
        uint64_t h = be64(p);
        uint32_t r = be32(p + 8);
        int dry = p[12] == 1;
        const uint8_t *proposer = p + 13, *vid = p + 33;
        uint32_t lb = be32(p + 65);
        if (lb > n - 73) return;
        const uint8_t *blk = p + 69;
        uint32_t lw = be32(blk + lb);
        if ((size_t)(n - 73 - lb) < lw) return;
        const uint8_t *wit = blk + lb + 4;
        if (S.synced && h == S.H + 1) return keep_future(type, p, n);
        if (!S.synced || h != S.H || h != S.tip + 1 || r >= MAXR || memcmp(proposer, my_addr, 20) || S.me < 0) return;
        if (!dry && !S.can_vote) return;
        if (!dry && S.locked_round >= 0 && memcmp(S.locked, vid, 32)) {
            printf("our proposal turn h=%llu r=%u: locked on another value, not proposing\n", (unsigned long long)h, (unsigned)r);
            return;
        }
        if (!dry && gw_proto < 4) return; /* it could not publish what validators need: do not sign for nothing */
        if (!dry && h < S.sH) return;
        /* app.rs proposal_hash: keccak(height be8 | round be8 (i64) | block JSON) */
        uint8_t *buf = heap_caps_malloc(lb + UL_PROPOSAL_OVERHEAD, MALLOC_CAP_SPIRAM);
        if (!buf) return;
        for (int i = 0; i < 8; i++) buf[i] = (uint8_t)(h >> (56 - 8 * i)), buf[8 + i] = (uint8_t)((uint64_t)r >> (56 - 8 * i));
        memcpy(buf + 16, blk, lb);
        uint8_t fin[8 + 4 + 1 + 32 + 64 + 64];
        size_t fin_len = gw_proto >= 4 ? sizeof fin : sizeof fin - 64;
        uint8_t ph[32];
        ul_keccak(buf, 16 + lb, ph);
        /* the guard compares the exact bytes: other JSON for the same block would be another proposal */
        if (!dry && (h < S.pH || (h == S.pH && (r < S.pR || (r == S.pR && memcmp(S.p_hash, ph, 32)))))) {
            printf("guard: refusing a second proposal at h=%llu r=%u\n", (unsigned long long)h, (unsigned)r);
            free(buf);
            return;
        }
        if (!execute_proposal(h, r, vid, my_addr, blk, lb, wit, lw) || (!dry && raise_hmark(h))) {
            free(buf);
            return;
        }
        size_t pl = ul_proposal_sign_bytes(h, r, vid, blk, lb, my_addr, buf);
        memcpy(fin, p, 12);
        fin[12] = dry;
        memcpy(fin + 13, vid, 32);
        if (dry) {
            /* domain-separated: these are no proposal signatures */
            static const char tag[] = "unicrium-gateway-dry-run";
            uint8_t t[sizeof tag - 1 + 32], msg[32];
            memcpy(t, tag, sizeof tag - 1);
            memcpy(t + sizeof tag - 1, ph, 32);
            ul_keccak(t, sizeof t, msg);
            crypto_sign_detached(fin + 45, NULL, msg, 32, cons_sk);
            ul_keccak(buf, pl, t + sizeof tag - 1);
            ul_keccak(t, sizeof t, msg);
            crypto_sign_detached(fin + 109, NULL, msg, 32, cons_sk);
            S.dry_proposals++;
        } else {
            S.pH = h, S.pR = r;
            memcpy(S.p_vid, vid, 32);
            memcpy(S.p_hash, ph, 32);
            crypto_sign_detached(fin + 45, NULL, ph, 32, cons_sk);
            crypto_sign_detached(fin + 109, NULL, buf, pl, cons_sk);
            S.prop[r].has = 1, S.prop[r].ok = 1, S.prop[r].pol = -1;
            memcpy(S.prop[r].vid, vid, 32);
            prop_rx[r] = now_ms();
            if (r == S.R && !S.round_start) S.round_start = now_ms();
            S.proposed++;
        }
        free(buf);
        printf("%s proposal h=%llu r=%u signed\n", dry ? "dry-run" : "OUR", (unsigned long long)h, (unsigned)r);
        send_frame(D_FIN, fin, fin_len);
        break;
    }
    case F_CODE:
        if (n > 32) keep_code(p, p + 32, n - 32);
        break;
    case F_RESULT:
        if (n < 1) return;
        if (p[0]) {
            S.published++;
        } else {
            S.refused++;
            size_t l = n - 1 < sizeof S.last_refusal - 1 ? n - 1 : sizeof S.last_refusal - 1;
            memcpy(S.last_refusal, p + 1, l);
            S.last_refusal[l] = 0;
            printf("gateway refused our vote: %s\n", S.last_refusal);
        }
        break;
    }
}

/* ------------------------------------------------------------------ status reports */

typedef struct {
    char body[700];
} report_t;

static void queue_report(void) {
    static report_t r;
    char ha[41];
    wifi_ap_record_t ap = {0};
    esp_wifi_sta_get_ap_info(&ap);
    tohex(my_addr, 20, ha);
    char th[65];
    tohex(S.tip_hash, 32, th);
    snprintf(r.body, sizeof r.body,
             "{\"v\":2,\"fw\":\"c-0.5-validator\",\"role\":\"validator\",\"block\":%llu,\"hash\":\"0x%s\",\"signed\":%llu,"
             "\"total\":%llu,\"signers\":%u,\"address\":\"0x%s\",\"balance\":\"0.000000\",\"ms\":%d,\"uptime\":%lld,"
             "\"rssi\":%d,\"heap\":%u,\"psram\":%u,\"anchor\":%d,\"verified\":%u,\"rejected\":%u,\"can_vote\":%d,"
             "\"prevotes\":%u,\"precommits\":%u,\"late\":%u,\"published\":%u,\"refused\":%u,\"in_cert\":%u,\"executed\":%u,\"exec_failed\":%u,\"exec_ms\":%d,\"proposed\":%u,\"dry_proposals\":%u}",
             (unsigned long long)S.tip, th, (unsigned long long)S.last_signed, (unsigned long long)S.last_total,
             S.last_signers, ha, S.last_ms, (long long)(esp_timer_get_time() / 1000000), ap.rssi,
             (unsigned)(heap_caps_get_free_size(MALLOC_CAP_INTERNAL) / 1024),
             (unsigned)(heap_caps_get_free_size(MALLOC_CAP_SPIRAM) / 1024), CONFIG_UNICRIUM_ANCHOR_HEIGHT, S.commits,
             S.rejected, S.can_vote, S.signed_pv, S.signed_pc, S.late_pc, S.published, S.refused, S.in_cert, S.executed, S.exec_failed, S.exec_ms, S.proposed, S.dry_proposals);
    xQueueOverwrite(reports, &r);
}

static void report_task(void *arg) {
    static report_t r;
    for (;;) {
        if (xQueueReceive(reports, &r, portMAX_DELAY) == pdTRUE) report_post(r.body, (int)strlen(r.body));
    }
}

/* ------------------------------------------------------------------ gateway connection */

static char gw_name[64];

/* the n-th "host:port" of CONFIG_UNICRIUM_GATEWAYS; 0 if there is none */
static int gw_entry(int n, char *host, size_t hl, char *port, size_t pl) {
    const char *p = CONFIG_UNICRIUM_GATEWAYS;
    for (int i = 0; i < n && p; i++) {
        p = strchr(p, ',');
        if (p) p++;
    }
    if (!p || !*p) return 0;
    const char *end = strchr(p, ','), *colon = memchr(p, ':', end ? (size_t)(end - p) : strlen(p));
    if (!colon) return 0;
    size_t h = (size_t)(colon - p), q = (end ? (size_t)(end - colon) : strlen(colon)) - 1;
    if (h >= hl || q >= pl) return 0;
    memcpy(host, p, h), host[h] = 0;
    memcpy(port, colon + 1, q), port[q] = 0;
    return 1;
}

static int gw_connect(int n) {
    struct addrinfo hints = {.ai_family = AF_INET, .ai_socktype = SOCK_STREAM}, *res = NULL;
    char host[48], port[8];
    if (!gw_entry(n, host, sizeof host, port, sizeof port)) return -2;
    snprintf(gw_name, sizeof gw_name, "%s:%s", host, port);
    if (getaddrinfo(host, port, &hints, &res) || !res) return -1;
    int s = socket(res->ai_family, res->ai_socktype, 0);
    if (s < 0) {
        freeaddrinfo(res);
        return -1;
    }
    struct timeval tv = {.tv_sec = 5};
    setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
    /* connect with a 3 s limit: an address that drops packets must not hold us for a minute */
    int fl = fcntl(s, F_GETFL, 0);
    fcntl(s, F_SETFL, fl | O_NONBLOCK);
    int rc = connect(s, res->ai_addr, res->ai_addrlen);
    freeaddrinfo(res);
    if (rc && errno != EINPROGRESS) {
        close(s);
        return -1;
    }
    if (rc) {
        fd_set w;
        FD_ZERO(&w);
        FD_SET(s, &w);
        struct timeval ct = {.tv_sec = 3};
        int err = 0;
        socklen_t el = sizeof err;
        if (select(s + 1, NULL, &w, NULL, &ct) <= 0 || getsockopt(s, SOL_SOCKET, SO_ERROR, &err, &el) || err) {
            close(s);
            return -1;
        }
    }
    fcntl(s, F_SETFL, fl);
    int one = 1;
    setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    tv.tv_sec = 0;
    tv.tv_usec = 50000;
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    return s;
}

void validator_run(void) {
    load_keys();
    reports = xQueueCreate(1, sizeof(report_t));
    job_go = xSemaphoreCreateBinary();
    job_done = xSemaphoreCreateBinary();
    /* A deep stack, in PSRAM (this task never writes flash): any transaction can call the ML-DSA precompiles, and
     * ML-DSA-87 (0x14) alone needs about 200 KB. With 96 KB such a transaction crashed the device. */
    if (xTaskCreatePinnedToCoreWithCaps(exec_task, "exec", EXEC_STACK, NULL, 5, NULL, 1, MALLOC_CAP_SPIRAM) != pdPASS) abort();
    xTaskCreate(report_task, "report", 8192, NULL, 3, NULL);
    uint8_t *rbuf = heap_caps_malloc(RBUF, MALLOC_CAP_SPIRAM);
    if (!rbuf) abort();
    printf("validator mode: gateways %s, anchor %d\n", CONFIG_UNICRIUM_GATEWAYS, CONFIG_UNICRIUM_ANCHOR_HEIGHT);
    int gw = 0;
    for (;;) {
        sock = gw_connect(gw);
        if (sock == -2) { /* past the end of the list: start again after a pause */
            gw = 0;
            led_set(16, 0, 0);
            vTaskDelay(pdMS_TO_TICKS(3000));
            continue;
        }
        if (sock < 0) {
            printf("gateway %s: cannot connect, trying the next\n", gw_name);
            gw++;
            continue;
        }
        printf("gateway %s: connected\n", gw_name);
        gw_old = 0;
        led_set(0, 0, 8);
        /* ask for the anchor; until it is verified nothing else is trusted */
        S.synced = 0;
        /* and nothing of the previous connection's height is used (locks and signing guards stay) */
        S.H = 0, S.me = -1, S.can_vote = 0;
        for (int i = 0; i < n_future; i++) free(future[i]);
        n_future = 0;
        free(pending_commit);
        pending_commit = NULL;
        uint8_t get[8];
        for (int i = 0; i < 8; i++) get[i] = (uint8_t)((uint64_t)CONFIG_UNICRIUM_ANCHOR_HEIGHT >> (56 - 8 * i));
        send_frame(D_GET, get, 8);
        size_t len = 0;
        int64_t last_ping = now_ms();
        int64_t big_start = 0; /* when the first bytes of a big frame arrived (delivery timing) */
        for (;;) {
            int r = recv(sock, rbuf + len, RBUF - len, 0);
            if (r == 0 || (r < 0 && errno != EAGAIN && errno != EWOULDBLOCK)) break;
            if (r > 0) len += (size_t)r;
            size_t off = 0;
            while (len - off >= 4) {
                uint32_t fl = be32(rbuf + off);
                if (fl == 0 || fl > RBUF - 4) {
                    len = 0;
                    goto drop;
                }
                if (len - off < 4 + (size_t)fl) {
                    if (fl > 16384 && !big_start) big_start = now_ms();
                    break;
                }
                if (fl > 16384) {
                    printf("[%lld] %u-byte frame type %u arrived over %lld ms\n", (long long)now_ms(), (unsigned)fl,
                           rbuf[off + 4], big_start ? (long long)(now_ms() - big_start) : 0LL);
                    big_start = 0;
                }
                handle_frame(rbuf[off + 4], rbuf + off + 5, fl - 1);
                off += 4 + fl;
            }
            if (off) memmove(rbuf, rbuf + off, len - off), len -= off;
            if (len == RBUF || gw_old) break;
            tick();
            if (now_ms() - last_ping > 30000) {
                send_frame(D_PING, NULL, 0);
                last_ping = now_ms();
            }
        }
    drop:
        printf("gateway %s: disconnected\n", gw_name);
        gw++;
        close(sock);
        sock = -1;
        led_set(16, 0, 0);
        vTaskDelay(pdMS_TO_TICKS(2000));
    }
}

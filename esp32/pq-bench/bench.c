/* ML-DSA-44/65 speed test on the ESP32-S3, with Wi-Fi connected. Not part of the firmware: build it in a copy of
 * the firmware tree with libpqb.a (this folder) in place of libucs.a and a call to pq_bench() after wifi_start().
 * It reads no key and writes nothing to flash. The digests must equal those of src/bin/host.rs. */
#include <sodium.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "esp_heap_caps.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/idf_additions.h"
#include "freertos/semphr.h"
#include "freertos/task.h"

#define S(k)                                                                                                            \
    size_t pqb##k##_size(void);                                                                                        \
    void pqb##k##_keygen(const uint8_t *, uint8_t *, uint8_t *);                                                       \
    int pqb##k##_sign(const uint8_t *, const uint8_t *, size_t, uint8_t *);                                            \
    int pqb##k##_verify(const uint8_t *, const uint8_t *, size_t, const uint8_t *);                                    \
    int pqb##k##_verify_cold(const uint8_t *, const uint8_t *, size_t, const uint8_t *);
S(44) S(65)

typedef struct {
    const char *name;
    size_t (*size)(void);
    void (*keygen)(const uint8_t *, uint8_t *, uint8_t *);
    int (*sign)(const uint8_t *, const uint8_t *, size_t, uint8_t *);
    int (*verify)(const uint8_t *, const uint8_t *, size_t, const uint8_t *);
    int (*cold)(const uint8_t *, const uint8_t *, size_t, const uint8_t *);
    size_t pk, sig;
} alg_t;
static const alg_t A44 = {"ML-DSA-44", pqb44_size, pqb44_keygen, pqb44_sign, pqb44_verify, pqb44_verify_cold, 1312, 2420};
static const alg_t A65 = {"ML-DSA-65", pqb65_size, pqb65_keygen, pqb65_sign, pqb65_verify, pqb65_verify_cold, 1952, 3309};

typedef struct {
    const alg_t *a;
    int n;
    uint32_t mem_caps;
    size_t stack;
    const char *where;
    SemaphoreHandle_t done;
} job_t;

static int cmp(const void *a, const void *b) {
    int32_t x = *(const int32_t *)a, y = *(const int32_t *)b;
    return x < y ? -1 : x > y;
}
static void line(const char *what, int32_t *t, int n) {
    int64_t sum = 0;
    for (int i = 0; i < n; i++) sum += t[i];
    qsort(t, n, sizeof *t, cmp);
    printf("BENCH   %-14s mean %7.1f  median %7.1f  p99 %7.1f  max %7.1f ms\n", what, sum / 1000.0 / n, t[n / 2] / 1000.0,
           t[n * 99 / 100] / 1000.0, t[n - 1] / 1000.0);
}
static void fold(uint8_t d[32], const uint8_t *s, size_t n) {
    uint64_t h[4];
    memcpy(h, d, 32);
    for (size_t i = 0; i < n; i++) h[i & 3] = (h[i & 3] ^ s[i]) * 0x100000001b3ULL;
    memcpy(d, h, 32);
}

static void run(void *arg) {
    job_t *j = arg;
    const alg_t *a = j->a;
    uint8_t seed[32], pk[1952], d[32] = {0}, msg[100];
    for (int i = 0; i < 32; i++) seed[i] = (uint8_t)(i + 1);
    uint8_t *mem = heap_caps_aligned_alloc(8, a->size(), j->mem_caps);
    uint8_t *sig = heap_caps_malloc(a->sig, MALLOC_CAP_SPIRAM);
    int32_t *t[4];
    for (int i = 0; i < 4; i++) t[i] = heap_caps_malloc(j->n * sizeof(int32_t), MALLOC_CAP_SPIRAM);
    int bad = 0;
    if (!mem || !sig || !t[3]) {
        printf("BENCH %s: no memory\n", a->name);
        goto out;
    }
    int64_t t0 = esp_timer_get_time();
    a->keygen(seed, mem, pk);
    int64_t kg = esp_timer_get_time() - t0;
    fold(d, pk, a->pk);
    for (int i = 0; i < j->n; i++) {
        memset(msg, 0x5a, sizeof msg);
        memcpy(msg, &i, 4);
        int64_t x0 = esp_timer_get_time();
        bad += a->sign(mem, msg, sizeof msg, sig) != 0;
        int64_t x1 = esp_timer_get_time();
        bad += a->verify(mem, msg, sizeof msg, sig) != 0;
        int64_t x2 = esp_timer_get_time();
        bad += a->cold(pk, msg, sizeof msg, sig) != 0;
        int64_t x3 = esp_timer_get_time();
        t[0][i] = (int32_t)(x1 - x0), t[1][i] = (int32_t)(x2 - x1), t[2][i] = (int32_t)(x3 - x2);
        fold(d, sig, a->sig);
        sig[7] ^= 1;
        bad += a->verify(mem, msg, sizeof msg, sig) != 1;
        if (i % 8 == 7) vTaskDelay(1);
    }
    char hex[65];
    sodium_bin2hex(hex, sizeof hex, d, 32);
    printf("BENCH %s, %s: n=%d errors=%d keygen %.1f ms, stack used %u of %u\n", a->name, j->where, j->n, bad, kg / 1000.0,
           (unsigned)(j->stack - uxTaskGetStackHighWaterMark(NULL)), (unsigned)j->stack);
    line("sign", t[0], j->n);
    line("verify", t[1], j->n);
    line("verify+expand", t[2], j->n);
    printf("BENCH   digest %s\n", hex);
out:
    free(mem), free(sig);
    for (int i = 0; i < 4; i++) free(t[i]);
    xSemaphoreGive(j->done);
    vTaskSuspend(NULL);
}

static void go(const alg_t *a, int n, uint32_t mem, size_t stack, uint32_t stack_caps, const char *where) {
    job_t j = {a, n, mem, stack, where, xSemaphoreCreateBinary()};
    TaskHandle_t h = NULL;
    if (xTaskCreatePinnedToCoreWithCaps(run, "bench", stack, &j, 5, &h, 1, stack_caps) != pdPASS) {
        printf("BENCH %s, %s: no room for the stack (largest internal block %u)\n", a->name, where,
               (unsigned)heap_caps_get_largest_free_block(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT));
        return;
    }
    xSemaphoreTake(j.done, portMAX_DELAY);
    vTaskDeleteWithCaps(h);
    vSemaphoreDelete(j.done);
}

static void ed25519(void) {
    uint8_t pk[32], sk[64], seed[32] = {7}, sig[64], msg[100] = {0};
    static int32_t ts[200], tv[200];
    crypto_sign_seed_keypair(pk, sk, seed);
    for (int i = 0; i < 200; i++) {
        msg[0] = (uint8_t)i;
        int64_t a = esp_timer_get_time();
        crypto_sign_detached(sig, NULL, msg, sizeof msg, sk);
        int64_t b = esp_timer_get_time();
        if (crypto_sign_verify_detached(sig, msg, sizeof msg, pk)) printf("BENCH ed25519 error\n");
        ts[i] = (int32_t)(b - a), tv[i] = (int32_t)(esp_timer_get_time() - b);
        if (i % 16 == 15) vTaskDelay(1);
    }
    printf("BENCH Ed25519 (libsodium, today's votes)\n");
    line("sign", ts, 200);
    line("verify", tv, 200);
}

void pq_bench(void) {
    const uint32_t RAM_EXT = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT, RAM_INT = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    printf("BENCH start; internal free %u, largest %u\n", (unsigned)heap_caps_get_free_size(RAM_INT), (unsigned)heap_caps_get_largest_free_block(RAM_INT));
    ed25519();
    go(&A44, 1000, RAM_EXT, 192 * 1024, RAM_EXT, "stack and key in PSRAM");
    go(&A44, 200, RAM_INT, 192 * 1024, RAM_EXT, "stack PSRAM, key internal");
    go(&A65, 300, RAM_EXT, 192 * 1024, RAM_EXT, "stack and key in PSRAM");
    printf("BENCH end\n");
}

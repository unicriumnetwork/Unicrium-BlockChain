/*
 * Unicrium light client on an ESP32-S3.
 *
 * Follows the chain over Wi-Fi from a built-in trusted block and checks every new block (Ed25519
 * precommits of more than 2/3 of the voting power, Tendermint 1/3 rule across validator-set changes)
 * and one account balance (Merkle-Patricia proof against the verified state root). Altered blocks, votes
 * or proofs are caught, but the validator sets come from the server and are not proven yet: the device
 * trusts its server for them.
 *
 * Wi-Fi credentials live in the device's NVS (namespace "unicrium", keys "ssid" and "pass"), never in
 * this firmware. Each verified block is reported (HTTPS, signed with the device's own Ed25519 key, made
 * on first boot and kept in NVS) to the status page, which compares the hash with the chain. RGB LED: blue = connecting, green flash = block verified, red = rejected or error.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "cJSON.h"
#include "esp_crt_bundle.h"
#include "esp_event.h"
#include "esp_heap_caps.h"
#include "esp_http_client.h"
#include "esp_netif.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/event_groups.h"
#include "freertos/task.h"
#include "led_strip.h"
#include "nvs_flash.h"
#include "sodium.h"
#include "unicrium_light.h"
#include "validator.h"
#include "ucrust.h"

#define MAX_PROOF 24
#define RESP_MAX (256 * 1024)

/* ------------------------------------------------------------------ LED */

static led_strip_handle_t led;

void led_set(uint8_t r, uint8_t g, uint8_t b) {
    if (!led) return;
    led_strip_set_pixel(led, 0, r, g, b);
    led_strip_refresh(led);
}

static void led_init(void) {
    if (CONFIG_UNICRIUM_LED_GPIO < 0) return;
    led_strip_config_t sc = {
        .strip_gpio_num = CONFIG_UNICRIUM_LED_GPIO,
        .max_leds = 1,
        .led_pixel_format = LED_PIXEL_FORMAT_GRB,
        .led_model = LED_MODEL_WS2812,
    };
    led_strip_rmt_config_t rc = {.clk_src = RMT_CLK_SRC_DEFAULT, .resolution_hz = 10 * 1000 * 1000};
    if (led_strip_new_rmt_device(&sc, &rc, &led) != ESP_OK) led = NULL;
    led_set(0, 0, 0);
}

/* ------------------------------------------------------------------ Wi-Fi */

static EventGroupHandle_t wifi_events;
#define WIFI_UP BIT0

static void on_wifi(void *arg, esp_event_base_t base, int32_t id, void *data) {
    if (base == WIFI_EVENT && id == WIFI_EVENT_STA_START) {
        esp_wifi_connect();
    } else if (base == WIFI_EVENT && id == WIFI_EVENT_STA_DISCONNECTED) {
        xEventGroupClearBits(wifi_events, WIFI_UP);
        printf("Wi-Fi disconnected, retrying\n");
        led_set(0, 0, 16);
        vTaskDelay(pdMS_TO_TICKS(2000));
        esp_wifi_connect();
    } else if (base == IP_EVENT && id == IP_EVENT_STA_GOT_IP) {
        ip_event_got_ip_t *e = data;
        printf("Wi-Fi up, IP " IPSTR "\n", IP2STR(&e->ip_info.ip));
        xEventGroupSetBits(wifi_events, WIFI_UP);
    }
}

static int wifi_start(void) {
    nvs_handle_t h;
    wifi_config_t wc = {0};
    size_t n = sizeof wc.sta.ssid;
    if (nvs_open("unicrium", NVS_READONLY, &h) != ESP_OK || nvs_get_str(h, "ssid", (char *)wc.sta.ssid, &n) != ESP_OK) {
        printf("no Wi-Fi credentials in NVS (namespace \"unicrium\", keys \"ssid\", \"pass\")\n");
        return -1;
    }
    n = sizeof wc.sta.password;
    if (nvs_get_str(h, "pass", (char *)wc.sta.password, &n) != ESP_OK) wc.sta.password[0] = 0;
    nvs_close(h);
    wc.sta.threshold.authmode = wc.sta.password[0] ? WIFI_AUTH_WPA2_PSK : WIFI_AUTH_OPEN;
    wc.sta.pmf_cfg.capable = true;

    wifi_events = xEventGroupCreate();
    ESP_ERROR_CHECK(esp_netif_init());
    ESP_ERROR_CHECK(esp_event_loop_create_default());
    esp_netif_create_default_wifi_sta();
    wifi_init_config_t cfg = WIFI_INIT_CONFIG_DEFAULT();
    ESP_ERROR_CHECK(esp_wifi_init(&cfg));
    ESP_ERROR_CHECK(esp_event_handler_register(WIFI_EVENT, ESP_EVENT_ANY_ID, on_wifi, NULL));
    ESP_ERROR_CHECK(esp_event_handler_register(IP_EVENT, IP_EVENT_STA_GOT_IP, on_wifi, NULL));
    ESP_ERROR_CHECK(esp_wifi_set_mode(WIFI_MODE_STA));
    ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_STA, &wc));
    ESP_ERROR_CHECK(esp_wifi_start());
    /* no modem sleep: a sleeping radio delays incoming frames by beacon intervals (USB-powered anyway) */
    esp_wifi_set_ps(WIFI_PS_NONE);
    printf("Wi-Fi: joining \"%s\"\n", (char *)wc.sta.ssid);
    xEventGroupWaitBits(wifi_events, WIFI_UP, false, true, portMAX_DELAY);
    return 0;
}

/* ------------------------------------------------------------------ JSON-RPC over HTTP */

static char *resp; /* PSRAM */

/* POST a JSON-RPC call; returns the parsed "result" (caller frees the root via *root), or NULL. */
static cJSON *rpc(const char *method, const char *params, cJSON **root) {
    char body[256];
    int blen = snprintf(body, sizeof body, "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"%s\",\"params\":%s}", method, params);
    esp_http_client_config_t cfg = {.url = CONFIG_UNICRIUM_RPC_URL, .method = HTTP_METHOD_POST, .timeout_ms = 15000};
    esp_http_client_handle_t c = esp_http_client_init(&cfg);
    esp_http_client_set_header(c, "Content-Type", "application/json");
    int total = 0;
    *root = NULL;
    if (esp_http_client_open(c, blen) != ESP_OK || esp_http_client_write(c, body, blen) != blen) {
        printf("%s: cannot reach the RPC server\n", method);
        goto done;
    }
    esp_http_client_fetch_headers(c);
    for (;;) {
        int r = esp_http_client_read(c, resp + total, RESP_MAX - 1 - total);
        if (r <= 0) break;
        total += r;
        if (total >= RESP_MAX - 1) break;
    }
    resp[total] = 0;
    *root = cJSON_ParseWithLength(resp, total);
done:
    esp_http_client_cleanup(c);
    if (!*root) {
        if (total) printf("%s: bad JSON (%d bytes)\n", method, total);
        return NULL;
    }
    cJSON *err = cJSON_GetObjectItem(*root, "error");
    if (err) {
        char *s = cJSON_PrintUnformatted(err);
        printf("%s: rpc error %s\n", method, s);
        free(s);
        return NULL;
    }
    return cJSON_GetObjectItem(*root, "result");
}

/* ------------------------------------------------------------------ helpers */

int unhex(const char *s, uint8_t *out, size_t max) {
    if (!s) return -1;
    if (s[0] == '0' && (s[1] == 'x' || s[1] == 'X')) s += 2;
    size_t n = strlen(s);
    if (n % 2 || n / 2 > max) return -1;
    for (size_t i = 0; i < n / 2; i++) {
        unsigned v;
        if (sscanf(s + 2 * i, "%2x", &v) != 1) return -1;
        out[i] = (uint8_t)v;
    }
    return (int)(n / 2);
}

/* 32-byte big-endian wei -> "1234.567890" UNM (6 decimals) */
static void fmt_unm(const uint8_t be[32], char *out, size_t outlen) {
    uint8_t n[32];
    char dig[80];
    int nd = 0;
    memcpy(n, be, 32);
    for (;;) {
        int zero = 1;
        unsigned rem = 0;
        for (int i = 0; i < 32; i++) {
            unsigned cur = (rem << 8) | n[i];
            n[i] = (uint8_t)(cur / 10);
            rem = cur % 10;
            zero &= n[i] == 0;
        }
        dig[nd++] = (char)('0' + rem);
        if (zero) break;
    }
    while (nd < 19) dig[nd++] = '0'; /* at least "0." + 18 decimals */
    char s[90];
    int k = 0;
    for (int i = nd - 1; i >= 18; i--) s[k++] = dig[i];
    s[k++] = '.';
    for (int i = 17; i >= 12; i--) s[k++] = dig[i];
    s[k] = 0;
    snprintf(out, outlen, "%s", s);
}

/* ------------------------------------------------------------------ device key and status reports */

static uint8_t dev_sk[crypto_sign_SECRETKEYBYTES]; /* libsodium layout: seed || public key */
static unsigned n_verified, n_rejected;

void tohex(const uint8_t *b, size_t n, char *out) {
    for (size_t i = 0; i < n; i++) sprintf(out + 2 * i, "%02x", b[i]);
}

/* the device's own key: made once (after Wi-Fi is up, so the hardware RNG is fully seeded) */
static void device_key(void) {
    nvs_handle_t h;
    size_t n = sizeof dev_sk;
    char hex[65];
    if (nvs_open("unicrium", NVS_READWRITE, &h) != ESP_OK) return;
    if (nvs_get_blob(h, "devkey", dev_sk, &n) != ESP_OK || n != sizeof dev_sk) {
        uint8_t pk[32];
        crypto_sign_keypair(pk, dev_sk);
        nvs_set_blob(h, "devkey", dev_sk, sizeof dev_sk);
        nvs_commit(h);
        printf("new device key made\n");
    }
    nvs_close(h);
    tohex(dev_sk + 32, 32, hex);
    printf("device key %s\n", hex);
}

void report_post(const char *body, int len) {
    if (!CONFIG_UNICRIUM_REPORT_URL[0]) return;
    char sighex[129], pkhex[65];
    uint8_t sig[64];
    crypto_sign_detached(sig, NULL, (const uint8_t *)body, len, dev_sk);
    tohex(sig, 64, sighex);
    tohex(dev_sk + 32, 32, pkhex);
    esp_http_client_config_t cfg = {.url = CONFIG_UNICRIUM_REPORT_URL,
                                    .method = HTTP_METHOD_POST,
                                    .timeout_ms = 10000,
                                    .crt_bundle_attach = esp_crt_bundle_attach};
    esp_http_client_handle_t c = esp_http_client_init(&cfg);
    esp_http_client_set_header(c, "Content-Type", "application/json");
    esp_http_client_set_header(c, "X-Device-Key", pkhex);
    esp_http_client_set_header(c, "X-Signature", sighex);
    esp_http_client_set_post_field(c, body, len);
    esp_err_t e = esp_http_client_perform(c);
    int st = esp_http_client_get_status_code(c);
    if (e != ESP_OK || st != 200) printf("status report: %s, HTTP %d\n", esp_err_to_name(e), st);
    esp_http_client_cleanup(c);
}

static void report(uint64_t n, const uint8_t hash[32], const ul_verified *vr, const char *bal, int ms) {
    if (!CONFIG_UNICRIUM_REPORT_URL[0]) return;
    char body[600], hx[65];
    wifi_ap_record_t ap = {0};
    esp_wifi_sta_get_ap_info(&ap);
    tohex(hash, 32, hx);
    int len = snprintf(body, sizeof body,
                       "{\"v\":1,\"fw\":\"c-0.2\",\"block\":%llu,\"hash\":\"0x%s\",\"signed\":%llu,\"total\":%llu,"
                       "\"signers\":%u,\"address\":\"%s\",\"balance\":\"%s\",\"ms\":%d,\"uptime\":%lld,\"rssi\":%d,"
                       "\"heap\":%u,\"psram\":%u,\"anchor\":%d,\"verified\":%u,\"rejected\":%u}",
                       (unsigned long long)n, hx, (unsigned long long)vr->signed_power, (unsigned long long)vr->total_power,
                       (unsigned)vr->signers, CONFIG_UNICRIUM_WATCH_ADDRESS, bal, ms,
                       (long long)(esp_timer_get_time() / 1000000), ap.rssi,
                       (unsigned)(heap_caps_get_free_size(MALLOC_CAP_INTERNAL) / 1024),
                       (unsigned)(heap_caps_get_free_size(MALLOC_CAP_SPIRAM) / 1024), CONFIG_UNICRIUM_ANCHOR_HEIGHT,
                       n_verified, n_rejected);
    report_post(body, len);
}

/* ------------------------------------------------------------------ light blocks */

typedef struct {
    ul_header header;
    ul_cert cert;
    ul_validator set[UL_MAX_VALIDATORS];
    size_t n_set;
} light_block;

static light_block blk;
static ul_validator trusted[UL_MAX_VALIDATORS];
static size_t n_trusted;
static uint8_t *scratch; /* PSRAM, for hex-decoded RLP / certificates / proof nodes */

static int get_light_block(uint64_t n, light_block *b) {
    char params[40];
    snprintf(params, sizeof params, "[\"0x%llx\"]", (unsigned long long)n);
    cJSON *root, *r = rpc("unicrium_getLightBlock", params, &root);
    int ok = -1, len, e;
    if (!r || cJSON_IsNull(r)) goto out;
    len = unhex(cJSON_GetStringValue(cJSON_GetObjectItem(r, "headerRlp")), scratch, 64 * 1024);
    if (len < 0 || (e = ul_decode_header(scratch, len, &b->header))) {
        printf("light block %llu: bad header\n", (unsigned long long)n);
        goto out;
    }
    len = unhex(cJSON_GetStringValue(cJSON_GetObjectItem(r, "certificate")), scratch, 64 * 1024);
    if (len < 0 || (e = ul_decode_certificate(scratch, len, &b->cert))) {
        printf("light block %llu: bad certificate\n", (unsigned long long)n);
        goto out;
    }
    cJSON *vals = cJSON_GetObjectItem(r, "validators"), *v;
    b->n_set = 0;
    cJSON_ArrayForEach(v, vals) {
        if (b->n_set == UL_MAX_VALIDATORS) goto out;
        ul_validator *x = &b->set[b->n_set++];
        if (unhex(cJSON_GetStringValue(cJSON_GetObjectItem(v, "pubkey")), x->pubkey, 32) != 32) goto out;
        x->power = (uint64_t)cJSON_GetNumberValue(cJSON_GetObjectItem(v, "power"));
    }
    ok = 0;
out:
    cJSON_Delete(root);
    return ok;
}

/* ------------------------------------------------------------------ main */

void app_main(void) {
    printf("\nUnicrium light client on ESP32-S3 (C, ESP-IDF)\n");
    printf("RPC %s (untrusted), anchor block %d, watching %s\n", CONFIG_UNICRIUM_RPC_URL, CONFIG_UNICRIUM_ANCHOR_HEIGHT,
           CONFIG_UNICRIUM_WATCH_ADDRESS);
    led_init();
    led_set(0, 0, 16);
    if (sodium_init() < 0) abort();
    esp_err_t e = nvs_flash_init();
    if (e != ESP_OK) printf("nvs: %s\n", esp_err_to_name(e));
    resp = heap_caps_malloc(RESP_MAX, MALLOC_CAP_SPIRAM);
    scratch = heap_caps_malloc(128 * 1024, MALLOC_CAP_SPIRAM);
    if (!resp || !scratch) {
        printf("PSRAM allocation failed\n");
        abort();
    }
    printf("PSRAM free: %u KB\n", (unsigned)(heap_caps_get_free_size(MALLOC_CAP_SPIRAM) / 1024));
    if (wifi_start()) {
        led_set(16, 0, 0);
        return;
    }
    device_key();
#if CONFIG_UNICRIUM_VALIDATOR
    validator_run();
#endif

    uint8_t anchor_hash[32], address[20];
    unhex(CONFIG_UNICRIUM_ANCHOR_HASH, anchor_hash, 32);
    unhex(CONFIG_UNICRIUM_WATCH_ADDRESS, address, 20);
    uint64_t height = CONFIG_UNICRIUM_ANCHOR_HEIGHT;
    ul_verified vr;

    /* 1. the built-in anchor: the server must give exactly that block, with a valid certificate */
    for (;;) {
        if (get_light_block(height, &blk) == 0) {
            if (memcmp(blk.header.hash, anchor_hash, 32)) {
                printf("REJECTED: the server's block %llu is not the trusted one\n", (unsigned long long)height);
            } else if ((e = ul_verify_block(&blk.header, &blk.cert, blk.set, blk.n_set, &vr))) {
                printf("anchor certificate REJECTED: %s\n", ul_strerror(e));
            } else {
                printf("anchor %llu verified: %llu/%llu power, %u signatures\n", (unsigned long long)height,
                       (unsigned long long)vr.signed_power, (unsigned long long)vr.total_power, (unsigned)vr.signers);
                memcpy(trusted, blk.set, sizeof trusted);
                n_trusted = blk.n_set;
                break;
            }
        }
        led_set(16, 0, 0);
        vTaskDelay(pdMS_TO_TICKS(10000));
    }

    /* 2. follow the head: the proof first (it names its block), then that block's light data */
    static const uint8_t *nodes[MAX_PROOF];
    static size_t lens[MAX_PROOF];
    char params[120];
    snprintf(params, sizeof params, "[\"%s\",[],\"latest\"]", CONFIG_UNICRIUM_WATCH_ADDRESS);
    for (;;) {
        int64_t t0 = esp_timer_get_time();
        cJSON *root, *p = rpc("eth_getProof", params, &root);
        if (p) {
            uint64_t n = strtoull(cJSON_GetStringValue(cJSON_GetObjectItem(p, "blockNumber")) ?: "0", NULL, 16);
            size_t np = 0, used = 0;
            int bad = 0;
            cJSON *x;
            cJSON_ArrayForEach(x, cJSON_GetObjectItem(p, "accountProof")) {
                int l = np < MAX_PROOF ? unhex(cJSON_GetStringValue(x), scratch + used, 128 * 1024 - used) : -1;
                if (l < 0) {
                    bad = 1;
                    break;
                }
                nodes[np] = scratch + used;
                lens[np++] = (size_t)l;
                used += (size_t)l;
            }
            /* the proof nodes stay in scratch[0..used); the light block decodes after them */
            uint8_t *keep = scratch;
            scratch += used;
            if (bad) {
                printf("eth_getProof: bad proof encoding\n");
            } else if (n > height && get_light_block(n, &blk) == 0) {
                if ((e = ul_verify_skip(&blk.header, &blk.cert, blk.set, blk.n_set, trusted, n_trusted, &vr))) {
                    printf("block %llu REJECTED: %s\n", (unsigned long long)n, ul_strerror(e));
                    n_rejected++;
                    led_set(16, 0, 0);
                } else {
                    ul_account acct;
                    int r = ul_verify_account(blk.header.state_root, address, nodes, lens, np, &acct);
                    if (r < 0) {
                        printf("block %llu: account proof REJECTED: %s\n", (unsigned long long)n, ul_strerror(r));
                        n_rejected++;
                        led_set(16, 0, 0);
                    } else {
                        char bal[90];
                        int ms = (int)((esp_timer_get_time() - t0) / 1000);
                        if (r == 0) memset(acct.balance, 0, 32);
                        fmt_unm(acct.balance, bal, sizeof bal);
                        n_verified++;
                        printf("block %llu VERIFIED: %llu/%llu power, %u signatures | balance %s UNM (proof OK) | %lld ms\n",
                               (unsigned long long)n, (unsigned long long)vr.signed_power,
                               (unsigned long long)vr.total_power, (unsigned)vr.signers, bal, (long long)ms);
                        memcpy(trusted, blk.set, sizeof trusted);
                        n_trusted = blk.n_set;
                        height = n;
                        led_set(0, 24, 0);
                        report(n, blk.header.hash, &vr, bal, ms);
                        led_set(0, 2, 0);
                    }
                }
            }
            scratch = keep;
        } else {
            led_set(16, 0, 0);
        }
        cJSON_Delete(root);
        vTaskDelay(pdMS_TO_TICKS(CONFIG_UNICRIUM_POLL_SECONDS * 1000));
    }
}

#pragma once
#include <stddef.h>
#include <stdint.h>

/* from main.c */
void led_set(uint8_t r, uint8_t g, uint8_t b);
void tohex(const uint8_t *b, size_t n, char *out);
int unhex(const char *s, uint8_t *out, size_t max);
void report_post(const char *body, int len); /* signed with the device key, HTTPS to the status page */

/* validator mode: never returns */
void validator_run(void);

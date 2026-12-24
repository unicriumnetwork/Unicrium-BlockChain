# ML-DSA speed on the ESP32-S3

Measured on 24 December 2026 on an ESP32-S3-N16R8 (240 MHz, octal PSRAM at 80 MHz) with Wi-Fi connected, 100-byte
messages, fips204 0.5.0 (opt-level 2), stack and keys in PSRAM. Times in milliseconds.

| | n | sign median | sign p99 | sign max | verify | verify + expand key | key generation | peak stack |
|---|---|---|---|---|---|---|---|---|
| Ed25519 (libsodium) | 200 | 7.3 | 8.4 | 8.7 | 21.8 | | | |
| ML-DSA-44 | 1000 | 44.5 | 207.5 | 289.2 | 16.1 | 18.8 | 26.1 | 113,568 bytes |
| ML-DSA-65 | 300 | 83.9 | 394.2 | 600.6 | 28.3 | 32.7 | 44.4 | 175,664 bytes |

No errors, and the signatures are byte for byte the same as on a PC (`cargo run --release --features host --bin host -- 1000 300`
prints the same digests). The stack must be at least 160 KB for ML-DSA-44; it overflows with 96 KB.
`bench.c` explains how to run it.

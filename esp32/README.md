# Unicrium light client for ESP32-S3

Firmware that follows the Unicrium chain over Wi-Fi and checks every block and one account balance
itself:

- the block hash is keccak256 of the header RLP;
- the commit certificate must carry Ed25519 precommits for that hash from validators holding more than
  2/3 of the voting power, and (Tendermint skipping rule) more than 1/3 of the last trusted set;
- the balance comes with a Merkle-Patricia proof (`eth_getProof`) against the verified state root.

**Limit:** the validator sets come from the server and are not yet proven against the chain (not even the first one, for
the built-in anchor block). A hostile server could therefore invent a validator set and with it blocks and balances;
use a server you trust. A server that only alters blocks, votes or proofs is caught. The
verification code (`components/unicrium_light`) is a line-by-line port of `crates/light` (Rust) and
needs no heap; Ed25519 comes from libsodium.

Tested on an ESP32-S3-N16R8 (16 MB flash, 8 MB octal PSRAM): about 0.4 s per block including Wi-Fi.
The RPC must serve `unicrium_getLightBlock` and `eth_getProof`.

## Build and flash (ESP-IDF v5.5)

First build the Rust library (see "Re-executing blocks" below) and copy `libucs.a` into `components/ucrust/`.

    . $IDF_PATH/export.sh
    idf.py set-target esp32s3
    idf.py menuconfig          # "Unicrium light client": RPC URL, anchor block, address, LED pin
    idf.py -p /dev/ttyACM0 flash monitor

## Wi-Fi credentials

They are not in the firmware. Write them to the device's NVS partition once:

    printf 'key,type,encoding,value\nunicrium,namespace,,\nssid,data,string,MyWifi\npass,data,string,secret\n' > creds.csv
    python $IDF_PATH/components/nvs_flash/nvs_partition_generator/nvs_partition_gen.py generate creds.csv nvs.bin 0x6000
    python -m esptool --chip esp32s3 -p /dev/ttyACM0 write_flash 0x9000 nvs.bin
    rm creds.csv nvs.bin

## Host test

Checks the C code against live blocks and proofs, plus forged signatures, fake validator sets and
tampered proofs:

    python3 test/fetch_vectors.py http://<rpc> <anchor height> <address> > test/vectors.txt
    cc -O2 -Icomponents/unicrium_light/include test/host_test.c components/unicrium_light/unicrium_light.c -lsodium -o test/host_test
    test/host_test test/vectors.txt

LED (WS2812 on GPIO 48 by default): blue = connecting, green flash = block verified, red = rejected.

## Status page

Each verified block is POSTed (HTTPS) to `CONFIG_UNICRIUM_REPORT_URL`, signed with the device's own
Ed25519 key (made on first boot, kept in NVS, printed on the serial log as `device key …`).
`status-server/server.cjs` accepts reports only from keys listed in
`/var/lib/unicrium-esp32/devices.json` (`{"<pubkey hex>": "name"}`), compares each block hash with
its own node and serves `/status` for the page at https://unicrium.network/explorer/esp32.html.

## Validator mode

With `CONFIG_UNICRIUM_VALIDATOR` the device votes in consensus with its own Ed25519 consensus key
(made on first boot, kept in NVS, printed as `consensus key 0x…`; register it with a 1,000 UNM stake).
It keeps no chain data. It connects to a node running the light validator gateway
(`[bft] gateway_addr = "0.0.0.0:27300"`, crates/consensus-bft/src/gateway.rs), which streams commits,
rounds, proposal headers and votes, and relays the device's signed votes unchanged.

On the device (`main/validator.c`): anchor-based commit verification, proposal header checks
(hash, height, parent), lazy vote signature checks, Tendermint prevote/precommit/lock rules, a
height/round/step signing guard and a height mark in flash (no second signature at a height after a
reboot), and re-execution of every proposed block before voting (next section). In its own rounds it
executes a block built by the gateway and signs both the block parts and the `Proposal` message; the first such block on
the public test network is 1,227,722 (24 December 2026). The link to the gateway is plain TCP
and the device trusts the gateway for the validator sets, so use your own gateway or one you trust.

## Re-executing blocks (crates/stateless)

Every proposal comes with the block (JSON) and a witness: the parent's account/storage trie nodes on
the paths the block touches, the bytecode it runs, all staking records and the previous validator
snapshot. The device runs `crates/stateless` (the node's transaction, executor, emission, staking and
liveness rules ported to no_std, with revm 14) and accepts the block only if gas used, receipts root,
logs bloom, staking root and state root all match the header, and the block's last-commit
certificate checks out against the parent's validator set. The gateway builds the witness by running
the same code against its own state, so every block is also a live comparison between the ported
rules and the node.

Build the static library (`rust-ucs`, xtensa Rust toolchain from espup) and copy it into the
component: `cargo +esp build --release && cp target/xtensa-esp32s3-none-elf/release/libucs.a ../components/ucrust/`.
`vendor/radium` is radium 0.7 told that the ESP32-S3 has no 64-bit atomics.

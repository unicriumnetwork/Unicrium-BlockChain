#!/usr/bin/env bash
# Starts this node from the latest state snapshot: seconds instead of replaying the whole chain.
# Checks: sha256 of the download and of the unpacked file, the block hash agreed by the snapshot server
# and the public RPC; the node then checks the state root, the genesis and the >2/3 validator signatures.
set -euo pipefail
cd "$(dirname "$0")"
CONFIG=${1:-config.toml}
[ -f "$CONFIG" ] || cp config.example.toml "$CONFIG"
J=$(curl -fsS https://unicrium.network/snapshots/latest.json)
field() { printf '%s' "$J" | grep -o "\"$1\": *\"[^\"]*\"" | cut -d'"' -f4; }
H=$(printf '%s' "$J" | grep -o '"height": *[0-9]*' | grep -o '[0-9]*$')
F=$(field download); HASH=$(field block_hash)
case "$F" in *[!A-Za-z0-9._-]*|"") echo "bad snapshot name"; exit 1;; esac
echo "snapshot of block $H"
curl -fsS -o snap.gz "https://unicrium.network/snapshots/$F"
echo "$(field download_sha256)  snap.gz" | sha256sum -c -
gunzip -f snap.gz
echo "$(field snap_sha256)  snap" | sha256sum -c -
RPC=$(curl -fsS -X POST -H 'content-type: application/json' \
  --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getBlockByNumber\",\"params\":[\"$(printf 0x%x "$H")\",false]}" \
  https://rpc.unicrium.network | grep -o '"hash":"0x[0-9a-f]*"' | head -1 | cut -d'"' -f4)
[ "$RPC" = "$HASH" ] || { echo "the snapshot server and the RPC disagree about block $H"; exit 1; }
ulimit -n 65536 2>/dev/null || true
./unicrium state-sync --config "$CONFIG" --file snap --trusted-hash "$HASH"
rm -f snap
echo "Done. Start the node with:  ./unicrium run --config $CONFIG"

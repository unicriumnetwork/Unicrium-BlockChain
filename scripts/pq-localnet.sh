#!/usr/bin/env bash
# Rehearsal of hard fork PQ-1 (ML-DSA-65 precompile) on a 4-validator localnet:
#   1. all four start on the OLD binary (no precompile) and finalize blocks
#   2. rolling upgrade: one node at a time is stopped and restarted on the NEW binary;
#      the other three keep finalizing, the upgraded node catches up to the same chain
#   3. the chain passes the fork height with identical hashes on all four
#   4. the precompile and PQWallet work with real ML-DSA-65 signatures (only with E2E set; that test is not in this repository)
#   5. all four still agree after the post-quantum transactions
#
# Usage: OLD=path NEW=path [FORK=90] [E2E="node .../pq-wallet-e2e.mjs"] scripts/pq-localnet.sh
# NEW must be built with UNICRIUM_PQ_FORK_HEIGHT_DEVNET=$FORK (the log line "activates at block" is checked).
set -euo pipefail

OLD=${OLD:?old binary}; NEW=${NEW:?new binary}; FORK=${FORK:-90}
WORK=${WORK:-$(mktemp -d /tmp/unicrium-pq-localnet.XXXXXX)}
N=4; RPC0=18540; P2P0=31300; BFT0=28100; MAX_IDLE=${MAX_IDLE:-1}
pids=()
cleanup() { for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

rpc() { curl -s -X POST -H 'content-type: application/json' --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":$3}" "127.0.0.1:$1"; }
head_of() { rpc "$((RPC0 + $1))" eth_blockNumber '[]' | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16))' 2>/dev/null || echo -1; }
hash_at() { rpc "$((RPC0 + $1))" eth_getBlockByNumber "[\"$(printf '0x%x' "$2")\",false]" | python3 -c 'import sys,json; r=json.load(sys.stdin)["result"]; print(r["hash"] if r else "none")' 2>/dev/null; }
wait_height() { local t=0; while [ "$(head_of "$1")" -lt "$2" ]; do sleep 1; t=$((t + 1)); [ "$t" -lt "$3" ] || { echo "FAIL: node$1 did not reach $2 (at $(head_of "$1"))"; exit 1; }; done; }
same_hash() { local h=$1 ref; ref=$(hash_at 0 "$h"); for i in 1 2 3; do [ "$(hash_at "$i" "$h")" = "$ref" ] || { echo "FAIL: node$i differs at $h"; exit 1; }; done; echo "$ref"; }

echo "work dir: $WORK  fork at $FORK"
for i in $(seq 0 $((N - 1))); do
  d=$WORK/node$i; mkdir -p "$d"; peers=""
  for j in $(seq 0 $((N - 1))); do [ "$j" = "$i" ] || peers="$peers\"/ip4/127.0.0.1/tcp/$((BFT0 + j))\","; done
  cat > "$d/config.toml" <<EOF
data_dir = "$d/data"
rpc_addr = "127.0.0.1:$((RPC0 + i))"
p2p_addr = "/ip4/127.0.0.1/tcp/$((P2P0 + i))"
bootnodes = [$([ "$i" = 0 ] || echo "\"/ip4/127.0.0.1/tcp/$P2P0\"")]
validator = true
genesis = "$WORK/genesis.json"
consensus = "bft"

[bft]
listen_addr = "/ip4/127.0.0.1/tcp/$((BFT0 + i))"
persistent_peers = [${peers%,}]
max_idle_secs = $MAX_IDLE
moniker = "node$i"
EOF
  "$OLD" consensus-key --config "$d/config.toml" > "$d/consensus.json"
done
python3 - "$WORK" "$N" <<'EOF'
import json, sys, time
work, n = sys.argv[1], int(sys.argv[2]); W = 10**18; stakes, alloc = {}, {}
for i in range(n):
    pk = json.load(open(f"{work}/node{i}/consensus.json"))["pubkey"][2:]
    staker = "0x" + f"{i+1:02x}" * 20
    alloc[staker] = hex(10 * W)
    stakes[staker] = {"staked": hex(1000 * W), "jailed": False, "unbonding_amount": "0x0", "unbonding_at": 0,
                      "missed_blocks": 0, "consensus_pubkey": list(bytes.fromhex(pk))}
alloc["0x19E7E376E7C213B7E7e7e46cc70A5dD086DAff2A"] = hex(100 * W)   # test key 0x11..11
json.dump({"chain_id": 592013, "timestamp": int(time.time()) - 5, "extra_data": "0x", "alloc": alloc, "validators": [],
           "stakes": stakes, "bft": {"activation_height": 1, "validators": []}}, open(f"{work}/genesis.json", "w"), indent=1)
EOF
start_node() { RUST_LOG=${RUST_LOG:-info} "$2" run --config "$WORK/node$1/config.toml" >> "$WORK/node$1/log" 2>&1 & pids[$1]=$!; }

# 1. old binary everywhere
for i in 0 1 2 3; do start_node "$i" "$OLD"; done
for i in 0 1 2 3; do wait_height "$i" 5 120; done
echo "OK 1: four nodes on the old binary, height 5 hash $(same_hash 5)"
# a call to 0x…0d01 before the fork returns nothing on the old binary
pre=$(rpc "$RPC0" eth_call '[{"to":"0x0000000000000000000000000000000000000d01","data":"0x00"},"latest"]')
echo "     before the fork, eth_call 0x0d01 -> $pre"

# 2. rolling upgrade, one node at a time
for i in 0 1 2 3; do
  kill "${pids[$i]}"; wait "${pids[$i]}" 2>/dev/null || true
  o=$(( (i + 1) % 4 )); before=$(head_of "$o")
  wait_height "$o" $((before + 3)) 120          # three nodes keep going
  start_node "$i" "$NEW"
  target=$(head_of "$o"); wait_height "$i" "$target" 180
  [ "$(hash_at "$i" "$target")" = "$(hash_at "$o" "$target")" ] || { echo "FAIL: node$i diverged after upgrade"; exit 1; }
  grep -q "activates at block $FORK" "$WORK/node$i/log" || { echo "FAIL: node$i is not scheduled for block $FORK"; exit 1; }
  echo "OK 2.$i: node$i upgraded, caught up to $target (chain kept going from $before while it was down)"
done
[ "$(head_of 0)" -lt "$FORK" ] || { echo "FAIL: the fork height was reached before every node was upgraded; raise FORK"; exit 1; }

# 3. pass the fork
for i in 0 1 2 3; do wait_height "$i" $((FORK + 3)) 600; done
echo "OK 3: passed the fork, height $((FORK + 3)) hash $(same_hash $((FORK + 3)))"

# 4. precompile + PQWallet with real ML-DSA-65 signatures
if [ -n "${E2E:-}" ]; then
  RPC=http://127.0.0.1:$((RPC0 + 2)) KEY=0x1111111111111111111111111111111111111111111111111111111111111111 $E2E
  echo "OK 4: post-quantum wallet end to end"
fi

# 5. everyone agrees after the PQ transactions
h=$(head_of 0); for i in 1 2 3; do wait_height "$i" "$h" 120; done
echo "OK 5: all four agree at height $h after the PQ transactions, hash $(same_hash "$h")"
echo "PASS (logs in $WORK)"

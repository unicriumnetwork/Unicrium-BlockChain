#!/usr/bin/env bash
# A validator without a node (scripts/gateway-device.cjs, as the ESP32) on a localnet: 4 validators, one
# non-validator node with the light validator gateway, and the device as 5th validator with the same stake.
#   1. blocks proposed by the device are committed, with the same hash on every node
#   2. the gateway node itself keeps up with those heights (it must not wait for block sync)
#   3. firmware without the Proposal signature is refused with a clear message, and the chain goes on
# Needs curl, python3, node, ethers (ETHERS=path). Usage: scripts/gateway-localnet.sh [unicrium-binary]
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${1:-${CARGO_TARGET_DIR:-target}/release/unicrium}; WORK=$(mktemp -d /tmp/unicrium-gateway-localnet.XXXXXX)
RPC0=19540; P2P0=32300; BFT0=29100; GW=29200; N=5; DEV=scripts/gateway-device.cjs
pids=(); trap 'for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done' EXIT
q() { curl -s -m 5 -X POST -H 'content-type: application/json' --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":$3}" "127.0.0.1:$((RPC0 + $1))"; }
head_of() { q "$1" eth_blockNumber '[]' | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16))' 2>/dev/null || echo -1; }
field() { q "$1" eth_getBlockByNumber "[\"$(printf '0x%x' "$2")\",false]" | python3 -c "import sys,json; print(json.load(sys.stdin)['result']['$3'])"; }
for i in $(seq 0 $((N - 1))); do   # node 4 = the gateway node, not a validator
  d=$WORK/node$i; mkdir -p "$d"; peers=""
  for j in $(seq 0 $((N - 1))); do [ "$j" = "$i" ] || peers="$peers\"/ip4/127.0.0.1/tcp/$((BFT0 + j))\","; done
  cat > "$d/config.toml" <<EOF
data_dir = "$d/data"
rpc_addr = "127.0.0.1:$((RPC0 + i))"
p2p_addr = "/ip4/127.0.0.1/tcp/$((P2P0 + i))"
bootnodes = [$([ "$i" = 0 ] || echo "\"/ip4/127.0.0.1/tcp/$P2P0\"")]
genesis = "$WORK/genesis.json"
consensus = "bft"

[bft]
validator = $([ "$i" = 4 ] && echo false || echo true)
listen_addr = "/ip4/127.0.0.1/tcp/$((BFT0 + i))"
persistent_peers = [${peers%,}]
max_idle_secs = 1
moniker = "node$i"
$([ "$i" = 4 ] && echo "gateway_addr = \"127.0.0.1:$GW\"")
EOF
  "$BIN" consensus-key --config "$d/config.toml" > "$d/consensus.json"
done
python3 - "$WORK" "$(node $DEV pubkey)" <<'EOF'
import json, sys, time
work, dev = sys.argv[1:]; W = 10**18; stakes, alloc = {}, {}
for i in range(5):
    pk = dev[2:] if i == 4 else json.load(open(f"{work}/node{i}/consensus.json"))["pubkey"][2:]
    a = "0x" + f"{i+1:02x}" * 20; alloc[a] = hex(10 * W)
    stakes[a] = {"staked": hex(1000 * W), "jailed": False, "unbonding_amount": "0x0", "unbonding_at": 0, "missed_blocks": 0, "consensus_pubkey": list(bytes.fromhex(pk))}
json.dump({"chain_id": 592013, "timestamp": int(time.time()) - 5, "extra_data": "0x", "alloc": alloc, "validators": [], "stakes": stakes, "bft": {"activation_height": 1, "validators": []}}, open(f"{work}/genesis.json", "w"))
EOF
for i in $(seq 0 $((N - 1))); do RUST_LOG=info "$BIN" run --config "$WORK/node$i/config.toml" > "$WORK/node$i/log" 2>&1 & pids+=($!); done
run_device() { node $DEV run 127.0.0.1 $GW ${1:-} > "$WORK/device${1:-}.log" 2>&1 & DPID=$!; pids+=($DPID); }
wait_head() { for _ in $(seq 1 "$3"); do [ "$(head_of "$1")" -ge "$2" ] && return 0; sleep 1; done; echo "FAIL: node$1 at $(head_of "$1"), wanted $2 (logs $WORK)"; exit 1; }
wait_head 0 3 120; run_device; start=$(head_of 0); wait_head 0 $((start + 60)) 400
kill "$DPID"; sleep 2; end=$(head_of 0); mine=0; r0=0
for h in $(seq "$start" "$end"); do
  if [ "$(field 0 "$h" miner)" = "0x0505050505050505050505050505050505050505" ]; then
    mine=$((mine + 1)); a=$(field 0 "$h" hash); for i in 1 2 3 4; do [ "$(field $i "$h" hash)" = "$a" ] || { echo "FAIL: hash differs at $h"; exit 1; }; done
  fi
done
echo "blocks $start..$end: $mine proposed by the device; relayed $(grep -c "published the device's proposal" "$WORK/node4/log")"
grep -E 'dry-run|REFUSED' "$WORK/device.log" | sort | uniq -c | head -5 || true
[ "$mine" -ge 3 ] || { echo "FAIL: the device's proposals are not committed (logs $WORK)"; exit 1; }
echo "OK 1: the device's blocks are committed, same hashes on all 5 nodes"
python3 - "$WORK" <<'EOF'
import re, sys
from datetime import datetime
def commits(i):
    out = {}
    for l in open(f"{sys.argv[1]}/node{i}/log", errors="replace"):
        l = re.sub(r"\x1b\[[0-9;]*m", "", l); m = re.match(r"(\S+)Z .*BFT commit height=(\d+)", l)
        if m: out[int(m[2])] = datetime.fromisoformat(m[1])
    return out
own = {int(m[1]) for l in open(f"{sys.argv[1]}/node4/log", errors="replace") if (m := re.search(r"published the device's proposal h=(\d+)", l))}
a, g = commits(0), commits(4); lag = sorted((g[h] - a[h]).total_seconds() for h in own if h in a and h in g)
print(f"gateway node commits the device's blocks {lag[len(lag)//2]:.2f} s (median), {lag[-1]:.2f} s (worst) after node0")
sys.exit("FAIL: the gateway node falls behind on the device's blocks" if lag[-1] > 3 else 0)
EOF
echo "OK 2: the gateway node keeps up"
run_device v3; start=$(head_of 0); wait_head 0 $((start + 30)) 400
grep -q 'REFUSED: this firmware does not sign the Proposal' "$WORK/devicev3.log" && echo "OK 3: old firmware refused, chain went on to $(head_of 0)" || { echo "FAIL: no refusal of old firmware (logs $WORK)"; exit 1; }
echo PASS; rm -rf "$WORK"

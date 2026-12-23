#!/usr/bin/env bash
# Rehearsal of hard fork FAIR-1 (stake-weighted proposer, short downtime window) on a 5-validator localnet.
# Four validators stake 20,000, the fifth ("phone") stakes 1,000, the minimum (1.2% of the power).
#   1. all five start on the OLD binary (plain rotation: the phone proposes 1 block in 5)
#   2. rolling upgrade to NEW, one node at a time; the others keep finalizing
#   3. the chain passes the fork with identical hashes on all five
#   4. after the fork the phone proposes about 1.2% of round-0 blocks instead of 20%
#   5. the phone goes offline: the chain keeps going with almost no extra rounds
#   6. (LONG=1) the offline phone is jailed at the first 1,000-block window boundary after the fork
#
# Usage: OLD=path NEW=path [FORK=200] [LONG=1] scripts/fair-localnet.sh
# NEW must be built with UNICRIUM_FAIR_FORK_HEIGHT_DEVNET=$FORK.
set -euo pipefail

OLD=${OLD:?old binary}; NEW=${NEW:?new binary}; FORK=${FORK:-200}
WORK=${WORK:-$(mktemp -d /tmp/unicrium-fair-localnet.XXXXXX)}
N=5; RPC0=18540; P2P0=31300; BFT0=28100; MAX_IDLE=${MAX_IDLE:-1}
pids=()
cleanup() { for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

rpc() { curl -s -X POST -H 'content-type: application/json' --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":$3}" "127.0.0.1:$1"; }
head_of() { rpc "$((RPC0 + $1))" eth_blockNumber '[]' | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16))' 2>/dev/null || echo -1; }
hash_at() { rpc "$((RPC0 + $1))" eth_getBlockByNumber "[\"$(printf '0x%x' "$2")\",false]" | python3 -c 'import sys,json; r=json.load(sys.stdin)["result"]; print(r["hash"] if r else "none")' 2>/dev/null; }
wait_height() { local t=0; while [ "$(head_of "$1")" -lt "$2" ]; do sleep 1; t=$((t + 1)); [ "$t" -lt "$3" ] || { echo "FAIL: node$1 did not reach $2 (at $(head_of "$1"))"; exit 1; }; done; }
same_hash() { local h=$1 ref; ref=$(hash_at 0 "$h"); for i in $(seq 1 $((N - 1))); do [ "$(hash_at "$i" "$h")" = "$ref" ] || { echo "FAIL: node$i differs at $h"; exit 1; }; done; echo "$ref"; }
# round-0 proposers seen by node0 for heights in [from, to): prints "<count of phone> <total> <rounds>0>"
proposers() { sed -e 's/\x1b\[[0-9;]*m//g' "$WORK/node0/log" | python3 -c '
import sys, re
lo, hi, phone = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3].upper()
seen, later, mine = {}, set(), 0
for l in sys.stdin:
    m = re.search(r"Started round height=(\d+) round=(\d+) proposer=([0-9A-F]+)", l)
    if not m: continue
    h, r, p = int(m.group(1)), int(m.group(2)), m.group(3)
    if not (lo <= h < hi): continue
    if r == 0: seen[h] = p
    else: later.add(h)
print(sum(1 for p in seen.values() if p == phone), len(seen), len(later))' "$1" "$2" "$PHONE"; }

# commit-certificate sizes seen by node0 for heights in [from, to): "<n>x<count> ..."
sigs() { sed -e 's/\x1b\[[0-9;]*m//g' "$WORK/node0/log" | python3 -c '
import sys, re, collections
lo, hi = int(sys.argv[1]), int(sys.argv[2]); c = collections.Counter()
for l in sys.stdin:
    m = re.search(r"Height finalized with extended certificate height=(\d+) round=\d+ total_signatures=(\d+)", l)
    if m and lo <= int(m.group(1)) < hi: c[int(m.group(2))] += 1
print(" ".join(f"{k} sigs x{v}" for k, v in sorted(c.items())) or "none")' "$1" "$2"; }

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
validator = true
listen_addr = "/ip4/127.0.0.1/tcp/$((BFT0 + i))"
persistent_peers = [${peers%,}]
max_idle_secs = $MAX_IDLE
moniker = "node$i"
EOF
  "$OLD" consensus-key --config "$d/config.toml" > "$d/consensus.json"
done
PHONE=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["address"])' "$WORK/node4/consensus.json")
python3 - "$WORK" "$N" <<'EOF'
import json, sys, time
work, n = sys.argv[1], int(sys.argv[2]); W = 10**18; stakes, alloc = {}, {}
for i in range(n):
    pk = json.load(open(f"{work}/node{i}/consensus.json"))["pubkey"][2:]
    staker = "0x" + f"{i+1:02x}" * 20
    alloc[staker] = hex(10 * W)
    stakes[staker] = {"staked": hex((1000 if i == n - 1 else 20000) * W), "jailed": False, "unbonding_amount": "0x0",
                      "unbonding_at": 0, "missed_blocks": 0, "consensus_pubkey": list(bytes.fromhex(pk))}
json.dump({"chain_id": 592013, "timestamp": int(time.time()) - 5, "extra_data": "0x", "alloc": alloc, "validators": [],
           "stakes": stakes, "bft": {"activation_height": 1, "validators": []}}, open(f"{work}/genesis.json", "w"), indent=1)
EOF
start_node() { RUST_LOG=${RUST_LOG:-info} "$2" run --config "$WORK/node$1/config.toml" >> "$WORK/node$1/log" 2>&1 & pids[$1]=$!; }

# 1. old binary everywhere
for i in $(seq 0 $((N - 1))); do start_node "$i" "$OLD"; done
for i in $(seq 0 $((N - 1))); do wait_height "$i" 30 180; done
read -r mine total later <<<"$(proposers 5 30)"
echo "OK 1: five nodes on the old binary, height 30 hash $(same_hash 30); phone proposed $mine of $total blocks (rotation)"
echo "     certificates on the old binary: $(sigs 5 30)"
[ "$mine" -ge $((total / 6)) ] || { echo "FAIL: the phone is not in the rotation (is it in the validator set?)"; exit 1; }

# 2. rolling upgrade
for i in $(seq 0 $((N - 1))); do
  kill "${pids[$i]}"; wait "${pids[$i]}" 2>/dev/null || true
  o=$(( (i + 1) % N )); before=$(head_of "$o")
  wait_height "$o" $((before + 3)) 120
  start_node "$i" "$NEW"
  target=$(head_of "$o"); wait_height "$i" "$target" 180
  [ "$(hash_at "$i" "$target")" = "$(hash_at "$o" "$target")" ] || { echo "FAIL: node$i diverged after upgrade"; exit 1; }
  echo "OK 2.$i: node$i upgraded, caught up to $target"
done
[ "$(head_of 0)" -lt "$FORK" ] || { echo "FAIL: the fork height was reached before every node was upgraded; raise FORK"; exit 1; }

# 3. pass the fork
for i in $(seq 0 $((N - 1))); do wait_height "$i" $((FORK + 5)) 600; done
echo "OK 3: passed the fork, height $((FORK + 5)) hash $(same_hash $((FORK + 5)))"

# 4. weighted proposers after the fork
for i in $(seq 0 $((N - 1))); do wait_height "$i" $((FORK + 400)) 1200; done
read -r mine total later <<<"$(proposers $((FORK + 1)) $((FORK + 400)))"
echo "OK 4: after the fork the phone (1.2% of power) proposed $mine of $total round-0 blocks; heights needing round>0: $later; hash $(same_hash $((FORK + 400)))"
[ "$mine" -le $((total / 20)) ] || { echo "FAIL: the phone still proposes too often"; exit 1; }
echo "     certificates on the new binary: $(sigs $((FORK + 1)) $((FORK + 400)))"

# 4b. FUND-1 (NEW built with UNICRIUM_FUND_FORK_HEIGHT_DEVNET=$FUND): pools paid out to the founder wallets
if [ -n "${FUND:-}" ]; then
  for i in $(seq 0 $((N - 1))); do wait_height "$i" $((FUND + 3)) 1200; done
  bal() { rpc "$((RPC0 + $1))" eth_getBalance "[\"$2\",\"latest\"]" | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16)//10**15)'; }
  for a in 0xf1b7DC13ee8aa4239C90c2cFFc1c4d23268e5DBc 0x5cC653964450eC237a585b066bbbd9e7C78d1442 0xd33210f5AA2E93C9842cc02Ad5A37F29dC5C12ED 0x00000000000000000000000000000000000000fc 0x00000000000000000000000000000000000000fd; do
    echo "     $a: $(for i in $(seq 0 $((N - 1))); do printf "%s " "$(bal "$i" "$a")"; done)(milli-UNM on each node)"
  done
  echo "OK 4b: FUND-1 at $FUND, all agree at $((FUND + 3)): $(same_hash $((FUND + 3)))"
fi

# 5. phone offline
kill "${pids[4]}"; wait "${pids[4]}" 2>/dev/null || true; pids[4]=""
from=$(head_of 0); t0=$(date +%s)
wait_height 0 $((from + 300)) 1200
read -r mine total later <<<"$(proposers "$from" $((from + 300)))"
echo "OK 5: phone offline, 300 more blocks in $(( $(date +%s) - t0 )) s; heights needing round>0: $later of $total"
N=4; echo "     the four remaining agree: $(same_hash $((from + 300)))"

# 6. downtime jail at the next 1,000 window boundary (long)
if [ "${LONG:-0}" = 1 ]; then
  b=$(( (FORK / 1000 + 1) * 1000 )); [ "$b" -gt $((from + 500)) ] || b=$((b + 1000))
  wait_height 0 $((b + 3)) 3600
  st=$(rpc "$RPC0" unicrium_getStake '["0x0505050505050505050505050505050505050505"]')
  echo "     phone stake after block $b: $st"
  echo "$st" | grep -q '"jailed":true' || { echo "FAIL: the offline phone was not jailed"; exit 1; }
  echo "OK 6: offline phone jailed at the window boundary $b"
fi
echo "PASS (logs in $WORK)"

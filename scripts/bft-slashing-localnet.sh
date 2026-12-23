#!/usr/bin/env bash
# BFT staking rules on a 4-validator localnet (chain id 592013), short windows:
#   1. a validator kept offline is jailed at the end of a liveness window and
#      leaves the validator set; the chain keeps finalizing
#   2. it comes back, sends UNJL after the minimum jail time, and re-enters
#   3. a 5th validator joins by staking (with its consensus key) and enters
#      the set two blocks later; the 5-validator chain keeps finalizing
#   4. an unstake shows up as unbonding and is released after the period
#
# Usage: scripts/bft-slashing-localnet.sh [path/to/unicrium-binary]
# Use a RELEASE binary: debug builds trip a debug_assert in Malachite's engine
# ("DecisionCommitted height must match current state height", a race when
# the app starts the next height right after a block with txs) that is
# compiled out of release builds.
# Needs python3 with eth_account. Leaves logs in $WORK.
set -euo pipefail
BIN=${1:-${CARGO_TARGET_DIR:-target}/release/unicrium}
WORK=${WORK:-$(mktemp -d /tmp/unicrium-bft-slashing.XXXXXX)}
N=4
RPC0=18640; P2P0=31400; BFT0=28200
MAX_IDLE=${MAX_IDLE:-2}
WINDOW=8; MIN_ELIGIBLE=4; MIN_JAIL=10; UNBONDING=15
pids=()
cleanup() { for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

rpc() { curl -s -X POST -H 'content-type: application/json' \
  --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":$3}" "127.0.0.1:$1"; }
head_of() { rpc "$((RPC0 + $1))" eth_blockNumber '[]' | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16))' 2>/dev/null || echo -1; }
stake_field() { # node addr field
  rpc "$((RPC0 + $1))" unicrium_getStake "[\"$2\"]" | python3 -c "import sys,json; r=json.load(sys.stdin)['result']; v=r['$3']; print(int(v,16) if isinstance(v,str) and v.startswith('0x') else v)"; }
set_size() { # node height
  rpc "$((RPC0 + $1))" unicrium_getValidatorSnapshot "[$2]" | python3 -c 'import sys,json; r=json.load(sys.stdin)["result"]; print(len(r) if r else 0)'; }
staker_key() { printf '0x%064x' "$((0x2100 + $1))"; }
addr_of_key() { python3 -c "from eth_account import Account; print(Account.from_key('$1').address)"; }
send_tx() { # node key to value_wei data_hex
  python3 - "$((RPC0 + $1))" "$2" "$3" "$4" "$5" <<'PY'
import json, sys, urllib.request
from eth_account import Account
port, key, to, value, data = sys.argv[1:6]
def rpc(m, p):
    r = urllib.request.Request(f"http://127.0.0.1:{port}", json.dumps({"jsonrpc":"2.0","id":1,"method":m,"params":p}).encode(), {"content-type":"application/json"})
    return json.load(urllib.request.urlopen(r))
acct = Account.from_key(key)
nonce = int(rpc("eth_getTransactionCount", [acct.address, "latest"])["result"], 16)
gp = int(rpc("eth_gasPrice", [])["result"], 16) * 2
tx = acct.sign_transaction({"to": to, "value": int(value), "gas": 60000, "gasPrice": gp, "nonce": nonce, "chainId": 592013, "data": bytes.fromhex(data.removeprefix("0x"))})
raw = getattr(tx, "raw_transaction", None) or tx.rawTransaction
res = rpc("eth_sendRawTransaction", ["0x" + raw.hex().removeprefix("0x")])
if "error" in res: sys.exit(f"send failed: {res['error']}")
print(res["result"])
PY
}
wait_receipt() { # node txhash
  local t=0
  until rpc "$((RPC0 + $1))" eth_getTransactionReceipt "[\"$2\"]" | grep -q '"blockNumber"'; do
    sleep 1; t=$((t + 1)); [ "$t" -lt 90 ] || { echo "FAIL: tx $2 not included"; exit 1; }
  done
}
wait_until() { # timeout_s description command...
  local limit=$1 what=$2; shift 2; local t=0
  until "$@"; do sleep 1; t=$((t + 1)); [ "$t" -lt "$limit" ] || { echo "FAIL: timeout waiting for $what"; exit 1; }; done
}
STAKING=0x00000000000000000000000000000000000000ff

make_node() { # index
  local i=$1 d=$WORK/node$1 peers=""
  mkdir -p "$d"
  for j in $(seq 0 4); do [ "$j" = "$i" ] || peers="$peers\"/ip4/127.0.0.1/tcp/$((BFT0 + j))\","; done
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
  "$BIN" consensus-key --config "$d/config.toml" > "$d/consensus.json"
}
start_node() {
  RUST_LOG=${RUST_LOG:-info} "$BIN" run --config "$WORK/node$1/config.toml" > "$WORK/node$1/log" 2>&1 &
  pids[$1]=$!
}
echo "work dir: $WORK"
for i in $(seq 0 $((N - 1))); do make_node "$i"; done

python3 - "$WORK" "$N" "$WINDOW" "$MIN_ELIGIBLE" "$MIN_JAIL" "$UNBONDING" <<'EOF'
import json, sys, time
from eth_account import Account
work, n, window, min_el, min_jail, unbonding = sys.argv[1], *map(int, sys.argv[2:])
W = 10**18
stakes, alloc = {}, {}
for i in range(n):
    pk = json.load(open(f"{work}/node{i}/consensus.json"))["pubkey"][2:]
    staker = Account.from_key("0x%064x" % (0x2100 + i)).address
    alloc[staker] = hex(10 * W)
    stakes[staker] = {"staked": hex(1000 * W), "jailed": False, "unbonding_amount": "0x0",
                      "unbonding_at": 0, "missed_blocks": 0, "consensus_pubkey": list(bytes.fromhex(pk))}
alloc[Account.from_key("0x" + "11" * 32).address] = hex(5000 * W)
g = {"chain_id": 592013, "timestamp": int(time.time()) - 5, "extra_data": "0x",
     "alloc": alloc, "validators": [], "stakes": stakes,
     "bft": {"activation_height": 1, "validators": [],
             "staking": {"liveness_window": window, "min_signed_pct": 5, "min_eligible_blocks": min_el,
                         "min_jail_secs": min_jail, "unbonding_secs": unbonding}}}
json.dump(g, open(f"{work}/genesis.json", "w"), indent=1)
EOF
for i in $(seq 0 $((N - 1))); do start_node "$i"; done
sleep 3
wait_until 120 "height 3" bash -c "[ \$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_blockNumber\",\"params\":[]}' 127.0.0.1:$RPC0 | python3 -c 'import sys,json; print(int(json.load(sys.stdin)[\"result\"],16))') -ge 3 ]"
echo "OK 0: 4 validators finalizing (height $(head_of 0))"

# --- 1. offline validator gets jailed ------------------------------------
S3=$(addr_of_key "$(staker_key 3)")
kill "${pids[3]}"; wait "${pids[3]}" 2>/dev/null || true
wait_until 180 "staker 4 jailed" bash -c "[ \"\$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"unicrium_getStake\",\"params\":[\"$S3\"]}' 127.0.0.1:$RPC0 | python3 -c 'import sys,json; print(json.load(sys.stdin)[\"result\"][\"jailed\"])')\" = True ]"
h=$(head_of 0)
staked=$(stake_field 0 "$S3" staked)
echo "OK 1: node3 jailed by height $h; stake now $(python3 -c "print($staked/1e18)") UNM (0.1% slashed)"
wait_until 60 "set of 3" bash -c "[ \$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"unicrium_getValidatorSnapshot\",\"params\":[$((h + 2))]}' 127.0.0.1:$RPC0 | python3 -c 'import sys,json; r=json.load(sys.stdin)[\"result\"]; print(len(r) if r else 0)') -eq 3 ]"
before=$(head_of 0); wait_until 60 "progress with 3" bash -c "[ \$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_blockNumber\",\"params\":[]}' 127.0.0.1:$RPC0 | python3 -c 'import sys,json; print(int(json.load(sys.stdin)[\"result\"],16))') -ge $((before + 3)) ]"
echo "OK 1b: validator set is 3 from height $((h + 2)); chain at $(head_of 0)"

# --- 2. comes back, unjails after the minimum jail time ------------------
start_node 3
wait_until 120 "node3 caught up" bash -c "[ \$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_blockNumber\",\"params\":[]}' 127.0.0.1:$((RPC0 + 3)) | python3 -c 'import sys,json; print(int(json.load(sys.stdin)[\"result\"],16))' 2>/dev/null || echo -1) -ge $(head_of 0) ]"
sleep "$MIN_JAIL"
tx=$(send_tx 0 "$(staker_key 3)" "$STAKING" 0 0x554e4a4c); wait_receipt 0 "$tx"
[ "$(stake_field 0 "$S3" jailed)" = False ] || { echo "FAIL: still jailed after UNJL"; exit 1; }
# The 0.1% slash left it at 999 UNM, below the 1,000 minimum: top up.
tx=$(send_tx 0 "$(staker_key 3)" "$STAKING" "1000000000000000000" 0x); wait_receipt 0 "$tx"
h=$(head_of 0)
wait_until 60 "set of 4 again" bash -c "[ \$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"unicrium_getValidatorSnapshot\",\"params\":[$((h + 2))]}' 127.0.0.1:$RPC0 | python3 -c 'import sys,json; r=json.load(sys.stdin)[\"result\"]; print(len(r) if r else 0)') -eq 4 ]"
echo "OK 2: node3 unjailed and topped up to 1000 UNM, set is 4 again from height $((h + 2))"

# --- 3. a 5th validator joins by staking ---------------------------------
make_node 4
K5=$(staker_key 4); S5=$(addr_of_key "$K5")
tx=$(send_tx 0 "0x$(printf '11%.0s' $(seq 32))" "$S5" "1100000000000000000000" 0x); wait_receipt 0 "$tx"
PK5=$(python3 -c "import json; print(json.load(open('$WORK/node4/consensus.json'))['pubkey'])")
tx=$(send_tx 0 "$K5" "$STAKING" "1000000000000000000000" "$PK5"); wait_receipt 0 "$tx"
h=$(head_of 0)
start_node 4
wait_until 90 "set of 5" bash -c "[ \$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"unicrium_getValidatorSnapshot\",\"params\":[$((h + 2))]}' 127.0.0.1:$RPC0 | python3 -c 'import sys,json; r=json.load(sys.stdin)[\"result\"]; print(len(r) if r else 0)') -eq 5 ]"
before=$(head_of 0)
wait_until 120 "progress with 5" bash -c "[ \$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_blockNumber\",\"params\":[]}' 127.0.0.1:$((RPC0 + 4)) | python3 -c 'import sys,json; print(int(json.load(sys.stdin)[\"result\"],16))' 2>/dev/null || echo -1) -ge $((before + 3)) ]"
echo "OK 3: 5th validator staked with its consensus key, set is 5 from height $((h + 2)); node4 at $(head_of 4)"

# --- 4. unstake -> unbonding -> release ----------------------------------
bal0=$(rpc "$RPC0" eth_getBalance "[\"$S5\",\"latest\"]" | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16))')
AMT=$(python3 -c 'print("%064x" % (100 * 10**18))')
tx=$(send_tx 0 "$K5" "$STAKING" 0 "0x$AMT"); wait_receipt 0 "$tx"
unb=$(stake_field 0 "$S5" unbonding)
[ "$unb" = "100000000000000000000" ] || { echo "FAIL: unbonding is $unb"; exit 1; }
echo "OK 4a: unstake of 100 UNM is unbonding"
wait_until $((UNBONDING + 60)) "release" bash -c "[ \"\$(curl -s -X POST -H 'content-type: application/json' --data '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"unicrium_getStake\",\"params\":[\"$S5\"]}' 127.0.0.1:$RPC0 | python3 -c 'import sys,json; print(int(json.load(sys.stdin)[\"result\"][\"unbonding\"],16))')\" = 0 ]"
bal1=$(rpc "$RPC0" eth_getBalance "[\"$S5\",\"latest\"]" | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16))')
python3 -c "import sys; d=($bal1-$bal0)/1e18; print(f'OK 4b: released, balance +{d:.4f} UNM'); sys.exit(0 if d > 99.9 else 1)" || { echo "FAIL: balance did not grow by ~100"; exit 1; }
echo "PASS (logs in $WORK)"

#!/usr/bin/env bash
# 4-validator BFT testnet on localhost, then a liveness check:
#   1. all four finalize blocks with identical hashes
#   2. one node down -> the other three keep finalizing (3/4 > 2/3)
#   3. the node restarts -> it catches up to the same head
#
# Usage: scripts/bft-localnet.sh [path/to/unicrium-binary]
# Leaves logs in $WORK (printed at the end). Chain id 592013.
set -euo pipefail

BIN=${1:-${CARGO_TARGET_DIR:-target}/debug/unicrium}
WORK=${WORK:-$(mktemp -d /tmp/unicrium-bft-localnet.XXXXXX)}
N=4
RPC0=18540; P2P0=31300; BFT0=28100
MAX_IDLE=${MAX_IDLE:-3}

pids=()
cleanup() { for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

rpc() { # port method params
  curl -s -X POST -H 'content-type: application/json' \
    --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":$3}" "127.0.0.1:$1"
}
head_of() { rpc "$((RPC0 + $1))" eth_blockNumber '[]' | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16))' 2>/dev/null || echo -1; }
hash_at() { rpc "$((RPC0 + $1))" eth_getBlockByNumber "[\"$(printf '0x%x' "$2")\",false]" | python3 -c 'import sys,json; r=json.load(sys.stdin)["result"]; print(r["hash"] if r else "none")' 2>/dev/null; }

echo "work dir: $WORK"
# --- configs and consensus keys -------------------------------------------
for i in $(seq 0 $((N - 1))); do
  d=$WORK/node$i; mkdir -p "$d"
  peers=""
  for j in $(seq 0 $((N - 1))); do
    [ "$j" = "$i" ] && continue
    peers="$peers\"/ip4/127.0.0.1/tcp/$((BFT0 + j))\","
  done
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
done

# --- genesis: four stakers, each registering one node's consensus key -----
python3 - "$WORK" "$N" <<'EOF'
import json, sys, time
work, n = sys.argv[1], int(sys.argv[2])
W = 10**18
stakes, alloc = {}, {}
for i in range(n):
    pk = json.load(open(f"{work}/node{i}/consensus.json"))["pubkey"][2:]
    staker = "0x" + f"{i+1:02x}" * 20
    alloc[staker] = hex(10 * W)
    stakes[staker] = {
        "staked": hex(1000 * W), "jailed": False,
        "unbonding_amount": "0x0", "unbonding_at": 0, "missed_blocks": 0,
        "consensus_pubkey": list(bytes.fromhex(pk)),
    }
# Funded test account (private key 0x11..11) for the transaction check.
alloc["0x19E7E376E7C213B7E7e7e46cc70A5dD086DAff2A"] = hex(100 * W)
g = {"chain_id": 592013, "timestamp": int(time.time()) - 5, "extra_data": "0x",
     "alloc": alloc, "validators": [], "stakes": stakes,
     "bft": {"activation_height": 1, "validators": []}}
json.dump(g, open(f"{work}/genesis.json", "w"), indent=1)
EOF

start_node() {
  RUST_LOG=${RUST_LOG:-info} "$BIN" run --config "$WORK/node$1/config.toml" > "$WORK/node$1/log" 2>&1 &
  pids[$1]=$!
}
for i in $(seq 0 $((N - 1))); do start_node "$i"; done

wait_height() { # node height timeout_s
  local t=0
  while [ "$(head_of "$1")" -lt "$2" ]; do
    sleep 1; t=$((t + 1))
    if [ "$t" -ge "$3" ]; then echo "FAIL: node$1 did not reach height $2 (at $(head_of "$1"))"; exit 1; fi
  done
  return 0
}

# --- 1. all finalize, same hashes ----------------------------------------
for i in $(seq 0 $((N - 1))); do wait_height "$i" 3 120; done
h=3
ref=$(hash_at 0 $h)
for i in $(seq 1 $((N - 1))); do
  [ "$(hash_at "$i" $h)" = "$ref" ] || { echo "FAIL: node$i hash at $h differs"; exit 1; }
done
echo "OK 1: 4 nodes finalized height $h with identical hash $ref"

# --- 2. one node down, chain continues -----------------------------------
kill "${pids[3]}"; wait "${pids[3]}" 2>/dev/null || true
before=$(head_of 0)
wait_height 0 $((before + 3)) 120
target=$(head_of 0)
for i in 1 2; do wait_height "$i" "$target" 60; done
[ "$(hash_at 1 "$target")" = "$(hash_at 0 "$target")" ] || { echo "FAIL: divergence with node3 down"; exit 1; }
echo "OK 2: with node3 down the others went from $before to $target"

# --- 3. restart, catch up -------------------------------------------------
start_node 3
target=$(head_of 0)
wait_height 3 "$target" 180
[ "$(hash_at 3 "$target")" = "$(hash_at 0 "$target")" ] || { echo "FAIL: node3 caught up to a different chain"; exit 1; }
echo "OK 3: node3 restarted and caught up to height $target (hash $(hash_at 3 "$target"))"
# --- 4. a tx sent to a non-proposer node gets in (tx gossip under BFT) ----
TXHASH=$(python3 - "$((RPC0 + 2))" <<'PY'
import json, sys, urllib.request
from eth_account import Account
port = sys.argv[1]
def rpc(m, p):
    r = urllib.request.Request(f"http://127.0.0.1:{port}", json.dumps({"jsonrpc":"2.0","id":1,"method":m,"params":p}).encode(), {"content-type":"application/json"})
    return json.load(urllib.request.urlopen(r))
acct = Account.from_key("0x" + "11" * 32)
nonce = int(rpc("eth_getTransactionCount", [acct.address, "latest"])["result"], 16)
gp = int(rpc("eth_gasPrice", [])["result"], 16) * 2
from eth_utils import to_checksum_address
tx = acct.sign_transaction({"to": to_checksum_address("0x" + "ab" * 20), "value": 10**18, "gas": 21000, "gasPrice": gp, "nonce": nonce, "chainId": 592013})
raw = getattr(tx, "raw_transaction", None) or tx.rawTransaction
print(rpc("eth_sendRawTransaction", ["0x" + raw.hex().removeprefix("0x")])["result"])
PY
)
t=0
until rpc "$RPC0" eth_getTransactionReceipt "[\"$TXHASH\"]" | grep -q '"status":"0x1"'; do
  sleep 1; t=$((t + 1)); if [ "$t" -ge 60 ]; then echo "FAIL: tx $TXHASH not included"; exit 1; fi
done
echo "OK 4: tx sent via node2 included and visible on node0 after ${t}s"

# --- 5. proposer share of emission went to the stakers' EVM addresses -----
for i in 1 2 3 4; do
  a=0x$(printf '%02x' "$i"); a=$a$(printf '%02x' "$i" | sed 's/.*/&&&&&&&&&&&&&&&&&&&/')
  bal=$(rpc "$RPC0" eth_getBalance "[\"$a\",\"latest\"]" | python3 -c 'import sys,json; print(int(json.load(sys.stdin)["result"],16)/1e18)')
  echo "staker $a balance $bal UNM (genesis 10)"
done
echo "PASS (logs in $WORK)"

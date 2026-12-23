#!/usr/bin/env bash
# A 4-validator localnet that stays up, with hard fork PQ-1 at block $FORK, for testing post-quantum wallets
# (wallet apps, relayer) before mainnet reaches the fork. RPC on 127.0.0.1:18540..18543.
# Usage: BIN=path-built-with-UNICRIUM_PQ_FORK_HEIGHT_DEVNET [WORK=dir] scripts/pq-devnet.sh   (stop: kill the process)
set -euo pipefail
BIN=${BIN:?binary}; WORK=${WORK:-/tmp/unicrium-pq-devnet}; N=4; RPC0=18540; P2P0=31300; BFT0=28100
rm -rf "$WORK"; mkdir -p "$WORK"
pids=(); trap 'for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done' EXIT
for i in $(seq 0 $((N - 1))); do
  d=$WORK/node$i; mkdir -p "$d"; peers=""
  for j in $(seq 0 $((N - 1))); do [ "$j" = "$i" ] || peers="$peers\"/ip4/127.0.0.1/tcp/$((BFT0 + j))\","; done
  cat > "$d/config.toml" <<EOT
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
max_idle_secs = 2
moniker = "node$i"
EOT
  "$BIN" consensus-key --config "$d/config.toml" > "$d/consensus.json"
done
python3 - "$WORK" "$N" <<'PY'
import json, sys, time
work, n = sys.argv[1], int(sys.argv[2]); W = 10**18; stakes, alloc = {}, {}
for i in range(n):
    pk = json.load(open(f"{work}/node{i}/consensus.json"))["pubkey"][2:]
    s = "0x" + f"{i+1:02x}" * 20; alloc[s] = hex(10 * W)
    stakes[s] = {"staked": hex(1000 * W), "jailed": False, "unbonding_amount": "0x0", "unbonding_at": 0, "missed_blocks": 0, "consensus_pubkey": list(bytes.fromhex(pk))}
alloc["0x19E7E376E7C213B7E7e7e46cc70A5dD086DAff2A"] = hex(1000 * W)   # test key 0x11..11
json.dump({"chain_id": 592013, "timestamp": int(time.time()) - 5, "extra_data": "0x", "alloc": alloc, "validators": [], "stakes": stakes,
           "bft": {"activation_height": 1, "validators": []}}, open(f"{work}/genesis.json", "w"), indent=1)
PY
for i in 0 1 2 3; do RUST_LOG=warn "$BIN" run --config "$WORK/node$i/config.toml" > "$WORK/node$i/log" 2>&1 & pids[$i]=$!; done
echo "devnet up in $WORK (RPC 127.0.0.1:$RPC0)"; wait

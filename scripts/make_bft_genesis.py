#!/usr/bin/env python3
"""Turn an `unicrium export-genesis` snapshot into the BFT genesis.

usage: make_bft_genesis.py exported.json out.json cutover_ts addr=pubkeyhex [addr=pubkeyhex ...]

- chain_id stays 592013; timestamp = cut-over time; emission_start keeps the
  original chain's origin (emission continues on the same curve, cap exact)
- each listed validator: consensus_pubkey set, stake topped up to 1100 UNM
  (the top-up comes out of the ecosystem fund so total supply is unchanged),
  missed/jailed cleared
- bft: activation_height 1, default staking params
"""
import json, sys
W = 10**18
ECO = "0x00000000000000000000000000000000000000fc"
src, out, cutover = sys.argv[1], sys.argv[2], int(sys.argv[3])
keys = dict(kv.split("=") for kv in sys.argv[4:])
g = json.load(open(src))
assert g["chain_id"] == 592013, "chain id must stay 592013"
g["emission_start"] = g.get("emission_start") or g["timestamp"]
g["timestamp"] = cutover
g["extra_data"] = "0x" + b"Unicrium BFT genesis".hex()

def find(d, addr):
    for k in d:
        if k.lower() == addr.lower():
            return k
    raise KeyError(addr)

def bal(v):  # alloc entry: hex string or {"balance": ...}
    return int(v["balance"] if isinstance(v, dict) else v, 16)

def setbal(key, amount):
    v = g["alloc"][key]
    if isinstance(v, dict): v["balance"] = hex(amount)
    else: g["alloc"][key] = hex(amount)

target = 1100 * W
topup_total = 0
for addr, pk in keys.items():
    k = find(g["stakes"], addr)
    st = g["stakes"][k]
    staked = int(st["staked"], 16)
    if staked < target:
        topup_total += target - staked
        st["staked"] = hex(target)
    st["consensus_pubkey"] = list(bytes.fromhex(pk.removeprefix("0x")))
    st["missed_blocks"] = 0
    st["jailed"] = False
eco = find(g["alloc"], ECO)
assert bal(g["alloc"][eco]) >= topup_total
setbal(eco, bal(g["alloc"][eco]) - topup_total)
g["bft"] = {"activation_height": 1, "validators": [], "staking": {
    "liveness_window": 10000, "min_signed_pct": 5, "min_eligible_blocks": 5000,
    "downtime_slash_bps": 10, "double_sign_slash_bps": 500, "min_jail_secs": 600,
    "unbonding_secs": 1209600, "max_evidence_age": 100000, "max_validators": 20}}
supply = sum(bal(v) for v in g["alloc"].values()) + sum(int(s["staked"], 16) + int(s.get("unbonding_amount", "0x0"), 16) for s in g["stakes"].values())
json.dump(g, open(out, "w"), indent=2)
print(f"validators with keys: {len(keys)}, top-up {topup_total / W:.0f} UNM from ecosystem fund, total supply {supply / W:,.4f} UNM")

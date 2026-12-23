#!/usr/bin/env python3
"""Fetch live test vectors for the C light client from a Unicrium RPC (untrusted; the C code checks them).

usage: fetch_vectors.py <rpc url> <anchor height> <address> > vectors.txt
"""
import json
import sys
import urllib.request

url, anchor, address = sys.argv[1], int(sys.argv[2]), sys.argv[3]


def rpc(method, params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    req = urllib.request.Request(url, body, {"Content-Type": "application/json"})
    r = json.load(urllib.request.urlopen(req, timeout=20))
    if "error" in r:
        raise SystemExit(f"{method}: {r['error']}")
    return r["result"]


def block(prefix, n):
    b = rpc("unicrium_getLightBlock", [hex(n)])
    print(prefix + "_header", b["headerRlp"][2:])
    print(prefix + "_cert", b["certificate"][2:])
    for v in b["validators"]:
        print(prefix + "_val", v["pubkey"][2:], v["power"])
    return b


a = block("anchor", anchor)
print("anchor_hash", a["hash"][2:])
p = rpc("eth_getProof", [address, ["0x" + "00" * 32], "latest"])
n = int(p["blockNumber"], 16)
block("head", n)
print("address", address[2:].lower())
print("reported_balance", p["balance"][2:])
for node in p["accountProof"]:
    print("proof", node[2:])
for node in p["storageProof"][0]["proof"]:
    print("sproof", node[2:])
# an address that almost surely has no account
q = rpc("eth_getProof", ["0x00000000000000000000000000000000000000ee", [], "latest"])
if int(q["blockNumber"], 16) == n:
    for node in q["accountProof"]:
        print("absent_proof", node[2:])

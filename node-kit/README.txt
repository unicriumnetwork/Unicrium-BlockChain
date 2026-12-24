Unicrium node (chain 592013) - https://unicrium.network/explorer/node.html

1. Start from the latest checked snapshot (a few seconds):
     ./start-from-snapshot.sh
2. Run the node:
     ./unicrium run --config config.toml
   Its JSON-RPC answers on 127.0.0.1:8545 (eth_blockNumber etc.).
3. Keep it running with systemd (example, adjust the path):
     [Service]
     WorkingDirectory=/opt/unicrium-node
     ExecStart=/opt/unicrium-node/unicrium run --config config.toml
     Restart=always
     LimitNOFILE=65536

Firewall: open TCP 27000 and 30303 if other nodes should be able to connect to you (optional for a full node).

Validator:
  ./unicrium consensus-key --config config.toml   prints the consensus public key (and creates the key).
  Register it from the wallet that holds your stake (keep a little more than 1,000 UNM staked): send 1 UNM to
  0x00000000000000000000000000000000000000ff with the 32-byte public key as the transaction data.
  A registered key cannot be changed. Back up unicrium-data/consensus.key, then set [bft] validator = true.
  NEVER run the same consensus key on two machines at once: double signing slashes 5% of the stake
  (bonded + unbonding) and bars the address from validating forever.

Need UNM to become a validator? Apply by email to unicriumnetwork@gmail.com and tell us who you are.
Identity verification (KYC) is required.

Updating: stop the node, replace the unicrium program with the one from the new package, start it again.
Keep your config.toml and the unicrium-data folder.
Source code: https://github.com/unicriumnetwork/Unicrium-BlockChain

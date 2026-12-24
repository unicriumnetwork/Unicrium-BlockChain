# Unicrium

An EVM-compatible Layer 1 blockchain written in Rust, with BFT finality and an open validator set.

- **Chain ID:** 592013 (public test network)
- **Coin:** UNM (18 decimals, test coin without market value)
- **RPC:** `https://rpc.unicrium.network` (WebSocket: `wss://rpc.unicrium.network`)
- **Explorer and docs:** <https://unicrium.network/explorer/>
- **Run a node:** <https://unicrium.network/explorer/node.html>

**This is a public test network.** UNM on it is a test coin: it has no market price, it is not for sale, and balances
may change with a new genesis. The software is young and has had no external security audit.

## What is in it

- **EVM execution** by [revm](https://github.com/bluealloy/revm). MetaMask, ethers.js and viem work with it.
- **BFT consensus** by [Malachite](https://github.com/circlefin/malachite) (Tendermint). A committed block is
  final; there are no reorganisations.
- **Staking in the protocol:** anyone with 1,000 UNM and a node can register as a validator. Downtime is
  punished with jail and a small slash, double signing with a 5% slash and a permanent ban.
- **Post-quantum signature checks:** precompiles for ML-DSA (FIPS 204).
- **State sync:** a new node starts from a checked snapshot instead of replaying the whole chain.
- **Light clients:** checks of block signatures and balance proofs, small enough for a microcontroller. The `esp32/`
  firmware follows the chain on an ESP32-S3 and can vote as a validator through a gateway node; its first own block on the public test network is
  [1,227,722](https://unicrium.network/explorer/block.html?id=1227722). One limit today: the validator set comes from the
  server and is not proven, so the client still trusts its server for that.
- **DexriumSwap:** the exchange and NFT market that runs on the chain, in `dexriumswap/`.

## Layout

| Path | Contents |
|---|---|
| `crates/node` | The `unicrium` binary: configuration, keys, run loop, snapshots |
| `crates/types` | Transactions, blocks, receipts, chain constants, emission, fork heights |
| `crates/evm` | Block executor on revm, post-quantum precompiles |
| `crates/storage` | RocksDB block store and world state, Merkle Patricia state root |
| `crates/mempool` | Transaction pool |
| `crates/consensus` | Chain rules: building, validating and committing blocks; staking, jail, slashing |
| `crates/consensus-bft` | Connects the chain to Malachite; light validator gateway |
| `crates/p2p` | libp2p gossip for transactions and blocks |
| `crates/rpc` | Ethereum JSON-RPC over HTTP and WebSocket |
| `crates/light` | Light client core (`no_std`) |
| `crates/stateless` | Re-executes a block from a witness, without a database (`no_std`) |
| `crates/explorer` | Indexer and API behind the block explorer |
| `dexriumswap/` | [DexriumSwap](dexriumswap/README.md): contracts, API and website |
| `esp32/` | ESP32-S3 light client and validator firmware |
| `node-kit/` | Example configuration and snapshot start scripts for the public test network |
| `scripts/` | Local test networks |
| `third_party/malachite` | Malachite with Unicrium's changes ([list](third_party/malachite/UNICRIUM-CHANGES.md)) |
| `genesis.json` | Genesis of the public test network |

## Build

You need Rust 1.90 or newer (`rustup update stable`), a C/C++ toolchain, clang and cmake. On Debian or Ubuntu:

```bash
sudo apt-get install -y build-essential clang libclang-dev cmake pkg-config
cargo build --release --locked -p unicrium-node
```

The binary is `target/release/unicrium`. The first build compiles RocksDB and takes a while.

Run the tests with:

```bash
cargo test --workspace --locked
```

## Run a full node

```bash
mkdir my-node
cp target/release/unicrium genesis.json node-kit/* my-node/
cd my-node
./start-from-snapshot.sh             # fetches and checks the latest state snapshot
./unicrium run --config config.toml  # JSON-RPC on 127.0.0.1:8545
```

Start the node from its own folder: the paths in `config.toml` are relative.

## Run a validator

1. Run a full node and let it reach the head of the chain.
2. Print the node's consensus key: `./unicrium consensus-key --config config.toml`
3. From the wallet that holds the stake, send at least 1,000 UNM to
   `0x00000000000000000000000000000000000000ff` with the 32-byte public key as the transaction data. A registered
   key cannot be changed.
4. Set `validator = true` in the `[bft]` section of `config.toml` and restart the node.

The 20 validators with the most stake are active. A validator that signs fewer than 10% of the blocks in a window of
1,000 is jailed and loses 0.1% of its stake, so stake a little more than 1,000 UNM: below that it stays out even after
leaving jail. These transactions also go to `0x00000000000000000000000000000000000000ff`, from the staking wallet and
with value 0:

- **Leave jail** (after 10 minutes): data `0x554e4a4c` ("UNJL").
- **Unstake:** data = the amount in wei as a 32-byte number. The coins are paid out after 14 days.

Back up `unicrium-data/consensus.key`, and **never run the same key on two machines**: signing two different
blocks at the same height costs 5% of the stake and bans the address for good.

## Local test network

```bash
cargo build --release --locked -p unicrium-node
scripts/bft-localnet.sh target/release/unicrium
```

It needs `curl` and Python 3 with `eth-account` (`pip install eth-account`).

This starts four validators on localhost, stops one, checks that the others keep finalizing blocks and that the
stopped one catches up. Use a release build: Malachite's debug assertions can stop a debug build.

`scripts/gateway-localnet.sh` does the same for a validator without a node behind a light validator gateway (it also
needs Node.js and ethers).

## Economics

The supply starts at 20,000,000 UNM and can never exceed 100,000,000. New coins follow the clock, not the block
count: 10,000,000 UNM per year for the first four years, halving every four years. Each block's emission goes 70%
to the validator that proposed it, 20% to the service pool and 10% to the ecosystem fund.

The rules changed at these block heights (see `crates/types/src/constants.rs`):

| Fork | Height | Change |
|---|---|---|
| PQ-1 | 1,070,000 | ML-DSA signature verification precompiles |
| FAIR-1 | 1,100,000 | Proposers drawn by stake; downtime judged every 1,000 blocks |
| FUND-1 | 1,117,000 | The balances of the two protocol pools were paid out in equal thirds to three founder wallets |

## Known limits

- `BLOCKHASH` returns zero.
- `eth_getBalance`, `eth_getCode`, `eth_getStorageAt` and `eth_getTransactionCount` answer for the latest state,
  whatever block is asked for.
- The transactions and receipts roots are plain commitment hashes, not Merkle Patricia tries.
- The staking table and validator sets are not covered by the header's state root, so a state snapshot has to
  come from a source you trust.
- A validator can avoid being jailed for downtime by sending the unjail transaction although it is not jailed. Closing
  this needs a hard fork.
- A node started from a snapshot knows the validator sets of the last 64 blocks before it only. A block with older
  double-sign evidence would stop it until it starts again from a newer snapshot.
- Contract source verification in the explorer API is off by default, because the compiler runs without a sandbox.
- `genesis.json` is an exported state: the chain restarted from an earlier Unicrium network on 24 November 2026. It includes encrypted test messages of that
  network with their senders and times.

## History

Until December 2026 this repository held an earlier Unicrium prototype, written in Python. That code is not
related to the running network; it stays available in the git history.

## Security

Please report vulnerabilities privately: see [SECURITY.md](SECURITY.md).

## Licence

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option, except:

- `third_party/malachite` and `crates/consensus-bft` (partly derived from Malachite): Apache-2.0
- `dexriumswap/contracts`: GPL-3.0-or-later for the files based on Uniswap V2, as marked in each file
- `esp32/rust-ucs/vendor/radium`: MIT (radium 0.7.0 with the ESP32-S3 atomics added to `build.rs`)

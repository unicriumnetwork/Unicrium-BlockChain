# Malachite, with Unicrium's changes

This folder is [Malachite](https://github.com/circlefin/malachite), the Tendermint BFT engine by Informal
Systems and Circle, licensed under Apache-2.0 (see `LICENSE`). It is based on upstream commit `8ee5d998`.
Only `code/` and the licence are included; the documentation, specifications and Terraform files are upstream.

Unicrium changed these files (each one carries a notice at the top):

| File (under `code/crates`) | Change |
|---|---|
| `discovery/src/handlers/dial.rs`, `discovery/src/lib.rs` | A persistent peer whose dial ended without a failure event is dialed again after two minutes. Before, a validator could stay isolated after a network outage. |
| `engine/src/consensus.rs` | When the WAL replay delay ends during a sync delivery, sync is told to request that height again. |
| `network/src/lib.rs` | On Android a fixed DNS resolver configuration is used, because there is no `/etc/resolv.conf`. |
| `core-consensus/src/handle/driver.rs` | A validator that decides on the precommits of others still casts its own missing precommit, so slower validators appear in commit certificates. |
| `app-channel/src/msgs.rs`, `engine/src/network.rs` | `NetworkMsg::RelayVote` and `RelayProposal` publish messages signed by a validator that is not on the network and deliver them to the node's own consensus (used by the light validator gateway). |

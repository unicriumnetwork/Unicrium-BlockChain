//! Stateless Unicrium block verification.
//!
//! A light validator (an ESP32 without chain data) re-executes each proposed block from a witness:
//! the trie nodes, bytecode and staking records the block touches, every piece checked against the
//! parent's state root and staking root. The rules are the node's own (types, executor, staking,
//! liveness), ported to `no_std`; the gateway node runs this same code against its full state for
//! every block and reports any disagreement with its own result.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod exec;
pub mod pq;
pub mod state;
pub mod trie;
pub mod types;
pub mod verify;

pub use state::{Direct, Missing, TrieId};
pub use verify::{touched, verify_block, Touched, VerifyError, Witness};

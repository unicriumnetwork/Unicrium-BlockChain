//! Malachite BFT consensus for Unicrium.
//!
//! Unicrium's own Malachite `Context` (Ed25519 keys, value = full block,
//! value id = block hash), its protobuf codec, and the application loop that
//! drives the Unicrium [`Chain`](unicrium_consensus::Chain) from consensus
//! decisions. The type modules started from Malachite's test crate.

mod address;
mod context;
mod height;
mod proposal;
mod proposal_part;
mod signing;
mod validator_set;
mod value;
mod vote;

pub mod app;
pub mod bft_data;
pub mod block_codec;
pub mod config;
pub mod gateway;
pub mod witness;
pub mod node;
pub mod store;
pub mod streaming;
pub mod codec;
pub mod proto;

pub use crate::address::*;
pub use crate::context::*;
pub use crate::height::*;
pub use crate::proposal::*;
pub use crate::proposal_part::*;
pub use crate::signing::*;
pub use crate::validator_set::*;
pub use crate::value::*;
pub use crate::vote::*;

pub use malachitebft_core_types::LinearTimeouts;
pub use config::BftConfig;
pub use node::run;

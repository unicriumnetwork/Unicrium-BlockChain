//! Ethereum-compatible JSON-RPC server for Unicrium.

pub mod hexfmt;
pub mod logs;
pub mod serialize;
pub mod server;
pub mod subs;

pub use server::{build_module, serve};

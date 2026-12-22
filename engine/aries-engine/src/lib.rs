//! Application support crate for the Aries CLI binary.
//!
//! This crate groups CLI parsing, application configuration, telemetry setup,
//! and command wiring for the `aries` executable.

pub mod app;
pub mod cli;
pub mod config;
pub mod cookie_cache;
mod eval_output;
pub mod fetch_dump;
mod network_trace;
mod robots;
pub mod telemetry;
pub mod tls;

/// Compatibility namespace for callers that used the embedded server through
/// the `aries` support crate before it became an independent crate.
pub mod protocol_server {
    pub use aries_protocol_server::{ProtocolServer, ServerConfig};
}

pub use aries_protocol_server::runtime_thread_budget;

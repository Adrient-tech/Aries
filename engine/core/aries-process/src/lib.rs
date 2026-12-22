//! The Aries process model: sandboxed helper processes next to the browser.
//!
//! - `flags`: the environment switches, with `ARIES_NO_PROCESSES=1` as a kill
//!   switch that restores today's single-process behaviour.
//! - `spawn`: starting `aries --aries-helper=<kind>` with a socket pair, and a
//!   one-request-at-a-time client with restart and give-up rules.
//! - `net`: the network helper (libcurl in its own sandbox).
//! - `renderer`: the renderer-process protocol, shared-memory frames and the
//!   browser's handle to a renderer.
//! - `site`: the site key that decides which renderer a URL belongs to.
//!
//! Credits are in THIRD_PARTY_NOTICES.md (the process split follows the
//! service layout of a BSD-2 reference browser). The helpers are on by default;
//! `ARIES_NO_PROCESSES=1` turns them all off.

pub mod broker;
pub mod flags;
pub mod net;
pub mod renderer;
pub mod site;
pub mod spawn;

pub use spawn::{HELPER_FD, HelperProcess, RpcHelper, Unavailable, spawn_helper, start_spawner};

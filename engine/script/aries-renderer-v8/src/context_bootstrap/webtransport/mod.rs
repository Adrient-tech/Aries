//! `WebTransport` for pages and workers: sessions over HTTP/3 (see the
//! `aries-webtransport` crate), with the streams, datagrams, statistics and
//! send groups of the W3C API. The classes are JavaScript (`webtransport.js`);
//! the only native entry point is `native(op, client, ...)`, handed to that
//! script as a closure argument, so pages never see it. Events come back by
//! polling the native queue from a timer the script owns while a session is open.
//!
//! The existing `WebTransportError` constructor is used for every failure, and the
//! existing `WebTransportBidirectionalStream` / `WebTransportDatagramDuplexStream`
//! constructors keep their identity: the script adds the members to their prototypes
//! and builds instances with `Object.create`.
//!
//! Hook (runtime_state.rs, after `webcodecs::install`; also from the worker
//! global setup, where the CSP and origin come from the worker state):
//! `super::webtransport::install(scope, global, secure_context_available)?;`
//! Cargo: `aries-webtransport = { path = "../../net/aries-webtransport" }`.

mod native;

use anyhow::Result;

/// Installs `WebTransport` and its stream classes on a Window or Worker global.
///
/// `[SecureContext]`: nothing is installed in an insecure context, and nothing
/// when the network crate was built without QUIC or `ARIES_DISABLE_WEBTRANSPORT`
/// is set (the script checks `native('supported')` itself).
pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    secure_context_available: bool,
) -> Result<()> {
    if !secure_context_available || !aries_webtransport::supported() {
        return Ok(());
    }
    // Installed on first use of `WebTransport` or one of its stream classes.
    super::webcodecs::install_lazy_shim(scope, global, super::webcodecs::LAZY_WEBTRANSPORT)
}

/// The native function handed to the lazily installed shim.
pub(in crate::context_bootstrap) fn lazy_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Value>> {
    v8::Function::builder(native::call)
        .length(1)
        .build(scope)
        .map(Into::into)
}

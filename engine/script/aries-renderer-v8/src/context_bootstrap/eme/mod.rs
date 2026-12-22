//! Encrypted Media Extensions: `navigator.requestMediaKeySystemAccess`,
//! `MediaKeySystemAccess`, `MediaKeys`, `MediaKeySession`, `MediaKeyStatusMap`,
//! `MediaKeyMessageEvent`, `MediaEncryptedEvent`, `HTMLMediaElement.setMediaKeys`
//! and the `encrypted` / `waitingforkey` events.
//!
//! Key systems: the open Clear Key system works out of the box. **Widevine is
//! not available** (it needs Google's licence and the proprietary CDM binary).
//! A licensed module implements `aries_eme::CdmFactory` and
//! `aries_eme::ContentDecryptionModule` and calls `aries_eme::register_factory`
//! at start-up; this layer then offers it with no change.
//!
//! The script (`eme.js`) wraps `SourceBuffer.prototype.appendBuffer`: bytes appended
//! to a source buffer of an element that has `MediaKeys` are passed through the
//! Common Encryption decryptor first (fMP4 `cenc`, `cens`, `cbc1`, `cbcs`). An
//! append waits (and `waitingforkey` fires) until the license delivers the key.
//!
//! Hook (runtime_state.rs, after `webtransport::install`, secure contexts only):
//! `super::eme::install(scope, global, secure_context_available)?;`
//! Cargo: `aries-eme = { path = "../../media/aries-eme" }`.

mod native;

use anyhow::{Result, anyhow};

pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    secure_context_available: bool,
) -> Result<()> {
    // EME is [SecureContext].
    if !secure_context_available {
        return Ok(());
    }
    let function = v8::Function::builder(native::call)
        .length(1)
        .build(scope)
        .ok_or_else(|| anyhow!("failed to create the EME native function"))?;
    super::webcodecs::run_script_installer(scope, global, include_str!("eme.js"), function.into(), "eme")
}

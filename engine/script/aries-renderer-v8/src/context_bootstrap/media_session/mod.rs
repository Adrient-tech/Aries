//! Media Session API for pages, exported to the desktop through MPRIS.
//!
//! The engine already has `navigator.mediaSession` with `setActionHandler` and
//! `playbackState` (navigator_runtime/media_session.rs, headless). This module
//! adds what is missing (`MediaMetadata`, `mediaSession.metadata`,
//! `setPositionState`) in `media_session.js`, mirrors the session state into
//! `aries_video::mpris`, and runs desktop commands (media keys, `playerctl`)
//! through the page's registered handlers. When the page registered no handler,
//! play/pause/stop/seek act on the page's media element, as a browser would.

#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
mod native;

/// Installs the Media Session additions on a Window global.
///
/// Hook (runtime_state.rs, after `media_recorder::install`):
/// `super::media_session::install(scope, global)?;`
/// Without `media-ext` the script still installs `MediaMetadata` and the
/// getters; only the desktop export is absent.
pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
) -> anyhow::Result<()> {
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    let native: v8::Local<'s, v8::Value> = v8::Function::builder(native::call)
        .length(1)
        .build(scope)
        .ok_or_else(|| anyhow::anyhow!("failed to create the MediaSession native function"))?
        .into();
    #[cfg(not(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    )))]
    let native: v8::Local<'s, v8::Value> = v8::null(scope).into();
    super::webcodecs::run_script_installer(
        scope,
        global,
        include_str!("media_session.js"),
        native,
        "media_session",
    )
}

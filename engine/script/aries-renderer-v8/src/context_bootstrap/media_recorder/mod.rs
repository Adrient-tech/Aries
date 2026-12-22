//! `MediaRecorder` for pages. The class is JavaScript (`media_recorder.js`);
//! encoding and muxing happen in `aries_video::recorder` (WebM / fragmented MP4).
//! Same shape as `webcodecs`: one native function handed to the script as a
//! closure argument. Canvas capture tracks are read through `track.canvas`;
//! other tracks need `MediaStreamTrackProcessor` (camera/microphone, W5).

#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
mod native;

/// Installs `MediaRecorder` on a Window global.
///
/// Hook (runtime_state.rs, after `webcodecs::install`):
/// `super::media_recorder::install(scope, global, secure_context_available)?;`
/// MediaRecorder is available in insecure contexts too, so the flag is unused.
#[allow(unused_variables)]
pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    secure_context_available: bool,
) -> anyhow::Result<()> {
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    {
        // Installed on first use of `MediaRecorder`.
        super::webcodecs::install_lazy_shim(scope, global, super::webcodecs::LAZY_MEDIA_RECORDER)?;
    }
    Ok(())
}

/// The native function handed to the lazily installed shim.
#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
pub(in crate::context_bootstrap) fn lazy_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Value>> {
    v8::Function::builder(native::call)
        .length(1)
        .build(scope)
        .map(Into::into)
}

#[cfg(not(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
)))]
pub(in crate::context_bootstrap) fn lazy_native<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Value>> {
    None
}

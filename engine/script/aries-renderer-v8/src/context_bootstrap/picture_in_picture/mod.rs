//! Picture-in-Picture for pages: `HTMLVideoElement.requestPictureInPicture()`,
//! `document.pictureInPictureElement` / `pictureInPictureEnabled` /
//! `exitPictureInPicture()`, `PictureInPictureWindow` and the
//! `enterpictureinpicture` / `leavepictureinpicture` events.
//!
//! The floating window itself belongs to W15. This module only defines the
//! request channel (`channel.rs`): the page asks, the host answers. With no
//! host installed `pictureInPictureEnabled` is false and requests reject with
//! `NotSupportedError`, so nothing pretends to succeed.
//!
//! The directory is named for the feature, but `context_bootstrap.rs` already
//! imports `aries_webapi::picture_in_picture` under the same name; declare this
//! module as `#[path = "picture_in_picture/mod.rs"] mod pip_page;` there.

pub(crate) mod channel;
mod native;

/// Installs the Picture-in-Picture surface on a Window global.
///
/// Hook (runtime_state.rs, after `media_session::install`):
/// `super::pip_page::install(scope, global, secure_context_available)?;`
/// (PiP is `[SecureContext]`; nothing is installed otherwise.)
pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    secure_context_available: bool,
) -> anyhow::Result<()> {
    if !secure_context_available {
        return Ok(());
    }
    let function = v8::Function::builder(native::call)
        .length(1)
        .build(scope)
        .ok_or_else(|| anyhow::anyhow!("failed to create the Picture-in-Picture native function"))?;
    super::webcodecs::run_script_installer(
        scope,
        global,
        include_str!("picture_in_picture.js"),
        function.into(),
        "picture_in_picture",
    )
}

//! The Fullscreen API: `Element.requestFullscreen()`, `Document.exitFullscreen()`,
//! `document.fullscreenElement` / `fullscreenEnabled` / `fullscreen`,
//! `ShadowRoot.fullscreenElement`, the `fullscreenchange` / `fullscreenerror`
//! events, `onfullscreenchange` / `onfullscreenerror`, and the `webkit`-prefixed
//! aliases players still call (`webkitRequestFullscreen`,
//! `webkitExitFullscreen`, `webkitFullscreenElement`,
//! `webkitIsFullScreen`, `webkitfullscreenchange`, ...).
//!
//! The page keeps its own fullscreen element stack (`fullscreen.js`); the
//! native `mark` operation sets the element's DOM flag, which makes
//! `:fullscreen` match. The UA sheet then moves the element into the top
//! layer (`position: fixed`, viewport sized, `::backdrop`). The window
//! hides its tabs and toolbar through `channel::FullscreenHost`.

pub mod channel;
mod native;

pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
) -> anyhow::Result<()> {
    let function = v8::Function::builder(native::call)
        .length(1)
        .build(scope)
        .ok_or_else(|| anyhow::anyhow!("failed to create the fullscreen native function"))?;
    super::webcodecs::run_script_installer(
        scope,
        global,
        include_str!("fullscreen.js"),
        function.into(),
        "fullscreen",
    )
}

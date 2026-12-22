//! WebCodecs for pages: `VideoDecoder`, `VideoEncoder`, `AudioDecoder`,
//! `AudioEncoder` and `ImageDecoder`, backed by the FFmpeg that `aries-video`
//! links (see `aries_video::codecs_api` and `aries_video::encoder`).
//!
//! The classes are written in JavaScript (`webcodecs.js`) on top of the engine's
//! own `VideoFrame`, `AudioData`, `EncodedVideoChunk` and `EncodedAudioChunk`.
//! The only native entry point is one function, `native(op, ...args)`, handed
//! to that script as a closure argument, so pages never see it. Codec work runs
//! on the page thread, in microtasks after the calling script returns.
//!
//! Hook (context_bootstrap.rs / runtime_state.rs): see `install`.

#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
mod native;

use anyhow::{Result, anyhow};

/// Runs `source` (a JS function expression `(function (native, global) {...})`)
/// and calls it with `native` and the global object. Shared by the sibling
/// modules `media_recorder`, `media_session` and `picture_in_picture`.
pub(in crate::context_bootstrap) fn run_script_installer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    source: &str,
    native: v8::Local<'s, v8::Value>,
    what: &str,
) -> Result<()> {
    let script = aries_v8_init::code_cache::compile_bootstrap(scope, what, source)
        .ok_or_else(|| anyhow!("{what}: script does not compile"))?;
    let installer = script
        .run(scope)
        .ok_or_else(|| anyhow!("{what}: script failed to run"))?;
    let installer = v8::Local::<v8::Function>::try_from(installer)
        .map_err(|_| anyhow!("{what}: script is not a function"))?;
    installer
        .call(scope, global.into(), &[native, global.into()])
        .ok_or_else(|| anyhow!("{what}: installer threw"))?;
    Ok(())
}

/// A JavaScript shim installed on first use. Page load does not pay for
/// compiling and running it: each global name it defines starts as a lazy data
/// property, and the first read of any of them runs the whole shim, which
/// replaces every one of those properties with the real constructor.
///
/// Only shims that touch nothing but their own global names can be lazy.
/// Shims that patch existing prototypes or `navigator` (platform APIs, EME,
/// Media Session, picture-in-picture, Speculation Rules) stay eager.
pub(in crate::context_bootstrap) struct LazyShim {
    what: &'static str,
    source: &'static str,
    names: &'static [&'static str],
    /// Private slot on the global marking the shim as run.
    slot: &'static str,
    native: for<'s, 'i> fn(&mut v8::PinScope<'s, 'i>) -> Option<v8::Local<'s, v8::Value>>,
}

pub(in crate::context_bootstrap) const LAZY_WEBCODECS: usize = 0;
pub(in crate::context_bootstrap) const LAZY_MEDIA_RECORDER: usize = 1;
pub(in crate::context_bootstrap) const LAZY_WEBTRANSPORT: usize = 2;

#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
fn webcodecs_native<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::Value>> {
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
fn webcodecs_native<'s>(_scope: &mut v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::Value>> {
    None
}

static LAZY_SHIMS: [LazyShim; 3] = [
    LazyShim {
        what: "webcodecs",
        source: include_str!("webcodecs.js"),
        names: &[
            "VideoDecoder",
            "AudioDecoder",
            "VideoEncoder",
            "AudioEncoder",
            "ImageDecoder",
            "ImageTrack",
            "ImageTrackList",
        ],
        slot: "__ariesLazyWebCodecs",
        native: webcodecs_native,
    },
    LazyShim {
        what: "media_recorder",
        source: include_str!("../media_recorder/media_recorder.js"),
        names: &["MediaRecorder"],
        slot: "__ariesLazyMediaRecorder",
        native: super::media_recorder::lazy_native,
    },
    LazyShim {
        what: "webtransport",
        source: include_str!("../webtransport/webtransport.js"),
        names: &[
            "WebTransport",
            "WebTransportReceiveStream",
            "WebTransportSendStream",
            "WebTransportSendGroup",
        ],
        slot: "__ariesLazyWebTransport",
        native: super::webtransport::lazy_native,
    },
];

/// Defines the global names of shim `index` as lazy data properties.
pub(in crate::context_bootstrap) fn install_lazy_shim<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    index: usize,
) -> Result<()> {
    let shim = LAZY_SHIMS
        .get(index)
        .ok_or_else(|| anyhow!("unknown lazy shim {index}"))?;
    for (name_idx, name) in shim.names.iter().enumerate() {
        let packed = ((index as u32) << 16) | (name_idx as u32);
        let data: v8::Local<'s, v8::Value> =
            v8::Integer::new_from_unsigned(scope, packed).into();
        let key = aries_v8_util::v8_string(scope, name)
            .ok_or_else(|| anyhow!("{}: cannot allocate `{name}`", shim.what))?;
        let getter = v8::Function::builder(lazy_shim_getter)
            .data(data)
            .build(scope)
            .ok_or_else(|| anyhow!("{}: cannot build `{name}` getter", shim.what))?;
        let setter = v8::Function::builder(lazy_shim_setter)
            .data(data)
            .build(scope)
            .ok_or_else(|| anyhow!("{}: cannot build `{name}` setter", shim.what))?;
        let mut desc = v8::PropertyDescriptor::new_from_get_set(getter.into(), setter.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        global
            .define_property(scope, key.into(), &desc)
            .unwrap_or(false)
            .then_some(())
            .ok_or_else(|| anyhow!("{}: failed to define lazy `{name}`", shim.what))?;
    }
    Ok(())
}

fn decode_shim_data(
    scope: &mut v8::PinScope<'_, '_>,
    data: v8::Local<'_, v8::Value>,
) -> Option<(&'static LazyShim, &'static str)> {
    let packed = data.uint32_value(scope)?;
    let shim_idx = (packed >> 16) as usize;
    let name_idx = (packed & 0xffff) as usize;
    let shim = LAZY_SHIMS.get(shim_idx)?;
    let name = *shim.names.get(name_idx)?;
    Some((shim, name))
}

fn lazy_shim_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some((shim, name_str)) = decode_shim_data(scope, args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(name) = aries_v8_util::v8_string(scope, name_str) else {
        return;
    };
    if aries_v8_util::get_private_value(scope, global, shim.slot).is_some() {
        let undef = v8::undefined(scope).into();
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(undef, true);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = global.define_property(scope, name.into(), &desc);
        return;
    }
    let marker = v8::Boolean::new(scope, true).into();
    aries_v8_util::set_private_value(scope, global, shim.slot, marker);
    let installed = {
        let try_catch = std::pin::pin!(v8::TryCatch::new(scope));
        let scope = &mut try_catch.init();
        match (shim.native)(scope) {
            Some(native) => {
                run_script_installer(scope, global, shim.source, native, shim.what).is_ok()
            }
            None => false,
        }
    };
    if !installed {
        tracing::warn!(shim = shim.what, "lazy Web API shim failed to install");
        let undef = v8::undefined(scope).into();
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(undef, true);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = global.define_property(scope, name.into(), &desc);
        return;
    }
    // Return the installed value (if the script didn't define this name, replace with undefined).
    if let Some(value) = global.get(scope, name.into()) {
        rv.set(value);
    }
}

fn lazy_shim_setter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some((_, name_str)) = decode_shim_data(scope, args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(name) = aries_v8_util::v8_string(scope, name_str) else {
        return;
    };
    let mut desc = v8::PropertyDescriptor::new_from_value_writable(args.get(0), true);
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let _ = global.define_property(scope, name.into(), &desc);
}

/// Installs the WebCodecs classes on a Window global.
///
/// Call from `runtime_state.rs`, next to `install_storage_runtime_state`:
/// `super::webcodecs::install(scope, global, secure_context_available)?;`
/// WebCodecs is `[SecureContext]`, so nothing is installed otherwise. Builds
/// without `media-ext` keep the existing "unsupported" shells.
#[allow(unused_variables)]
pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
    secure_context_available: bool,
) -> Result<()> {
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    {
        // MediaCapabilities reports `smooth` / `powerEfficient` from what the
        // GPU really decodes (probed once, on first use, not here).
        aries_webapi::media_capabilities::set_hardware_codec_probe(aries_video::hardware_video_codecs);
        if secure_context_available {
            // Installed on first use of any WebCodecs constructor.
            install_lazy_shim(scope, global, LAZY_WEBCODECS)?;
        }
    }
    Ok(())
}

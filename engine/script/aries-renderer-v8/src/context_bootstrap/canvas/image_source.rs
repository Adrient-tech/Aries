//! Shared CanvasImageSource identity and native pixel snapshots.
use super::backing_store::{canvas_like_origin_clean, canvas_like_pixels_copy};
use crate::{
    context_bootstrap::throw_dom_exception_value, native_bridge::CanvasImageSize,
    web_api_interfaces,
};
use aries_webapi::image_bitmap::image_bitmap_pixels_copy;

pub(in crate::context_bootstrap) struct CanvasImageSource;

impl CanvasImageSource {
    pub(in crate::context_bootstrap) const NAME: &'static str = "CanvasImageSource";

    pub(in crate::context_bootstrap) fn is_instance<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        source: v8::Local<'s, v8::Object>,
    ) -> bool {
        [
            web_api_interfaces::HTMLImageElement::DESCRIPTOR,
            web_api_interfaces::SVGImageElement::DESCRIPTOR,
            web_api_interfaces::HTMLVideoElement::DESCRIPTOR,
            web_api_interfaces::HTMLCanvasElement::DESCRIPTOR,
            web_api_interfaces::OffscreenCanvas::DESCRIPTOR,
            web_api_interfaces::ImageBitmap::DESCRIPTOR,
            web_api_interfaces::VideoFrame::DESCRIPTOR,
        ]
        .iter()
        .any(|interface| interface.is_instance(scope, source))
    }
}

pub(in crate::context_bootstrap) fn image_source_pixels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
    size: CanvasImageSize,
) -> Option<(Vec<u8>, u32, u32)> {
    let (pixels, width, height, origin_clean) = image_source_snapshot(scope, source, size)?;
    if !origin_clean {
        throw_dom_exception_value(
            scope,
            "The image source is not origin-clean.",
            "SecurityError",
        );
        return None;
    }
    Some((pixels, width, height))
}

pub(super) fn image_source_snapshot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
    size: CanvasImageSize,
) -> Option<(Vec<u8>, u32, u32, bool)> {
    if web_api_interfaces::VideoFrame::is_instance(scope, source) {
        return super::super::video_frame::rendered_pixels(scope, source)
            .map(|(bytes, width, height)| (bytes, width, height, true));
    }
    if web_api_interfaces::ImageBitmap::is_instance(scope, source) {
        let pixels = image_bitmap_pixels_copy(scope, source);
        if pixels.is_none() {
            throw_dom_exception_value(scope, "The ImageBitmap is detached.", "InvalidStateError");
        }
        return pixels.map(|(bytes, width, height)| (bytes, width, height, true));
    }
    if web_api_interfaces::HTMLImageElement::is_instance(scope, source)
        || web_api_interfaces::SVGImageElement::is_instance(scope, source)
    {
        let realm = scope.get_current_context();
        let (pixels, _, origin_clean) = image_element_pixels(scope, source, realm, size)?;
        Some((
            pixels.rgba.clone(),
            pixels.width,
            pixels.height,
            origin_clean,
        ))
    } else if web_api_interfaces::HTMLCanvasElement::is_instance(scope, source)
        || web_api_interfaces::OffscreenCanvas::is_instance(scope, source)
    {
        canvas_like_pixels_copy(scope, source).map(|(bytes, width, height)| {
            (
                bytes,
                width,
                height,
                canvas_like_origin_clean(scope, source),
            )
        })
    } else if web_api_interfaces::HTMLVideoElement::is_instance(scope, source) {
        let (frame, origin_clean) = video_element_pixels(scope, source)?;
        Some((frame.rgba.clone(), frame.width, frame.height, origin_clean))
    } else {
        None
    }
}

/// The frame a `<video>` element currently shows, from the same native producer layout paints
/// video boxes with, and whether it is origin-clean. `None` while no frame is available
/// (nothing is drawn, as for a video whose ready state is below HAVE_CURRENT_DATA).
///
/// The media is origin-clean when its current source is same-origin with the caller's
/// document, a `data:`/`blob:`/`file:` URL, or was fetched in CORS mode (`crossorigin`
/// attribute; a failed CORS check never produces frames).
#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
pub(super) fn video_element_pixels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
) -> Option<(std::sync::Arc<aries_image::RgbaImage>, bool)> {
    let (host, handle) =
        crate::native_bridge::node_runtime_and_handle_from_object_or_detached(scope, source)
            .ok()?;
    let host = unsafe { &*host };
    let frame = host.video_full_image(handle)?;
    let element = host
        .dom_host()
        .node(handle)
        .and_then(crate::dom::native::Node::as_element)?;
    let cors = element.has_attribute("crossorigin");
    let src = element.media_current_src().to_owned();
    let origin = canvas_window_origin(scope.get_current_context());
    let clean = cors
        || url::Url::parse(&src).is_ok_and(|url| {
            matches!(url.scheme(), "data" | "blob" | "file")
                || origin.is_some_and(|origin| origin.same_origin_url(&url))
        });
    Some((frame, clean))
}

/// Builds without media support have no video frames.
#[cfg(not(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
)))]
pub(super) fn video_element_pixels<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
    _source: v8::Local<'s, v8::Object>,
) -> Option<(std::sync::Arc<aries_image::RgbaImage>, bool)> {
    None
}

pub(super) fn image_element_pixels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
    realm: v8::Local<'s, v8::Context>,
    size: CanvasImageSize,
) -> Option<(std::sync::Arc<aries_image::RgbaImage>, (f64, f64), bool)> {
    let (host, handle) =
        crate::native_bridge::node_runtime_and_handle_from_object_or_detached(scope, source)
            .ok()?;
    let origin = canvas_window_origin(realm)?;
    let caller = scope
        .get_incumbent_context()
        .unwrap_or_else(|| scope.get_current_context());
    if caller != realm
        && !canvas_window_origin(caller).is_some_and(|caller| caller.same_origin(&origin))
    {
        return None;
    }
    unsafe { &*host }.canvas_image_pixels(handle, &origin, size)
}

fn canvas_window_origin(context: v8::Local<'_, v8::Context>) -> Option<aries_url::WebOrigin> {
    let host = crate::util::context_host_ptr_from_context_slot(context)?;
    let host = unsafe { &*host };
    let identity = host.window_execution_context_identity_for_access_check(context)?;
    if !host.window_execution_context_identity_is_current(identity) {
        return None;
    }
    let origin = host.window_document_origin(identity.dispatch_scope())?;
    Some(aries_url::WebOrigin::from_serialized(&origin))
}

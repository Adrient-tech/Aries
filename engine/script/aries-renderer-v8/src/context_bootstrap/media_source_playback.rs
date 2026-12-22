use bytes::Bytes;
use aries_web_mime::{MediaSourceTracks, media_source_tracks};
use aries_webapi_declare::{WebApiFunctionTemplate, WebApiObject};

use super::media_queries::{
    dispatch_simple_event_target_event, initialize_simple_event_target,
    simple_event_target_handler_getter_callback as handler,
    simple_event_target_handler_setter_callback as set_handler,
};
use crate::document_runtime::DomHandle;
use crate::native_bridge::PageScriptHost;
use crate::util::{
    context_host_ptr_from_global_bridge, get_private_object, get_private_value, set_private_value,
    v8str,
};
use crate::{web_api_interfaces, webidl};

const MEDIA_SOURCE: &str = "__ariesMediaSource";
const ATTACHED: &str = "__ariesMediaSourceVideo";
const ENDED: &str = "__ariesMediaSourceEnded";
const DURATION: &str = "__ariesMediaSourceDuration";
const BUFFERS: &str = "__ariesMediaSourceTrackBuffers";
const SOURCE_BUFFERS: &str = "__ariesMediaSourceBuffers";
const ACTIVE_BUFFERS: &str = "__ariesMediaSourceActiveBuffers";
const UPDATING: &str = "__ariesSourceBufferUpdating";
const OFFSET: &str = "__ariesSourceBufferTimestampOffset";
const TRACKS: &str = "__ariesSourceBufferTracks";
const WINDOW_START: &str = "__ariesSourceBufferWindowStart";
const WINDOW_END: &str = "__ariesSourceBufferWindowEnd";
/// Set by `abort()` while an append runs: its completion fires no events.
const ABORTED: &str = "__ariesSourceBufferAborted";
const MAX_APPEND_BYTES: usize = 128 * 1024 * 1024;

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::MediaSource, enumerable)]
struct SourcePrototype {
    #[webapi(accessor_property, getter = source_state)]
    ready_state: (),
    #[webapi(accessor_property, getter = duration, setter = set_duration)]
    duration: (),
    #[webapi(accessor_property, getter = lists, data = v8str(scope, SOURCE_BUFFERS))]
    source_buffers: (),
    #[webapi(accessor_property, getter = lists, data = v8str(scope, ACTIVE_BUFFERS))]
    active_source_buffers: (),
    #[webapi(accessor_property, getter = handler, setter = set_handler, data = v8str(scope, "onsourceopen"))]
    onsourceopen: (),
    #[webapi(accessor_property, getter = handler, setter = set_handler, data = v8str(scope, "onsourceclose"))]
    onsourceclose: (),
    #[webapi(accessor_property, getter = handler, setter = set_handler, data = v8str(scope, "onsourceended"))]
    onsourceended: (),
    #[webapi(method, length = 1, callback = add_source_buffer)]
    add_source_buffer: (),
    #[webapi(method, length = 0, callback = end_of_stream)]
    end_of_stream: (),
    #[webapi(method, length = 1, callback = remove_source_buffer)]
    remove_source_buffer: (),
    #[webapi(method, length = 2, callback = set_live_seekable_range)]
    set_live_seekable_range: (),
    #[webapi(method, length = 0, callback = clear_live_seekable_range)]
    clear_live_seekable_range: (),
}

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::SourceBuffer, enumerable)]
struct BufferPrototype {
    #[webapi(accessor_property, getter = updating)]
    updating: (),
    #[webapi(accessor_property, getter = buffered)]
    buffered: (),
    #[webapi(accessor_property, getter = timestamp_offset, setter = set_timestamp_offset)]
    timestamp_offset: (),
    #[webapi(accessor_property, getter = handler, setter = set_handler, data = v8str(scope, "onupdatestart"))]
    onupdatestart: (),
    #[webapi(accessor_property, getter = handler, setter = set_handler, data = v8str(scope, "onupdate"))]
    onupdate: (),
    #[webapi(accessor_property, getter = handler, setter = set_handler, data = v8str(scope, "onupdateend"))]
    onupdateend: (),
    #[webapi(accessor_property, getter = handler, setter = set_handler, data = v8str(scope, "onerror"))]
    onerror: (),
    #[webapi(accessor_property, getter = buffer_mode)]
    mode: (),
    #[webapi(accessor_property, getter = window_start, setter = set_window_start)]
    append_window_start: (),
    #[webapi(accessor_property, getter = window_end, setter = set_window_end)]
    append_window_end: (),
    #[webapi(method, length = 1, callback = append_buffer)]
    append_buffer: (),
    #[webapi(method, length = 2, callback = remove)]
    remove: (),
    #[webapi(method, length = 0, callback = abort)]
    abort: (),
    #[webapi(method, length = 1, callback = change_type)]
    change_type: (),
}

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::SourceBufferList, enumerable)]
struct ListPrototype {
    #[webapi(accessor_property, getter = list_length)]
    length: (),
    #[webapi(intrinsic_data_property = v8::Intrinsic::ArrayProtoValues, symbol = "iterator")]
    iterator: (),
}

#[derive(WebApiObject)]
#[webapi(interface = web_api_interfaces::SourceBuffer, require_prototype)]
struct BufferObject<'s> {
    #[webapi(slot = MEDIA_SOURCE)]
    source: v8::Local<'s, v8::Object>,
}

#[derive(WebApiObject)]
#[webapi(interface = web_api_interfaces::SourceBufferList, require_prototype)]
struct ListObject<'s> {
    #[webapi(slot = MEDIA_SOURCE)]
    source: v8::Local<'s, v8::Object>,
}

#[derive(webidl::WebIdlArgs)]
#[webidl(prefix = "MediaSource.addSourceBuffer")]
struct AddSourceBufferArgs {
    #[webidl(required, name = "type")]
    media_type: String,
}

#[derive(webidl::WebIdlArgs)]
#[webidl(prefix = "SourceBuffer.appendBuffer")]
struct AppendBufferArgs<'s> {
    #[webidl(required, converter = "raw")]
    data: v8::Local<'s, v8::Value>,
}

pub(crate) fn media_source_constructor_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let source = args.this();
    initialize_simple_event_target(scope, source);
    set_flag(scope, source, MEDIA_SOURCE, true);
    rv.set(source.into());
}

pub(super) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    name: &str,
) {
    match name {
        "MediaSource" => SourcePrototype::initialize_prototype_template(
            scope,
            template.prototype_template(scope),
        ),
        "SourceBuffer" => BufferPrototype::initialize_prototype_template(
            scope,
            template.prototype_template(scope),
        ),
        "SourceBufferList" => {
            ListPrototype::initialize_prototype_template(scope, template.prototype_template(scope))
        }
        _ => {}
    }
}

fn target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> v8::Local<'s, v8::Object> {
    aries_webapi_declare::web_api_object_target(scope, object)
        .expect("validated media-source receiver")
}

pub(super) fn media_source_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    let object = aries_webapi_declare::web_api_object_target(scope, object)?;
    flag(scope, object, MEDIA_SOURCE).then_some(object)
}

pub(crate) fn attached_media<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
) -> Option<DomHandle> {
    let value = get_private_value(scope, source, ATTACHED)?;
    let index = v8::Local::<v8::Number>::try_from(value).ok()?.value();
    Some(DomHandle::new(index as usize))
}

pub(crate) fn attach(
    scope: &mut v8::PinScope<'_, '_>,
    source: v8::Local<'_, v8::Object>,
    media: DomHandle,
) {
    let index = v8::Number::new(scope, media.index() as f64);
    set_private_value(scope, source, ATTACHED, index.into());
}

pub(crate) fn detach(scope: &mut v8::PinScope<'_, '_>, source: v8::Local<'_, v8::Object>) {
    let undefined = v8::undefined(scope);
    for key in [ATTACHED, ENDED, DURATION, BUFFERS] {
        set_private_value(scope, source, key, undefined.into());
    }
}

pub(crate) fn publish_duration(
    scope: &mut v8::PinScope<'_, '_>,
    source: v8::Local<'_, v8::Object>,
    value: f64,
) {
    let value = v8::Number::new(scope, value);
    set_private_value(scope, source, DURATION, value.into());
}

pub(crate) fn set_updating(
    scope: &mut v8::PinScope<'_, '_>,
    buffer: v8::Local<'_, v8::Object>,
    updating: bool,
) {
    set_flag(scope, buffer, UPDATING, updating);
}

pub(crate) fn dispatch_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &'static str,
) {
    if let Some(event) =
        crate::native_bridge::element::construct_simple_event(scope, name, false, false, false)
    {
        dispatch_simple_event_target_event(scope, object, name, event);
    }
}

fn set_flag(
    scope: &mut v8::PinScope<'_, '_>,
    object: v8::Local<'_, v8::Object>,
    key: &'static str,
    value: bool,
) {
    let value = v8::Boolean::new(scope, value);
    set_private_value(scope, object, key, value.into());
}

fn flag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> bool {
    get_private_value(scope, object, key).is_some_and(|value| value.is_true())
}

fn state<'s>(scope: &mut v8::PinScope<'s, '_>, source: v8::Local<'s, v8::Object>) -> &'static str {
    if source_attachment(scope, source).is_none() {
        "closed"
    } else if flag(scope, source, ENDED) {
        "ended"
    } else {
        "open"
    }
}

fn source_attachment<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
) -> Option<(*mut PageScriptHost, DomHandle)> {
    let media = attached_media(scope, source)?;
    let host = context_host_ptr_from_global_bridge(scope)?;
    unsafe { &*host }
        .owns_media_source(scope, media, source)
        .then_some((host, media))
}

fn source_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let source = target(scope, args.this());
    let state = state(scope, source);
    rv.set(v8str(scope, state).into());
}

fn duration<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let source = target(scope, args.this());
    let duration = get_private_value(scope, source, DURATION)
        .and_then(|value| value.number_value(scope))
        .unwrap_or(f64::NAN);
    rv.set_double(duration);
}

fn set_duration<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some(value) = args.get(0).number_value(scope) else {
        return;
    };
    if value.is_nan() || value < 0.0 {
        return crate::util::throw_type_error(scope, "MediaSource duration must be nonnegative.");
    }
    let source = target(scope, args.this());
    let Some((host, media)) = open_source(scope, source) else {
        return;
    };
    publish_duration(scope, source, value);
    unsafe { &mut *host }.set_media_source_duration(media, value);
}

fn open_source<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
) -> Option<(*mut PageScriptHost, DomHandle)> {
    if !flag(scope, source, ENDED)
        && let Some(attachment) = source_attachment(scope, source)
    {
        return Some(attachment);
    }
    invalid_state(scope);
    None
}

fn invalid_state(scope: &mut v8::PinScope<'_, '_>) {
    super::constructors::throw_dom_exception_value(
        scope,
        "The MediaSource or SourceBuffer is unavailable.",
        "InvalidStateError",
    );
}

fn add_source_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some(parsed) = webidl::parse_args::<AddSourceBufferArgs>(scope, &args) else {
        return;
    };
    if parsed.media_type.is_empty() {
        return crate::util::throw_type_error(scope, "The SourceBuffer media type is empty.");
    }
    if std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
        eprintln!("[media] addSourceBuffer({})", parsed.media_type);
    }
    let Some(tracks) = media_source_tracks(
        &parsed.media_type,
        aries_webapi::media_source::SUPPORTS_MSE_AAC,
    ) else {
        return super::constructors::throw_dom_exception_value(
            scope,
            "This SourceBuffer media type is unsupported.",
            "NotSupportedError",
        );
    };
    let source = target(scope, args.this());
    let Some((host, media)) = open_source(scope, source) else {
        return;
    };
    if !unsafe { &mut *host }.add_media_source_tracks(media, tracks) {
        return super::constructors::throw_dom_exception_value(
            scope,
            "The MediaSource already has a buffer for these tracks.",
            "QuotaExceededError",
        );
    }
    let Some(context) = source.get_creation_context(scope) else {
        return;
    };
    let scope = &mut v8::ContextScope::new(scope, context);
    let Ok(buffer) = BufferObject::new(source).bind(scope) else {
        return;
    };
    initialize_simple_event_target(scope, buffer);
    let track_code = v8::Integer::new(
        scope,
        match tracks {
            MediaSourceTracks::Video => 1,
            MediaSourceTracks::Audio => 2,
            MediaSourceTracks::VideoAndAudio => 3,
        },
    );
    set_private_value(scope, buffer, TRACKS, track_code.into());
    let buffers = source_buffers(scope, source).unwrap_or_else(|| {
        let buffers = v8::Array::new(scope, 0);
        set_private_value(scope, source, BUFFERS, buffers.into());
        buffers
    });
    buffers.set_index(scope, buffers.length(), buffer.into());
    rv.set(buffer.into());
}

fn end_of_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let source = target(scope, args.this());
    let Some((host, media)) = open_source(scope, source) else {
        return;
    };
    if source_buffers(scope, source).is_some_and(|buffers| {
        (0..buffers.length()).any(|index| {
            buffer_at(scope, buffers, index).is_some_and(|buffer| flag(scope, buffer, UPDATING))
        })
    }) {
        return invalid_state(scope);
    }
    if let Some(duration) = unsafe { &mut *host }.end_media_source(scope, media) {
        set_flag(scope, source, ENDED, true);
        publish_duration(scope, source, duration);
    } else {
        invalid_state(scope);
    }
}

fn lists<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let source = target(scope, args.this());
    let key = args.data().to_rust_string_lossy(scope);
    if let Some(list) = get_private_object(scope, source, &key) {
        rv.set(list.into());
        return;
    }
    let Some(context) = source.get_creation_context(scope) else {
        return;
    };
    let scope = &mut v8::ContextScope::new(scope, context);
    let template = v8::ObjectTemplate::new(scope);
    template.set_indexed_property_handler(
        v8::IndexedPropertyHandlerConfiguration::new()
            .getter(index)
            .query(query_index),
    );
    let Some(list) = template.new_instance(scope) else {
        return;
    };
    if ListObject::new(source).bind_into(scope, list).is_err() {
        return;
    }
    initialize_simple_event_target(scope, list);
    set_private_value(scope, source, &key, list.into());
    rv.set(list.into());
}

fn source_buffers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Object>,
) -> Option<v8::Local<'s, v8::Array>> {
    get_private_object(scope, source, BUFFERS)?.try_into().ok()
}

fn buffer_at<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    buffers: v8::Local<'s, v8::Array>,
    index: u32,
) -> Option<v8::Local<'s, v8::Object>> {
    let value = buffers.get_index(scope, index)?;
    value.try_into().ok()
}

fn list_buffers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: v8::Local<'s, v8::Object>,
) -> Option<v8::Local<'s, v8::Array>> {
    let source = get_private_object(scope, list, MEDIA_SOURCE)?;
    source_buffers(scope, source)
}

fn list_length<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let list = target(scope, args.this());
    rv.set_uint32(list_buffers(scope, list).map_or(0, |buffers| buffers.length()));
}

fn index<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) -> v8::Intercepted {
    if let Some(buffers) = list_buffers(scope, args.holder())
        && let Some(buffer) = buffer_at(scope, buffers, index)
    {
        rv.set(buffer.into());
        v8::Intercepted::kYes
    } else {
        v8::Intercepted::kNo
    }
}

fn query_index<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Integer>,
) -> v8::Intercepted {
    if list_buffers(scope, args.holder()).is_some_and(|buffers| index < buffers.length()) {
        rv.set_int32(v8::PropertyAttribute::READ_ONLY.as_u32() as i32);
        v8::Intercepted::kYes
    } else {
        v8::Intercepted::kNo
    }
}

fn updating<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let buffer = target(scope, args.this());
    rv.set_bool(flag(scope, buffer, UPDATING));
}

fn buffer_attachment<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    buffer: v8::Local<'s, v8::Object>,
) -> Option<(*mut PageScriptHost, DomHandle, v8::Local<'s, v8::Object>)> {
    let source = get_private_object(scope, buffer, MEDIA_SOURCE)?;
    if let Some(buffers) = source_buffers(scope, source)
        && (0..buffers.length()).any(|index| buffer_at(scope, buffers, index) == Some(buffer))
        && let Some((host, media)) = source_attachment(scope, source)
    {
        return Some((host, media, source));
    }
    invalid_state(scope);
    None
}

fn buffer_tracks<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    buffer: v8::Local<'s, v8::Object>,
) -> MediaSourceTracks {
    match get_private_value(scope, buffer, TRACKS).and_then(|value| value.uint32_value(scope)) {
        Some(1) => MediaSourceTracks::Video,
        Some(2) => MediaSourceTracks::Audio,
        Some(3) => MediaSourceTracks::VideoAndAudio,
        _ => unreachable!("attached SourceBuffer must have a track type"),
    }
}

fn buffered<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let buffer = target(scope, args.this());
    let Some((host, media, _)) = buffer_attachment(scope, buffer) else {
        return;
    };
    let ranges = unsafe { &*host }.media_source_buffered(media, buffer_tracks(scope, buffer));
    rv.set(super::new_time_ranges_value(scope, &ranges).into());
}

fn offset<'s>(scope: &mut v8::PinScope<'s, '_>, buffer: v8::Local<'s, v8::Object>) -> f64 {
    get_private_value(scope, buffer, OFFSET)
        .and_then(|value| value.number_value(scope))
        .unwrap_or(0.0)
}

fn timestamp_offset<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let buffer = target(scope, args.this());
    rv.set_double(offset(scope, buffer));
}

fn set_timestamp_offset<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let value = match webidl::convert::<webidl::Double>(
        scope,
        args.get(0),
        webidl::Context::member("SourceBuffer", "timestampOffset"),
    ) {
        Ok(value) => value.0,
        Err(error) => return webidl::throw_error(scope, &error),
    };
    let buffer = target(scope, args.this());
    if buffer_attachment(scope, buffer).is_none() {
        return;
    }
    if flag(scope, buffer, UPDATING) {
        return invalid_state(scope);
    }
    let value = v8::Number::new(scope, value);
    set_private_value(scope, buffer, OFFSET, value.into());
}

fn append_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some(parsed) = webidl::parse_args::<AppendBufferArgs>(scope, &args) else {
        return;
    };
    let data = match webidl::convert::<webidl::NonSharedBufferSource>(
        scope,
        parsed.data,
        webidl::Context::member("SourceBuffer", "appendBuffer"),
    ) {
        Ok(data) => data,
        Err(error) => return webidl::throw_error(scope, &error),
    };
    let buffer = target(scope, args.this());
    let Some((host, media, source)) = buffer_attachment(scope, buffer) else {
        return;
    };
    if state(scope, source) != "open" || flag(scope, buffer, UPDATING) {
        return invalid_state(scope);
    }
    let value = parsed.data;
    let len = v8::Local::<v8::ArrayBuffer>::try_from(value).map_or_else(
        |_| v8::Local::<v8::ArrayBufferView>::try_from(value).map_or(0, |view| view.byte_length()),
        |buffer| buffer.byte_length(),
    );
    if len > MAX_APPEND_BYTES {
        return super::constructors::throw_dom_exception_value(
            scope,
            "The SourceBuffer limit was exceeded.",
            "QuotaExceededError",
        );
    }
    // No copy on the page thread: the bytes keep the ArrayBuffer's backing
    // store alive and the decoder thread parses them (`shared_buffer.rs`).
    let bytes = super::shared_buffer::bytes_of(scope, &data)
        .unwrap_or_else(|| Bytes::from(data.to_vec(scope)));
    let offset = offset(scope, buffer);
    let tracks = buffer_tracks(scope, buffer);
    if unsafe { &mut *host }.append_media_source_buffer(scope, media, buffer, tracks, bytes, offset)
    {
        set_updating(scope, buffer, true);
    } else {
        invalid_state(scope);
    }
}

fn buffer_mode<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    rv.set(v8str(scope, "segments").into());
}

fn window_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    buffer: v8::Local<'s, v8::Object>,
    key: &str,
    default: f64,
) -> f64 {
    get_private_value(scope, buffer, key)
        .and_then(|value| value.number_value(scope))
        .unwrap_or(default)
}

fn window_start<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let buffer = target(scope, args.this());
    rv.set_double(window_value(scope, buffer, WINDOW_START, 0.0));
}

fn window_end<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let buffer = target(scope, args.this());
    rv.set_double(window_value(scope, buffer, WINDOW_END, f64::INFINITY));
}

/// `appendWindowStart` / `appendWindowEnd`: frames presented outside the
/// window are dropped by the decoder thread (video up to the next keyframe).
fn set_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    key: &'static str,
) {
    let Some(value) = args.get(0).number_value(scope) else {
        return;
    };
    if value.is_nan() || value < 0.0 {
        return crate::util::throw_type_error(scope, "The append window must be nonnegative.");
    }
    let buffer = target(scope, args.this());
    let Some((host, media, source)) = buffer_attachment(scope, buffer) else {
        return;
    };
    if flag(scope, buffer, UPDATING) {
        return invalid_state(scope);
    }
    let start = if key == WINDOW_START { value } else { window_value(scope, buffer, WINDOW_START, 0.0) };
    let end = if key == WINDOW_END { value } else { window_value(scope, buffer, WINDOW_END, f64::INFINITY) };
    if key == WINDOW_START && value >= end {
        return crate::util::throw_type_error(scope, "appendWindowStart must be less than appendWindowEnd.");
    }
    if key == WINDOW_END && value <= start {
        return crate::util::throw_type_error(scope, "appendWindowEnd must be greater than appendWindowStart.");
    }
    let _ = source;
    let number = v8::Number::new(scope, value);
    set_private_value(scope, buffer, key, number.into());
    let tracks = buffer_tracks(scope, buffer);
    unsafe { &mut *host }.set_media_source_append_window(media, tracks, start, end);
}

fn set_window_start<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    set_window(scope, args, WINDOW_START);
}

fn set_window_end<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    set_window(scope, args, WINDOW_END);
}

/// `SourceBuffer.remove(start, end)`: frees the packets and decoded sound of
/// a time range. Players call it to evict played data and when `appendBuffer`
/// throws `QuotaExceededError`.
fn remove<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let start = args.get(0).number_value(scope).unwrap_or(f64::NAN);
    let end = args.get(1).number_value(scope).unwrap_or(f64::NAN);
    if !start.is_finite() || start < 0.0 || end.is_nan() || end <= start {
        return crate::util::throw_type_error(scope, "The SourceBuffer remove range is invalid.");
    }
    let buffer = target(scope, args.this());
    let Some((host, media, source)) = buffer_attachment(scope, buffer) else {
        return;
    };
    if state(scope, source) == "closed" || flag(scope, buffer, UPDATING) {
        return invalid_state(scope);
    }
    let tracks = buffer_tracks(scope, buffer);
    if unsafe { &mut *host }.remove_media_source_buffer(scope, media, buffer, tracks, start, end) {
        set_updating(scope, buffer, true);
    } else {
        invalid_state(scope);
    }
}

/// `SourceBuffer.abort()`: ends a running append at once (`abort`,
/// `updateend`), drops any half-received segment so the next append starts
/// at a segment boundary, and resets the append window. Bytes the decoder
/// thread already parsed stay buffered, as the reset parser loop allows.
fn abort<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let buffer = target(scope, args.this());
    let Some((host, media, source)) = buffer_attachment(scope, buffer) else {
        return;
    };
    if state(scope, source) != "open" {
        return invalid_state(scope);
    }
    let tracks = buffer_tracks(scope, buffer);
    if flag(scope, buffer, UPDATING) {
        set_flag(scope, buffer, ABORTED, true);
        set_updating(scope, buffer, false);
        dispatch_event(scope, buffer, "abort");
        dispatch_event(scope, buffer, "updateend");
    }
    let undefined = v8::undefined(scope);
    for key in [WINDOW_START, WINDOW_END] {
        set_private_value(scope, buffer, key, undefined.into());
    }
    let host = unsafe { &mut *host };
    host.reset_media_source_parser(media, tracks);
    host.set_media_source_append_window(media, tracks, 0.0, f64::INFINITY);
}

/// True once: the append that `abort()` cut short has completed.
pub(crate) fn take_aborted(
    scope: &mut v8::PinScope<'_, '_>,
    buffer: v8::Local<'_, v8::Object>,
) -> bool {
    let aborted = flag(scope, buffer, ABORTED);
    if aborted {
        set_flag(scope, buffer, ABORTED, false);
    }
    aborted
}

/// `SourceBuffer.changeType(type)`: the new type must be supported and keep
/// the same kinds of tracks. The decoder is rebuilt from the next
/// initialization segment (a new generation), so no further state changes.
fn change_type<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let media_type = args.get(0).to_rust_string_lossy(scope);
    if media_type.is_empty() {
        return crate::util::throw_type_error(scope, "The SourceBuffer media type is empty.");
    }
    let Some(tracks) = media_source_tracks(&media_type, aries_webapi::media_source::SUPPORTS_MSE_AAC)
    else {
        return super::constructors::throw_dom_exception_value(
            scope,
            "This SourceBuffer media type is unsupported.",
            "NotSupportedError",
        );
    };
    let buffer = target(scope, args.this());
    if buffer_attachment(scope, buffer).is_none() {
        return;
    }
    if flag(scope, buffer, UPDATING) {
        return invalid_state(scope);
    }
    if tracks != buffer_tracks(scope, buffer) {
        super::constructors::throw_dom_exception_value(
            scope,
            "changeType cannot change the kinds of tracks.",
            "NotSupportedError",
        );
    }
}

fn remove_source_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(buffer) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return crate::util::throw_type_error(
            scope,
            "Failed to execute 'removeSourceBuffer' on 'MediaSource': parameter 1 is not of type 'SourceBuffer'.",
        );
    };
    let Some(buffer) = aries_webapi_declare::web_api_object_target(scope, buffer) else {
        return crate::util::throw_type_error(
            scope,
            "Failed to execute 'removeSourceBuffer' on 'MediaSource': parameter 1 is not of type 'SourceBuffer'.",
        );
    };
    let source = target(scope, args.this());
    let Some(list) = source_buffers(scope, source) else {
        return not_found(scope);
    };
    let Some(position) = (0..list.length()).find(|&index| buffer_at(scope, list, index) == Some(buffer))
    else {
        return not_found(scope);
    };
    if flag(scope, buffer, UPDATING) {
        return invalid_state(scope);
    }
    let tracks = buffer_tracks(scope, buffer);
    if let Some((host, media)) = source_attachment(scope, source) {
        unsafe { &mut *host }.remove_media_source_tracks(media, tracks);
    }
    let remaining = v8::Array::new(scope, 0);
    let mut next = 0;
    for index in 0..list.length() {
        if index != position
            && let Some(other) = list.get_index(scope, index)
        {
            remaining.set_index(scope, next, other);
            next += 1;
        }
    }
    set_private_value(scope, source, BUFFERS, remaining.into());
    let undefined = v8::undefined(scope);
    set_private_value(scope, buffer, MEDIA_SOURCE, undefined.into());
}

fn not_found(scope: &mut v8::PinScope<'_, '_>) {
    super::constructors::throw_dom_exception_value(
        scope,
        "The SourceBuffer is not in this MediaSource.",
        "NotFoundError",
    );
}

/// Live streams: the seekable window is derived from the buffered ranges, so
/// the call is accepted and has no further effect.
fn set_live_seekable_range<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let start = args.get(0).number_value(scope).unwrap_or(f64::NAN);
    let end = args.get(1).number_value(scope).unwrap_or(f64::NAN);
    if start.is_nan() || end.is_nan() || start < 0.0 || start > end {
        return crate::util::throw_type_error(scope, "The live seekable range is invalid.");
    }
    let source = target(scope, args.this());
    let _ = open_source(scope, source);
}

fn clear_live_seekable_range<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let source = target(scope, args.this());
    let _ = open_source(scope, source);
}

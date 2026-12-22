use super::media_queries::{dispatch_simple_event_target_event, simple_object_event_set_handler};
use super::shared::{
    READABLE_STREAM_HWM_SLOT, READABLE_STREAM_PENDING_READS_SLOT,
    SIMPLE_EVENT_TARGET_LISTENERS_SLOT, WRITABLE_STREAM_SINK_SLOT,
    define_non_enumerable_string_property, new_uint8_array_from_bytes,
};
use super::stream_adapter::{
    close_stream, enqueue_chunk, error_stream, error_writable_stream_with_value, stream_slot_array,
    stream_slot_number, stream_slot_object,
};
use crate::{
    blob,
    util::{
        callback_data_index_value, callback_data_item, context_host_ptr_from_global_bridge,
        get_private_value, set_private_value, throw_type_error, v8_string, v8str,
    },
};
use aries_websocket::Event as WebSocketEvent;

const WEBSOCKET_ID_SLOT: &str = "__ariesWebSocketId";
const WEBSOCKET_URL_SLOT: &str = "__ariesWebSocketUrl";
const WEBSOCKET_READY_STATE_SLOT: &str = "__ariesWebSocketReadyState";
const WEBSOCKET_BUFFERED_AMOUNT_SLOT: &str = "__ariesWebSocketBufferedAmount";
const WEBSOCKET_EXTENSIONS_SLOT: &str = "__ariesWebSocketExtensions";
const WEBSOCKET_PROTOCOL_SLOT: &str = "__ariesWebSocketProtocol";
const WEBSOCKET_BINARY_TYPE_SLOT: &str = "__ariesWebSocketBinaryType";
const WEBSOCKET_ONOPEN_SLOT: &str = "__ariesWebSocketOnOpen";
const WEBSOCKET_ONMESSAGE_SLOT: &str = "__ariesWebSocketOnMessage";
const WEBSOCKET_ONERROR_SLOT: &str = "__ariesWebSocketOnError";
const WEBSOCKET_ONCLOSE_SLOT: &str = "__ariesWebSocketOnClose";

const WEBSOCKET_STREAM_URL_SLOT: &str = "__ariesWebSocketStreamUrl";
const WEBSOCKET_STREAM_OPENED_SLOT: &str = "__ariesWebSocketStreamOpened";
const WEBSOCKET_STREAM_CLOSED_SLOT: &str = "__ariesWebSocketStreamClosed";
const WEBSOCKET_STREAM_OPENED_RESOLVER_SLOT: &str = "__ariesWebSocketStreamOpenedResolver";
const WEBSOCKET_STREAM_CLOSED_RESOLVER_SLOT: &str = "__ariesWebSocketStreamClosedResolver";
const WEBSOCKET_STREAM_READABLE_SLOT: &str = "__ariesWebSocketStreamReadable";
const WEBSOCKET_STREAM_WRITABLE_SLOT: &str = "__ariesWebSocketStreamWritable";
const WEBSOCKET_STREAM_ERROR_SLOT: &str = "__ariesWebSocketStreamError";
const WEBSOCKET_STREAM_PROMISE_RESOLVER_SLOT: &str = "__ariesWebSocketStreamPromiseResolver";
const WEBSOCKET_STREAM_SINK_CLOSED_PROMISE_SLOT: &str = "__ariesWebSocketStreamSinkClosedPromise";
const WEBSOCKET_STREAM_PENDING_WRITES_SLOT: &str = "__ariesWebSocketStreamPendingWrites";

const CONNECTING: f64 = 0.0;
const OPEN: f64 = 1.0;
const CLOSING: f64 = 2.0;
const CLOSED: f64 = 3.0;

mod accessors;
mod bindings;
mod constructor;
mod dispatch;
mod events;
mod helpers;
mod methods;
mod payload;
mod realm;
mod stream;

pub(super) use bindings::{install_websocket_bindings, install_websocket_stream_bindings};
pub(super) use constructor::{
    websocket_constructor_callback, websocket_error_constructor_callback,
    websocket_stream_constructor_callback,
};
pub(crate) use dispatch::{WebSocketDispatchResult, dispatch_websocket_event};

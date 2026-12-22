pub(in crate::context_bootstrap) const WINDOW_LOCATION_SLOT: &str = "__ariesWindowLocation";
pub(in crate::context_bootstrap) const WINDOW_LOCATION_HREF_SLOT: &str = "__ariesWindowLocationHref";
pub(in crate::context_bootstrap) const WINDOW_CONSOLE_SLOT: &str = "__ariesWindowConsole";
pub(in crate::context_bootstrap) const WINDOW_ORIGINAL_CONSOLE_SLOT: &str =
    "__ariesWindowOriginalConsole";
pub(in crate::context_bootstrap) const WINDOW_ONERROR_SLOT: &str = "__ariesWindowOnError";
pub(in crate::context_bootstrap) const WINDOW_BODY_ONERROR_COMPILED_SLOT: &str =
    "__ariesWindowBodyOnErrorCompiled";
pub(in crate::context_bootstrap) const WINDOW_ONUNHANDLEDREJECTION_SLOT: &str =
    "__ariesWindowOnUnhandledRejection";
pub(in crate::context_bootstrap) const WINDOW_ONREJECTIONHANDLED_SLOT: &str =
    "__ariesWindowOnRejectionHandled";
pub(in crate::context_bootstrap) const WINDOW_NAVIGATOR_SLOT: &str = "__ariesWindowNavigator";
pub(in crate::context_bootstrap) const WINDOW_EXTERNAL_SLOT: &str = "__ariesWindowExternal";
pub(in crate::context_bootstrap) const NAVIGATOR_RUNTIME_DATA_SLOT: &str =
    "__ariesNavigatorRuntimeData";
pub(in crate::context_bootstrap) const WINDOW_HISTORY_SLOT: &str = "__ariesWindowHistory";
pub(in crate::context_bootstrap) const WINDOW_NAVIGATION_SLOT: &str = "__ariesWindowNavigation";
pub(in crate::context_bootstrap) const WINDOW_SCREEN_SLOT: &str = "__ariesWindowScreen";
pub(in crate::context_bootstrap) const WINDOW_CRYPTO_SLOT: &str = "__ariesWindowCrypto";
pub(in crate::context_bootstrap) const WINDOW_PERFORMANCE_SLOT: &str = "__ariesWindowPerformance";
pub(in crate::context_bootstrap) const WINDOW_VISUAL_VIEWPORT_SLOT: &str =
    "__ariesWindowVisualViewport";
pub(in crate::context_bootstrap) const WINDOW_SPEECH_SYNTHESIS_SLOT: &str =
    "__ariesWindowSpeechSynthesis";
pub(in crate::context_bootstrap) const WINDOW_SCROLL_X_SLOT: &str = "__ariesWindowScrollX";
pub(in crate::context_bootstrap) const WINDOW_SCROLL_Y_SLOT: &str = "__ariesWindowScrollY";
pub(in crate::context_bootstrap) const WINDOW_SELECTION_SLOT: &str = "__ariesWindowSelection";
pub(in crate::context_bootstrap) const WINDOW_LOCAL_STORAGE_SLOT: &str = "__ariesWindowLocalStorage";
pub(in crate::context_bootstrap) const WINDOW_SESSION_STORAGE_SLOT: &str =
    "__ariesWindowSessionStorage";
pub(crate) const WINDOW_CUSTOM_ELEMENTS_SLOT: &str = "__ariesWindowCustomElements";
pub(crate) const WINDOW_NAME_SLOT: &str = "__ariesWindowName";
pub(crate) const CHILD_BROWSING_CONTEXT_HANDLE_SLOT: &str = "__ariesChildBrowsingContextHandle";
pub(in crate::context_bootstrap) const WINDOW_SELF_SLOT: &str = "__ariesWindowSelf";
pub(in crate::context_bootstrap) const WINDOW_PARENT_SLOT: &str = "__ariesWindowParent";
pub(in crate::context_bootstrap) const WINDOW_TOP_SLOT: &str = "__ariesWindowTop";
pub(in crate::context_bootstrap) const WINDOW_FRAMES_SLOT: &str = "__ariesWindowFrames";
// Each SimpleEventTarget stores its own listener registry directly under this key.
pub(crate) use aries_webapi::event_target::SIMPLE_EVENT_TARGET_LISTENERS_SLOT;
pub(in crate::context_bootstrap) const DOM_IMPLEMENTATION_SINGLETON_SLOT: &str =
    "__ariesDOMImplementationSingleton";
pub(in crate::context_bootstrap) const SELECTION_RANGE_SLOT: &str = "__ariesSelectionRange";

pub(in crate::context_bootstrap) const MESSAGE_PORT_PEER_SLOT: &str = "__ariesMessagePortPeer";
pub(in crate::context_bootstrap) const MESSAGE_PORT_ONMESSAGE_HANDLER_SLOT: &str =
    "__lmMessagePortOnmessageHandler";
pub(in crate::context_bootstrap) const MESSAGE_PORT_ONMESSAGEERROR_HANDLER_SLOT: &str =
    "__lmMessagePortOnmessageerrorHandler";
pub(in crate::context_bootstrap) const MESSAGE_PORT_ONCLOSE_HANDLER_SLOT: &str =
    "__lmMessagePortOncloseHandler";
pub(in crate::context_bootstrap) const MESSAGE_PORT_STARTED_SLOT: &str = "__ariesMessagePortStarted";
pub(in crate::context_bootstrap) const MESSAGE_PORT_CLOSED_SLOT: &str = "__ariesMessagePortClosed";
pub(in crate::context_bootstrap) const FILE_READER_PENDING_RESULT_SLOT: &str =
    "__ariesFileReaderPendingResult";
pub(in crate::context_bootstrap) const FILE_READER_PENDING_TOTAL_SLOT: &str =
    "__ariesFileReaderPendingTotal";
pub(in crate::context_bootstrap) const FILE_READER_READ_ID_SLOT: &str = "__ariesFileReaderReadId";
pub(in crate::context_bootstrap) const RESIZE_OBSERVER_CALLBACK_ID_SLOT: &str =
    "__ariesResizeObserverCallbackId";
pub(in crate::context_bootstrap) const RESIZE_OBSERVER_CALLBACK_VALUE_SLOT: &str =
    "__ariesResizeObserverCallbackValue";
pub(in crate::context_bootstrap) const RESIZE_OBSERVER_CALLBACK_RELEVANT_GLOBAL_SLOT: &str =
    "__ariesResizeObserverCallbackRelevantGlobal";
pub(in crate::context_bootstrap) const RESIZE_OBSERVER_CALLBACK_INCUMBENT_GLOBAL_SLOT: &str =
    "__ariesResizeObserverCallbackIncumbentGlobal";
pub(in crate::context_bootstrap) const RESIZE_OBSERVER_TARGETS_SLOT: &str =
    "__ariesResizeObserverTargets";
pub(in crate::context_bootstrap) const RESIZE_OBSERVER_PENDING_TARGETS_SLOT: &str =
    "__ariesResizeObserverPendingTargets";
pub(in crate::context_bootstrap) const RESIZE_OBSERVER_SCHEDULED_SLOT: &str =
    "__ariesResizeObserverScheduled";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_CALLBACK_ID_SLOT: &str =
    "__ariesPerformanceObserverCallbackId";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_CALLBACK_VALUE_SLOT: &str =
    "__ariesPerformanceObserverCallbackValue";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_CALLBACK_RELEVANT_GLOBAL_SLOT: &str =
    "__ariesPerformanceObserverCallbackRelevantGlobal";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_CALLBACK_INCUMBENT_GLOBAL_SLOT: &str =
    "__ariesPerformanceObserverCallbackIncumbentGlobal";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_PENDING_SLOT: &str =
    "__ariesPerformanceObserverPending";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_TYPE_SLOT: &str =
    "__ariesPerformanceObserverType";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_MODE_SLOT: &str =
    "__ariesPerformanceObserverMode";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_ENTRY_TYPES_SLOT: &str =
    "__ariesPerformanceObserverEntryTypes";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_ACTIVE_SLOT: &str =
    "__ariesPerformanceObserverActive";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_SCHEDULED_SLOT: &str =
    "__ariesPerformanceObserverScheduled";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_REQUIRES_DROPPED_ENTRIES_SLOT: &str =
    "__ariesPerformanceObserverRequiresDroppedEntries";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_QUEUE_SLOT: &str =
    "__ariesPerformanceObserverQueue";
pub(in crate::context_bootstrap) const PERFORMANCE_OBSERVER_SUPPORTED_ENTRY_TYPES_SLOT: &str =
    "__ariesPerformanceObserverSupportedEntryTypes";
pub(in crate::context_bootstrap) const PERFORMANCE_ENTRIES_SLOT: &str = "__ariesPerformanceEntries";
pub(in crate::context_bootstrap) use aries_webapi::media_query_list::{
    MEDIA_QUERY_LIST_MEDIA_SLOT, MEDIA_QUERY_LIST_ONCHANGE_SLOT,
};
pub(in crate::context_bootstrap) use aries_webapi::streams::slots::{
    READABLE_STREAM_CONTROLLER_SLOT, READABLE_STREAM_HWM_SLOT, READABLE_STREAM_PENDING_READS_SLOT,
    STREAM_CONTROLLER_ALGORITHMS_SLOT, TRANSFORM_STREAM_READABLE_SLOT,
    TRANSFORM_STREAM_WRITABLE_SLOT, WRITABLE_STREAM_SINK_SLOT,
};

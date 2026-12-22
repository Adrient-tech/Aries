//! Stable facade crate for Aries.
//!
//! This crate is the public entry point for browser runtime APIs such as
//! `runtime`, `page`, `network`, and `protocol_types`, while the heavier
//! implementation now lives in the split internal crates.

mod config;
pub mod cookie_hub;
mod dom;
pub mod download;
pub mod network;
pub mod page;
mod parser;
mod renderer;
pub mod runtime;
mod selector;
pub mod storage;
#[doc(hidden)]
pub mod testing;

/// Ad and tracker blocking shared by every tab.
pub use aries_content_blocker as content_blocker;
pub use aries_page_types as protocol_types;
pub use aries_page_types::{LayoutConfiguration, LayoutPolicy, OptionalResourceFetchMask};
pub use aries_renderer_v8::renderer_output_transport_channel;
/// Window side hand-off of the compositor's root scroll offset to the page.
pub use aries_renderer_v8::post_compositor_root_scroll;
/// Picture-in-Picture: the in-page mini player of this engine process.
pub use aries_renderer_v8::install_in_page_picture_in_picture_host;
pub use aries_renderer_v8::fullscreen_channel;
/// Entry point of the V8 startup snapshot helper process.
pub use aries_renderer_v8::run_snapshot_helper as run_v8_snapshot_helper;
pub use aries_renderer_v8::{
    DiagnosticEvent, DiagnosticSource, DiagnosticsSubscription, ErrorReportOutcome,
    ExceptionOrigin, ProcessEnvironmentOwner,
};
pub use aries_renderer_v8::{
    PageId, RendererBrowserContextRuntimeId, RendererDocumentLifecycleIdentity,
    RendererDocumentTitleChanged, RendererOutputCursor, RendererOutputFence,
    RendererOutputFenceLeaseId, RendererOutputItem, RendererOutputPublication,
    RendererOutputRecord, RendererOutputResidenceIdentity, RendererOutputStreamCloseReason,
    RendererOutputStreamControl, RendererOutputStreamEpoch, RendererOutputStreamIdentity,
    RendererOutputTransportDiagnostics, RendererOutputTransportMessage,
    RendererOutputTransportReceiver, RendererOutputTransportSendError,
    RendererOutputTransportSender, RendererOwnerAction, RendererOwnerLocalHostId,
    RendererOwnerResourceActivitySource, RendererOwnerRuntimeActivitySource,
    RendererProtocolObservation, RendererRuntimeCommandCausalIdentity,
    RendererRuntimeInspectorAsyncCompletion, RendererRuntimeInspectorResponseChannel,
    RendererRuntimeInspectorResponseSender, RendererRuntimeRemoteObjectResolution,
};
#[cfg(feature = "devtools")]
pub use aries_renderer_v8::{
    RendererCdpCall, RendererDevToolsPageCommand, RendererDevToolsPageReply,
    RendererNativeCommandReadyResponse, RendererNativeCommandResponseGuard,
    RendererNativeCommandTerminal, RendererNativeOperation, RendererNativeOperationStep,
    RendererNativeProtocolError, RendererNativeProtocolNotification,
    RendererNativeProtocolResponse, RendererNativeProtocolStateUpdate, RendererOverlayHighlight,
    RendererOverlayNode,
};
pub use aries_renderer_v8::{RendererPageAccessError, RendererPageCommand, RendererPageReply};
#[cfg(feature = "aries")]
pub use aries_renderer_v8::{
    RendererPageNavigationState, RendererViewportCursor, RendererViewportCursorKind,
    RendererViewportEdit, RendererViewportEditAction, RendererViewportEditReply,
    RendererViewportEditor, RendererViewportFrame, RendererViewportNavigation,
    RendererViewportPointerInput, RendererViewportWheelInput, RendererViewportWheelPhase,
};

/// ACE page tasks executed on the renderer owner thread.
#[cfg(feature = "ace-protocol")]
pub use aries_renderer_v8::ace_page_task;

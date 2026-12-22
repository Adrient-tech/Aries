//! Shared libcurl multi scheduler for Aries network requests.

mod dns_adapter;
mod host_resolve;
mod http;
mod network_policy;
mod proxy;
mod runtime;
mod tls;
pub mod websocket;

pub use dns_adapter::CurlDnsResolution;
pub use host_resolve::{HostResolveOverrides, validate_http_host_resolve_entries};
pub use http::priority::{
    BULK_MAX_WAIT, BULK_PRIORITY, CriticalPageLoadGuard, CurlBodyBackpressure,
    PageGateListener, add_page_gate_listener, remove_page_gate_listener, begin_critical_page_load, critical_page_load_snapshot,
    critical_page_loads_in_flight, page_key_for_url,
};
pub use http::{CurlHttpSender, CurlMultiCompletion, CurlMultiJob, CurlOriginKey, CurlSubmitError};
pub use network_policy::NetworkAddressPolicy;
pub use proxy::{
    ConnectionDnsEndpoint, ConnectionEndpointRole, ProxyRoute, ProxyScheme, ProxyTargetResolution,
    SelectedProxy, select_proxy_route, select_proxy_route_with_env,
};
pub use runtime::{CurlMultiRuntime, CurlMultiRuntimeConfig, CurlTransferId};
pub use tls::{CurlTlsConfig, HandshakeCheck, HandshakeEvidence, set_handshake_check};

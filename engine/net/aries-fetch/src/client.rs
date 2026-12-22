use std::{fmt, marker::PhantomData, ops::Deref, rc::Rc, sync::Arc};

use anyhow::{Context, Result};
use aries_cookie_jar::{SharedBrowserCookieStore, StoredCookieSetReport};
use url::Url;

use crate::{
    FetchCancelHandle, FetchConfig, InterceptedResponseKind, NetworkFetchResult, RawResponse,
    Request, Response, StreamingHtmlResponse, StreamingRawResponse,
    client_hints::{ClientHintPreferences, ClientHintResponsePolicy, SharedClientHintPreferences},
    network_fetch_result::{NetworkFetchFailureContext, NetworkObservationRecorder},
    response_effects::{apply_http_response_effects, can_apply_response_effect},
    runtime::{FetchRuntimeHandle, FetchRuntimeJoinReport, FetchRuntimeOwner},
};

/// Cloneable request-side access to a fetch client.
///
/// The semantic thread owner is intentionally absent from this type, so a
/// completion callback may capture a handle without acquiring join ownership.
#[derive(Clone)]
pub struct FetchClientHandle {
    config: FetchConfig,
    cookie_store: SharedBrowserCookieStore,
    client_hint_preferences: SharedClientHintPreferences,
    runtime: FetchRuntimeHandle,
    /// W20: the network helper serving this client's requests, started on
    /// first use when the browser enabled it (`crate::remote`).
    #[cfg(unix)]
    remote: Arc<parking_lot::Mutex<RemoteSlot>>,
}

/// W20: the connection to the network helper, with a restart budget.
#[cfg(unix)]
#[derive(Default)]
struct RemoteSlot {
    connection: Option<Arc<crate::remote::RemoteConnection>>,
    attempts: u32,
}

/// Helper starts per client before requests stay in process for good.
#[cfg(unix)]
const MAX_REMOTE_ATTEMPTS: u32 = 3;

/// Unique structured-concurrency owner for one fetch client.
///
/// This preserves the established `FetchClient::new(...)` construction
/// surface while keeping the semantic thread's join authority out of every
/// cloneable request handle. Deref exposes [`FetchClientHandle`] for ordinary
/// request operations; `clone()` therefore clones only that handle.
pub struct FetchClient {
    handle: FetchClientHandle,
    runtime_owner: FetchRuntimeOwner,
    _thread_affine: PhantomData<Rc<()>>,
}

impl FetchClientHandle {
    /// W20: the live network-helper connection, starting it when needed.
    /// `None`: run in process (service off, unavailable, or out of restarts).
    #[cfg(unix)]
    fn remote_connection(&self) -> Option<Arc<crate::remote::RemoteConnection>> {
        if !crate::remote::enabled() {
            return None;
        }
        let mut slot = self.remote.lock();
        if let Some(connection) = &slot.connection
            && connection.is_alive()
        {
            return Some(connection.clone());
        }
        slot.connection = None;
        if slot.attempts >= MAX_REMOTE_ATTEMPTS {
            return None;
        }
        slot.attempts += 1;
        slot.connection = crate::remote::RemoteConnection::connect(&self.config, &self.cookie_store);
        if slot.connection.is_none() {
            // A configuration the helper cannot serve will not change.
            slot.attempts = MAX_REMOTE_ATTEMPTS;
        }
        slot.connection.clone()
    }

    /// Resolves the host of `url` ahead of the first request, for
    /// `<link rel=dns-prefetch>`, `<link rel=preconnect>` and `Link:` hints.
    /// Never blocks. Ignored for IP literals, non-HTTP URLs and proxied
    /// routes. The warm answer lives in this client's resolver partition.
    ///
    /// libcurl cannot keep a connection ready for a later transfer (a
    /// connect-only connection is excluded from reuse), so a hint warms DNS
    /// only; the TLS and HTTP/2 connection starts with the first request.
    pub fn prefetch_dns(&self, url: &Url) {
        self.runtime.prefetch_dns(url);
    }

    /// `<link rel=preconnect>`: resolves the host and, for HTTPS origins on a
    /// direct route, completes TCP and TLS ahead of the first request. The
    /// negotiated TLS session is resumed by that request. Never blocks.
    pub fn preconnect(&self, url: &Url) {
        self.runtime.preconnect(url);
    }

    /// Prepare resource-dependent request headers before interception or
    /// network admission, after the caller has selected the resource kind.
    pub fn prepare_request(&self, request: &mut Request) {
        // Sites on the HSTS preload list are never contacted over plain http.
        crate::hsts_preload::upgrade_url(&mut request.url);
        request.prepare_accept_header(&self.config);
    }

    /// Creates native WebSockets on this client's HTTP owner and Multi. The
    /// capability does not keep the FetchClient owner alive; shutdown closes
    /// its WebSockets and makes future connection attempts fail.
    pub fn websocket_connector(&self) -> crate::CurlWebSocketConnector {
        self.runtime.websocket_connector()
    }

    /// Materialized text compatibility API.
    ///
    /// Non-auth requests enter the streaming raw transport first and only
    /// materialize at this API boundary. New call sites should prefer
    /// `fetch_raw_stream_with_cancel()` or `fetch_html_stream()` when they can
    /// consume chunks directly.
    pub async fn fetch(&self, request: Request) -> Result<Response> {
        self.fetch_with_cancel(request, FetchCancelHandle::new())
            .await
    }

    /// Materialized raw compatibility API.
    ///
    /// Non-auth requests enter the streaming raw transport first and only
    /// materialize at this API boundary. Auth challenge-response still uses the
    /// buffered libcurl path so intermediate 401/407 bodies are hidden.
    pub async fn fetch_raw(&self, request: Request) -> Result<RawResponse> {
        self.fetch_raw_with_cancel(request, FetchCancelHandle::new())
            .await
    }

    pub async fn fetch_raw_with_cancel(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<RawResponse> {
        if request.auth_requires_buffered_transport() {
            // Digest auth retries are still completed inside libcurl on the
            // buffered path. Keep auth requests there until the raw streaming
            // collector can model intermediate auth challenges without
            // surfacing them as final responses.
            return self
                .runtime
                .submit_auth_raw(request, cancel_handle)?
                .await
                .context("fetch runtime task dropped raw response channel")?;
        }

        let response = self
            .fetch_raw_stream_with_cancel(request, cancel_handle)
            .await?;
        response.into_materialized_raw_response().await
    }

    pub async fn fetch_raw_with_network_metadata(
        &self,
        request: Request,
    ) -> Result<NetworkFetchResult<RawResponse>> {
        self.fetch_raw_with_cancel_and_network_metadata(request, FetchCancelHandle::new())
            .await
    }

    pub async fn fetch_raw_with_cancel_and_network_metadata(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<NetworkFetchResult<RawResponse>> {
        let recorder = NetworkObservationRecorder::default();
        let request = request.with_network_observation_recorder(recorder.clone());
        network_fetch_result_from_result(
            self.fetch_raw_with_cancel(request, cancel_handle).await,
            recorder,
        )
    }

    pub async fn fetch_raw_stream_with_cancel(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<StreamingRawResponse> {
        let body_observer = request.body_chunk_observer().cloned();
        #[cfg(unix)]
        let request = match self.remote_connection() {
            Some(connection) => match connection.raw_stream(request, cancel_handle.clone()).await {
                Ok(result) => {
                    return result.map(|response| response.with_body_chunk_observer(body_observer));
                }
                Err(request) => request,
            },
            None => request,
        };
        self.fetch_raw_stream_local(request, cancel_handle)
            .await
            .map(|response| response.with_body_chunk_observer(body_observer))
    }

    /// The in-process transport (also what the network helper itself runs).
    pub(crate) async fn fetch_raw_stream_local(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<StreamingRawResponse> {
        self.runtime
            .submit_raw_stream(request, cancel_handle)?
            .into_response()
            .await
    }

    /// Streams a local file URL that the caller has authorized, using the
    /// configured response size limit.
    pub async fn fetch_authorized_file_stream(
        &self,
        url: url::Url,
        cancel_handle: FetchCancelHandle,
    ) -> Result<StreamingRawResponse> {
        crate::file_loader::stream_file(url, self.config.http_max_response_size(), cancel_handle)
            .await
    }

    pub async fn fetch_raw_stream_with_cancel_and_network_metadata(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<NetworkFetchResult<StreamingRawResponse>> {
        let recorder = NetworkObservationRecorder::default();
        let request = request.with_network_observation_recorder(recorder.clone());
        network_fetch_result_from_result(
            self.fetch_raw_stream_with_cancel(request, cancel_handle)
                .await,
            recorder,
        )
    }

    pub async fn fetch_with_cancel(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<Response> {
        #[cfg(unix)]
        let request = if !request.auth_requires_buffered_transport() && !request.transport_follows_redirects() {
            match self.remote_connection() {
                Some(connection) => match connection.buffered(request, cancel_handle.clone()).await {
                    Ok(result) => return result,
                    Err(request) => request,
                },
                None => request,
            }
        } else {
            request
        };
        self.fetch_with_cancel_inner(request, cancel_handle, false).await
    }

    /// The in-process buffered path (what the network helper runs).
    pub(crate) async fn fetch_with_cancel_local(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<Response> {
        self.fetch_with_cancel_inner(request, cancel_handle, true).await
    }

    async fn fetch_with_cancel_inner(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
        local: bool,
    ) -> Result<Response> {
        if request.auth_requires_buffered_transport() || !request.transport_follows_redirects() {
            // Auth retries still need the buffered libcurl path so
            // intermediate 401/407 challenge bodies are not exposed as final
            // streaming responses. Manual redirect callers also need the
            // intermediate 3xx response before any raw streaming body starts.
            return self
                .runtime
                .submit_with_cancel(request, cancel_handle)?
                .await
                .context("fetch runtime task dropped response channel")?;
        }

        let response = if local {
            self.fetch_raw_stream_local(request, cancel_handle).await?
        } else {
            self.fetch_raw_stream_with_cancel(request, cancel_handle).await?
        };
        response.into_lossy_materialized_text_response().await
    }

    pub async fn fetch_with_cancel_and_network_metadata(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
    ) -> Result<NetworkFetchResult<Response>> {
        let recorder = NetworkObservationRecorder::default();
        let request = request.with_network_observation_recorder(recorder.clone());
        network_fetch_result_from_result(
            self.fetch_with_cancel(request, cancel_handle).await,
            recorder,
        )
    }

    pub fn fetch_with_cancel_callback<F>(
        &self,
        request: Request,
        cancel_handle: FetchCancelHandle,
        callback: F,
    ) -> Result<()>
    where
        F: FnOnce(Result<Response>) + Send + 'static,
    {
        #[cfg(unix)]
        let (request, callback): (Request, Box<dyn FnOnce(Result<Response>) + Send>) =
            match self.remote_connection() {
                Some(connection) => {
                    match connection.buffered_with_callback(request, cancel_handle.clone(), Box::new(callback)) {
                        Ok(()) => return Ok(()),
                        Err(returned) => returned,
                    }
                }
                None => (request, Box::new(callback)),
            };
        #[cfg(not(unix))]
        let callback: Box<dyn FnOnce(Result<Response>) + Send> = Box::new(callback);
        self.runtime
            .submit_with_cancel_callback(request, cancel_handle, callback)
    }

    pub async fn fetch_html_stream(&self, request: Request) -> Result<StreamingHtmlResponse> {
        #[cfg(unix)]
        let request = match self.remote_connection() {
            Some(connection) => match connection.html_stream(request).await {
                Ok(result) => return result,
                Err(request) => request,
            },
            None => request,
        };
        self.fetch_html_stream_local(request).await
    }

    /// The in-process HTML stream (what the network helper runs).
    pub(crate) async fn fetch_html_stream_local(&self, request: Request) -> Result<StreamingHtmlResponse> {
        self.runtime
            .submit_html_stream(request)?
            .into_response()
            .await
    }

    pub fn user_agent(&self) -> &str {
        self.config.user_agent()
    }

    pub fn browser_identity(&self) -> &aries_browser_profile::BrowserIdentityProfile {
        self.config.browser_identity()
    }

    pub fn matches_config(&self, config: &FetchConfig) -> bool {
        &self.config == config
    }

    pub fn web_security_disabled(&self) -> bool {
        self.config.web_security_disabled()
    }
    pub fn http_proxy(&self) -> Option<&str> {
        self.config.http_proxy()
    }

    pub fn http_host_resolve(&self) -> &[String] {
        self.config.http_host_resolve()
    }

    pub fn http_no_proxy(&self) -> Option<&str> {
        self.config.http_no_proxy()
    }

    pub fn proxy_bearer_token(&self) -> Option<&str> {
        self.config.proxy_bearer_token()
    }

    pub fn tls_verify_host(&self) -> bool {
        self.config.tls_verify_host()
    }

    pub fn local_file_policy(&self) -> aries_url_policy::LocalFilePolicy {
        self.config.local_file_policy()
    }

    pub fn tls_config(&self) -> &aries_curl::CurlTlsConfig {
        self.config.tls_config()
    }

    pub fn request_timeout_ms(&self) -> u64 {
        self.config.request_timeout_ms()
    }

    pub fn cookie_store(&self) -> SharedBrowserCookieStore {
        Arc::clone(&self.cookie_store)
    }

    /// Apply newly supplied HTTP headers from a browser interception. Call
    /// before delivery or redirect handling, once for each supplied response.
    pub fn apply_intercepted_response_effects(
        &self,
        request: impl FnOnce() -> Request,
        response_url: &Url,
        status: u16,
        headers: &[(String, Vec<u8>)],
        kind: InterceptedResponseKind<'_>,
    ) -> Result<Vec<StoredCookieSetReport>> {
        if !matches!(response_url.scheme(), "http" | "https")
            || ((100..200).contains(&status) && status != 101)
        {
            return Ok(Vec::new());
        }
        let headers = kind.effect_headers(headers);
        if !headers
            .iter()
            .any(|(name, _)| can_apply_response_effect(name))
        {
            return Ok(Vec::new());
        }
        let request = request();
        let cookie_context = request
            .allows_credentials_for_url(response_url)
            .then(|| request.network_cookie_context());
        let client_hint_policy = ClientHintResponsePolicy::for_intercepted_response(
            &self.client_hint_preferences,
            &request,
        );
        Ok(apply_http_response_effects(
            &self.cookie_store,
            response_url,
            &headers,
            cookie_context.as_ref(),
            Some(&client_hint_policy),
        )?
        .cookie_set_reports)
    }

    /// Idempotently asks the semantic owner to stop without joining it.
    /// Structured owner roots use this when the last external runtime lease is
    /// released; only [`FetchClient`] may subsequently join.
    pub fn request_shutdown(&self) {
        self.runtime.request_shutdown();
    }

    #[cfg(test)]
    pub(crate) fn runtime_owner_count_for_testing(&self) -> usize {
        self.runtime.owner_count_for_testing()
    }
}

impl FetchClient {
    pub fn new(config: &FetchConfig, cookie_store: SharedBrowserCookieStore) -> Self {
        if let Err(error) = crate::blocking::trim_http_cache(config) {
            tracing::debug!("failed to trim HTTP cache during fetch client startup: {error}");
        }
        let client_hint_preferences =
            Arc::new(parking_lot::Mutex::new(ClientHintPreferences::default()));
        let runtime_owner = FetchRuntimeOwner::new_with_client_hint_preferences(
            config,
            Arc::clone(&cookie_store),
            Arc::clone(&client_hint_preferences),
        );
        let handle = FetchClientHandle {
            config: config.clone(),
            runtime: runtime_owner.handle(),
            cookie_store,
            client_hint_preferences,
            #[cfg(unix)]
            remote: Arc::default(),
        };
        Self {
            handle,
            runtime_owner,
            _thread_affine: PhantomData,
        }
    }

    pub fn handle(&self) -> FetchClientHandle {
        self.handle.clone()
    }

    pub fn request_shutdown(&self) {
        self.runtime_owner.request_shutdown();
    }

    pub fn join(&mut self) -> FetchRuntimeJoinReport {
        self.runtime_owner.join()
    }

    pub fn shutdown(mut self) -> FetchRuntimeJoinReport {
        self.request_shutdown();
        self.runtime_owner.join()
    }
}

impl Deref for FetchClient {
    type Target = FetchClientHandle;

    fn deref(&self) -> &Self::Target {
        &self.handle
    }
}

fn network_fetch_result_from_result<R>(
    result: Result<R>,
    recorder: NetworkObservationRecorder,
) -> Result<NetworkFetchResult<R>> {
    let observation_journal = recorder.snapshot();
    match result {
        Ok(response) => Ok(NetworkFetchResult::with_observation_journal(
            response,
            observation_journal,
        )),
        Err(source) if source.is::<NetworkFetchFailureContext>() => Err(source),
        Err(source) => Err(NetworkFetchFailureContext::attach(
            source,
            observation_journal,
        )),
    }
}

impl fmt::Debug for FetchClientHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchClientHandle")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for FetchClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchClient")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

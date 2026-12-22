//! W20: byte format of `Request` for the network helper. A child module of
//! `request`, so it reads and fills the private fields directly.
//!
//! Not sent: auth credentials, DevTools observers and interception
//! authorization (requests with those run in process, see
//! `Request::remote_blocker`), and the redirect policy closure, which is
//! replaced by a flag; the helper asks the page before each redirect.

use std::{str::FromStr, time::Duration};

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};
use aries_cookie_jar::NetworkCookieRequestContext;

use super::*;
use crate::remote_wire::{
    get_headers, get_opt_bytes, get_opt_url, get_origin, get_redirects, get_url, put_headers,
    put_opt_bytes, put_opt_url, put_origin, put_redirects, put_url,
};

const RESOURCE_TYPES: [RequestResourceType; 19] = [
    RequestResourceType::CssStyleSheet,
    RequestResourceType::Font,
    RequestResourceType::Raw,
    RequestResourceType::Script,
    RequestResourceType::ParserBlockingScript,
    RequestResourceType::ClassicAsyncOrDeferScript,
    RequestResourceType::LatePreloadScript,
    RequestResourceType::LatePreloadCssStyleSheet,
    RequestResourceType::Manifest,
    RequestResourceType::Image,
    RequestResourceType::TextTrack,
    RequestResourceType::Media,
    RequestResourceType::SvgDocument,
    RequestResourceType::Beacon,
    RequestResourceType::Ping,
    RequestResourceType::CspReport,
    RequestResourceType::LinkPrefetch,
    RequestResourceType::SpeculationRules,
    RequestResourceType::Dictionary,
];

const BROWSER_METADATA: [BrowserRequestMetadata; 20] = [
    BrowserRequestMetadata::Audio,
    BrowserRequestMetadata::AudioWorklet,
    BrowserRequestMetadata::Beacon,
    BrowserRequestMetadata::EventSource,
    BrowserRequestMetadata::Fetch,
    BrowserRequestMetadata::Font,
    BrowserRequestMetadata::Image,
    BrowserRequestMetadata::JsonModule,
    BrowserRequestMetadata::TextModule,
    BrowserRequestMetadata::Manifest,
    BrowserRequestMetadata::Ping,
    BrowserRequestMetadata::Script,
    BrowserRequestMetadata::SharedWorker,
    BrowserRequestMetadata::ServiceWorker,
    BrowserRequestMetadata::Style,
    BrowserRequestMetadata::StyleModule,
    BrowserRequestMetadata::TextTrack,
    BrowserRequestMetadata::Video,
    BrowserRequestMetadata::Worker,
    BrowserRequestMetadata::Xhr,
];

fn index_of<T: PartialEq>(table: &[T], value: &T) -> u8 {
    table.iter().position(|item| item == value).unwrap_or(0) as u8
}

fn from_table<T: Copy>(table: &[T], code: u8) -> Result<T, DecodeError> {
    table.get(usize::from(code)).copied().ok_or(DecodeError::BadTag(code))
}

fn put_opt_string(out: &mut Encoder, value: &Option<String>) {
    value.encode(out);
}

fn put_fetch_priority(out: &mut Encoder, value: Option<FetchPriorityHint>) {
    out.u8(match value {
        None => 0,
        Some(FetchPriorityHint::Low) => 1,
        Some(FetchPriorityHint::Auto) => 2,
        Some(FetchPriorityHint::High) => 3,
    });
}

fn get_fetch_priority(input: &mut Decoder<'_>) -> Result<Option<FetchPriorityHint>, DecodeError> {
    Ok(match input.u8()? {
        0 => None,
        1 => Some(FetchPriorityHint::Low),
        2 => Some(FetchPriorityHint::Auto),
        3 => Some(FetchPriorityHint::High),
        other => return Err(DecodeError::BadTag(other)),
    })
}

fn mode_code(mode: RequestMode) -> u8 {
    match mode {
        RequestMode::Navigate => 0,
        RequestMode::SameOrigin => 1,
        RequestMode::NoCors => 2,
        RequestMode::Cors => 3,
    }
}

fn mode(code: u8) -> Result<RequestMode, DecodeError> {
    Ok(match code {
        0 => RequestMode::Navigate,
        1 => RequestMode::SameOrigin,
        2 => RequestMode::NoCors,
        3 => RequestMode::Cors,
        other => return Err(DecodeError::BadTag(other)),
    })
}

fn credentials_code(mode: RequestCredentialsMode) -> u8 {
    match mode {
        RequestCredentialsMode::Include => 0,
        RequestCredentialsMode::SameOrigin => 1,
        RequestCredentialsMode::Omit => 2,
    }
}

fn credentials(code: u8) -> Result<RequestCredentialsMode, DecodeError> {
    Ok(match code {
        0 => RequestCredentialsMode::Include,
        1 => RequestCredentialsMode::SameOrigin,
        2 => RequestCredentialsMode::Omit,
        other => return Err(DecodeError::BadTag(other)),
    })
}

/// Encodes the request. The second value says whether it carried a redirect
/// policy (the page keeps the closure and answers `RedirectCheck`).
pub(crate) fn encode_request(request: &Request, out: &mut Encoder) {
    put_url(out, &request.url);
    out.str(&request.method);
    put_opt_bytes(out, &request.body);
    request.body_text.as_deref().map(str::to_owned).encode(out);
    put_headers(out, &request.request_headers);
    match &request.redirect_headers {
        None => {
            out.u8(0);
        }
        Some(headers) => {
            out.u8(1);
            put_headers(out, headers);
        }
    }
    put_headers(out, &request.removed_redirect_headers);
    put_opt_string(out, &request.additional_cookies);
    out.u8(match request.cookie_header_policy {
        CookieHeaderPolicy::PreferStore => 0,
        CookieHeaderPolicy::PreserveExplicit => 1,
    });
    let cache: &'static str = request.cache_mode.into();
    out.str(cache);
    out.u8(index_of(&RESOURCE_TYPES, &request.resource_type));
    match &request.subresource_request_metadata {
        None => {
            out.u8(0);
        }
        Some(metadata) => {
            out.u8(1);
            put_opt_string(out, &metadata.referrer_policy);
            put_opt_string(out, &metadata.document_referrer_policy);
            put_opt_string(out, &metadata.integrity);
        }
    }
    out.u8(match request.script_scheduler_priority {
        None => 0,
        Some(ScriptFetchSchedulerPriority::Low) => 1,
        Some(ScriptFetchSchedulerPriority::Auto) => 2,
        Some(ScriptFetchSchedulerPriority::High) => 3,
        Some(ScriptFetchSchedulerPriority::VeryHigh) => 4,
    });
    // Per-page bulk-transfer gate in the network helper's scheduler.
    request.load_page_key.encode(out);
    put_fetch_priority(out, request.priority_hints.fetch_priority);
    out.bool(request.priority_hints.link_preload)
        .bool(request.priority_hints.subframe_context)
        .bool(request.priority_hints.in_document_image_priority_boost);
    match request.browser_request_metadata {
        None => {
            out.u8(0);
        }
        Some(metadata) => {
            out.u8(1 + index_of(&BROWSER_METADATA, &metadata));
        }
    }
    out.bool(matches!(request.browser_navigation_kind, BrowserNavigationRequestKind::Reload));
    match &request.context {
        RequestContext::Http => {
            out.u8(0);
        }
        RequestContext::Browser(origin) => {
            out.u8(1);
            put_origin(out, origin);
        }
    }
    put_opt_string(out, &request.redirect_origin_header);
    match &request.referrer_source {
        ReferrerSource::Client => {
            out.u8(0);
        }
        ReferrerSource::None => {
            out.u8(1);
        }
        ReferrerSource::Url(url) => {
            out.u8(2);
            put_url(out, url);
        }
    }
    put_opt_url(out, &request.client_referrer_url);
    out.bool(matches!(request.local_file_navigation_access, LocalFileNavigationAccess::BrowserGranted))
        .bool(request.use_page_network_policy)
        .u8(mode_code(request.request_mode))
        .bool(request.use_cors_preflight)
        .u8(match request.redirect_handling {
            RequestRedirectHandling::Follow => 0,
            RequestRedirectHandling::FollowByCaller => 1,
            RequestRedirectHandling::Manual => 2,
            RequestRedirectHandling::Error => 3,
        })
        .u8(credentials_code(request.credentials_mode));
    put_redirects(out, &request.redirect_chain);
    put_opt_string(out, &request.network_partition_key);
    request.cookie_context.encode(out);
    match request.timeout_policy.minimum_request_timeout {
        None => {
            out.u8(0);
        }
        Some(minimum) => {
            out.u8(1).u64(minimum.as_millis().min(u128::from(u64::MAX)) as u64);
        }
    }
    out.bool(request.timeout_policy.disabled);
    let identity = request
        .browser_identity
        .as_deref()
        .and_then(|identity| serde_json::to_string(identity).ok());
    identity.encode(out);
    out.bool(request.redirect_policy.is_some());
}

/// Decodes a request. Returns it with `true` when the page holds a redirect
/// policy that must be asked before every redirect.
pub(crate) fn decode_request(input: &mut Decoder<'_>) -> Result<(Request, bool), DecodeError> {
    let url = get_url(input)?;
    let method = input.string()?;
    let mut request = Request::new_http_with_url(&method, url, None, crate::RequestHeaders::default());
    request.body = get_opt_bytes(input)?;
    request.body_text = Option::<String>::decode(input)?.map(|text| std::sync::Arc::from(text.as_str()));
    request.request_headers = get_headers(input)?;
    request.redirect_headers = match input.u8()? {
        0 => None,
        1 => Some(get_headers(input)?),
        other => return Err(DecodeError::BadTag(other)),
    };
    request.removed_redirect_headers = get_headers(input)?;
    request.additional_cookies = input.get()?;
    request.cookie_header_policy = match input.u8()? {
        0 => CookieHeaderPolicy::PreferStore,
        1 => CookieHeaderPolicy::PreserveExplicit,
        other => return Err(DecodeError::BadTag(other)),
    };
    request.cache_mode = RequestCacheMode::from_str(&input.string()?).map_err(|_| DecodeError::BadTag(0))?;
    request.resource_type = from_table(&RESOURCE_TYPES, input.u8()?)?;
    request.subresource_request_metadata = match input.u8()? {
        0 => None,
        1 => Some(SubresourceRequestMetadata {
            referrer_policy: input.get()?,
            document_referrer_policy: input.get()?,
            integrity: input.get()?,
        }),
        other => return Err(DecodeError::BadTag(other)),
    };
    request.script_scheduler_priority = match input.u8()? {
        0 => None,
        1 => Some(ScriptFetchSchedulerPriority::Low),
        2 => Some(ScriptFetchSchedulerPriority::Auto),
        3 => Some(ScriptFetchSchedulerPriority::High),
        4 => Some(ScriptFetchSchedulerPriority::VeryHigh),
        other => return Err(DecodeError::BadTag(other)),
    };
    request.load_page_key = input.get()?;
    request.priority_hints = RequestPriorityHints {
        fetch_priority: get_fetch_priority(input)?,
        link_preload: input.bool()?,
        subframe_context: input.bool()?,
        in_document_image_priority_boost: input.bool()?,
    };
    request.browser_request_metadata = match input.u8()? {
        0 => None,
        code => Some(from_table(&BROWSER_METADATA, code - 1)?),
    };
    request.browser_navigation_kind = if input.bool()? {
        BrowserNavigationRequestKind::Reload
    } else {
        BrowserNavigationRequestKind::Navigate
    };
    request.context = match input.u8()? {
        0 => RequestContext::Http,
        1 => RequestContext::Browser(get_origin(input)?),
        other => return Err(DecodeError::BadTag(other)),
    };
    request.redirect_origin_header = input.get()?;
    request.referrer_source = match input.u8()? {
        0 => ReferrerSource::Client,
        1 => ReferrerSource::None,
        2 => ReferrerSource::Url(get_url(input)?),
        other => return Err(DecodeError::BadTag(other)),
    };
    request.client_referrer_url = get_opt_url(input)?;
    request.local_file_navigation_access = if input.bool()? {
        LocalFileNavigationAccess::BrowserGranted
    } else {
        LocalFileNavigationAccess::Denied
    };
    request.use_page_network_policy = input.bool()?;
    request.request_mode = mode(input.u8()?)?;
    request.use_cors_preflight = input.bool()?;
    request.redirect_handling = match input.u8()? {
        0 => RequestRedirectHandling::Follow,
        1 => RequestRedirectHandling::FollowByCaller,
        2 => RequestRedirectHandling::Manual,
        3 => RequestRedirectHandling::Error,
        other => return Err(DecodeError::BadTag(other)),
    };
    request.credentials_mode = credentials(input.u8()?)?;
    request.redirect_chain = get_redirects(input)?;
    request.network_partition_key = input.get()?;
    request.cookie_context = NetworkCookieRequestContext::decode(input)?;
    request.timeout_policy = RequestTimeoutPolicy {
        minimum_request_timeout: match input.u8()? {
            0 => None,
            1 => Some(Duration::from_millis(input.u64()?)),
            other => return Err(DecodeError::BadTag(other)),
        },
        disabled: input.bool()?,
    };
    request.browser_identity = Option::<String>::decode(input)?
        .map(|json| serde_json::from_str(&json).map_err(|_| DecodeError::Utf8))
        .transpose()?
        .map(std::sync::Arc::new);
    let has_redirect_policy = input.bool()?;
    Ok((request, has_redirect_policy))
}

impl Request {
    /// Why this request cannot run in the network helper, if it cannot. Such
    /// requests run in process: HTTP auth (the credentials stay here),
    /// DevTools observers (they record into this process), interception
    /// authorization of a redirected hop, and local files.
    pub(crate) fn remote_blocker(&self) -> Option<&'static str> {
        if self.auth.is_some() {
            return Some("http auth");
        }
        if self.network_observation_recorder.is_some() || self.network_request_observer.is_some() {
            return Some("devtools observer");
        }
        if self.interception_authorization_url.is_some() {
            return Some("interception authorization");
        }
        if !matches!(self.url.scheme(), "http" | "https") {
            return Some("not http");
        }
        None
    }

    /// The redirect policy closure, for the page side of a remote fetch.
    pub(crate) fn redirect_policy_for_remote(&self) -> Option<RequestRedirectPolicy> {
        self.redirect_policy.clone()
    }
}

impl RequestRedirectPolicy {
    /// Runs the check for one redirect target (the page side of a remote fetch).
    pub(crate) fn check_hop(&self, url: &Url, ordinal: usize) -> Result<()> {
        (self.0)(url, ordinal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_request_round_trips() {
        let url = Url::parse("https://a.test/x").unwrap();
        let request = Request::get_with_url(url.clone())
            .with_request_origin(WebOrigin::from_url(&Url::parse("https://b.test/").unwrap()))
            .with_request_mode(RequestMode::Cors)
            .with_cache_mode(RequestCacheMode::Validate)
            .with_credentials_mode(RequestCredentialsMode::SameOrigin);
        let mut out = Encoder::new();
        encode_request(&request, &mut out);
        let bytes = out.finish();
        let mut input = Decoder::new(&bytes);
        let (decoded, policy) = decode_request(&mut input).unwrap();
        input.finish().unwrap();
        assert!(!policy);
        assert_eq!(decoded.url, url);
        assert_eq!(decoded.request_mode, RequestMode::Cors);
        assert_eq!(decoded.cache_mode, RequestCacheMode::Validate);
        assert_eq!(decoded.credentials_mode, RequestCredentialsMode::SameOrigin);
        assert_eq!(decoded.cookie_context, request.cookie_context);
        assert_eq!(decoded.serialized_origin(), request.serialized_origin());
    }
}

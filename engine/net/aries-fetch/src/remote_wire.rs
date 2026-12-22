//! W20: byte format of the fetch types shared by page processes and the
//! network helper (`remote.rs`). Request and config encoders live next to
//! their types (`request_wire.rs`, `config.rs`) because they read private fields.

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};
use aries_url::WebOrigin;
use url::Url;

use crate::{
    NegotiatedHttpVersion, RedirectInfo, RedirectSource, RequestHeaders, ResponseCacheState,
    ResponseHead,
};

pub(crate) fn put_url(out: &mut Encoder, url: &Url) {
    out.str(url.as_str());
}

pub(crate) fn get_url(input: &mut Decoder<'_>) -> Result<Url, DecodeError> {
    Url::parse(&input.string()?).map_err(|_| DecodeError::BadTag(0))
}

pub(crate) fn put_opt_url(out: &mut Encoder, url: &Option<Url>) {
    match url {
        None => {
            out.u8(0);
        }
        Some(url) => {
            out.u8(1);
            put_url(out, url);
        }
    }
}

pub(crate) fn get_opt_url(input: &mut Decoder<'_>) -> Result<Option<Url>, DecodeError> {
    match input.u8()? {
        0 => Ok(None),
        1 => Ok(Some(get_url(input)?)),
        other => Err(DecodeError::BadTag(other)),
    }
}

pub(crate) fn put_header_list(out: &mut Encoder, headers: &[(String, Vec<u8>)]) {
    out.u32(headers.len() as u32);
    for (name, value) in headers {
        out.str(name).bytes(value);
    }
}

pub(crate) fn get_header_list(input: &mut Decoder<'_>) -> Result<Vec<(String, Vec<u8>)>, DecodeError> {
    let count = input.u32()? as usize;
    if count > input.remaining() {
        return Err(DecodeError::TooLong);
    }
    let mut headers = Vec::with_capacity(count);
    for _ in 0..count {
        headers.push((input.string()?, input.bytes()?.to_vec()));
    }
    Ok(headers)
}

pub(crate) fn put_headers(out: &mut Encoder, headers: &RequestHeaders) {
    put_header_list(out, headers);
}

pub(crate) fn get_headers(input: &mut Decoder<'_>) -> Result<RequestHeaders, DecodeError> {
    Ok(RequestHeaders::from_bytes(get_header_list(input)?))
}

pub(crate) fn put_origin(out: &mut Encoder, origin: &WebOrigin) {
    match origin {
        WebOrigin::Tuple(tuple) => {
            out.u8(1).str(tuple.ascii_serialization());
        }
        WebOrigin::Opaque => {
            out.u8(0);
        }
    }
}

pub(crate) fn get_origin(input: &mut Decoder<'_>) -> Result<WebOrigin, DecodeError> {
    match input.u8()? {
        0 => Ok(WebOrigin::Opaque),
        1 => Ok(WebOrigin::from_serialized(&input.string()?)),
        other => Err(DecodeError::BadTag(other)),
    }
}

pub(crate) fn put_opt_bytes(out: &mut Encoder, bytes: &Option<bytes::Bytes>) {
    match bytes {
        None => {
            out.u8(0);
        }
        Some(bytes) => {
            out.u8(1).bytes(bytes);
        }
    }
}

pub(crate) fn get_opt_bytes(input: &mut Decoder<'_>) -> Result<Option<bytes::Bytes>, DecodeError> {
    match input.u8()? {
        0 => Ok(None),
        1 => Ok(Some(bytes::Bytes::copy_from_slice(input.bytes()?))),
        other => Err(DecodeError::BadTag(other)),
    }
}

/// A redirect hop without the DevTools-only observations (extra info,
/// dispatched request, cookie reports), which stay in the helper.
pub(crate) fn put_redirect(out: &mut Encoder, redirect: &RedirectInfo) {
    out.u8(match redirect.source {
        RedirectSource::Network => 0,
        RedirectSource::SyntheticResponse => 1,
        RedirectSource::ServiceWorker => 2,
        RedirectSource::Internal => 3,
    });
    put_url(out, &redirect.from_url);
    put_url(out, &redirect.to_url);
    out.u32(u32::from(redirect.status));
    put_header_list(out, &redirect.headers);
    out.bool(redirect.network_extra_info_available)
        .bool(redirect.redirect_has_extra_info)
        .bool(redirect.from_cache);
    put_http_version(out, redirect.negotiated_http_version);
}

pub(crate) fn get_redirect(input: &mut Decoder<'_>) -> Result<RedirectInfo, DecodeError> {
    let source = match input.u8()? {
        0 => RedirectSource::Network,
        1 => RedirectSource::SyntheticResponse,
        2 => RedirectSource::ServiceWorker,
        3 => RedirectSource::Internal,
        other => return Err(DecodeError::BadTag(other)),
    };
    let from_url = get_url(input)?;
    let to_url = get_url(input)?;
    let status = u16::try_from(input.u32()?).map_err(|_| DecodeError::TooLong)?;
    let headers = get_header_list(input)?;
    let network_extra_info_available = input.bool()?;
    let redirect_has_extra_info = input.bool()?;
    let from_cache = input.bool()?;
    let negotiated_http_version = get_http_version(input)?;
    Ok(RedirectInfo {
        source,
        from_url,
        to_url,
        status,
        headers,
        network_extra_info_available,
        request_extra_info: None,
        dispatched_request: None,
        response_extra_info: None,
        redirect_has_extra_info,
        request_cookie_report: None,
        cookie_set_reports: Vec::new(),
        from_cache,
        negotiated_http_version,
    })
}

pub(crate) fn put_redirects(out: &mut Encoder, redirects: &[RedirectInfo]) {
    out.u32(redirects.len() as u32);
    for redirect in redirects {
        put_redirect(out, redirect);
    }
}

pub(crate) fn get_redirects(input: &mut Decoder<'_>) -> Result<Vec<RedirectInfo>, DecodeError> {
    let count = input.u32()? as usize;
    // Browsers stop after 20 redirects; anything far beyond is a lie.
    if count > 64 {
        return Err(DecodeError::TooLong);
    }
    (0..count).map(|_| get_redirect(input)).collect()
}

fn put_http_version(out: &mut Encoder, version: Option<NegotiatedHttpVersion>) {
    out.u8(match version {
        None => 0,
        Some(NegotiatedHttpVersion::Http09) => 1,
        Some(NegotiatedHttpVersion::Http10) => 2,
        Some(NegotiatedHttpVersion::Http11) => 3,
        Some(NegotiatedHttpVersion::Http2) => 4,
        Some(NegotiatedHttpVersion::Http3) => 5,
    });
}

fn get_http_version(input: &mut Decoder<'_>) -> Result<Option<NegotiatedHttpVersion>, DecodeError> {
    Ok(match input.u8()? {
        0 => None,
        1 => Some(NegotiatedHttpVersion::Http09),
        2 => Some(NegotiatedHttpVersion::Http10),
        3 => Some(NegotiatedHttpVersion::Http11),
        4 => Some(NegotiatedHttpVersion::Http2),
        5 => Some(NegotiatedHttpVersion::Http3),
        other => return Err(DecodeError::BadTag(other)),
    })
}

/// A response head. Cookie reports are DevTools data and are not sent; the
/// cookie changes themselves reach the page through the cookie mirror.
pub(crate) struct HeadWire(pub ResponseHead);

impl Wire for HeadWire {
    fn encode(&self, out: &mut Encoder) {
        let head = &self.0;
        put_url(out, &head.final_url);
        out.u32(u32::from(head.status));
        head.status_text.encode(out);
        put_header_list(out, &head.headers);
        out.bool(head.redirected);
        put_redirects(out, &head.redirect_chain);
        out.bool(head.from_cache);
        out.u8(match head.cache_state {
            ResponseCacheState::None => 0,
            ResponseCacheState::Local => 1,
            ResponseCacheState::Validated => 2,
        });
        put_http_version(out, head.negotiated_http_version);
    }

    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let final_url = get_url(input)?;
        let status = u16::try_from(input.u32()?).map_err(|_| DecodeError::TooLong)?;
        if !(100..=999).contains(&status) && status != 0 {
            return Err(DecodeError::BadTag(0));
        }
        Ok(Self(ResponseHead {
            final_url,
            status,
            status_text: input.get()?,
            headers: get_header_list(input)?,
            request_cookie_report: None,
            cookie_set_reports: Vec::new(),
            redirected: input.bool()?,
            redirect_chain: get_redirects(input)?,
            from_cache: input.bool()?,
            cache_state: match input.u8()? {
                0 => ResponseCacheState::None,
                1 => ResponseCacheState::Local,
                2 => ResponseCacheState::Validated,
                other => return Err(DecodeError::BadTag(other)),
            },
            negotiated_http_version: get_http_version(input)?,
        }))
    }
}

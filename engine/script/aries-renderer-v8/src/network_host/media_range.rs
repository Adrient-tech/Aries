//! HTTP byte-range loading for `<video src>` / `<audio src>`.
//!
//! The element's first request asks for `Range: bytes=0-(1 MiB - 1)`. A
//! server that answers `206` with a total size gets the file played from an
//! `aries_video::RangedResource`: the decoder thread asks for the bytes it
//! needs and this module fetches them with the same request (credentials,
//! referrer, CORS mode, partition) plus a `Range` header. A server that
//! ignores `Range` answers `200` with the whole body, which plays as before.

use std::sync::{Arc, OnceLock, Weak};

use aries_fetch::{Request, RequestHeaders};
use aries_video::RangedResource;

use crate::network::{RendererResourceTaskRunner, ResourceRequestClient};

/// What later range requests of one media load are made from.
#[derive(Clone)]
pub(crate) struct MediaRangeContext {
    loader: ResourceRequestClient,
    task_runner: RendererResourceTaskRunner,
    request: Request,
    log: MediaRangeLog,
}

/// Finished range requests waiting to be listed in DevTools' Network panel.
/// Range fetches run off the page thread; the page thread drains this
/// (`PageScriptHost::record_media_range_requests`).
#[derive(Clone)]
pub(crate) struct MediaRangeLog {
    entries: Arc<parking_lot::Mutex<Vec<(url::Url, Result<aries_fetch::ResponseHead, String>)>>>,
    pub(crate) frame_id: Option<String>,
    pub(crate) document_url: url::Url,
    pub(crate) resource_type: crate::types::SubresourceResourceType,
}

impl MediaRangeLog {
    pub(crate) fn new(
        frame_id: Option<String>,
        document_url: url::Url,
        resource_type: crate::types::SubresourceResourceType,
    ) -> Self {
        Self { entries: Arc::default(), frame_id, document_url, resource_type }
    }

    fn push(&self, url: url::Url, result: Result<aries_fetch::ResponseHead, String>) {
        let mut entries = self.entries.lock();
        // Nobody drains while the element is gone: keep the list bounded.
        if entries.len() < 512 {
            entries.push((url, result));
        }
    }

    /// The finished requests since the last call, as DevTools records.
    pub(crate) fn take(
        &self,
    ) -> Vec<(url::Url, Result<crate::protocol_types::NavigationResponse, String>)> {
        std::mem::take(&mut *self.entries.lock())
            .into_iter()
            .map(|(url, result)| {
                (
                    url,
                    result.map(|head| {
                        crate::protocol_types::NavigationResponse::from(
                            aries_fetch::Response::from_head_and_text_body(head, String::new()),
                        )
                    }),
                )
            })
            .collect()
    }
}

/// `Range` value of the element's first request.
pub(crate) fn first_range_header() -> (String, String) {
    (
        "Range".to_owned(),
        format!("bytes=0-{}", aries_video::ranged::RANGE_CHUNK - 1),
    )
}

pub(crate) fn with_range(mut request: Request, start: u64, end_inclusive: u64) -> Request {
    request.request_headers.overlay(RequestHeaders::from_utf8(vec![(
        "Range".to_owned(),
        format!("bytes={start}-{end_inclusive}"),
    )]));
    request
}

impl MediaRangeContext {
    pub(crate) fn new(
        loader: ResourceRequestClient,
        task_runner: RendererResourceTaskRunner,
        request: Request,
        log: MediaRangeLog,
    ) -> Self {
        Self {
            loader,
            task_runner,
            request,
            log,
        }
    }

    pub(crate) fn log(&self) -> MediaRangeLog {
        self.log.clone()
    }

    /// The ranged file: `len` bytes in total, `initial` from the first answer.
    pub(crate) fn resource(self, len: u64, initial: bytes::Bytes) -> Arc<RangedResource> {
        let target: Arc<OnceLock<Weak<RangedResource>>> = Arc::default();
        let weak = target.clone();
        let fetcher = move |start: u64, len: u64| {
            let Some(resource) = weak.get().and_then(Weak::upgrade) else {
                return;
            };
            let request = with_range(self.request.clone(), start, start + len - 1);
            let headers = request.request_headers.to_byte_strings();
            let url = request.url.clone();
            let log = self.log.clone();
            let loader = self.loader.clone();
            let resource = Arc::downgrade(&resource);
            // Never deliver from inside the fetcher: the resource is locked.
            self.task_runner.spawn(async move {
                let result = super::fetch_browser_subresource_with_preflight_headers(
                    loader, request, None, headers,
                )
                .await;
                // DevTools: every range request is listed in the Network
                // panel (head only; the page thread records it).
                log.push(
                    url,
                    result.as_ref().map(|response| response.head()).map_err(Clone::clone),
                );
                let Some(resource) = resource.upgrade() else {
                    return;
                };
                match result {
                    Ok(response) if response.status == 206 => {
                        let begin = response
                            .headers
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case("content-range"))
                            .and_then(|(_, value)| std::str::from_utf8(value).ok())
                            .and_then(aries_video::parse_content_range)
                            .map_or(start, |(begin, _, _)| begin);
                        let (_, body) = response.into_byte_parts();
                        resource.deliver(begin, bytes::Bytes::from(body));
                    }
                    // The server ignored `Range` this time: it sent everything.
                    Ok(response) if response.status == 200 => {
                        let (_, body) = response.into_byte_parts();
                        resource.deliver(0, bytes::Bytes::from(body));
                    }
                    Ok(response) => resource.fail(start, format!("HTTP {}", response.status)),
                    Err(error) => resource.fail(start, error),
                }
            });
        };
        let resource = RangedResource::new(len, initial, Box::new(fetcher));
        let _ = target.set(Arc::downgrade(&resource));
        resource
    }
}

/// `Content-Range` of a `206` answer to the first request: the total size
/// when the answer starts at byte 0 and the file is bigger than the answer.
pub(crate) fn ranged_total(response: &crate::protocol_types::NavigationResponse) -> Option<u64> {
    if response.status != 206 {
        return None;
    }
    let value = aries_web_mime::response_header_value(&response.headers, "content-range")?;
    let (start, end, total) = aries_video::parse_content_range(&value)?;
    let total = total?;
    (start == 0 && total > end + 1 && end + 1 == response.body_bytes().len() as u64).then_some(total)
}

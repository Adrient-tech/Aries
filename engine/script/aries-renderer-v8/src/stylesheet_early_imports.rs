//! Early `@import` fetches shared with the import graph.
//!
//! While a stylesheet downloads, `stylesheet_stream_scan` finds its `@import`
//! targets and starts them here. Each early fetch is the exact request the
//! import graph would make later (same fetcher, same document, CSS initiator,
//! default import options), stored in an in-flight map as a shared future.
//! When the graph reaches that import it takes the entry and awaits the same
//! future, so the file is downloaded once even when it is not cacheable.
//!
//! Entries that are never claimed (an `@import` the graph rejects, a sheet
//! that was dropped) are removed after `UNCLAIMED_TTL`; the map holds at most
//! `MAX_ENTRIES`.

use std::{
    collections::HashMap,
    sync::OnceLock,
    time::{Duration, Instant},
};

use futures_util::future::{BoxFuture, FutureExt, Shared};
use parking_lot::Mutex;
use url::Url;

use crate::stylesheet_blocking::{
    RendererStylesheetFetcher, StylesheetFetchOptions, StylesheetFetchTerminal, StylesheetFetcher,
};

const UNCLAIMED_TTL: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 128;

type SharedTerminal = Shared<BoxFuture<'static, StylesheetFetchTerminal>>;

/// Everything that makes two import requests the same request.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct EarlyImportKey {
    cache_scope: u64,
    document_url: String,
    url: String,
    request: String,
}

struct Entry {
    started: Instant,
    terminal: SharedTerminal,
}

fn entries() -> &'static Mutex<HashMap<EarlyImportKey, Entry>> {
    static ENTRIES: OnceLock<Mutex<HashMap<EarlyImportKey, Entry>>> = OnceLock::new();
    ENTRIES.get_or_init(Default::default)
}

fn key(fetcher: &RendererStylesheetFetcher, document_url: &Url, url: &Url) -> EarlyImportKey {
    EarlyImportKey {
        cache_scope: fetcher.resource_cache_scope(),
        document_url: document_url.as_str().to_owned(),
        url: url.as_str().to_owned(),
        request: fetcher.import_request_signature(),
    }
}

fn prune(map: &mut HashMap<EarlyImportKey, Entry>, now: Instant) {
    map.retain(|_, entry| now.duration_since(entry.started) < UNCLAIMED_TTL);
}

/// Start the import request for `url` now, unless one is already in flight.
pub(crate) fn start(fetcher: &RendererStylesheetFetcher, document_url: &Url, url: Url) {
    if !matches!(url.scheme(), "http" | "https") {
        return;
    }
    let key = key(fetcher, document_url, &url);
    let now = Instant::now();
    let terminal = {
        let mut map = entries().lock();
        prune(&mut map, now);
        if map.contains_key(&key) || map.len() >= MAX_ENTRIES {
            return;
        }
        let future: BoxFuture<'static, StylesheetFetchTerminal> = fetcher
            .clone()
            .with_request_initiator_type(crate::types::SubresourceRequestInitiatorType::Css)
            .fetch_stylesheet_resource(document_url.clone(), url, StylesheetFetchOptions::default());
        let terminal = future.shared();
        map.insert(
            key,
            Entry {
                started: now,
                terminal: terminal.clone(),
            },
        );
        terminal
    };
    // Drive the request now; the import graph awaits the same result later.
    fetcher.spawn_stylesheet_task(Box::pin(async move {
        let _ = terminal.await;
    }));
}

/// The in-flight early request for this import, if one was started. Removes
/// the entry: one early fetch serves exactly one import request.
pub(crate) fn take(
    fetcher: &RendererStylesheetFetcher,
    document_url: &Url,
    url: &Url,
) -> Option<BoxFuture<'static, StylesheetFetchTerminal>> {
    let key = key(fetcher, document_url, url);
    let entry = entries().lock().remove(&key)?;
    Some(Box::pin(entry.terminal))
}

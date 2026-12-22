//! Speculation-rules prerendering for a tab.
//!
//! A page's rule set (see `speculation.js` in the renderer) queues prerender
//! candidates behind a private bridge object. The tab reads the queue after
//! input and every [`PROBE_INTERVAL`] while visible, checks every URL again
//! (http(s), same origin as the shown page, not the shown URL), and loads
//! accepted URLs in hidden second pages of the same engine, with
//! `document.prerendering` true. When the user follows a link to a ready
//! prerender (or types its address), the tab swaps the hidden page in; the page
//! then sees `prerenderingchange`, becomes visible and focused, and the old page
//! is kept hidden for one Back step.
//!
//! Limits: [`MAX_PRERENDERS`] hidden pages per tab, each dropped after
//! [`PRERENDER_TTL`], all dropped when the tab is hidden or the shown page
//! moves to another origin, and a load that takes longer than
//! [`PRERENDER_LOAD_TIMEOUT`] is abandoned.
//!
//! This runs in the in-process tab loop. With renderer processes on, that loop
//! runs inside the site's renderer process, and a prerender is same-origin, so
//! the hidden page lives in the same process and the browser side only sees the
//! shown document change.

use std::{
    future::Future,
    pin::Pin,
    task::Poll,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use aries_core::{
    page::{Page, RendererPageWindowIdentity},
    protocol_types::{DocumentActivity, ViewportSurface},
    runtime::Browser,
};
use tokio::task::JoinHandle;

pub(super) const MAX_PRERENDERS: usize = 2;
pub(super) const PRERENDER_TTL: Duration = Duration::from_secs(300);
pub(super) const PRERENDER_LOAD_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const PROBE_INTERVAL: Duration = Duration::from_secs(2);
const MAX_CANDIDATES_PER_PROBE: usize = 10;

fn without_fragment(url: &url::Url) -> String {
    let mut copy = url.clone();
    copy.set_fragment(None);
    copy.to_string()
}

struct Prerender {
    key: String,
    task: Option<JoinHandle<Result<Page>>>,
    page: Option<Page>,
    started: Instant,
}

#[derive(Default)]
pub(super) struct Prerenders {
    list: Vec<Prerender>,
}

/// What the page's bridge returned.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ProbeReply {
    /// The page has the rule-set bridge (it answered with an object).
    pub present: bool,
    pub prerender: Vec<String>,
    pub activate: Option<String>,
}

/// A candidate the tab may load: http(s), same origin as `current`, not `current` itself.
pub(super) fn admissible(current: &url::Url, candidate: &str) -> Option<url::Url> {
    let url = current.join(candidate).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.origin() != current.origin()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url)
}

/// The script that reads the page's queue and tells it which URLs are ready.
pub(super) fn probe_script(ready: &[String]) -> String {
    let ready = serde_json::to_string(ready).unwrap_or_else(|_| "[]".to_owned());
    format!(
        "(()=>{{const b=globalThis[Symbol.for('aries.speculation')];\
         return b&&typeof b.take==='function'?b.take({ready}):null;}})()"
    )
}

pub(super) fn parse_probe(value: &serde_json::Value) -> ProbeReply {
    let value = super::probe_value(value);
    if !value.is_object() {
        return ProbeReply::default();
    }
    let prerender = value
        .get("prerender")
        .and_then(serde_json::Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(serde_json::Value::as_str)
                .take(MAX_CANDIDATES_PER_PROBE)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let activate = value.get("activate").and_then(serde_json::Value::as_str).map(str::to_owned);
    ProbeReply { present: true, prerender, activate }
}

pub(super) async fn probe(page: &mut Page, ready: &[String]) -> ProbeReply {
    match page.evaluate_runtime_expression_by_value_async(&probe_script(ready)).await {
        Ok(value) => parse_probe(&value),
        Err(_) => ProbeReply::default(),
    }
}

/// Closes a page without waiting for it.
pub(super) fn close_page(page: Page) {
    tokio::task::spawn_local(async move {
        let _ = page.close_async().await;
    });
}

async fn load(browser: Browser, url: url::Url, surface: Option<ViewportSurface>) -> Result<Page> {
    let mut page = browser
        .create_viewport_page(RendererPageWindowIdentity::default())
        .await
        .context("create the prerender page")?;
    page.set_document_activity_async(DocumentActivity::prerender()).await?;
    if surface.is_some() {
        page.set_viewport_surface_async(surface).await?;
    }
    let pending = page.start_viewport_navigation(Some(url.to_string()))?;
    let completion = tokio::time::timeout(PRERENDER_LOAD_TIMEOUT, pending.wait())
        .await
        .context("the prerender took too long")??;
    page.finish_viewport_navigation(completion)?;
    Ok(page)
}

impl Prerenders {
    /// Gives every hidden page the tab's new surface, so a swap shows a laid-out page.
    pub(super) async fn resize(&mut self, surface: ViewportSurface) {
        for entry in &mut self.list {
            if let Some(page) = entry.page.as_mut() {
                let _ = page.set_viewport_surface_async(Some(surface)).await;
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub(super) fn loading(&self) -> bool {
        self.list.iter().any(|entry| entry.task.is_some())
    }

    /// URLs (without fragment) whose hidden page finished loading.
    pub(super) fn ready_urls(&self) -> Vec<String> {
        self.list.iter().filter(|entry| entry.page.is_some()).map(|entry| entry.key.clone()).collect()
    }

    /// Starts loading `url` unless it is already loading or loaded. The oldest
    /// prerender is dropped when the limit is reached.
    pub(super) fn start(&mut self, browser: &Browser, url: url::Url, surface: Option<ViewportSurface>) {
        let key = without_fragment(&url);
        if self.list.iter().any(|entry| entry.key == key) {
            return;
        }
        if self.list.len() >= MAX_PRERENDERS {
            let oldest = self.list.remove(0);
            Self::discard(oldest);
        }
        let task = tokio::task::spawn_local(load(browser.clone(), url, surface));
        self.list.push(Prerender { key, task: Some(task), page: None, started: Instant::now() });
    }

    fn discard(entry: Prerender) {
        if let Some(task) = entry.task {
            task.abort();
        }
        if let Some(page) = entry.page {
            close_page(page);
        }
    }

    /// Takes the ready hidden page for `url`, if there is one.
    pub(super) fn take_ready(&mut self, url: &url::Url) -> Option<Page> {
        let key = without_fragment(url);
        let index = self.list.iter().position(|entry| entry.key == key && entry.page.is_some())?;
        self.list.remove(index).page
    }

    /// Drops prerenders that no longer fit the shown page: another origin, the
    /// shown URL itself, or older than the time limit.
    pub(super) fn retain_for(&mut self, shown: &url::Url) {
        let shown_key = without_fragment(shown);
        let origin = shown.origin();
        let mut kept = Vec::new();
        for entry in self.list.drain(..) {
            let fits = url::Url::parse(&entry.key).is_ok_and(|url| url.origin() == origin)
                && entry.key != shown_key
                && entry.started.elapsed() < PRERENDER_TTL;
            if fits { kept.push(entry) } else { Self::discard(entry) }
        }
        self.list = kept;
    }

    pub(super) fn expire(&mut self) {
        let mut kept = Vec::new();
        for entry in self.list.drain(..) {
            if entry.started.elapsed() < PRERENDER_TTL { kept.push(entry) } else { Self::discard(entry) }
        }
        self.list = kept;
    }

    pub(super) fn clear(&mut self) {
        for entry in self.list.drain(..) {
            Self::discard(entry);
        }
    }

    /// Completes when one loading prerender finishes; never completes when none is loading.
    pub(super) async fn next_finished(&mut self) {
        if !self.loading() {
            return std::future::pending::<()>().await;
        }
        let (index, result) = std::future::poll_fn(|cx| {
            for (index, entry) in self.list.iter_mut().enumerate() {
                if let Some(task) = entry.task.as_mut()
                    && let Poll::Ready(result) = Pin::new(task).poll(cx)
                {
                    let result = result.map_err(anyhow::Error::from).and_then(|result| result);
                    return Poll::Ready((index, result));
                }
            }
            Poll::Pending
        })
        .await;
        let entry = &mut self.list[index];
        entry.task = None;
        match result {
            Ok(page) => entry.page = Some(page),
            Err(error) => {
                eprintln!("Prerender failed: {error:#}");
                self.list.remove(index);
            }
        }
    }
}

impl Drop for Prerenders {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_same_origin_http_urls_are_admitted() {
        let current = url::Url::parse("https://a.test/page").unwrap();
        assert_eq!(admissible(&current, "/next").unwrap().as_str(), "https://a.test/next");
        assert!(admissible(&current, "https://b.test/").is_none());
        assert!(admissible(&current, "javascript:alert(1)").is_none());
        assert!(admissible(&current, "https://u:p@a.test/").is_none());
    }

    #[test]
    fn the_probe_reply_is_parsed_and_bounded() {
        let value = serde_json::json!({ "result": { "value": {
            "prerender": ["/a", "/b", 3], "activate": "https://a.test/a#top"
        } } });
        let reply = parse_probe(&value);
        assert_eq!(reply.prerender, vec!["/a".to_owned(), "/b".to_owned()]);
        assert_eq!(reply.activate.as_deref(), Some("https://a.test/a#top"));
        assert_eq!(parse_probe(&serde_json::Value::Null), ProbeReply::default());
        assert!(probe_script(&["https://a.test/a".into()]).contains("aries.speculation"));
    }
}

//! Feeds script response bytes to V8 while they download, so classic scripts
//! and modules are parsed and compiled from the first chunk on instead of
//! after the whole body arrived (see `aries_v8_init::background_compile`).

use std::sync::Arc;

use aries_v8_init::background_compile::{LiveStreamFeed, begin_live_stream};

struct LiveScriptObserver(Arc<LiveStreamFeed>);

impl aries_fetch::BodyChunkObserver for LiveScriptObserver {
    fn chunk(&self, bytes: &[u8]) {
        self.0.push(bytes);
    }

    fn end(&self, complete: bool) {
        self.0.end(complete);
    }
}

/// Starts a live V8 stream for a network script. Call on the thread of the
/// isolate that will run the script, when its fetch is issued. `None` for
/// non-network URLs or when no stream slot is free; the script then compiles
/// the normal way.
pub(crate) fn live_script_observer(
    url: &url::Url,
    module: bool,
) -> Option<Arc<dyn aries_fetch::BodyChunkObserver>> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if module && crate::planning::is_webassembly_module_script_url(url) {
        return None;
    }
    begin_live_stream(url.as_str(), module)
        .map(|feed| Arc::new(LiveScriptObserver(feed)) as Arc<dyn aries_fetch::BodyChunkObserver>)
}

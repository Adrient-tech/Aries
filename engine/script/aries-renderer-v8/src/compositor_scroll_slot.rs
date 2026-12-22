//! Hand-off of the compositor's newest root scroll offset to the page.
//!
//! The window learns a scroll offset on its own thread and used to send it to
//! the page as a queued command, so a frame's `requestAnimationFrame` often
//! ran against the offset of the frame before. The window now also posts the
//! offset here; the rendering opportunity takes it before it runs animation
//! frame callbacks, so scroll-driven script (parallax, scrub timelines,
//! smooth-scroll libraries) reads the offset the compositor is showing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::runtime::RendererDocumentLifecycleIdentity;

/// The newest offset not yet applied to the page.
#[derive(Default)]
pub(crate) struct CompositorScrollSlot(Mutex<Option<(f64, f64)>>);

impl CompositorScrollSlot {
    pub(crate) fn take(&self) -> Option<(f64, f64)> {
        self.0.lock().ok().and_then(|mut slot| slot.take())
    }

    fn put(&self, offset: (f64, f64)) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(offset);
        }
    }
}

fn registry() -> &'static Mutex<HashMap<RendererDocumentLifecycleIdentity, Arc<CompositorScrollSlot>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<RendererDocumentLifecycleIdentity, Arc<CompositorScrollSlot>>>> =
        OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

/// Page side: makes `slot` the target of `post_compositor_root_scroll` for
/// this document. Entries whose page is gone (only the registry holds them)
/// are dropped.
pub(crate) fn bind(document: RendererDocumentLifecycleIdentity, slot: &Arc<CompositorScrollSlot>) {
    if let Ok(mut map) = registry().lock() {
        map.retain(|_, held| Arc::strong_count(held) > 1);
        map.insert(document, Arc::clone(slot));
    }
}

/// Window side (any thread): the compositor now shows this root offset.
/// Does nothing when the document lives in another process; the renderer
/// process posts it from its own side of the connection.
pub fn post_compositor_root_scroll(document: RendererDocumentLifecycleIdentity, offset: (f64, f64)) {
    let slot = registry().lock().ok().and_then(|map| map.get(&document).cloned());
    if let Some(slot) = slot {
        slot.put(offset);
    }
}

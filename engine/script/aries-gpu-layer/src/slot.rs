//! The hand-over point between a GPU canvas and the window.

use std::{
    collections::HashMap,
    os::fd::{AsRawFd, OwnedFd},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
};

use crate::DmabufImage;

/// What a canvas hands to the window.
#[derive(Clone)]
pub enum LayerImage {
    /// A WebGL frame in a dmabuf-backed buffer. Rows are top-down,
    /// premultiplied alpha (the GL side flips and fixes alpha when it copies
    /// the drawing buffer in).
    Dmabuf(Arc<DmabufImage>),
    /// A texture on the window's own device (WebGPU canvas, video frame).
    /// Premultiplied RGBA or BGRA, top-down.
    Texture(wgpu::Texture),
}

/// One finished canvas frame.
pub struct LayerFrame {
    pub image: LayerImage,
    pub width: u32,
    pub height: u32,
    /// A sync_file that signals when the GPU finished writing the frame.
    /// `None` means the writes are already complete.
    pub fence: Option<OwnedFd>,
    /// Held while the window may still sample this frame; the canvas reuses a
    /// ring buffer only when it holds the last reference.
    pub keep_alive: Option<Arc<dyn std::any::Any + Send + Sync>>,
    /// Counts frames of one slot; the window uses it to see a new frame.
    pub serial: u64,
}

impl LayerFrame {
    /// The texture the window samples.
    pub fn texture(&self) -> &wgpu::Texture {
        match &self.image {
            LayerImage::Dmabuf(image) => &image.texture,
            LayerImage::Texture(texture) => texture,
        }
    }

    /// True when the GPU finished writing the frame.
    pub fn is_ready(&self) -> bool {
        let Some(fence) = &self.fence else {
            return true;
        };
        let mut poll = libc::pollfd {
            fd: fence.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` points at one valid pollfd; timeout 0 never blocks.
        let ready = unsafe { libc::poll(&mut poll, 1, 0) };
        // A failed poll must not hide the canvas for ever: treat it as ready.
        ready != 0
    }
}

/// Asks a canvas to present its newest drawing into the slot it is given.
/// Runs on the page thread.
pub type LayerPresenter = std::rc::Rc<dyn Fn(&LayerSlot) -> LayerPresent>;

/// Result of asking a canvas to present its newest drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerPresent {
    /// A new frame was published to the slot.
    New,
    /// Nothing changed since the last frame.
    Unchanged,
    /// Every buffer is still in use; try again at the next frame.
    Busy,
    /// This canvas cannot use layers (no dmabuf support, unsupported
    /// attributes, error). The host reads pixels back instead.
    Unavailable,
}

/// What the window gets from `LayerSlot::acquire`.
pub struct Acquired {
    /// The newest frame that is ready to be sampled.
    pub frame: Option<Arc<LayerFrame>>,
    /// A newer frame exists but the GPU is not done with it; ask for another
    /// window frame soon.
    pub waiting: bool,
}

#[derive(Default)]
struct Inner {
    pending: Option<LayerFrame>,
    shown: Option<Arc<LayerFrame>>,
    serial: u64,
    size: (u32, u32),
}

/// The per-canvas slot. Created on the page thread, read on the window thread.
pub struct LayerSlot {
    id: u32,
    inner: Mutex<Inner>,
    pixels_requested: AtomicBool,
    /// Asks the page to paint again (used when a layer falls back).
    repaint: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Whether the canvas content may show page content through it.
    translucent: AtomicBool,
    generation: AtomicU64,
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

fn registry() -> &'static Mutex<HashMap<u32, Weak<LayerSlot>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<u32, Weak<LayerSlot>>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

type Waker = Arc<dyn Fn() + Send + Sync>;

fn waker() -> &'static Mutex<Option<Waker>> {
    static WAKER: OnceLock<Mutex<Option<Waker>>> = OnceLock::new();
    WAKER.get_or_init(Default::default)
}

/// The window sets a callback that wakes its next display frame whenever any
/// slot gets a new frame. It may be called from any thread.
pub fn set_frame_waker(callback: Option<Waker>) {
    if let Ok(mut slot) = waker().lock() {
        *slot = callback;
    }
}

fn wake_window() {
    let callback = waker().lock().ok().and_then(|slot| slot.clone());
    if let Some(callback) = callback {
        callback();
    }
}

/// The slot behind a layer id, if its canvas is still alive.
pub fn lookup_slot(id: u32) -> Option<Arc<LayerSlot>> {
    registry().lock().ok()?.get(&id)?.upgrade()
}

/// Layer id hidden in a placeholder pixel: the page painter draws a GPU canvas
/// as a 1x1 image with alpha 0 whose RGB bytes carry the slot id, so the
/// snapshot walker can tell which fragment is which canvas.
pub fn id_from_placeholder_pixel(rgba: &[u8]) -> Option<u32> {
    match rgba {
        [r, g, b, 0] => Some(u32::from_le_bytes([*r, *g, *b, 0])),
        _ => None,
    }
}

impl LayerSlot {
    /// Create and register a slot. `repaint` makes the page paint again.
    pub fn new(repaint: Arc<dyn Fn() + Send + Sync>, translucent: bool) -> Arc<Self> {
        // 24 bits fit in the placeholder pixel. Skip ids still in use.
        let mut map = registry().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, slot| slot.strong_count() > 0);
        let id = loop {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed) & 0x00FF_FFFF;
            if id != 0 && !map.contains_key(&id) {
                break id;
            }
        };
        let slot = Arc::new(Self {
            id,
            inner: Mutex::new(Inner::default()),
            pixels_requested: AtomicBool::new(false),
            repaint: Mutex::new(Some(repaint)),
            translucent: AtomicBool::new(translucent),
            generation: AtomicU64::new(0),
        });
        map.insert(id, Arc::downgrade(&slot));
        slot
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// The 1x1 RGBA bytes the page painter draws instead of the canvas.
    pub fn placeholder_pixel(&self) -> [u8; 4] {
        let [r, g, b, _] = self.id.to_le_bytes();
        [r, g, b, 0]
    }

    /// Pixel size of the newest published frame, `(0, 0)` before the first.
    pub fn size(&self) -> (u32, u32) {
        self.inner.lock().map_or((0, 0), |inner| inner.size)
    }

    /// Increases whenever a frame is published.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn is_translucent(&self) -> bool {
        self.translucent.load(Ordering::Relaxed)
    }

    /// Publish a finished frame. The previous unseen frame is dropped, which
    /// returns its buffer to the canvas.
    pub fn publish(&self, mut frame: LayerFrame) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.serial += 1;
            frame.serial = inner.serial;
            inner.size = (frame.width, frame.height);
            inner.pending = Some(frame);
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        wake_window();
    }

    /// Window side: the newest frame whose GPU work is done.
    pub fn acquire(&self) -> Acquired {
        let Ok(mut inner) = self.inner.lock() else {
            return Acquired { frame: None, waiting: false };
        };
        let mut waiting = false;
        if let Some(pending) = inner.pending.take() {
            if pending.is_ready() {
                inner.shown = Some(Arc::new(pending));
            } else {
                inner.pending = Some(pending);
                waiting = true;
            }
        }
        Acquired { frame: inner.shown.clone(), waiting }
    }

    /// Stop using layers for this canvas: the page reads pixels back from now
    /// on and paints the canvas picture itself.
    pub fn request_pixels(&self) {
        if self.pixels_requested.swap(true, Ordering::AcqRel) {
            return;
        }
        let repaint = self.repaint.lock().ok().and_then(|slot| slot.clone());
        if let Some(repaint) = repaint {
            repaint();
        }
    }

    pub fn pixels_requested(&self) -> bool {
        self.pixels_requested.load(Ordering::Acquire)
    }
}

impl Drop for LayerSlot {
    fn drop(&mut self) {
        if let Ok(mut map) = registry().lock() {
            map.remove(&self.id);
        }
    }
}

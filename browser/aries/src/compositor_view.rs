//! The window side of the compositor: hands commits from the page to the
//! compositor thread, draws the frames it publishes, and turns what it
//! reports back into tab commands. `ARIES_COMPOSITOR=0` keeps all of this off
//! and the surface uses its old page-image path.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use aries_compositor::animation::{AnimationCommand, AnimationSpec};
use aries_compositor::frame::{Frame, QuadSource};
use aries_compositor::raster::{RasterError, TileBuffer, TileJob, TilePixels, TileRaster};
use aries_compositor::scroll::{InputEvent, ScrollKey};
use aries_compositor::{Compositor, CompositorEvent, CompositorHandle, Config, Size};
use aries_core::RendererDocumentLifecycleIdentity;
use aries_core::page::compositor::{CompositorCommit, GpuTileImage};
use gpui::{BgraImage, Bounds, ContentMask, PaintQuad, Pixels, Window, point, px, size};

use crate::gpu_layers::GpuLayerPainter;

/// Raster used before the first commit: there is no content to draw yet.
struct NoContent;

impl TileRaster for NoContent {
    fn raster(&self, _job: &TileJob) -> Result<TileBuffer, RasterError> {
        Err(RasterError::Stale)
    }
}

/// A key the compositor scrolls for, as sent to the page when it must see it.
#[derive(Clone)]
pub(super) struct PendingKey {
    pub key: &'static str,
}

pub(super) struct SurfaceCompositor {
    _owner: Compositor,
    pub handle: CompositorHandle,
    events: std::sync::mpsc::Receiver<CompositorEvent>,
    /// `(document, epoch)` of the tree handed over last.
    committed: Option<(RendererDocumentLifecycleIdentity, u64)>,
    raster: Option<usize>,
    animations: Option<Arc<[AnimationSpec]>>,
    pub document: Option<RendererDocumentLifecycleIdentity>,
    /// Document origin and CSS size of the snapshot the last commit came from.
    pub capture: ((f32, f32), (f32, f32)),
    /// Wheel events sent to the compositor, waiting for its verdict.
    pub pending_wheels: VecDeque<aries_core::RendererViewportWheelInput>,
    /// Keys sent to the compositor, waiting for its verdict.
    pub pending_keys: VecDeque<(PendingKey, u8)>,
    /// A scrollbar drag the compositor owns.
    pub drag: bool,
    tiles: HashMap<usize, Rc<BgraImage>>,
    /// The frame drawn last.
    pub frame: Option<Arc<Frame>>,
}

impl SurfaceCompositor {
    /// `None` when `ARIES_COMPOSITOR=0` or the thread could not start.
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        if !aries_compositor::enabled() {
            return None;
        }
        let (owner, events) = match Compositor::spawn(Config::default(), Arc::new(NoContent), wake) {
            Ok(started) => started,
            Err(error) => {
                eprintln!("Aries: compositor thread did not start, drawing on the page thread ({error})");
                return None;
            }
        };
        let handle = owner.handle();
        Some(Self {
            _owner: owner,
            handle,
            events,
            committed: None,
            raster: None,
            animations: None,
            document: None,
            capture: ((0.0, 0.0), (0.0, 0.0)),
            pending_wheels: VecDeque::new(),
            pending_keys: VecDeque::new(),
            drag: false,
            tiles: HashMap::new(),
            frame: None,
        })
    }

    pub fn take_events(&mut self) -> Vec<CompositorEvent> {
        self.events.try_iter().collect()
    }

    /// Forget the page (tab switch, navigation to a new process).
    pub fn reset(&mut self, window: &mut Window) {
        self.handle.reset();
        self.committed = None;
        self.raster = None;
        self.animations = None;
        self.document = None;
        self.pending_wheels.clear();
        self.pending_keys.clear();
        self.drag = false;
        self.frame = None;
        for (_, image) in self.tiles.drain() {
            window.drop_bgra_image(&image);
        }
    }

    /// Gives the compositor what changed in this commit.
    pub fn hand_over(&mut self, commit: &CompositorCommit, viewport: Size) {
        if self.document != Some(commit.document) {
            self.handle.reset();
            self.committed = None;
            self.animations = None;
            self.document = Some(commit.document);
        }
        let raster = Arc::as_ptr(&commit.raster).cast::<()>() as usize;
        if self.raster != Some(raster) {
            self.raster = Some(raster);
            self.handle.set_raster(Arc::clone(&commit.raster));
        }
        if self.committed != Some((commit.document, commit.tree.epoch)) {
            self.committed = Some((commit.document, commit.tree.epoch));
            self.handle.commit((*commit.tree).clone());
        }
        if !self.animations.as_ref().is_some_and(|last| Arc::ptr_eq(last, &commit.animations)) {
            self.animations = Some(Arc::clone(&commit.animations));
            self.handle.animation(AnimationCommand::Sync(commit.animations.to_vec()));
        }
        self.capture = (commit.capture_origin, commit.capture_size);
        self.handle.resize(viewport);
    }

    /// True once the compositor has drawn a frame of the current document.
    pub fn is_drawing(&self) -> bool {
        self.document.is_some() && self.frame.is_some()
    }

    /// Whether a window point (viewport CSS px) is over an overlay scrollbar.
    pub fn over_scrollbar(&self, position: (f64, f64)) -> bool {
        let at = aries_compositor::Point::new(position.0 as f32, position.1 as f32);
        self.frame
            .as_ref()
            .is_some_and(|frame| frame.scrollbars.iter().any(|bar| bar.track.inflate(2.0).contains(at)))
    }

    /// Keyboard scrolling may run on the compositor for this key.
    pub fn scroll_key(&self, key: &str, modifiers: u8) -> Option<(ScrollKey, PendingKey)> {
        if modifiers & 0b1111 != 0 || !self.frame.as_ref().is_some_and(|frame| frame.keyboard_scroll) {
            return None;
        }
        let (scroll, name) = match key {
            "up" => (ScrollKey::LineUp, "ArrowUp"),
            "down" => (ScrollKey::LineDown, "ArrowDown"),
            "left" => (ScrollKey::LineLeft, "ArrowLeft"),
            "right" => (ScrollKey::LineRight, "ArrowRight"),
            "pageup" => (ScrollKey::PageUp, "PageUp"),
            "pagedown" => (ScrollKey::PageDown, "PageDown"),
            "home" => (ScrollKey::Home, "Home"),
            "end" => (ScrollKey::End, "End"),
            _ => return None,
        };
        Some((scroll, PendingKey { key: name }))
    }

    pub fn input(&self, event: InputEvent) {
        self.handle.input(event);
    }

    /// Draws the newest compositor frame into `bounds`. Returns false when
    /// there is no frame yet.
    pub fn paint(
        &mut self,
        bounds: Bounds<Pixels>,
        zoom: f32,
        window: &mut Window,
        layers: &mut GpuLayerPainter,
    ) -> bool {
        // Present = vsync: ask for the next frame now so the compositor
        // follows the display instead of its own timer.
        self.handle.begin_frame();
        let Some(frame) = self.handle.latest_frame() else {
            return false;
        };
        let css = (frame.viewport.width.max(1.0), frame.viewport.height.max(1.0));
        let (sx, sy) = Self::frame_scale(bounds, css, zoom);
        // Place the frame at its native CSS-to-window scale anchored top-left
        // and clip to `bounds`, so an older frame during resize is cropped or
        // shows background rather than stretching.
        let frame_bounds = Bounds::new(
            bounds.origin,
            size(px(css.0 * sx), px(css.1 * sy)),
        );
        let to_window = |x: f32, y: f32, w: f32, h: f32| {
            Bounds::new(
                point(bounds.origin.x + px(x * sx), bounds.origin.y + px(y * sy)),
                size(px(w * sx), px(h * sy)),
            )
        };
        window.paint_quad(PaintQuad::new(bounds).background(color(frame.background.0, 1.0)));
        layers.begin_compositor_frame();
        let mut drawn: HashSet<usize> = HashSet::new();
        for quad in &frame.quads {
            let clip = quad
                .clip
                .map(|clip| to_window(clip.x, clip.y, clip.width, clip.height).intersect(&bounds))
                .unwrap_or(bounds);
            if clip.size.width <= px(0.) || clip.size.height <= px(0.) || quad.opacity <= 0.0 {
                continue;
            }
            let t = quad.transform;
            let axis_aligned = t.is_axis_aligned() && t.a > 0.0 && t.d > 0.0;
            let mapped = t.map_rect(quad.rect);
            let target = to_window(mapped.x, mapped.y, mapped.width, mapped.height);
            match &quad.source {
                QuadSource::Solid(fill) | QuadSource::Checker(fill) => {
                    window.with_content_mask(Some(ContentMask { bounds: clip, fade_out: Default::default() }), |window| {
                        window.paint_quad(PaintQuad::new(target).background(color(fill.0, quad.opacity)));
                    });
                }
                QuadSource::External(_) => {
                    // GPU canvases and video are drawn by the layer painter after the page.
                }
                QuadSource::Tile { buffer, src } => {
                    let key = Arc::as_ptr(buffer) as usize;
                    let matrix = [
                        f64::from(t.a),
                        f64::from(t.b),
                        f64::from(t.c),
                        f64::from(t.d),
                        f64::from(t.e),
                        f64::from(t.f),
                    ];
                    let rect = [quad.rect.x, quad.rect.y, quad.rect.width, quad.rect.height];
                    let source = [src.x, src.y, src.width, src.height];
                    let clip_css = quad.clip.map(|clip| [clip.x, clip.y, clip.width, clip.height]);
                    match &buffer.pixels {
                        TilePixels::Gpu(tile) => {
                            if let Some(image) = tile.as_any().downcast_ref::<GpuTileImage>() {
                                window.with_content_mask(
                                    Some(ContentMask { bounds, fade_out: Default::default() }),
                                    |window| {
                                        layers.paint_compositor_texture(
                                            key as u64, &image.0.texture, source, rect, matrix, quad.opacity, clip_css, frame_bounds, css, window,
                                        );
                                    },
                                );
                            }
                        }
                        TilePixels::Bgra(pixels) => {
                            // Plain placement: GPUI draws the image. Opacity,
                            // rotation and skew go through the GPU pass.
                            let simple = axis_aligned && quad.opacity >= 0.999;
                            if !simple
                                && let Some(texture) = layers.upload_tile(key as u64, buffer.width, buffer.height, pixels, window)
                            {
                                window.with_content_mask(
                                    Some(ContentMask { bounds, fade_out: Default::default() }),
                                    |window| {
                                        layers.paint_compositor_texture(
                                            key as u64, &texture, source, rect, matrix, quad.opacity, clip_css, frame_bounds, css, window,
                                        );
                                    },
                                );
                                drawn.insert(key);
                                continue;
                            }
                            let fresh = !self.tiles.contains_key(&key);
                            let image = match self.tiles.get(&key) {
                                Some(image) => image.clone(),
                                None => match BgraImage::new(size(buffer.width.into(), buffer.height.into())) {
                                    Ok(image) => {
                                        let image = Rc::new(image);
                                        self.tiles.insert(key, image.clone());
                                        image
                                    }
                                    Err(_) => continue,
                                },
                            };
                            drawn.insert(key);
                            // The whole image placed so that `src` lands on the quad.
                            let scale_x = f32::from(target.size.width) / src.width.max(1e-3);
                            let scale_y = f32::from(target.size.height) / src.height.max(1e-3);
                            let whole = Bounds::new(
                                point(target.origin.x - px(src.x * scale_x), target.origin.y - px(src.y * scale_y)),
                                size(px(buffer.width as f32 * scale_x), px(buffer.height as f32 * scale_y)),
                            );
                            let mask = target.intersect(&clip);
                            window.with_content_mask(Some(ContentMask { bounds: mask, fade_out: Default::default() }), |window| {
                                if let Err(error) =
                                    window.paint_bgra_image(whole, &image, fresh.then_some(pixels.as_slice()))
                                {
                                    eprintln!("Could not draw a compositor tile: {error:#}");
                                }
                            });
                        }
                    }
                }
            }
        }
        layers.end_compositor_frame();
        // CPU tile images no frame uses any more.
        let stale: Vec<usize> = self.tiles.keys().copied().filter(|key| !drawn.contains(key)).collect();
        for key in stale {
            if let Some(image) = self.tiles.remove(&key) {
                window.drop_bgra_image(&image);
            }
        }
        self.frame = Some(frame);
        true
    }

    fn frame_scale(bounds: Bounds<Pixels>, css: (f32, f32), zoom: f32) -> (f32, f32) {
        let zoom = zoom.max(f32::EPSILON);
        let expected_w = css.0 * zoom;
        let expected_h = css.1 * zoom;
        let fits = (expected_w - f32::from(bounds.size.width)).abs() < 1.5
            && (expected_h - f32::from(bounds.size.height)).abs() < 1.5;
        if fits {
            (
                f32::from(bounds.size.width) / css.0.max(1.0),
                f32::from(bounds.size.height) / css.1.max(1.0),
            )
        } else {
            (zoom, zoom)
        }
    }

    /// Where GPU canvases of the page go: the snapshot's surface, moved by
    /// the compositor's root scroll.
    pub fn canvas_bounds(&self, bounds: Bounds<Pixels>, zoom: f32) -> Option<(Bounds<Pixels>, (f32, f32))> {
        let frame = self.frame.as_ref()?;
        let ((origin_x, origin_y), (width, height)) = self.capture;
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let css = (frame.viewport.width.max(1.0), frame.viewport.height.max(1.0));
        let (sx, sy) = Self::frame_scale(bounds, css, zoom);
        let dx = origin_x - frame.root_scroll.x;
        let dy = origin_y - frame.root_scroll.y;
        Some((
            Bounds::new(
                point(bounds.origin.x + px(dx * sx), bounds.origin.y + px(dy * sy)),
                size(px(width * sx), px(height * sy)),
            ),
            (width, height),
        ))
    }
}

/// `0xAARRGGBB` with an extra opacity, as a GPUI colour.
fn color(argb: u32, opacity: f32) -> gpui::Rgba {
    let alpha = ((((argb >> 24) & 0xff) as f32) * opacity.clamp(0.0, 1.0)).round() as u32;
    gpui::rgba(((argb & 0x00ff_ffff) << 8) | alpha)
}

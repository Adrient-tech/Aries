//! Messages between a renderer process and the compositor in the browser
//! process, and the browser-side raster that asks the renderer for tiles.
//!
//! They travel inside the existing renderer channel as one opaque, versioned
//! byte string per message (`RendererRequest::Compositor` and
//! `RendererEvent::Compositor`), so the channel code does not need to know the
//! layout of these messages.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use aries_ipc::{Bytes, DecodeError, Decoder, Encoder, Wire};
use parking_lot::Mutex;

use crate::animation::{AnimationCommand, AnimationEvent};
use crate::geometry::Rect;
use crate::layer::{LayerId, LayerTree};
use crate::raster::{RasterError, TileBuffer, TileJob, TilePixels, TileRaster};
use crate::scroll::ScrollReport;

/// Bumped when a message layout changes. A peer with another version is ignored.
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest tile a renderer may be asked for or may send, in pixels per side.
pub const MAX_TILE_SIDE: u32 = 1024;

/// Renderer to browser.
#[derive(Debug)]
pub enum FromRenderer {
    /// A new layer tree. Sent only when layout or paint changed. `document`
    /// is the renderer's document number, `viewport_revision` the viewport
    /// the tree was painted for.
    Commit { document: u64, viewport_revision: u64, tree: LayerTree },
    /// Start, pause or cancel a compositor animation. A layer new in the
    /// newest commit may be animated right after it.
    Animation(AnimationCommand),
    TileReady { request: u64, width: u32, height: u32, pixels: Bytes },
    /// Same as `TileReady`, with pixels in a `memfd` passed as an `SCM_RIGHTS` fd.
    TileReadyShm { request: u64, width: u32, height: u32 },
    TileFailed { request: u64, stale: bool },
}

/// Browser to renderer.
#[derive(Debug)]
pub enum ToRenderer {
    /// Draw this part of a layer and answer with `TileReady` or `TileFailed`.
    TileRequest {
        request: u64,
        document: u64,
        layer: LayerId,
        version: u64,
        rect: Rect,
        scale: f32,
        width: u32,
        height: u32,
    },
    /// The request is no longer needed.
    TileCancel { request: u64 },
    /// The compositor moved a scroller: apply the offset to the DOM and fire `scroll`.
    Scroll(ScrollReport),
    /// A wheel event the compositor already scrolled for: dispatch the DOM
    /// events, do not scroll. `phase` as in `RendererRequest::Wheel`.
    Wheel { position: (f64, f64), buttons: i32, delta: (f64, f64), modifiers: u8, phase: u8, precise: bool },
    Animation(AnimationEvent),
    /// The compositor draws this commit now.
    Committed { epoch: u64 },
    CommitRejected { epoch: u64 },
}

impl Wire for FromRenderer {
    fn encode(&self, out: &mut Encoder) {
        out.u32(PROTOCOL_VERSION);
        match self {
            Self::Commit { document, viewport_revision, tree } => {
                out.u8(0).u64(*document).u64(*viewport_revision);
                tree.encode(out);
            }
            Self::Animation(command) => {
                out.u8(1);
                command.encode(out);
            }
            Self::TileReady { request, width, height, pixels } => {
                out.u8(2).u64(*request).u32(*width).u32(*height);
                pixels.encode(out);
            }
            Self::TileFailed { request, stale } => {
                out.u8(3).u64(*request).bool(*stale);
            }
            Self::TileReadyShm { request, width, height } => {
                out.u8(4).u64(*request).u32(*width).u32(*height);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        if input.u32()? != PROTOCOL_VERSION {
            return Err(DecodeError::BadTag(0xfe));
        }
        Ok(match input.u8()? {
            0 => Self::Commit {
                document: input.u64()?,
                viewport_revision: input.u64()?,
                tree: LayerTree::decode(input)?,
            },
            1 => Self::Animation(AnimationCommand::decode(input)?),
            2 => {
                let request = input.u64()?;
                let width = input.u32()?;
                let height = input.u32()?;
                let pixels = Bytes::decode(input)?;
                Self::TileReady { request, width, height, pixels }
            }
            3 => Self::TileFailed { request: input.u64()?, stale: input.bool()? },
            4 => Self::TileReadyShm {
                request: input.u64()?,
                width: input.u32()?,
                height: input.u32()?,
            },
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for ToRenderer {
    fn encode(&self, out: &mut Encoder) {
        out.u32(PROTOCOL_VERSION);
        match self {
            Self::TileRequest { request, document, layer, version, rect, scale, width, height } => {
                out.u8(0).u64(*request).u64(*document);
                layer.encode(out);
                out.u64(*version);
                rect.encode(out);
                out.f64(f64::from(*scale)).u32(*width).u32(*height);
            }
            Self::TileCancel { request } => {
                out.u8(1).u64(*request);
            }
            Self::Scroll(report) => {
                out.u8(2);
                report.encode(out);
            }
            Self::Animation(event) => {
                out.u8(3);
                event.encode(out);
            }
            Self::Committed { epoch } => {
                out.u8(4).u64(*epoch);
            }
            Self::CommitRejected { epoch } => {
                out.u8(5).u64(*epoch);
            }
            Self::Wheel { position, buttons, delta, modifiers, phase, precise } => {
                out.u8(6).f64(position.0).f64(position.1).i32(*buttons).f64(delta.0).f64(delta.1);
                out.u8(*modifiers).u8(*phase).bool(*precise);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        if input.u32()? != PROTOCOL_VERSION {
            return Err(DecodeError::BadTag(0xfe));
        }
        Ok(match input.u8()? {
            0 => {
                let request = input.u64()?;
                let document = input.u64()?;
                let layer = LayerId::decode(input)?;
                let version = input.u64()?;
                let rect = Rect::decode(input)?;
                let scale = input.f64()? as f32;
                let width = input.u32()?;
                let height = input.u32()?;
                if !scale.is_finite()
                    || scale <= 0.0
                    || width == 0
                    || height == 0
                    || width > MAX_TILE_SIDE
                    || height > MAX_TILE_SIDE
                {
                    return Err(DecodeError::TooLong);
                }
                Self::TileRequest { request, document, layer, version, rect, scale, width, height }
            }
            1 => Self::TileCancel { request: input.u64()? },
            2 => Self::Scroll(ScrollReport::decode(input)?),
            3 => Self::Animation(AnimationEvent::decode(input)?),
            4 => Self::Committed { epoch: input.u64()? },
            5 => Self::CommitRejected { epoch: input.u64()? },
            6 => {
                let position = (input.f64()?, input.f64()?);
                let buttons = input.i32()?;
                let delta = (input.f64()?, input.f64()?);
                if !(position.0.is_finite() && position.1.is_finite() && delta.0.is_finite() && delta.1.is_finite()) {
                    return Err(DecodeError::BadTag(0xfd));
                }
                Self::Wheel {
                    position,
                    buttons,
                    delta,
                    modifiers: input.u8()?,
                    phase: input.u8()?,
                    precise: input.bool()?,
                }
            }
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

/// Raster for a layer of a page that lives in a renderer process: each tile is
/// a request to the renderer, which draws it with the same display list it
/// paints the page from. A worker thread blocks until the reply arrives.
pub struct RemoteRaster {
    send: Box<dyn Fn(ToRenderer) -> bool + Send + Sync>,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, Sender<Result<TileBuffer, RasterError>>>>,
    timeout: Duration,
}

impl RemoteRaster {
    /// `send` writes one message to the renderer; it returns false when the renderer is gone.
    pub fn new(send: impl Fn(ToRenderer) -> bool + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            send: Box::new(send),
            next: AtomicU64::new(1),
            waiting: Mutex::new(HashMap::new()),
            timeout: Duration::from_secs(15),
        })
    }

    /// Feeds a tile reply from the renderer. Other messages and unknown requests are ignored.
    pub fn deliver(&self, message: &FromRenderer) {
        let owned = match message {
            FromRenderer::TileReady { request, width, height, pixels } => FromRenderer::TileReady {
                request: *request,
                width: *width,
                height: *height,
                pixels: Bytes(pixels.0.clone()),
            },
            FromRenderer::TileFailed { request, stale } => FromRenderer::TileFailed {
                request: *request,
                stale: *stale,
            },
            _ => return,
        };
        self.deliver_with_shm(owned, None);
    }

    /// Feeds a tile reply from the renderer along with an optional shared-memory
    /// pixel slice for `TileReadyShm`.
    pub fn deliver_with_shm(&self, message: FromRenderer, shm: Option<&[u8]>) {
        let (request, result) = match message {
            FromRenderer::TileReady { request, width, height, pixels } => {
                let ok = width > 0
                    && height > 0
                    && width <= MAX_TILE_SIDE
                    && height <= MAX_TILE_SIDE
                    && u64::from(width) * u64::from(height) * 4 == pixels.0.len() as u64;
                if ok {
                    (
                        request,
                        Ok(TileBuffer {
                            width,
                            height,
                            pixels: TilePixels::Bgra(pixels.0),
                        }),
                    )
                } else {
                    (request, Err(RasterError::Failed("tile size does not match its pixels".into())))
                }
            }
            FromRenderer::TileReadyShm { request, width, height } => {
                let expected = usize::try_from(u64::from(width) * u64::from(height) * 4);
                let valid = width > 0
                    && height > 0
                    && width <= MAX_TILE_SIDE
                    && height <= MAX_TILE_SIDE;
                match (valid, expected, shm) {
                    (true, Ok(expected), Some(bytes)) if bytes.len() == expected => (
                        request,
                        Ok(TileBuffer {
                            width,
                            height,
                            pixels: TilePixels::Bgra(bytes.to_vec()),
                        }),
                    ),
                    _ => (request, Err(RasterError::Failed("tile shared buffer missing or invalid".into()))),
                }
            }
            FromRenderer::TileFailed { request, stale } => (
                request,
                Err(if stale {
                    RasterError::Stale
                } else {
                    RasterError::Failed("renderer could not draw the tile".into())
                }),
            ),
            _ => return,
        };
        if let Some(waiter) = self.waiting.lock().remove(&request) {
            let _ = waiter.send(result);
        }
    }

    /// Fails every waiting request (the renderer died).
    pub fn fail_all(&self) {
        for (_, waiter) in self.waiting.lock().drain() {
            let _ = waiter.send(Err(RasterError::Failed("renderer is gone".into())));
        }
    }
}

impl TileRaster for RemoteRaster {
    fn raster(&self, job: &TileJob) -> Result<TileBuffer, RasterError> {
        let request = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.waiting.lock().insert(request, tx);
        let sent = (self.send)(ToRenderer::TileRequest {
            request,
            document: job.document,
            layer: job.key.layer,
            version: job.version,
            rect: job.rect,
            scale: job.scale,
            width: job.width,
            height: job.height,
        });
        if !sent {
            self.waiting.lock().remove(&request);
            return Err(RasterError::Failed("renderer is gone".into()));
        }
        match rx.recv_timeout(self.timeout) {
            Ok(result) => result,
            Err(_) => {
                self.waiting.lock().remove(&request);
                let _ = (self.send)(ToRenderer::TileCancel { request });
                Err(RasterError::Failed("tile request timed out".into()))
            }
        }
    }
}

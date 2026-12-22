//! Paints screen strips (full-width row bands) on a persistent worker pool.
//!
//! Earlier each frame spawned new threads and gave every strip a new zeroed
//! buffer and a new renderer. Here the threads live for the whole process,
//! each keeps its renderer (and the glyph data inside it) plus one scratch
//! buffer between frames, and a strip without a filter margin renders
//! straight into the caller's frame rows.

use std::cell::RefCell;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock, PoisonError};

use anyrender::ImageRenderer;
use anyrender::PaintScene;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use aries_layout::PaintSnapshot;
use peniko::kurbo::{Affine, Rect};
use rayon::{ThreadPool, ThreadPoolBuilder};

use super::{
    RasterBufferLayout, RasterPaintResources, RasterPixelFormat, convert_raster_output,
    paint_canvas, paint_fragment_stream,
};
use crate::PaintError;

/// Vello CPU rasterizes 4-pixel-high tile rows.
pub(super) const TILE_HEIGHT: u32 = 4;
/// A strip is never split below this many rows; thread hand-off would cost more.
const MIN_BAND_ROWS: u32 = 96;
/// Most worker threads the pool uses.
const MAX_WORKERS: usize = 8;
/// A worker builds a fresh renderer after this many strips, which bounds any
/// cache that grows inside one.
const RENDERER_REUSE_LIMIT: u32 = 4096;

fn pool() -> Option<&'static ThreadPool> {
    static POOL: OnceLock<Option<ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        // The calling raster thread waits while strips paint, so all but one
        // core can work.
        let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        ThreadPoolBuilder::new()
            .num_threads(cores.saturating_sub(1).clamp(1, MAX_WORKERS))
            .thread_name(|index| format!("aries-raster-{index}"))
            .build()
            .ok()
    })
    .as_ref()
}

/// Per-thread state kept between strips and frames.
#[derive(Default)]
struct Worker {
    renderer: Option<VelloCpuImageRenderer>,
    size: (u32, u32),
    uses: u32,
    /// Strip pixels for strips that render more rows than they own.
    scratch: Vec<u8>,
}

impl Worker {
    /// A renderer for a `width` x `height` strip, reusing the previous one
    /// when the width is unchanged.
    fn renderer(&mut self, width: u32, height: u32) -> &mut VelloCpuImageRenderer {
        let reusable = self.uses < RENDERER_REUSE_LIMIT && self.size.0 == width;
        let renderer = match self.renderer.take() {
            Some(mut renderer) if reusable => {
                if self.size.1 == height {
                    renderer.reset();
                } else {
                    renderer.resize(width, height);
                }
                renderer
            }
            _ => {
                self.uses = 0;
                VelloCpuImageRenderer::new(width, height)
            }
        };
        self.size = (width, height);
        self.uses += 1;
        self.renderer.insert(renderer)
    }
}

/// Renders a pre-recorded scene into `pixels` using this thread's cached
/// `VelloCpuImageRenderer` (preserving its glyph cache across tiles).
pub(super) fn render_with_worker(
    width: u32,
    height: u32,
    canvas_color: aries_layout::PaintColor,
    bounds: Rect,
    recording: anyrender::Scene,
    offset: Affine,
    pixels: &mut [u8],
) {
    WORKER.with(|worker| {
        let mut worker = worker.borrow_mut();
        worker.renderer(width, height).render(
            |scene| {
                paint_canvas(scene, canvas_color, bounds);
                scene.append_scene(recording, offset);
            },
            pixels,
        );
    });
}

thread_local! {
    static WORKER: RefCell<Worker> = RefCell::new(Worker::default());
}

/// Paints the rows `start .. start + out.len() / row_bytes` into `out`.
/// `margin` extra rows above and below are rendered (and dropped) so blurred
/// edges match a single full render.
fn paint_band(
    snapshot: &PaintSnapshot,
    layout: RasterBufferLayout,
    margin: u32,
    format: RasterPixelFormat,
    start: u32,
    out: &mut [u8],
) -> Result<(), PaintError> {
    let row_bytes = layout.width as usize * 4;
    let end = start + (out.len() / row_bytes) as u32;
    let band_start = start.saturating_sub(margin) / TILE_HEIGHT * TILE_HEIGHT;
    let band_end = ((end + margin).div_ceil(TILE_HEIGHT) * TILE_HEIGHT).min(layout.height);
    let height = band_end - band_start;
    let mut recording = anyrender::Scene::new();
    let mut resources = RasterPaintResources::for_raster(layout.byte_len);
    paint_fragment_stream(
        &mut recording,
        snapshot,
        &snapshot.fragments,
        f64::from(snapshot.surface.device_scale),
        Rect::new(
            0.0,
            f64::from(band_start),
            f64::from(layout.width),
            f64::from(band_end),
        ),
        &mut resources,
    )?;
    let offset = Affine::translate((0.0, -f64::from(band_start)));
    let bounds = Rect::new(0.0, 0.0, f64::from(layout.width), f64::from(height));
    let canvas_color = snapshot.canvas_color;
    WORKER.with(|worker| {
        let mut worker = worker.borrow_mut();
        if band_start == start && band_end == end {
            // No margin: the strip is exactly the frame rows, so render
            // into them and skip the copy.
            worker.renderer(layout.width, height).render(
                |scene| {
                    paint_canvas(scene, canvas_color, bounds);
                    scene.append_scene(recording, offset);
                },
                out,
            );
        } else {
            let mut band = std::mem::take(&mut worker.scratch);
            band.resize(row_bytes * height as usize, 0);
            worker.renderer(layout.width, height).render(
                |scene| {
                    paint_canvas(scene, canvas_color, bounds);
                    scene.append_scene(recording, offset);
                },
                &mut band,
            );
            let skip = (start - band_start) as usize * row_bytes;
            let length = out.len();
            out.copy_from_slice(&band[skip..skip + length]);
            worker.scratch = band;
        }
    });
    convert_raster_output(out, format);
    Ok(())
}

/// Paints the given rows of `pixels` and leaves every other row untouched.
/// `ranges` must be sorted, disjoint, aligned to `TILE_HEIGHT` (except at the
/// bottom edge) and inside the frame.
pub(super) fn render_ranges(
    snapshot: &PaintSnapshot,
    layout: RasterBufferLayout,
    pixels: &mut [u8],
    ranges: &[Range<u32>],
    margin: u32,
    format: RasterPixelFormat,
) -> Result<(), PaintError> {
    let row_bytes = layout.width as usize * 4;
    let total: u32 = ranges.iter().map(|range| range.end - range.start).sum();
    if total == 0 || row_bytes == 0 {
        return Ok(());
    }
    let workers = pool().map_or(1, |pool| pool.current_num_threads()) as u32;
    let rows_per_job = total
        .div_ceil(workers.max(1))
        .max(MIN_BAND_ROWS)
        .div_ceil(TILE_HEIGHT)
        * TILE_HEIGHT;

    // Cut the frame into disjoint row slices, one per job, in frame order.
    let mut jobs: Vec<(u32, &mut [u8])> = Vec::new();
    let mut rest: &mut [u8] = pixels;
    let mut cursor = 0_u32;
    for range in ranges {
        let (_, tail) = std::mem::take(&mut rest).split_at_mut((range.start - cursor) as usize * row_bytes);
        rest = tail;
        cursor = range.start;
        while cursor < range.end {
            let rows = rows_per_job.min(range.end - cursor);
            let (head, tail) = std::mem::take(&mut rest).split_at_mut(rows as usize * row_bytes);
            rest = tail;
            jobs.push((cursor, head));
            cursor += rows;
        }
    }

    let Some(pool) = pool().filter(|_| jobs.len() > 1) else {
        for (start, out) in jobs {
            paint_band(snapshot, layout, margin, format, start, out)?;
        }
        return Ok(());
    };
    let first_error: Mutex<Option<PaintError>> = Mutex::new(None);
    pool.scope(|scope| {
        for (start, out) in jobs {
            let first_error = &first_error;
            scope.spawn(move |_| {
                // A panicking strip keeps its old pixels, as before.
                let result = catch_unwind(AssertUnwindSafe(|| {
                    paint_band(snapshot, layout, margin, format, start, out)
                }));
                if let Ok(Err(error)) = result {
                    first_error
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_or_insert(error);
                }
            });
        }
    });
    match first_error
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
    {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Aligns rows to tile rows, drops empty ranges, and merges ranges that
/// touch or overlap. Output is sorted and disjoint.
pub(super) fn normalize_ranges(ranges: &[Range<u32>], height: u32) -> Vec<Range<u32>> {
    let mut aligned: Vec<Range<u32>> = ranges
        .iter()
        .filter_map(|range| {
            let start = range.start.min(height) / TILE_HEIGHT * TILE_HEIGHT;
            let end = (range.end.min(height).div_ceil(TILE_HEIGHT) * TILE_HEIGHT).min(height);
            (start < end).then_some(start..end)
        })
        .collect();
    aligned.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<u32>> = Vec::with_capacity(aligned.len());
    for range in aligned {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_aligned_sorted_and_merged() {
        let merged = normalize_ranges(&[100..110, 3..9, 8..13, 500..600, 0..0], 520);
        assert_eq!(merged, vec![0..16, 100..112, 500..520]);
    }

    #[test]
    fn empty_and_out_of_frame_ranges_vanish() {
        assert!(normalize_ranges(&[7..7, 900..950], 600).is_empty());
    }
}

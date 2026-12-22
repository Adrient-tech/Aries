//! Playback of animated GIF, WebP and APNG images shown by `<img>` and CSS images.
//!
//! The decode job keeps every composited frame as an `Arc<RgbaImage>`. Paint
//! samples [`ImageAnimation::current`] each time it asks for the element's
//! image (`<img>` is a "live paint image", see `native_replaced_image`), so a
//! frame change needs a repaint and no layout. One process-wide ticker thread
//! sleeps until the earliest frame change among all live animations, then
//! bumps the owning page's visual resource generation, which wakes the
//! viewport. The thread exits when no animation is alive and starts again on
//! the next one.
//!
//! Safe limits: decoding is capped by the caller (`MAX_ANIMATED_IMAGE_BYTES`),
//! the shortest wake interval is `MIN_TICK`, and a finished finite animation
//! stops ticking.

use std::{
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use aries_image::{AnimatedImage, AnimationTimeline, RgbaImage};
use parking_lot::{Condvar, Mutex};

use crate::native_bridge::context_host::visual_resource_generation::VisualResourceGeneration;

/// Composited RGBA an animated `<img>` may retain (all frames together).
pub(super) const MAX_ANIMATED_IMAGE_BYTES: usize = 128 * 1024 * 1024;
/// The ticker never wakes more often than this.
const MIN_TICK: Duration = Duration::from_millis(10);
/// Longest single sleep, so a changed clock or a new animation is noticed.
const MAX_TICK: Duration = Duration::from_secs(5);

/// A decoded animation and its running clock.
pub(super) struct ImageAnimation {
    frames: Vec<Arc<RgbaImage>>,
    timeline: AnimationTimeline,
    /// Set once by [`ImageAnimation::start`]; the clock begins when the image first becomes ready.
    started: OnceLock<(Instant, VisualResourceGeneration)>,
    /// Frame index last published to the page.
    published: AtomicUsize,
}

impl ImageAnimation {
    /// Splits a decoded animation into per-frame shared pixels. Returns the
    /// animation and its first frame (the static fallback and `pixels` value).
    pub(super) fn from_decoded(animated: AnimatedImage) -> Option<(Arc<Self>, Arc<RgbaImage>)> {
        if !animated.is_animated() {
            return None;
        }
        let timeline = animated.timeline();
        if animated.truncated {
            tracing::debug!(
                frames = animated.frames.len(),
                "animated image exceeded a frame or byte limit; playing the frames that fit"
            );
        }
        let frames: Vec<Arc<RgbaImage>> = animated
            .frames
            .into_iter()
            .map(|frame| Arc::new(frame.image))
            .collect();
        let first = frames.first()?.clone();
        Some((
            Arc::new(Self {
                frames,
                timeline,
                started: OnceLock::new(),
                published: AtomicUsize::new(0),
            }),
            first,
        ))
    }

    /// Decoded RGBA bytes held by all frames.
    #[cfg(test)]
    pub(super) fn byte_len(&self) -> usize {
        self.frames.iter().map(|frame| frame.byte_len()).sum()
    }

    /// Starts the clock (first call wins) and registers with the ticker.
    pub(super) fn start(self: &Arc<Self>, visual: &VisualResourceGeneration) {
        if self.started.set((Instant::now(), visual.clone())).is_ok() {
            ticker().register(self);
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.started
            .get()
            .map_or(0, |(start, _)| start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64)
    }

    fn index_now(&self) -> usize {
        self.timeline
            .frame_at(self.elapsed_ms())
            .index
            .min(self.frames.len() - 1)
    }

    /// The frame to paint now.
    pub(super) fn current(&self) -> Arc<RgbaImage> {
        self.frames[self.index_now()].clone()
    }

    /// Time until the shown frame changes; `None` when the animation is over.
    fn next_change(&self) -> Option<Duration> {
        self.timeline
            .frame_at(self.elapsed_ms())
            .next_change_ms
            .map(Duration::from_millis)
    }

    /// Publishes a frame change to the page. Returns whether anything changed.
    fn publish_if_changed(&self) -> bool {
        let index = self.index_now();
        if self.published.swap(index, Ordering::AcqRel) == index {
            return false;
        }
        if let Some((_, visual)) = self.started.get() {
            visual.bump();
        }
        true
    }
}

struct Ticker {
    state: Mutex<TickerState>,
    wake: Condvar,
}

#[derive(Default)]
struct TickerState {
    animations: Vec<Weak<ImageAnimation>>,
    running: bool,
    /// Incremented by every registration, so the ticker notices an animation
    /// that arrived while it was computing its sleep.
    registrations: u64,
}

fn ticker() -> &'static Arc<Ticker> {
    static TICKER: OnceLock<Arc<Ticker>> = OnceLock::new();
    TICKER.get_or_init(|| {
        Arc::new(Ticker { state: Mutex::new(TickerState::default()), wake: Condvar::new() })
    })
}

impl Ticker {
    fn register(self: &Arc<Self>, animation: &Arc<ImageAnimation>) {
        let mut state = self.state.lock();
        state.animations.push(Arc::downgrade(animation));
        state.registrations += 1;
        if state.running {
            self.wake.notify_one();
            return;
        }
        let this = self.clone();
        match thread::Builder::new()
            .name("aries-image-animation".into())
            .spawn(move || this.run())
        {
            Ok(_) => state.running = true,
            // Without a thread the animation stays on its first frame.
            Err(error) => tracing::warn!(%error, "could not start the image animation ticker"),
        }
    }

    fn run(self: Arc<Self>) {
        loop {
            let mut state = self.state.lock();
            state.animations.retain(|animation| animation.strong_count() > 0);
            let seen_registrations = state.registrations;
            let live: Vec<Arc<ImageAnimation>> =
                state.animations.iter().filter_map(Weak::upgrade).collect();
            if live.is_empty() {
                state.running = false;
                return;
            }
            // Drop finished finite animations from the schedule; their last
            // frame was already published by the pass that finished them.
            let mut sleep = MAX_TICK;
            let mut finished = Vec::new();
            drop(state);
            for animation in &live {
                animation.publish_if_changed();
                match animation.next_change() {
                    Some(wait) => sleep = sleep.min(wait),
                    None => finished.push(Arc::as_ptr(animation)),
                }
            }
            let mut state = self.state.lock();
            if !finished.is_empty() {
                state
                    .animations
                    .retain(|weak| weak.upgrade().is_some_and(|a| !finished.contains(&Arc::as_ptr(&a))));
            }
            drop(live);
            if state.animations.is_empty() {
                state.running = false;
                return;
            }
            if state.registrations != seen_registrations {
                continue;
            }
            let _ = self.wake.wait_for(&mut state, sleep.max(MIN_TICK));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aries_image::{AnimationFrame, AnimationLoops, RasterImageFormat};

    fn frame(value: u8, ms: u32) -> AnimationFrame {
        AnimationFrame {
            image: RgbaImage::try_new(1, 1, vec![value, 0, 0, 255]).unwrap(),
            duration_ms: ms,
        }
    }

    fn animated(loops: AnimationLoops) -> AnimatedImage {
        AnimatedImage {
            format: RasterImageFormat::Gif,
            width: 1,
            height: 1,
            loops,
            frames: vec![frame(1, 200), frame(2, 200)],
            truncated: false,
        }
    }

    #[test]
    fn single_frame_images_do_not_animate() {
        let still = AnimatedImage {
            frames: vec![frame(1, 0)],
            ..animated(AnimationLoops::Infinite)
        };
        assert!(ImageAnimation::from_decoded(still).is_none());
    }

    #[test]
    fn the_clock_selects_the_frame_and_publishes_changes() {
        let (animation, first) = ImageAnimation::from_decoded(animated(AnimationLoops::Infinite)).unwrap();
        assert_eq!(first.rgba[0], 1);
        assert_eq!(animation.frames.len(), 2);
        assert_eq!(animation.byte_len(), 8);
        // Not started: stays on the first frame and publishes nothing.
        assert_eq!(animation.current().rgba[0], 1);
        assert!(!animation.publish_if_changed());
        let visual = VisualResourceGeneration::default();
        animation.start(&visual);
        assert_eq!(animation.current().rgba[0], 1);
        std::thread::sleep(Duration::from_millis(260));
        assert_eq!(animation.current().rgba[0], 2);
        let before = visual.current();
        animation.publish_if_changed();
        assert!(visual.current() >= before);
    }
}

//! Page timeline recorder behind DevTools `Tracing` (the Performance panel).
//!
//! The engine marks the work it does for a page (script, style, layout,
//! paint, frames) with [`span`], [`complete`] and [`instant`]. Nothing is
//! recorded until [`start`] runs; while stopped, every call is one relaxed
//! atomic load. [`stop`] returns the events as trace-event records (the JSON the Performance panel loads).
//!
//! Timestamps are microseconds of the monotonic clock (`CLOCK_MONOTONIC`),
//! the clock V8's CPU profiler uses, so the trace's script samples and these
//! events share one time line.

// Aries' lint config prefers parking_lot, which this crate does not depend on.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

/// Most events kept for one recording. A longer recording drops its newest
/// events and reports how many in [`Recording::dropped`].
const MAX_EVENTS: usize = 400_000;

/// One recorded event, in the shape of a trace-event record.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineEvent {
    pub name: &'static str,
    pub category: &'static str,
    /// Trace phase: `X` complete, `I` instant, `b`/`e` async begin and end.
    pub phase: char,
    pub timestamp_us: f64,
    pub duration_us: f64,
    pub thread: u64,
    /// A JSON object text (`{"key":1}`), or empty for no arguments.
    pub args: String,
}

/// What [`stop`] returns.
#[derive(Debug, Default)]
pub struct Recording {
    pub events: Vec<TimelineEvent>,
    pub dropped: usize,
    pub start_us: f64,
}

struct State {
    events: Vec<TimelineEvent>,
    dropped: usize,
    start_us: f64,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State { events: Vec::new(), dropped: 0, start_us: 0.0 });

/// Whether a recording is running.
#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Microseconds of the monotonic clock.
pub fn now_us() -> f64 {
    #[cfg(unix)]
    {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `time` is a valid, writable timespec for the whole call.
        let status = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
        if status == 0 {
            return time.tv_sec as f64 * 1_000_000.0 + time.tv_nsec as f64 / 1_000.0;
        }
    }
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1_000_000.0
}

fn thread_id() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::thread::current().id().hash(&mut hasher);
    // Trace viewers read thread ids as JSON numbers: keep them below 2^53.
    hasher.finish() & ((1u64 << 53) - 1)
}

fn push(event: TimelineEvent) {
    let Ok(mut state) = STATE.lock() else { return };
    if state.events.len() >= MAX_EVENTS {
        state.dropped += 1;
    } else {
        state.events.push(event);
    }
}

/// Starts a recording. A recording already running restarts empty.
pub fn start() {
    if let Ok(mut state) = STATE.lock() {
        state.events.clear();
        state.dropped = 0;
        state.start_us = now_us();
    }
    ENABLED.store(true, Ordering::SeqCst);
}

/// Ends the recording and hands its events over (empty when none ran).
pub fn stop() -> Recording {
    ENABLED.store(false, Ordering::SeqCst);
    let Ok(mut state) = STATE.lock() else { return Recording::default() };
    Recording {
        events: std::mem::take(&mut state.events),
        dropped: std::mem::take(&mut state.dropped),
        start_us: state.start_us,
    }
}

/// Records a finished piece of work that began at `start_us` and took `duration_us`.
pub fn complete(category: &'static str, name: &'static str, start_us: f64, duration_us: f64, args: &str) {
    if !enabled() {
        return;
    }
    push(TimelineEvent {
        name,
        category,
        phase: 'X',
        timestamp_us: start_us,
        duration_us: duration_us.max(0.0),
        thread: thread_id(),
        args: args.to_owned(),
    });
}

/// Records something that happened now.
pub fn instant(category: &'static str, name: &'static str, args: &str) {
    if !enabled() {
        return;
    }
    push(TimelineEvent {
        name,
        category,
        phase: 'I',
        timestamp_us: now_us(),
        duration_us: 0.0,
        thread: thread_id(),
        args: args.to_owned(),
    });
}

/// Records `duration` of work that just ended, as one event that ends now.
pub fn complete_ending_now(category: &'static str, name: &'static str, duration: std::time::Duration, args: &str) {
    if !enabled() {
        return;
    }
    let micros = duration.as_secs_f64() * 1_000_000.0;
    complete(category, name, now_us() - micros, micros, args);
}

/// Records the time between creating it and dropping it.
pub struct Span {
    category: &'static str,
    name: &'static str,
    start_us: f64,
}

/// Starts a [`Span`]. While no recording runs this reads no clock.
#[inline]
pub fn span(category: &'static str, name: &'static str) -> Option<Span> {
    enabled().then(|| Span { category, name, start_us: now_us() })
}

impl Drop for Span {
    fn drop(&mut self) {
        complete(self.category, self.name, self.start_us, now_us() - self.start_us, "");
    }
}

/// Renders one event as a trace-event object (`pid` is the process id).
pub fn to_json(event: &TimelineEvent, pid: u32) -> String {
    let mut out = format!(
        "{{\"name\":\"{}\",\"cat\":\"{}\",\"ph\":\"{}\",\"ts\":{:.3},\"pid\":{pid},\"tid\":{}",
        event.name, event.category, event.phase, event.timestamp_us, event.thread
    );
    if event.phase == 'X' {
        out.push_str(&format!(",\"dur\":{:.3}", event.duration_us));
    }
    if event.phase == 'I' {
        out.push_str(",\"s\":\"t\"");
    }
    if event.args.is_empty() {
        out.push_str(",\"args\":{}");
    } else {
        out.push_str(",\"args\":");
        out.push_str(&event.args);
    }
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // The recorder is process-global: one test drives all of it.
    #[test]
    fn records_only_between_start_and_stop() {
        assert!(span("devtools.timeline", "Idle").is_none());
        instant("devtools.timeline", "Before", "");
        start();
        {
            let _span = span("devtools.timeline", "Layout");
        }
        instant("devtools.timeline", "DrawFrame", "{\"frame\":1}");
        complete_ending_now("devtools.timeline", "Paint", std::time::Duration::from_micros(250), "");
        let recording = stop();
        instant("devtools.timeline", "After", "");
        let names: Vec<_> = recording.events.iter().map(|event| event.name).collect();
        assert_eq!(names, ["Layout", "DrawFrame", "Paint"]);
        assert!(recording.events[0].duration_us >= 0.0);
        let json = to_json(&recording.events[1], 7);
        assert!(json.contains("\"ph\":\"I\"") && json.contains("\"args\":{\"frame\":1}"), "{json}");
        assert!(stop().events.is_empty());
    }
}

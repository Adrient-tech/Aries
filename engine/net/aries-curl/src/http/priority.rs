//! Load-order policy for the shared curl scheduler.
//!
//! Page assets (HTML, CSS, fonts, scripts, images, fetch/XHR) are admitted
//! before bulk transfers (video, audio, large media range reads, prefetch).
//! A bulk transfer never waits forever: after `BULK_MAX_WAIT` it is admitted
//! even while page loads are still running, but with a small connection share.

use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// Scheduler rank of bulk transfers. Every page-asset rank is above this.
pub const BULK_PRIORITY: u8 = 0;

/// Longest time a bulk transfer waits for page assets before it is admitted.
pub const BULK_MAX_WAIT: Duration = Duration::from_secs(3);

/// Bulk transfers running at once while page work is in flight.
pub const BULK_SHARE_WHILE_BUSY: usize = 1;

/// Bulk transfers running at once when nothing else is in flight.
pub const BULK_SHARE_WHEN_IDLE: usize = 3;

/// Bulk transfers to one origin at once. Leaves the rest of the per-origin
/// connection budget (6 on HTTP/1) to CSS and scripts.
pub const BULK_PER_ORIGIN_MAX: usize = 2;

static CRITICAL_PAGE_LOADS: OnceLock<Mutex<HashMap<u64, usize>>> = OnceLock::new();

fn critical_page_loads() -> &'static Mutex<HashMap<u64, usize>> {
    CRITICAL_PAGE_LOADS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Stable key of one page load, derived from its document URL without the
/// fragment. The renderer uses the same key for the guard and for requests.
pub fn page_key_for_url(url: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let without_fragment = url.split('#').next().unwrap_or(url);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    without_fragment.hash(&mut hasher);
    hasher.finish()
}

/// Held by a document from creation until its DOMContentLoaded. While a guard
/// for page `key` is alive, new bulk transfers of that page wait (until
/// `BULK_MAX_WAIT`). Other pages are not affected.
#[derive(Debug)]
pub struct CriticalPageLoadGuard {
    page_key: u64,
}

/// Called with `(page_key, true)` when a document starts its critical load
/// and `(page_key, false)` when it ends. The out-of-process network helper
/// uses this to mirror the gate, since its scheduler runs in another process.
pub type PageGateListener = Arc<dyn Fn(u64, bool) + Send + Sync>;

static PAGE_GATE_LISTENERS: OnceLock<Mutex<Vec<(u64, PageGateListener)>>> = OnceLock::new();
static NEXT_PAGE_GATE_LISTENER: AtomicUsize = AtomicUsize::new(1);

/// Adds a listener for gate changes in this process. Keep the returned id
/// and pass it to [`remove_page_gate_listener`] when the listener's owner
/// (a network-helper connection) goes away.
pub fn add_page_gate_listener(listener: PageGateListener) -> u64 {
    let id = NEXT_PAGE_GATE_LISTENER.fetch_add(1, Ordering::SeqCst) as u64;
    PAGE_GATE_LISTENERS
        .get_or_init(Default::default)
        .lock()
        .push((id, listener));
    id
}

/// Removes a listener added by [`add_page_gate_listener`].
pub fn remove_page_gate_listener(id: u64) {
    if let Some(listeners) = PAGE_GATE_LISTENERS.get() {
        listeners.lock().retain(|(listener_id, _)| *listener_id != id);
    }
}

fn notify_page_gate(page_key: u64, loading: bool) {
    let Some(listeners) = PAGE_GATE_LISTENERS.get() else {
        return;
    };
    let listeners: Vec<PageGateListener> = listeners
        .lock()
        .iter()
        .map(|(_, listener)| listener.clone())
        .collect();
    for listener in listeners {
        listener(page_key, loading);
    }
}

/// Documents currently in their critical load, per page key.
pub fn critical_page_load_snapshot() -> Vec<(u64, usize)> {
    critical_page_loads()
        .lock()
        .iter()
        .map(|(key, count)| (*key, *count))
        .collect()
}

/// Marks one document as still loading its critical HTML/CSS/JS.
pub fn begin_critical_page_load(page_key: u64) -> CriticalPageLoadGuard {
    *critical_page_loads().lock().entry(page_key).or_insert(0) += 1;
    notify_page_gate(page_key, true);
    CriticalPageLoadGuard { page_key }
}

impl Drop for CriticalPageLoadGuard {
    fn drop(&mut self) {
        {
            let mut loads = critical_page_loads().lock();
            if let Some(count) = loads.get_mut(&self.page_key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    loads.remove(&self.page_key);
                }
            }
        }
        notify_page_gate(self.page_key, false);
    }
}

/// Documents still loading critical resources: for one page, or (`None`,
/// used by transfers that carry no page key) across all pages.
pub fn critical_page_loads_in_flight(page_key: Option<u64>) -> usize {
    let loads = critical_page_loads().lock();
    match page_key {
        Some(key) => loads.get(&key).copied().unwrap_or(0),
        None => loads.values().sum(),
    }
}

/// True when two transfers belong to the same page or either has no page key.
pub(crate) fn same_page(a: Option<u64>, b: Option<u64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Inputs of one bulk admission decision. Pure so it can be unit tested.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BulkAdmission {
    pub waited: Duration,
    pub page_jobs_pending: bool,
    pub page_jobs_active: usize,
    pub critical_loads: usize,
    pub bulk_active: usize,
    pub bulk_active_same_origin: usize,
    pub total_active: usize,
    pub max_active: usize,
}

impl BulkAdmission {
    pub(crate) fn admits(self) -> bool {
        // Keep one global slot free for page assets.
        if self.max_active > 1 && self.total_active + 1 >= self.max_active {
            return false;
        }
        if self.bulk_active_same_origin >= BULK_PER_ORIGIN_MAX {
            return false;
        }
        let page_busy =
            self.page_jobs_pending || self.page_jobs_active > 0 || self.critical_loads > 0;
        if self.waited >= BULK_MAX_WAIT {
            // Starvation guard: a small share is always allowed.
            return self.bulk_active < BULK_SHARE_WHILE_BUSY.max(1);
        }
        if self.page_jobs_pending || self.critical_loads > 0 {
            return false;
        }
        if page_busy {
            return self.bulk_active < BULK_SHARE_WHILE_BUSY;
        }
        self.bulk_active < BULK_SHARE_WHEN_IDLE
    }
}

/// Shared flow control between a curl write callback and the body consumer.
///
/// The producer asks `should_pause` before it hands a chunk on and returns
/// `WriteError::Pause` when the consumer is behind. The consumer reports what
/// it read with `on_consumed`. The scheduler calls `take_resumable` every
/// tick and unpauses the transfer once the buffer drained below `low`.
#[derive(Debug)]
pub struct CurlBodyBackpressure {
    buffered: AtomicUsize,
    paused: AtomicBool,
    high: usize,
    low: usize,
}

impl CurlBodyBackpressure {
    pub fn new(high: usize, low: usize) -> Arc<Self> {
        Arc::new(Self {
            buffered: AtomicUsize::new(0),
            paused: AtomicBool::new(false),
            high: high.max(1),
            low: low.min(high.saturating_sub(1)),
        })
    }

    /// Producer side: true when the chunk must not be delivered now.
    pub fn should_pause(&self) -> bool {
        if self.buffered.load(Ordering::SeqCst) >= self.high {
            self.paused.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }

    pub fn on_produced(&self, bytes: usize) {
        self.buffered.fetch_add(bytes, Ordering::SeqCst);
    }

    pub fn on_consumed(&self, bytes: usize) {
        let _ = self
            .buffered
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                Some(value.saturating_sub(bytes))
            });
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffered.load(Ordering::SeqCst)
    }

    /// Scheduler side: true once when a paused transfer may continue.
    pub(crate) fn take_resumable(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
            && self.buffered.load(Ordering::SeqCst) <= self.low
            && self.paused.swap(false, Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle() -> BulkAdmission {
        BulkAdmission {
            waited: Duration::ZERO,
            page_jobs_pending: false,
            page_jobs_active: 0,
            critical_loads: 0,
            bulk_active: 0,
            bulk_active_same_origin: 0,
            total_active: 0,
            max_active: 256,
        }
    }

    #[test]
    fn bulk_waits_for_pending_page_jobs_then_starts_after_timeout() {
        let mut a = idle();
        a.page_jobs_pending = true;
        assert!(!a.admits());
        a.waited = BULK_MAX_WAIT;
        assert!(a.admits());
        a.bulk_active = 1;
        assert!(!a.admits(), "starvation share is one transfer");
    }

    #[test]
    fn bulk_waits_while_a_document_is_loading_critical_resources() {
        let mut a = idle();
        a.critical_loads = 1;
        assert!(!a.admits());
    }

    #[test]
    fn bulk_gets_one_slot_while_page_transfers_are_in_flight() {
        let mut a = idle();
        a.page_jobs_active = 2;
        assert!(a.admits());
        a.bulk_active = 1;
        assert!(!a.admits());
    }

    #[test]
    fn bulk_never_takes_the_last_global_slot_or_more_than_the_origin_share() {
        let mut a = idle();
        a.max_active = 4;
        a.total_active = 3;
        assert!(!a.admits());
        let mut b = idle();
        b.bulk_active_same_origin = BULK_PER_ORIGIN_MAX;
        assert!(!b.admits());
    }

    #[test]
    fn backpressure_pauses_at_high_and_resumes_at_low() {
        let bp = CurlBodyBackpressure::new(100, 20);
        assert!(!bp.should_pause());
        bp.on_produced(100);
        assert!(bp.should_pause());
        assert!(!bp.take_resumable());
        bp.on_consumed(85);
        assert!(bp.take_resumable());
        assert!(!bp.take_resumable());
        assert!(!bp.should_pause());
    }

    #[test]
    fn critical_page_load_guard_counts_and_releases() {
        let key = page_key_for_url("https://guard-test.invalid/a#frag");
        assert_eq!(key, page_key_for_url("https://guard-test.invalid/a"));
        let other = page_key_for_url("https://guard-test.invalid/b");
        let guard = begin_critical_page_load(key);
        assert_eq!(critical_page_loads_in_flight(Some(key)), 1);
        assert_eq!(critical_page_loads_in_flight(Some(other)), 0);
        drop(guard);
        assert_eq!(critical_page_loads_in_flight(Some(key)), 0);
    }
}

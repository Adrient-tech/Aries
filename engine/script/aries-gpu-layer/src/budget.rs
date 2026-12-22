//! One memory budget for everything the browser keeps on the GPU on purpose:
//! shared dmabuf images (WebGL, video), the page raster ring and the
//! compositor tiles.
//!
//! Why: on an integrated GPU the "VRAM" is a small carve-out of system RAM
//! (2 GB on the test machine). When the kernel cannot place a buffer it
//! rejects the command stream with -ENOMEM, and Mesa then aborts the whole
//! process. So memory is reserved here first; when the budget or the system is
//! short, owners are asked to evict, and when that is not enough the request
//! is refused and the caller uses its CPU path.
//!
//! Rules: every owner calls [`MemoryBudget::try_reserve`] before it allocates
//! and keeps the returned [`Reservation`] for as long as the memory lives
//! (dropping it gives the bytes back). Evictors run on the thread that asked
//! for memory, without any budget lock held; they must not block and must
//! only free memory they can free right now.

use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

/// Who holds budget memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BudgetOwner {
    /// Dmabuf images shared with a GL driver (WebGL, video).
    SharedImage,
    /// The page raster ring on the window device.
    PageRaster,
    /// The compositor's tiles and layer textures.
    CompositorTiles,
}

impl BudgetOwner {
    const ALL: [BudgetOwner; 3] = [Self::SharedImage, Self::PageRaster, Self::CompositorTiles];

    fn index(self) -> usize {
        self as usize
    }
}

/// Frees memory when the budget is short. Gets the number of bytes wanted and
/// returns how many bytes it released (by dropping reservations).
pub type Evictor = Arc<dyn Fn(u64) -> u64 + Send + Sync>;

/// Bytes held from the budget. Dropping it returns them.
pub struct Reservation {
    budget: &'static MemoryBudget,
    owner: BudgetOwner,
    bytes: u64,
}

impl Reservation {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.used[self.owner.index()].fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

pub struct MemoryBudget {
    limit: AtomicU64,
    used: [AtomicU64; 3],
    evictors: Mutex<Vec<(BudgetOwner, Evictor)>>,
    /// `(checked at, MemAvailable in bytes)`.
    system: Mutex<Option<(Instant, u64)>>,
}

/// Total budget when no device has been configured yet.
const DEFAULT_LIMIT: u64 = 512 << 20;
/// Integrated GPUs: never more than this, whatever the heaps say.
const INTEGRATED_CAP: u64 = 768 << 20;
/// Keep this much system memory free; below it the budget is halved.
const SYSTEM_RESERVE: u64 = 1 << 30;

/// The process-wide budget.
pub fn memory_budget() -> &'static MemoryBudget {
    static BUDGET: OnceLock<MemoryBudget> = OnceLock::new();
    BUDGET.get_or_init(|| MemoryBudget {
        limit: AtomicU64::new(env_limit().unwrap_or(DEFAULT_LIMIT)),
        used: Default::default(),
        evictors: Mutex::new(Vec::new()),
        system: Mutex::new(None),
    })
}

/// `ARIES_GPU_MEMORY_MB` overrides the computed limit.
fn env_limit() -> Option<u64> {
    std::env::var("ARIES_GPU_MEMORY_MB").ok()?.parse::<u64>().ok().map(|mb| mb.saturating_mul(1 << 20))
}

impl MemoryBudget {
    /// Total bytes the browser may hold on the GPU right now. Halved while the
    /// system is short of memory.
    pub fn limit_bytes(&self) -> u64 {
        let limit = self.limit.load(Ordering::Relaxed);
        if self.system_is_short() { limit / 2 } else { limit }
    }

    pub fn used_bytes(&self) -> u64 {
        self.used.iter().map(|used| used.load(Ordering::Acquire)).sum()
    }

    pub fn used_by(&self, owner: BudgetOwner) -> u64 {
        self.used[owner.index()].load(Ordering::Acquire)
    }

    /// Set the limit from the device: integrated GPUs get a quarter of the
    /// largest heap capped at 768 MB, discrete GPUs half of the device-local
    /// heap. Called by `set_shared_gpu`.
    pub(crate) fn configure_for_heaps(&self, integrated: bool, device_local_bytes: u64, largest_heap_bytes: u64) {
        if let Some(limit) = env_limit() {
            self.limit.store(limit, Ordering::Relaxed);
            return;
        }
        let limit = if integrated {
            (largest_heap_bytes / 4).min(INTEGRATED_CAP)
        } else {
            device_local_bytes / 2
        };
        self.limit.store(limit.max(128 << 20), Ordering::Relaxed);
    }

    /// Register what `owner` can free under pressure.
    pub fn set_evictor(&self, owner: BudgetOwner, evictor: Evictor) {
        if let Ok(mut evictors) = self.evictors.lock() {
            evictors.retain(|(existing, _)| *existing != owner);
            evictors.push((owner, evictor));
        }
    }

    /// Reserve `bytes` for `owner`. When the budget is short, other owners
    /// are asked to evict first (the asking owner last), then the request is
    /// refused with `None`: the caller must use its CPU path.
    pub fn try_reserve(&'static self, owner: BudgetOwner, bytes: u64) -> Option<Reservation> {
        if bytes == 0 {
            return Some(Reservation { budget: self, owner, bytes });
        }
        for round in 0..2 {
            let limit = self.limit_bytes();
            if bytes > limit {
                return None;
            }
            // Optimistic add, undone when over the limit: two threads cannot
            // both slip under it.
            self.used[owner.index()].fetch_add(bytes, Ordering::AcqRel);
            if self.used_bytes() <= limit {
                return Some(Reservation { budget: self, owner, bytes });
            }
            self.used[owner.index()].fetch_sub(bytes, Ordering::AcqRel);
            if round == 1 {
                break;
            }
            let wanted = (self.used_bytes() + bytes).saturating_sub(limit);
            self.evict(owner, wanted);
        }
        None
    }

    fn evict(&self, asking: BudgetOwner, mut wanted: u64) {
        let evictors: Vec<(BudgetOwner, Evictor)> = match self.evictors.lock() {
            Ok(evictors) => evictors.clone(),
            Err(_) => return,
        };
        // Other owners first, the asking owner last.
        for pass_asking in [false, true] {
            for (owner, evictor) in &evictors {
                if (*owner == asking) != pass_asking || wanted == 0 {
                    continue;
                }
                wanted = wanted.saturating_sub(evictor(wanted));
            }
        }
    }

    /// True when the system has less than [`SYSTEM_RESERVE`] of memory
    /// available. Read from `/proc/meminfo` at most twice a second.
    fn system_is_short(&self) -> bool {
        let Ok(mut cached) = self.system.lock() else {
            return false;
        };
        let now = Instant::now();
        let stale = cached.is_none_or(|(at, _)| now.duration_since(at) > Duration::from_millis(500));
        if stale {
            let available = std::fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find_map(|line| line.strip_prefix("MemAvailable:"))
                        .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                })
                .map_or(u64::MAX, |kb| kb.saturating_mul(1024));
            *cached = Some((now, available));
        }
        cached.is_some_and(|(_, available)| available < SYSTEM_RESERVE)
    }

    /// Owners and their usage, for logs.
    pub fn report(&self) -> String {
        let parts: Vec<String> = BudgetOwner::ALL
            .iter()
            .map(|owner| format!("{owner:?} {} MB", self.used_by(*owner) >> 20))
            .collect();
        format!("{} of {} MB ({})", self.used_bytes() >> 20, self.limit_bytes() >> 20, parts.join(", "))
    }
}

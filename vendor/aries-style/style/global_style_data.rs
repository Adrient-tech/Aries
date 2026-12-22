/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Global style data

use crate::context::StyleSystemOptions;
#[cfg(feature = "gecko")]
use crate::gecko_bindings::bindings;
use crate::parallel::STYLE_THREAD_STACK_SIZE_KB;
use crate::shared_lock::SharedRwLock;
use crate::thread_state;
use parking_lot::{Mutex, RwLock, RwLockReadGuard};
#[cfg(all(unix, not(target_arch = "wasm32")))]
use std::os::unix::thread::{JoinHandleExt, RawPthread};
#[cfg(windows)]
use std::os::windows::{io::AsRawHandle, prelude::RawHandle};
use std::{io, sync::LazyLock, thread};
use thin_vec::ThinVec;

/// Platform-specific handle to a thread.
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub type PlatformThreadHandle = RawPthread;
/// Platform-specific handle to a thread.
#[cfg(windows)]
pub type PlatformThreadHandle = RawHandle;

/// A noop thread join handle for wasm
/// The usize field is a dummy field to make this type non-zero sized so as not to confuse FFI
#[cfg(all(target_arch = "wasm32", not(feature = "gecko")))]
pub struct DummyThreadHandle;
#[cfg(all(target_arch = "wasm32", not(feature = "gecko")))]
impl DummyThreadHandle {
    /// A noop thread join method for wasm
    pub fn join(&self) {
        // Do nothing
    }
}
#[cfg(all(target_arch = "wasm32", not(feature = "gecko")))]
/// Platform-specific handle to a thread.
pub type PlatformThreadHandle = DummyThreadHandle;

/// Global style data
pub struct GlobalStyleData {
    /// Shared RWLock for CSSOM objects
    pub shared_lock: SharedRwLock,

    /// Global style system options determined by env vars.
    pub options: StyleSystemOptions,
}

/// Global thread pool.
pub struct StyleThreadPool {
    /// How many threads parallel styling can use. If not using a thread pool, this is set to `None`.
    pub num_threads: Option<usize>,

    /// The parallel styling thread pool.
    ///
    /// For leak-checking purposes, we want to terminate the thread-pool, which
    /// waits for all the async jobs to complete. Thus the RwLock.
    style_thread_pool: RwLock<Option<rayon::ThreadPool>>,
}

fn thread_name(index: usize) -> String {
    format!("StyleThread#{}", index)
}

/// JoinHandles for spawned style threads. These will be joined during
/// StyleThreadPool::shutdown() after exiting the thread pool.
///
/// This would be quite inefficient if rayon destroyed and re-created
/// threads regularly during threadpool operation in response to demand,
/// however rayon actually never destroys its threads until the entire
/// thread pool is shut-down, so the size of this list is bounded.
static STYLE_THREAD_JOIN_HANDLES: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());

fn thread_spawn(options: rayon::ThreadBuilder) -> io::Result<()> {
    let mut b = thread::Builder::new();
    if let Some(name) = options.name() {
        b = b.name(name.to_owned());
    }
    if let Some(stack_size) = options.stack_size() {
        b = b.stack_size(stack_size);
    }
    let join_handle = b.spawn(|| options.run())?;
    STYLE_THREAD_JOIN_HANDLES.lock().push(join_handle);
    Ok(())
}

fn thread_startup(_index: usize) {
    thread_state::initialize_layout_worker_thread();
    #[cfg(feature = "gecko")]
    unsafe {
        bindings::Gecko_SetJemallocThreadLocalArena(true);
        let name = thread_name(_index);
        gecko_profiler::register_thread(&name);
    }
}

fn thread_shutdown(_: usize) {
    #[cfg(feature = "gecko")]
    unsafe {
        gecko_profiler::unregister_thread();
        bindings::Gecko_SetJemallocThreadLocalArena(false);
    }
}

impl StyleThreadPool {
    /// Shuts down the thread pool, waiting for all work to complete.
    pub fn shutdown() {
        if STYLE_THREAD_JOIN_HANDLES.lock().is_empty() {
            return;
        }
        {
            // Drop the pool.
            let _ = STYLE_THREAD_POOL.style_thread_pool.write().take();
        }

        // Join spawned threads until all of the threads have been joined. This
        // will usually be pretty fast, as on shutdown there should be basically
        // no threads left running.
        while let Some(join_handle) = STYLE_THREAD_JOIN_HANDLES.lock().pop() {
            let _ = join_handle.join();
        }
    }

    /// Returns a reference to the thread pool.
    ///
    /// We only really want to give read-only access to the pool, except
    /// for shutdown().
    pub fn pool(&self) -> RwLockReadGuard<'_, Option<rayon::ThreadPool>> {
        self.style_thread_pool.read()
    }

    /// Returns a list of the pool's platform-specific thread handles.
    pub fn get_thread_handles(handles: &mut ThinVec<PlatformThreadHandle>) {
        // Force the lazy initialization of STYLE_THREAD_POOL so that the threads get spawned and
        // their join handles are added to STYLE_THREAD_JOIN_HANDLES.
        LazyLock::force(&STYLE_THREAD_POOL);

        for join_handle in STYLE_THREAD_JOIN_HANDLES.lock().iter() {
            #[cfg(all(unix, not(target_arch = "wasm32")))]
            let handle = join_handle.as_pthread_t();
            #[cfg(windows)]
            let handle = join_handle.as_raw_handle();
            #[cfg(all(target_arch = "wasm32", not(feature = "gecko")))]
            let handle = {
                let _ = join_handle;
                DummyThreadHandle
            };

            handles.push(handle);
        }
    }
}

#[cfg(feature = "servo")]
fn aries_style_threads_pref() -> i32 {
    crate::pref!("layout.threads")
}

#[cfg(feature = "gecko")]
fn aries_style_threads_pref() -> i32 {
    crate::pref!("layout.css.aries_style-threads")
}

/// The performance benefit of additional threads seems to level off at around six, so we cap it
/// there on many-core machines (see bug 1431285 comment 14).
///
/// Aries: capped at 4. Style threads compete with script, layout and paint for
/// the same cores, so a smaller pool keeps the page responsive.
pub(crate) const ARIES_STYLE_MAX_THREADS: usize = 4;

/// Aries: number of style worker threads, in order of priority:
///
/// 1. `ARIES_STYLE_THREADS` (`0` or `1` = sequential styling, otherwise capped
///    at `ARIES_STYLE_MAX_THREADS`),
/// 2. the `layout.threads` pref when it is not negative,
/// 3. available cores minus one, at least 1 and at most `ARIES_STYLE_MAX_THREADS`.
fn aries_style_thread_count() -> usize {
    use std::cmp;
    if let Some(value) = std::env::var("ARIES_STYLE_THREADS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
    {
        return cmp::min(value, ARIES_STYLE_MAX_THREADS);
    }
    let threads_pref: i32 = aries_style_threads_pref();
    if threads_pref >= 0 {
        return cmp::min(threads_pref as usize, ARIES_STYLE_MAX_THREADS);
    }
    cmp::min(
        cmp::max(num_cpus::get().saturating_sub(1), 1),
        ARIES_STYLE_MAX_THREADS,
    )
}

/// Global thread pool
pub static STYLE_THREAD_POOL: LazyLock<StyleThreadPool> = LazyLock::new(|| {
    use std::cmp;
    // Aries: see `aries_style_thread_count`.
    let num_threads = aries_style_thread_count();
    let num_threads = cmp::min(num_threads, ARIES_STYLE_MAX_THREADS);
    // Aries: one worker is no faster than the sequential path, so use no pool.
    let (pool, num_threads) = if num_threads <= 1 {
        (None, None)
    } else {
        let workers = rayon::ThreadPoolBuilder::new()
            .spawn_handler(thread_spawn)
            // Aries: the style pool does not adopt the calling thread. Aries
            // can start style from different threads, and `ScopedTLS` needs a
            // fixed worker index per thread. `traverse_dom` hands the work to a
            // pool thread when the caller is not one and waits for it.
            .num_threads(num_threads)
            .thread_name(thread_name)
            .start_handler(thread_startup)
            .exit_handler(thread_shutdown)
            .stack_size(STYLE_THREAD_STACK_SIZE_KB * 1024)
            .build();
        (workers.ok(), Some(num_threads))
    };

    StyleThreadPool {
        num_threads,
        style_thread_pool: RwLock::new(pool),
    }
});

/// Global style data
pub static GLOBAL_STYLE_DATA: LazyLock<GlobalStyleData> = LazyLock::new(|| GlobalStyleData {
    shared_lock: SharedRwLock::new_leaked(),
    options: StyleSystemOptions::default(),
});

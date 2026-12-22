# Aries threading model

This page documents which threads the running browser creates, what each one is
allowed to do, and which work is pooled. Every thread name below is a literal
`std::thread::Builder::name(...)` in the source, so you can match it against a
`ps -T -p <pid>` listing or a debugger backtrace.

## Rules the engine follows

- **One thread per job that must never stall the UI.** I/O, decoding, blocking
  and audio never run on the window/UI thread; they get their own thread or pool.
- **Named threads.** Every spawned thread sets a name, so stacks are readable.
- **Bounded pools scale with the machine.** Pool sizes derive from
  `std::thread::available_parallelism()`, not fixed constants.
- **Pools are lazily created and live for the process.** A pool that has no work
  costs one parked thread, not CPU.
- **Unwinding across V8.** Panics unwind (workspace `panic = "unwind"`) so the
  V8 callback panic barriers can catch them and turn them into script
  exceptions instead of aborting the process.

## Thread inventory

| Thread / pool | Source | Purpose |
| --- | --- | --- |
| main | `browser/aries/src/main.rs` | Event loop, window, input, UI painting |
| `aries-host` | `browser/aries/src/host.rs` | Host-side page command dispatch |
| `aries-renderer-requests` | `browser/aries/src/host.rs` | Requests from the renderer side of the compositor bridge |
| `aries-compositor` | `engine/compositor/aries-compositor/src/thread.rs` | Compositor main loop: layerize, assign tiles, dispatch raster |
| `aries-tile-raster-{n}` | `engine/compositor/aries-compositor/src/thread.rs` | Tile raster pool; size follows CPU count (see below) |
| `aries-net-broker`, `aries-net-relay`, `aries-net-socks`, `aries-net-broker-watch` | `engine/core/aries-process/src/broker.rs` | Network broker process plumbing: relay, SOCKS, watchdog |
| `aries-net-writer` | `engine/core/aries-process/src/net.rs` | Network socket writer |
| curl runtime owner (configurable `thread_name`) | `engine/net/aries-curl/src/runtime.rs` | Single owner thread for the curl multi-handle: all transfers and WebSocket connects run here |
| `aries-video-{n}` | `engine/paint/aries-video/src/worker.rs` | FFmpeg software decode pool; `(cores / 2).clamp(1, 4)` workers |
| `aries-video` | `engine/paint/aries-video/src/lib.rs` | Video worker controller |
| `aries-audio` | `engine/paint/aries-video/src/audio.rs` | Audio playback for media elements |
| `aries-audio-capture` | `engine/paint/aries-video/src/audio.rs` | Audio capture for recording |
| `aries-mpris` | `engine/paint/aries-video/src/mpris.rs` | Media key / MPRIS session |
| `aries-media-remote` | `engine/paint/aries-video/src/remote_media.rs` | Remote media control session |
| `aries-camera`, `aries-microphone`, `aries-screen`, `aries-speaker`, `aries-capture` | `engine/media/aries-capture/src/` | Device capture sessions |
| `aries-ai`, `aries-ai-jobs` | built-in AI agent | Local model and job workers |
| `aries-page-assist` | built-in AI agent | Page assistance tasks |
| `aries-content-blocking`, `aries-content-blocking-refresh`, `aries-blocker-sync` | content blocking | Filter list load, refresh and sync |
| `aries-cookie-sender`, `aries-cookie-relay` | cookie plumbing | Cookie updates between store and network |
| `aries-ext-store` | extensions | Extension storage |
| `aries-internal-pages`, `aries-internal-page-conn` | `browser/aries/src/internal_pages.rs` | `aries://` internal page serving |
| `aries-wallpaper` | `browser/aries/src/wallpaper.rs` | Wallpaper loading |
| `aries-device-chooser` | device chooser UI | Media device selection prompts |
| `aries-rates` | rate limiting | Rate bookkeeping |
| `aries-window-cleanup` | `browser/aries/src/main.rs` | Window teardown |

## Pool sizing

- **Tile raster** (`aries-tile-raster-{n}`, `engine/compositor/aries-compositor/src/thread.rs`):
  `default_raster_threads()` derives the worker count from
  `available_parallelism()`, so raster throughput follows the machine instead of
  a fixed constant. The per-frame tile budget scales the same way.
- **Video decode** (`aries-video-{n}`): half the cores, clamped to 1..=4, created
  on first use and reused for every media element and WebRTC stream.

## What is deliberately single-threaded today

- **Layout** runs on one thread. Parallel layout per subtree is planned
  (see `PLAN.md`); do not assume rayon exists in layout code.
- **Network transfers** share one curl runtime owner thread by design: curl's
  multi interface wants a single driver, and moving blocking work off it is done
  by adding transfers, not threads.
- **The compositor loop** is one thread; only rasterization is pooled.

## Adding a thread

1. Ask whether the work can join an existing pool first (raster, video, curl).
2. If it must be new, spawn with `std::thread::Builder::new().name("aries-…")`
   and keep the name in the pattern above so it lands in this table.
3. Never block the UI thread; if a task can stall, it belongs on a worker.

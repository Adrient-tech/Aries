# Aries architecture

This page describes how Aries is built: its processes, threads, rendering pipeline and source layout. Thread names below match the names you see in `ps -T -p <pid>` or a debugger.

## Processes

Aries runs as a set of cooperating processes. Every helper is the same executable started as `aries --aries-helper=<kind>`. A helper never opens a window.

| Process | Role |
|---|---|
| **Browser** | Window, tabs, address bar, settings, downloads, the compositor and the AI agent. It owns the profile. |
| **Renderer** (one per site) | Parses the page, computes style and layout, runs scripts in V8 and records what to paint. Each site gets its own process. |
| **Network** | Sockets, HTTP, TLS, cookies and the shared HTTP cache, including CORS checks. |
| **Image decode** | Decodes images from untrusted data. |
| **Media** | Demuxes and decodes audio and video with FFmpeg. |
| **Media and image-decode helpers** | Decode video, audio and images outside the page process. A short GPU check process tests the GPU at startup before GPU features turn on. |

### Sandbox

Each process applies its own policy before it handles any data.

- **Landlock** limits which files a process can open. A renderer sees only system libraries, fonts, its profile data and the folders it needs.
- **seccomp** blocks system calls a process does not need, such as `ptrace`, `mount`, `bpf` and `io_uring`.
- The image decode helper has no network and almost no file access. The network helper has sockets but no access to profile files.

### Communication

Processes talk over Unix socket pairs. Messages are length-framed with a small hand-written codec, and large buffers travel as shared memory (`memfd`) file descriptors. The browser treats every byte from a helper as untrusted: it checks lengths and sizes, enforces timeouts, and restarts a helper that misbehaves. A helper dies with its parent.

### Failure handling

A crashed renderer shows a "This page crashed" page in its tab, and Reload starts a fresh process. A helper that fails repeatedly is replaced by in-process work so the browser keeps working. The network helper restarts when it exits.

### Process switches

Set these environment variables to change process behaviour. The full list is in [`docs/SETTINGS.md`](docs/SETTINGS.md).

| Variable | Effect |
|---|---|
| `ARIES_NO_PROCESSES=1` | Run everything in the browser process |
| `ARIES_PROCESS_PER_SITE=0` | Run pages in the browser process |
| `ARIES_NET_PROCESS=0` | No network helper |
| `ARIES_DECODE_PROCESS=0` | Decode images in process |
| `ARIES_MEDIA_PROCESS=0` | Decode media in process |
| `ARIES_SANDBOX=0` | Turn the sandbox off |

## Threads

The engine follows four rules: work that can stall never runs on the UI thread, every thread has a name, pools scale with `available_parallelism()`, and panics unwind so V8 callback barriers can turn them into script exceptions.

| Thread or pool | Purpose |
|---|---|
| main | Event loop, window, input and UI painting |
| `aries-host` | Dispatches page commands from the browser to tabs |
| `aries-renderer-requests` | Requests from the renderer side of the compositor bridge |
| page thread | One per renderer: parse, style, layout and script |
| `aries-compositor` | Compositor loop: builds layers, assigns tiles, dispatches raster, composes frames |
| `aries-tile-raster-{n}` | Tile raster pool, sized from the CPU count |
| `aries-video-{n}` | Video decode pool, `(cores / 2)` clamped to 1 to 4 |
| `aries-video`, `aries-audio`, `aries-audio-capture`, `aries-mpris`, `aries-media-remote` | Video control, audio playback and capture, media keys, remote media |
| `aries-camera`, `aries-microphone`, `aries-screen`, `aries-speaker`, `aries-capture` | Device capture sessions |
| `aries-net-broker`, `aries-net-relay`, `aries-net-socks`, `aries-net-writer` | Network helper plumbing |
| curl owner thread | Drives all HTTP transfers and WebSocket connections |
| `aries-ai`, `aries-ai-jobs`, `aries-page-assist` | AI agent model and job workers |
| `aries-content-blocking`, `aries-content-blocking-refresh`, `aries-blocker-sync` | Filter list load, refresh and sync |
| `aries-cookie-sender`, `aries-cookie-relay` | Cookie updates between store and network |
| `aries-ext-store` | Extension storage |
| `aries-internal-pages`, `aries-internal-page-conn` | Serve `aries://` pages |
| `aries-wallpaper`, `aries-device-chooser`, `aries-window-cleanup` | Wallpaper, device prompts, window teardown |

Layout for one page runs on that page's thread. The compositor loop is one thread, and only rasterisation is pooled. All network transfers share one curl owner thread, because curl's multi interface needs a single driver.

To add a thread, first try to use an existing pool (raster, video or curl). If a new thread is needed, create it with `std::thread::Builder::new().name("aries-...")`.

## Rendering pipeline

```
fetch -> parse -> style -> layout -> paint -> compositor -> screen
```

1. **Fetch.** The network process downloads the document and its sub-resources through the shared HTTP cache. HTML is streamed into the parser as it arrives.
2. **Parse.** The HTML parser builds the DOM. The CSS parser reads stylesheets. Scripts run in V8, with a code cache for repeat visits.
3. **Style.** Selectors are matched and CSS values are computed for each element.
4. **Layout.** Boxes are sized and positioned: block, inline, flexbox, grid, tables and text.
5. **Paint.** The renderer records display items for the page and hands them over as layers.
6. **Compositor.** The compositor thread splits layers into tiles, rasterises them in the tile pool on the GPU, and composes the final frame. Scrolling, pinch zoom and many animations update here without waiting for the page thread.
7. **Screen.** The browser presents the composed frame in the window. Video frames and WebGL or WebGPU canvases arrive as GPU layers and are composed without a copy through the CPU.

### Load priority

Requests are ordered so the page becomes usable first. From highest to lowest:

1. HTML, CSS, fonts and parser-blocking scripts
2. Other scripts, `fetch` and XHR
3. Async and deferred scripts
4. Images
5. Video, audio and prefetch (bulk transfers)

Bulk transfers wait while page-critical requests are pending, use at most a small share of connections, and still start after a short wait so they are never starved. Their read-ahead buffer is bounded, so TCP flow control slows a fast download. Video and iframes below the first screen start after the document has loaded and when they come near the viewport.

## Crate map

The workspace is a Cargo workspace. Folders under the project root:

| Folder | What it holds |
|---|---|
| `browser/aries` | The application: window, tabs, UI, internal pages, downloads, settings, extensions, DevTools, printing and the AI panel |
| `engine/aries-engine` | The engine entry point and the `serve`, `mcp` and related commands |
| `engine/core` | Shared building blocks: IPC, process spawning, sandbox, tracing, time, geometry, fonts and locale, bounded buffers and shared types for pages, fetch, commands and storage |
| `engine/dom` | DOM, HTML parser, encodings, selectors, XPath, SVG DOM, HTML to Markdown |
| `engine/style` | CSS parsing and stylesheet blocking |
| `engine/layout` | `aries-layout`: block, inline, flex, grid and table layout |
| `engine/paint` | Painting, canvas, images, SVG, video and parkable image storage |
| `engine/compositor` | `aries-compositor`: layers, tiles, raster dispatch, frame composition |
| `engine/script` | V8 integration and Web APIs: modules, workers, streams, structured clone, WebGL, WebGPU, Web Audio, Web Crypto, message ports, broadcast channels, file API and extensions (`aries-webext`) |
| `engine/net` | HTTP client (`aries-curl`, `aries-fetch`), cache, cookies, URL and site logic, CSP, DNS, WebSocket, WebTransport, content blocker, sync |
| `engine/media` | Capture, WebRTC and encrypted media plumbing |
| `engine/storage` | Profile, history, session history, passwords, IndexedDB, OPFS, SQLite, web storage and the storage service |
| `engine/platform` | Accessibility, desktop bridge, devices, spellcheck and updates |
| `agent` | The AI agent (`aries-ai*`), MCP server (`aries-mcp`), CDP, WebDriver BiDi and Classic servers, WebMCP, input and the DevTools bridge |
| `tools` | Shared test support and web platform compatibility tooling |
| `vendor` | Vendored third-party sources. Credits are in `THIRD_PARTY_NOTICES.md` |
| `packaging`, `scripts`, `install.sh` | Packaging, helper scripts and the installer |

For how to add code to each area, see [`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md).

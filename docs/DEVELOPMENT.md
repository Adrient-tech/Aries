# Aries development guide

How the repository is laid out, how a page moves through the crates, how to run checks and tests, how to add a Web API, an `aries://` page command or a browser command, and how to contribute.

## Contents

1. [Conventions](#1-conventions)
2. [Repository layout](#2-repository-layout)
3. [Crates](#3-crates)
4. [How a page flows through the crates](#4-how-a-page-flows-through-the-crates)
5. [The browser window](#5-the-browser-window)
6. [Add a Web API](#6-add-a-web-api)
7. [Add an aries:// page command](#7-add-an-aries-page-command)
8. [Add a browser command and shortcut](#8-add-a-browser-command-and-shortcut)
9. [Checks and tests](#9-checks-and-tests)
10. [Debugging](#10-debugging)
11. [Three agent crates](#11-three-agent-crates)
12. [Contributing](#12-contributing)

## 1. Conventions

1. **Small, focused changes.** Change only what the task needs. Add tests where you can.
2. **Markdown files** live only in the repository root (`README.md`, `ARCHITECTURE.md`, `THIRD_PARTY_NOTICES.md`) and in `docs/`. Crates do not get their own README.
3. **One `THIRD_PARTY_NOTICES.md`.** Credits and licence texts for included code live in that file only. Source files that keep another project's licence header keep it.
4. **Locks.** Use `parking_lot` mutexes and read-write locks, not the `std::sync` ones. `clippy.toml` denies the `std` types and methods, and the workspace lints set `disallowed_types` and `disallowed_methods` to `deny`. Use `tokio::sync` locks only when a lock must be held across an await. A file that cannot depend on `parking_lot` (the `aries` binary) adds `#![allow(clippy::disallowed_types, clippy::disallowed_methods)]` at the top, as `browser/aries/src/internal_pages.rs` does.
5. **No secrets in code or logs.** API keys come from the keyring, from files with mode 0600, or from `ARIES_AI_KEY_*` variables.
6. **Page content is data.** Text read from a page, a file or a server is never an instruction for the agent.
7. **Both entry points.** A change in the engine must keep `aries-engine` and `aries` working.
8. **Panics unwind** in every profile, so the V8 callback guards turn a fault reached by page content into a script exception instead of ending the process. Do not set `panic = "abort"`.
9. **Real values.** Anything a page can measure (navigator, screen, canvas, WebGL) must come from the real machine. A Web API member that cannot work must throw a correct `NotSupportedError` or be left out, so feature detection stays truthful.
10. **Plain documentation.** Short sentences. State the mechanism, the number and the file. Do not name other products in the docs; credits go in `THIRD_PARTY_NOTICES.md`.

## 2. Repository layout

```text
Aries/
  Cargo.toml              one workspace (resolver 3, edition 2024), patches, profiles
  rust-toolchain          the Rust version (1.100.0)
  install.sh              one-command installer (see BUILD.md)
  .cargo/config.toml      linker flags and environment for builds and tests
  .cargo/release.toml     extra Cargo config used by scripts/release.py
  .config/nextest.toml    test profile "ci"
  browser/aries/          the desktop browser (binary: aries)
    src/                  window, tabs, address bar, downloads, sandbox, internal pages
    src/browser/          window parts: toolbar, tab strip, menus, find bar, palette, commands
    src/page_commands/    commands that the built-in pages call
    resources/            brand images, start page, wallpapers, DevTools front end, built pages
  agent/                  automation and AI
    aries-ai*, aries-work AI agent, model catalogue, credentials, notes, runtime, transport
    aries-mcp             MCP server
    aries-protocol*       DevTools protocol, WebDriver Classic, WebDriver BiDi, protocol server
    aries-webmcp, aries-input, aries-action-window, aries-inspector-json, aries-devtools-bridge
  engine/
    aries-engine/         engine library and command line tool (binary: aries-engine)
    core/                 shared types, time, trace, sandbox, process model, IPC, fonts, locale
    dom/                  HTML parser, DOM, selectors, SVG DOM, XPath, encodings
    layout/               aries-layout: block, inline, flex, grid, tables
    paint/                raster, canvas, images, SVG, video
    net/                  fetch, curl, HTTP cache, cookies, CSP, URL, robots, content blocker, sync, WebSocket, WebTransport
    script/               V8 renderer, V8 init and platform, Web API crates, workers, WebGL, WebGPU, Web Audio
    media/                capture, WebRTC, encrypted media
    platform/             accessibility, desktop bridge, devices, spellcheck, updates
    storage/              profile, history, passwords, SQLite, IndexedDB
    compositor/           GPU compositor
  vendor/                 pinned and patched libraries (see BUILD.md)
  tools/                  smoke tests, benchmarks, WPT runner, built-in page builder, dev probe
  scripts/                build, install, release scripts
  docs/                   these guides
  packaging/linux/        desktop entry template and metainfo
  LICENSE-MIT, LICENSE-APACHE, THIRD_PARTY_NOTICES.md, license-metadata.json
```

The workspace members are the `members` array in `Cargo.toml`. A folder that is not in that list is not built.

## 3. Crates

| Group | Crates |
|---|---|
| Browser | `aries` |
| Engine entry | `aries-engine` |
| Core | `aries-core` (page runtime), `aries-ipc`, `aries-process`, `aries-sandbox`, `aries-process-signal`, `aries-time`, `aries-trace`, `aries-geometry`, `aries-disk-pool`, `aries-bounded-buffer`, `aries-bounded-json`, `aries-local-executor`, `aries-owner-queue`, `aries-system-fonts`, `aries-system-locale`, `aries-window-features`, `aries-types/*` (shared command, fetch, IndexedDB, page and WebSocket types) |
| DOM | `aries-dom`, `aries-parser`, `aries-selector`, `aries-xpath`, `aries-svg-dom`, `aries-encoding`, `aries-encoding-detector`, `aries-html2md`, `aries-html-input-type`, `aries-html-input-temporal` |
| Style | `aries-css-parse`, `aries-stylesheet-blocking` (the style engine is in `vendor/aries-style`) |
| Layout | `aries-layout` |
| Storage | `aries-browser-profile`, `aries-stores`, `aries-history`, `aries-passwords`, `aries-sqlite`, `aries-indexeddb`, `aries-opfs`, `aries-web-storage`, `aries-session-history`, `aries-storage-service`, `aries-storage-key`, `aries-fs-observer`, `aries-leveldb-parser` |
| Paint | `aries-paint`, `aries-canvas`, `aries-image`, `aries-parkable-image`, `aries-svg`, `aries-svg2anyrender`, `aries-video` |
| Network | `aries-fetch`, `aries-curl`, `aries-http-cache`, `aries-cookie-*`, `aries-csp`, `aries-url`, `aries-url-policy`, `aries-site`, `aries-robots`, `aries-content-blocker`, `aries-content-type`, `aries-charset-parser`, `aries-crypto`, `aries-dns-resolver`, `aries-header-field`, `aries-multipart`, `aries-sync`, `aries-web-bot-auth`, `aries-web-mime`, `aries-websocket`, `aries-webtransport` |
| Script | `aries-renderer-v8`, `aries-v8-init`, `aries-v8-platform`, `aries-script`, `aries-webapi`, `aries-webapi-declare`, `aries-webidl`, `aries-webaudio`, `aries-webgl`, `aries-webgpu`, `aries-webcrypto`, `aries-webext`, `aries-streams`, `aries-structured-clone`, `aries-message-port`, `aries-broadcast-channel`, `aries-shared-worker`, `aries-file-api`, `aries-import-map`, `aries-module-script-tree`, `aries-module-syntax`, `aries-gpu-layer` |
| Media | `aries-capture`, `aries-webrtc`, `aries-eme` |
| Platform | `aries-a11y`, `aries-desktop-bridge`, `aries-devices`, `aries-spell`, `aries-update` |
| Agent | `aries-ai`, `aries-ai-catalog`, `aries-ai-credentials`, `aries-ai-notes`, `aries-ai-page`, `aries-ai-runtime`, `aries-ai-transport`, `aries-work`, `aries-mcp`, `aries-protocol*`, `aries-webmcp`, `aries-input`, `aries-action-window`, `aries-inspector-json`, `aries-devtools-bridge` |

## 4. How a page flows through the crates

```text
address bar text
  -> address_target.rs (browser): URL, keyword, search, aries:// alias
  -> host.rs (browser): BrowserHost starts the engine, sends TabCommand::Navigate
  -> aries-core: page runtime, one document per tab, resource requests
  -> aries-fetch / aries-curl: HTTP, redirects, cookies, cache, CSP, content blocker
  -> aries-parser: HTML into the DOM (aries-dom)
  -> style: CSS parsing, selector matching, computed style (vendor/aries-style, aries-selector)
  -> aries-layout: boxes and text
  -> aries-paint: display list, raster, images, SVG, canvas, video frames
  -> surface.rs (browser): frame buffer shown in the window; input events go back as TabCommands
  JavaScript: aries-renderer-v8 runs V8 (aries-v8-init), Web API objects from aries-webapi, events, timers, workers
```

- Pages run in sandboxed renderer processes, one per tab and site (Linux). The window process holds the window; the network and decode helpers are separate processes. Switches: `ARIES_NO_PROCESSES=1` (everything in one process), `ARIES_PROCESS_PER_SITE=0`, `ARIES_NET_PROCESS=0|1|2`, `ARIES_DECODE_PROCESS=0`, `ARIES_MEDIA_PROCESS=0`, and the `process_per_site` setting. `aries_process::flags` is the one place that reads them. After three renderer start failures in a row the browser runs new tabs in its own process.
- Layout and paint can run on their own threads (`ARIES_NO_LAYOUT_THREAD` and `ARIES_NO_PAINT_THREAD` turn them off).
- The browser talks to the engine with `TabCommand` values (in `host.rs`) and receives `BrowserEvent` values.
- Scripts the browser itself needs (find, mute, source, save page, AI snapshot) go through `TabCommand::Evaluate` and run inside the page.
- Built-in `aries://` pages are static files served from `127.0.0.1` by `internal_pages.rs`. Page code calls the browser through `resources/pages/aries-bridge.js` (`window.aries.invoke`).
- `aries-engine serve` is the same engine without a window. It exposes the DevTools protocol, WebDriver Classic and WebDriver BiDi (`agent/aries-protocol*`).

## 5. The browser window

| File | Role |
|---|---|
| `main.rs` | Parses `--profile-dir`, `--max-fps`, `--mcp-server`, `--mcp-port` and the URL. Installs the sandbox and caches, the internal pages server, the AI backend, the MCP server and the ad blocker. Opens the window. |
| `browser.rs` | `BrowserWindow`: tabs, active tab, popups, events from the engine. Declares the window parts. |
| `browser/split_glue.rs` | Split view: which surface shows which tab, the active side, drag to split, close and swap. Use `surface_for(tab)` and `active_surface()`, never `self.surface` directly. |
| `browser/commands.rs` | One key interceptor and `run_command(id)`. Every command id is handled here. |
| `host.rs` | Engine host, tab connections, renderer processes, download plumbing. |
| `surface.rs` | The page view: frames, mouse, keyboard, text input, drops. |
| `internal_pages.rs` | The loopback page server, `PAGES`, setting get and set, page requests. |
| `page_commands/*.rs` | Feature handlers for page commands (section 7). |
| `settings.rs` | The `settings.json` model. |
| `sandbox.rs` | Landlock and seccomp set-up and helper processes. |
| `ai_backend.rs`, `ai_panel.rs` | The agent thread and the panel UI. |
| `mcp_host.rs` | The window's MCP server. |
| `content_blocking.rs`, `downloads.rs`, `download_page.rs`, `wallpaper.rs`, `start_page.rs`, `favicon.rs`, `crash_report.rs` | One feature each. |

## 6. Add a Web API

A Web API has three parts: the value types and logic, the interface identity, and the V8 binding.

1. **Logic and value types** go in `engine/script/aries-webapi/src/<name>.rs`. Write plain Rust that tests without V8. Export the module from `aries-webapi/src/lib.rs`.
2. **Interface identity.** Add the interface name and its parent to the `interfaces! { ... }` list in `engine/script/aries-webapi/src/interfaces.rs`. Names become `web_api_interfaces::<Name>`.
3. **Constructor entry.** In `engine/script/aries-renderer-v8/src/context_bootstrap/specs/registry.rs` add a `ConstructorSpec` for the interface, and a `ConstructorKind::<Name>` variant in `specs/types.rs`. Kinds that are `Illegal` throw `TypeError: Illegal constructor`, which is right for objects that only the engine creates.
4. **V8 binding.** Create `engine/script/aries-renderer-v8/src/context_bootstrap/<name>.rs` and add `mod <name>;` in `context_bootstrap.rs`. Declare the JavaScript surface with the `aries-webapi-declare` derive macros (`WebApiObject`, `WebApiFunctionTemplate`): `#[webapi(data_property)]`, `#[webapi(method, callback = ...)]`, `#[webapi(accessor_property, getter = ...)]`, constants and slots. Use the `webidl` crate for WebIDL enums, dictionaries and type conversion. `context_bootstrap/video_color_space.rs` is a short complete example.
5. **Template installation.** Match the new `ConstructorKind` in `context_bootstrap/assets/constructor_templates.rs` and call your `install_*_template_bindings` function.
6. **Realm exposure.** Check that the interface is exposed in the realms it needs: window, dedicated worker, service worker.
7. **Tests.** Unit tests next to the logic (`cargo test -p aries-webapi <name>`). For behaviour seen by scripts, add a test in `aries-renderer-v8` or run the web-platform tests for the area with `tools/wpt/aries_wpt.py --area <area>`.

## 7. Add an aries:// page command

A page command is a function the built-in pages call through `window.aries.invoke(command, args)`.

1. Choose the feature file in `browser/aries/src/page_commands/`: `account` (sync), `ai`, `extensions`, `library` (tabs, spaces, bookmarks, history queries), `passwords`, `shell` (keymap, profiles, diagnostics, info pages), `site` (permissions, downloads, zoom, blocker), `storage` (import and export), `system` (updates, login item), `work` (notes, tasks, media, voice). Add a new file only for a new feature area, with `pub mod` and an `.or_else(...)` line in `page_commands/mod.rs::dispatch`.
2. In the file's `handle(command, args) -> Answer`, add a match arm. Return `None` for commands you do not own and `Some(Ok(json))` or `Some(Err(text))` for your own. Read arguments with `args.get("name").and_then(Value::as_str)` and return an error for a missing one. Validate every value (length, characters, URL scheme), because the call comes from a page.
3. The handler runs on a page-server thread and must not touch window toolkit objects. To ask the window to do something, call `page_commands::shell::queue_command(id)` or send a `PageRequest` through `internal_pages` (`request_page_action`). To tell pages about a change, call `internal_pages::global().emit("aries:<event>", payload)`.
4. Core commands (`setting_get`, `setting_set`, `run_command`, `browser_open_url`, `blocker_set_enabled`, `onboarding_finish`, `about_info`, `update_status`) are answered in `internal_pages.rs::dispatch`. Add there only when no feature file fits. Settings keys that map to `settings.json` go through `SettingsChange`, `get_setting` and `set_setting`.
5. Add a unit test in the same file for the pure parts. Handlers are plain functions of `(command, args)`, so they test without a window.
6. A new page needs its name in `PAGES` in `internal_pages.rs`, a `<name>.html` in `browser/aries/resources/pages/` (through `tools/pages/overlay` or `tools/pages/static`) and a check in `tools/pages/build_pages.sh`. Native pages such as `aries://downloads/` stay out of `PAGES`.

## 8. Add a browser command and shortcut

1. Add a row `c("group.name", "Title", "group", "Ctrl+Key")` to `COMMANDS` in `page_commands/shell.rs`. The group is one of `app`, `file`, `edit`, `view`, `history`, `bookmarks`, `window`, `help`. Use an empty key text for no default. The shortcut editor and the command palette read this table.
2. Add a match arm for the id in `BrowserWindow::run_command` in `browser/commands.rs`.
3. Keys that the page and text fields own are reserved (`RESERVED` in `shell.rs`). A bindable default needs Ctrl, Alt or Meta, or is a function key.
4. Add the row to [SHORTCUTS.md](SHORTCUTS.md).
5. For a menu entry, add `self.command_item(id, icon, label, "command.id", colors, cx)` in `browser/menus.rs` (main menu), a `menu_item` in the page right-click menu (`context_menu_view`), or the tab menu (`tab_menu_panel` in `tab_strip.rs`).

## 9. Checks and tests

Use `-j` and `-p` to keep memory use reasonable (see [BUILD.md](BUILD.md#14-memory-and-disk-use)).

```bash
cargo check -p aries -j 2                      # type check one crate
cargo clippy -p aries-url -- -D warnings       # lints, including the lock rules
cargo fmt --all -- --check                     # formatting
cargo test -p aries-url                        # one small crate
cargo test -p aries-webapi canvas              # filter by test name
cargo test -p aries-engine --test cli          # one integration test file
cargo nextest run --profile ci -p aries-layout # if cargo-nextest is installed
```

- `.cargo/config.toml` clears the proxy variables so local test servers work.
- `.config/nextest.toml` defines the `ci` profile: no fail-fast, 2 retries, retried and flaky tests reported, success output hidden.
- `aries-engine` integration tests are in `engine/aries-engine/tests/`. They use `tools/aries-test-support`, a small local HTTP and DevTools protocol helper.
- Browser tests (`cargo test -p aries`) use a window test context. Pure helpers in the browser (`address_target.rs`, `shell.rs`, `commands.rs`) have unit tests that need no window.
- Smoke tests need a built `aries-engine` and the tools named in their `pyproject.toml` or `package.json`: `tools/aries-cdp-smoke`, `tools/aries-webdriver-smoke`, `tools/aries-frontend-smoke`. Benchmarks are in `tools/aries-benchmark`.
- Web-platform tests: `python3 tools/wpt/aries_wpt.py --list-areas`, then `--area <name> --out target/wpt/<run>`. Compare with `--baseline <results.json> --fail-on-regression`. Give the test checkout with `--wpt-root`. When you change Web API behaviour, run the closest area and note the before and after counts.
- `scripts/aries-wpt-run.sh [--wpt-root PATH] [--venv PATH] [--aries-bin PATH]` runs the wdspec tests (uses `uv`).
- `tools/dev/probe.sh` runs `tools/dev/probe.js` inside a development build through `ARIES_DEV_EVAL` and prints the result from the session log.

## 10. Debugging

- Logs: `~/.cache/aries/logs/session-*.log` for every run and `crash-*.log` after a panic, with a backtrace. The newest 20 of each are kept.
- `ARIES_TRACE=info` with `ARIES_CPU_PROFILE=1` prints engine timing events. `ARIES_DEBUG_ANIM` and `ARIES_DEBUG_MEDIA` print animation and media debug output.
- `scripts/dev.sh` builds the `dev-fast` profile with CPU and memory caps, runs it with `RUST_LOG=warn,aries=info` and prints the log folder.
- `aries-engine fetch --dump markdown URL` tests parsing and scripts without the window.
- To isolate a problem, turn features off one at a time: `ARIES_GPU_LAYERS=0`, `ARIES_NO_LAYOUT_THREAD=1`, `ARIES_NO_PAINT_THREAD=1`, `ARIES_V8_CODE_CACHE=0`, `ARIES_V8_SNAPSHOT=0`, `ARIES_SANDBOX=0`, `ARIES_NO_PROCESSES=1`.

## 11. Three agent crates

**`aries-action-window`** batches browser actions without owning a timer.

- The first action opens a one-shot window that ends 1 second later. Later actions join it and do not move the deadline.
- A batch is released by the deadline or by a read barrier such as a screenshot, which flushes first.
- Adjacent scrolls in the same scope become one ordered run. Only the latest complete click in a scope is kept. Other actions keep their order.
- The page loop arms one timer for the next deadline, runs ready batches, and flushes before capture.

**`aries-inspector-json`** carries script-inspector messages through the automation protocol without turning their strings into Rust text.

- It checks the JSON, shares fields between clones, and rewrites the command ID and session on their own.
- Unpaired UTF-16 escapes keep their wire form. The cached text view replaces them with U+FFFD, and the wire output does not change.
- Equality compares the wire form. Compare `message.value()` for text equality.

**`aries-protocol-cdp` schemas** are generated into the build.

- The build merges the local protocol extensions, selects commands and events through `aries-protocol-cdp-defs`, and checks definitions, type references and domain dependencies.
- To add a local event, add it to the `LocalCdpEvent` enum and use it where it is sent. The advertised names come from the enum.
- Keep the schema files unchanged. When you upgrade the script engine, update the schemas from a matching pinned revision.

## 12. Contributing

1. Build and run the checks in section 9 for every crate you touch.
2. Follow the conventions in section 1. Match the style of the surrounding code.
3. Keep a change to one topic. Describe what changed and how you tested it.
4. Do not commit secrets, private keys, profile data or build output. The release signing key stays outside the repository ([BUILD.md](BUILD.md#16-signing-releases)).
5. Code you add is licensed `MIT OR Apache-2.0`, like the workspace. Code taken from another project keeps its licence and gets an entry in `THIRD_PARTY_NOTICES.md`.
6. Report a security problem by email, not in a public issue. See [SECURITY.md](SECURITY.md).

Questions: info@adrient.com

[Back to README](../README.md)

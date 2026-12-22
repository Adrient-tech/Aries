# Aries: hardening and Chrome-parity plan

## Goal and users

Make the Aries engine a browser that AI agents can drive directly (in-process MCP and
local-network MCP, no Playwright/BrowserUse/WebDriver bridge), and bring the engine's
runtime surface — threads, GPU, compositor, media, storage/cookies — up to Chromium
behaviour. Users: agent operators who need a scripted browser, and people who want a
fast desktop browser.

"Working" means: an agent can start `aries-engine mcp`, list tools, navigate a page,
read the DOM, click, screenshot and read console/network logs with no third-party
tools installed; the engine builds and its test suites pass; the security posture of
the agent control surface is documented and tested.

## Scope

In scope:
- Security hardening of the agent control surface (MCP stdio + loopback HTTP), network
  policy, cookie/storage handling, profile files.
- Correctness bugs found by the crate test suites (build, run, fix, regression-test).
- Threading/runtime layout, GPU path, compositor, media (audio/video), storage and
  cookie parity with Chromium, in that order of risk.

Out of scope for now: full web-platform completeness (WPT conformance), extension
compatibility, and cross-machine performance tuning — they follow once the engine
behaves like Chrome.

## Architecture

- Rust workspace; `engine/` holds the crates (core, net, script, style, layout, paint,
  media, compositor), `agent/` the MCP server and AI plumbing, `browser/` the window UI.
- The agent surface is `agent/aries-mcp`: JSON-RPC over stdio, or streamable HTTP on
  127.0.0.1 with a bearer token from the profile. It drives the in-process headless
  engine through CDP (`agent/aries-mcp/src/cdp.rs`), so no external driver exists.
- Safety: `agent/aries-mcp/src/safety.rs` — per-tool policy file, per-site allow list,
  rate limit, approval gate, audit log with redaction.
- Network egress: `engine/net/aries-curl/src/network_policy.rs` (private ranges, DNS
  rebinding, redirect caps) and `engine/net/aries-url-policy` (scheme registry).
- rustls: the process links both `aws-lc-rs` (wtransport) and `ring` (dtls/webrtc). A
  default provider is installed at startup in `engine/aries-engine/src/tls.rs`.

## Risks and assumptions

- The workspace test graph mixes rustls providers; any code that relies on the rustls
  *default* must install it first (fixed for the engine binary and curl TLS tests).
- Media and GPU paths depend on the host drivers/FFmpeg build; CI-less checks on this
  machine cannot prove other machines.
- No git history is available inside this working copy (the user has not committed),
  so fixes are reasoned from the code and tests rather than from blame.

## Phase 1: Threat model, findings, and agent-controlled browser proof

Goal: name the trust boundaries of the agent surface, fix the highest-severity issue
with a regression test, and prove an agent can drive the browser end-to-end.

- [x] Threat model for MCP stdio/HTTP, profile files, network policy, cookies.
- [x] Fix: ambiguous rustls crypto provider (panic class) — startup installer in
      `engine/aries-engine/src/tls.rs` + regression test; TLS test servers select the
      provider explicitly.
- [x] MCP stdio end-to-end: initialize, tools/list, navigate, snapshot, get_text,
      evaluate denial, screenshot, unknown tool/method.
- [x] Findings report with severity and evidence (docs/SECURITY_AUDIT.md).

Acceptance: `aries-engine mcp` answers a scripted client over stdio against a local
page; `cargo test` passes for the engine, MCP, protocol, cookie and URL crates.

## Phase 2: Network and storage parity

Goal: cookies, storage and network behaviour that match Chromium on the same inputs.

- [ ] Cookie store: SameSite, partitioned cookies, priority, eviction order covered by
      cross-implementation tests.
- [ ] Storage: quota and eviction per origin; IndexedDB and CacheStorage survive restart.
- [ ] Network: HTTP/2 and HTTP/3 error mapping; proxy auth; TLS session resumption.

Acceptance: a scripted crawl of a cookie/storage test site produces the same stored
state as Chromium for the same steps.

## Phase 3: Media

Goal: audio and video playback with the same codec coverage and controls as Chrome.

- [ ] Media pipeline: demux/decode/clock, seek, buffering states, tracks.
- [ ] Audio output device selection and volume; video frame delivery to the compositor.
- [ ] MSE and EME hooks where licensed; captions and text tracks.

Acceptance: a local video plays, seeks and reports `timeupdate`; audio plays; no
dropped-frame storm at 60 Hz.

## Phase 4: GPU, compositor, threads

Goal: compositor-driven rendering on the GPU with a deterministic thread model.

- [x] Layerisation and tile scheduling on the compositor thread; scroll and transform
      animations off the main thread. Present in `engine/compositor/aries-compositor`
      (`thread.rs` owns the tree, tile manager and animation clock); the raster pool
      size now follows the machine instead of a fixed 3
      (`Config::default` → `default_raster_threads`, `ARIES_RASTER_THREADS` overrides).
      Verified by the compositor suite (28 passed); no 60 fps measurement yet.
- [x] GPU raster and compositing paths behind a fallback to CPU. Present in
      `browser/aries/src/gpu_layers.rs` with the contract in
      `.agents/design/gpu-compositor-contract.md`; not re-verified this run.
- [x] Threading model: network, renderer, compositor, media, GPU process boundaries
      documented and enforced. Media decodes on its own pool (`aries-video-{n}`,
      `engine/paint/aries-video/src/worker.rs`); every thread in the runtime is listed
      in [docs/THREADING.md](docs/THREADING.md). Enforced by naming and by the rule
      that blocking work never runs on the UI thread.

Acceptance: a scrolling and animated page stays at 60 fps with the main thread busy;
CPU fallback renders identically. **Not met — no measurement harness yet.**

## Phase 5: Performance

Goal: beat other browsers on cold start and page load on low-end machines.

- [ ] Startup budget with measurements (cold start, first paint, tab open).
- [ ] Renderer warm-up, snapshotting, and code-cache reuse.
- [ ] Benchmark harness with before/after numbers in the repository.

Acceptance: published numbers on at least three hardware profiles, with a regression
gate in CI.

## Recently closed (with evidence)

- Top-level image navigation renders the engine image document instead of a blank
  page: `engine/script/aries-renderer-v8/src/document_response_decoder.rs`
  (`is_image_document_mime`, `image_document_markup`); SVG stays a markup document.
- Modal and lightbox scroll lock: the paint snapshot carries the root scroller's
  policy (`root_scroll`, filled by `root_scroll_record`), and the renderer zeroes an
  axis whose viewport forbids user scrolling
  (`runtime/page_viewport.rs`). Test:
  `viewport_overflow_hidden_locks_root_user_scrolling`.
- Context menu: "Save image as…" and "Save link as…"
  (`browser/aries/src/browser/menus.rs`, `save_media.rs`, `host.rs`). In-process tabs
  fetch with the page's credentials; remote tabs start the download from the page.
  The file lands in the download list through `Downloads::adopt_finished`.
- Compositor raster workers follow the machine, and each frame feeds eight tiles per
  worker (32–128) instead of a fixed 32 (`Thread::draw` in `thread.rs`).
- Release script: `scripts/release.py` read its version from
  `<root>/aries-engine/Cargo.toml`, which does not exist; it now reads
  `engine/aries-engine/Cargo.toml`.
- Documentation: the missing [`docs/AUDIT.md`](docs/AUDIT.md) page (referenced from
  README and several guides) now exists and is written from the source;
  [`docs/THREADING.md`](docs/THREADING.md) is new; the stale `panic = "abort"`,
  DevTools, extensions, user-agent and version statements across the guides are
  corrected.

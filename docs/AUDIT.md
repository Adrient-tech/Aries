# Known limitations and web platform status

This page lists what Aries does not do yet, so you can tell a real gap from a
bug. It is written from the source; each entry names where the behaviour lives.
Pages that feature-detect correctly keep working when something here is missing.

## How to read this page

- **Working** means the implementation exists, is wired into the browser and has
  automated tests.
- **Partial** means the main path works but some members are missing or return
  conservative values.
- **Missing** means the member is absent or throws `NotSupportedError`. Feature
  detection (`if ('x' in navigator)`) sees the truth.

## Browser window and UI

| Area | Status | Note |
| --- | --- | --- |
| Tabs, address bar, navigation, history, downloads | Working | |
| Context menu: save image, save link, copy image address, inspect | Working | Page-credentialed fetch, `%20`-safe file names, download entry |
| Developer tools (Elements, Console, Network, Sources) | Working | `browser/aries/src/devtools.rs`, opened from the menu or F12 |
| View source | Working | `browser/aries/src/browser/reader.rs` renders the page source with line numbers |
| Image/media viewer pages | Working | `image/*`, `audio/*` and `video/*` navigations render in a viewer document instead of empty markup |
| Scroll policy for lightbox pages | Working | A page that sets `html, body { overflow: hidden }` cannot be scrolled; the root scroller policy travels with the paint snapshot |

## Web platform

| Area | Status | Note |
| --- | --- | --- |
| HTML, CSS (flex, grid), JavaScript, WebAssembly, SVG, images, fonts | Working | |
| Canvas 2D | Working | Text, gradients, blend modes, shadows, filters, export |
| WebGL | Partial | Some calls are accepted as no-ops; do not assume a full GL pipeline |
| Web Animations, SMIL | Working | `element.animate()`, timelines, SMIL timing |
| Media devices (`getUserMedia`) | Working | Camera, microphone and screen share with permission prompts |
| WebRTC | Partial | Transport exists; live calls (Meet, Teams, Zoom) have not been validated end to end |
| Web Audio | Working | |
| WebCodecs, Media Session, picture-in-picture, recording | Working | |
| `navigator.userAgent` | Working | Chrome-compatible string (`Chrome/156.0.0.0`), no `Aries` token; client hints match |
| `navigator.connection` | Partial | Reports a stable value, not live link measurements |
| USB, HID, serial, Bluetooth, WebXR | Partial | Sessions open; device coverage is small |
| WebTransport, worklets, speculation rules, encrypted media (EME) | Missing | Parsed or guarded, not implemented |

## Engine performance work in progress

- **Parallel layout.** Layout runs on one thread. Splitting it per subtree is the
  next large load-time win; until then layout is the step that grows with page
  complexity.
- **GPU video surfaces.** Decoded frames travel as RGBA images through the paint
  path. The compositor's external-surface slot exists but nothing feeds it yet,
  so video-heavy pages do more copies than they need to.
- **Startup.** Cold start is dominated by font discovery and filter-list loading,
  both cached after the first run.

See [`THREADING.md`](THREADING.md) for which threads exist today, and
[`../PLAN.md`](../PLAN.md) for the ordered roadmap.

## Reporting a gap

If a page works in Chrome and not in Aries, send the address, the version
(`aries://version`) and what you expected to [info@adrient.com](mailto:info@adrient.com).

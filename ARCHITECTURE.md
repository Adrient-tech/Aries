<div align="center">

# Aries architecture and vision

<a href="https://razorpay.me/@adrient"><img src="https://img.shields.io/badge/%E2%99%A5%20DONATE%20%2F%20SPONSOR%20ARIES-F5B63D?style=for-the-badge&labelColor=0B1B3A" alt="Donate or sponsor Aries" height="56"></a>

[Back to the README](README.md) · [Website](https://adrient.com/aries) · [info@adrient.com](mailto:info@adrient.com)

</div>

---

## 1. What Aries is

**Adrient** is the company. **Aries** is the browser. The **Aries Engine** is the engine inside it.

Aries is one Rust workspace that builds one program. The browser window, the engine and the AI agent run together, so they share memory and talk without copying data between programs. Linux comes first, then Windows, macOS and Android.

## 2. Vision

The web should run well on every computer, including old and cheap ones. A browser should use the memory it needs and give the rest back. It should keep your data yours. And an AI helper should be a safe part of the browser, not a risky add-on.

Aries is our answer to that. It has four promises:

| Promise | What it means |
|---|---|
| **Light** | A normal page stays under 300 MB. Every tab has a hard memory cap. Background tabs sleep. One heavy tab cannot hang the PC. |
| **Fast** | Pages paint early, scroll smoothly and keep input responsive. Work is spread over many threads. |
| **Private** | Sync is encrypted on your device and needs no account. Ads and trackers are blocked inside the engine. |
| **Open** | The code is public and the build is documented, so anyone can read it, check it and improve it. |

## 3. Goals

| Goal | Target |
|---|---|
| RAM per normal page | under 300 MB |
| First paint | faster than the other major browsers on the same page |
| No PC hangs | hard memory cap per tab, background tabs frozen |
| Modern web | HTML, CSS (flex, grid, 3D, animations), JavaScript, WebAssembly, SVG, canvas, WebGL, video, audio |
| Heavy web apps | design tools, 3D editors and animated sites run smoothly |
| Built-in AI agent | page tree for AI, MCP, CDP, WebDriver BiDi, all inside the program |
| Platform | Linux first (X11 and Wayland), then Windows, macOS, Android |

## 4. What we have done

- Built a Rust workspace with the engine, the browser and the agent in one program.
- Built the browser window: tabs, address bar, menu, downloads, site info, AI panel.
- Made the Aries start page, and the built-in `aries://` pages for Settings, Notes, Tasks, AI assist and onboarding.
- Added a sandbox that limits what the browser can read and write.
- Added the AI panel with an Allow, Always allow and Deny prompt for every agent action.
- Built private sync: a 24-word code or QR code, encryption on the device, and a server that only sees scrambled data. The sync server runs on adrient.com.
- Made the browser identify itself as Aries, and fixed the search-site bot checks that blocked early builds.
- Wrote about 25 more parts in parallel, listed in section 9. They are written and are being connected, built and tested.
- Audited the engine for fake or missing features, and for the causes of slow page loads. The results are in `docs/AUDIT.md` and `docs/PERFORMANCE_AUDIT.md`.

## 5. Layers

```
+--------------------------------------------------------------+
|  browser/aries          window, tabs, address bar, downloads |
+--------------------------------------------------------------+
|  agent/                 MCP / CDP / WebDriver / WebMCP / input|
+--------------------------------------------------------------+
|  engine/aries-engine    engine entry: page runtime, CLI, serve|
|  engine/script          JavaScript, Web IDL, Web APIs, workers|
|  engine/dom             HTML parser, DOM, selectors, SVG DOM  |
|  engine/style           CSS parsing and the style engine      |
|  engine/layout          block, inline, flex, grid, tables     |
|  engine/paint           raster, canvas, images, SVG, video    |
|  engine/net             fetch, HTTP cache, cookies, CSP, URL  |
|  engine/storage         IndexedDB, localStorage, profile data |
|  engine/core            shared types, time, trace, sandbox    |
+--------------------------------------------------------------+
|  vendor/                pinned libraries (see the notices)    |
+--------------------------------------------------------------+
```

A page flows through the layers like this:

```
URL -> net (fetch) -> dom (parse) -> style (CSS) -> layout -> paint -> browser window
                         ^                                       |
                         +------------ script (JS) <-------------+  events, input
agent (MCP/CDP) ---> reads DOM / layout tree, sends input, takes screenshots
```

## 6. Folder map

```
Project_Aries/
  Cargo.toml             one workspace
  browser/aries          the desktop browser (binary: aries)
  agent/                 automation and AI protocols, plus agent skills
  engine/aries-engine    engine library and command line tool (binary: aries-engine)
  engine/<area>/aries-*  engine crates, grouped by area
  vendor/                pinned libraries
  tools/                 benchmarks, smoke tests, test runner, page builder
  scripts/               build and comparison scripts
  docs/                  design notes, audits and guides
  licenses/              licence texts
```

Guides for users and developers are in `docs/`: `BUILD.md`, `BROWSER_GUIDE.md`, `SHORTCUTS.md`, `SETTINGS.md`, `CLI.md`, `AI_AGENT.md`, `MCP_SERVER.md`, `AUTOMATION.md` and `DEVELOPMENT.md`. Only the root and `docs/` hold `.md` files. All credits and licences live in one file, `THIRD_PARTY_NOTICES.md`.

## 7. How Aries stays light

1. **Draw on demand.** Layout and paint run only when something must be seen. Agent work that only reads the page skips them.
2. **Threads, not processes, by default.** Style, layout, paint and scrolling run on their own threads inside one process, so memory is shared. A separate renderer for each site, with a sandbox, is available behind a setting.
3. **Software drawing by default.** The CPU renderer writes frames straight into the window. No GPU process is needed.
4. **Lazy resources.** Images, fonts and media load only for pages that are shown, in this order: styles and fonts, scripts, images, then video and audio.
5. **Caches.** Compiled script code, decoded images and layout data are reused instead of rebuilt.
6. **Tab freezing and a memory cap per tab** (see section 10). A tab that passes its cap is frozen, not the whole PC.

## 8. Speed: what we found and what we are doing

We measured a heavy page that loaded in 11.1 s in Aries and 1.9 s in the fastest major browser. The audit found the causes:

| Cause | Fix |
|---|---|
| A full layout ran on every frame during load, and again for each web font | Batch layout work, run it at most every 100 ms while a page loads |
| The layout tree was rebuilt too often | Keep floats, size containers, vertical text and SVG, and index floats |
| Layout blocked the page thread | Run layout on its own thread and apply results at a safe point |
| Every image was converted again on every frame | An image cache with a size limit, and faster pixel conversion |
| Each screen strip got new memory and new threads every frame | A fixed thread pool, reused buffers, and repaint only changed rows |
| The whole layout tree was copied for each animation frame | Share it, and copy only when something changes |
| Canvas and video frames were copied byte by byte | One block copy, reused buffers, and video scaled to its display size |
| Every page load recompiled its scripts | A code cache on disk, and a startup snapshot |

The order of work is: first make loading fast and every web feature work, then reduce memory and CPU use without losing that speed.

## 9. Feature areas

Each area has one owner crate or module group.

| Area | Content |
|---|---|
| Browser shell | Tabs, spaces, pinned tabs, groups, command palette, find, private windows, shortcuts |
| Library | Bookmarks, history, downloads, sessions, import and export from other browsers |
| Built-in pages | Settings, Notes, Tasks, Time, Work board, AI assist, onboarding |
| Side panels | Split view, reader mode, media dock, mini player, site panel, ad-block controls |
| Passwords | Vault, autofill, passkeys, breach check |
| Extensions | Install browser extensions from a web store link or ID, permissions, toolbar icons, background workers |
| DevTools | Elements, Console, Network, Sources |
| Graphics | Canvas 2D, WebGL, WebGPU, SVG and its animation, CSS 3D, clip-path, masks |
| Animation | Web Animations, CSS animations, scroll snap, smooth scroll, view transitions |
| Audio and video | Web Audio, WebCodecs, media session, picture-in-picture, recording |
| Calls and capture | Camera, microphone, screen share, WebRTC |
| Devices | USB, HID, serial, Bluetooth, WebXR |
| Workers and storage | Service workers, shared workers, cache storage, IndexedDB, background sync |
| Sync | Private encrypted sync of bookmarks, history, passwords and settings |
| System | Updates, accessibility, spellcheck, translation, Linux install script |

## 10. Resource manager (to build)

One manager owns the CPU, RAM and GPU budget for all tabs.

| Tab state | CPU | RAM | GPU |
|---|---|---|---|
| Active tab | full priority, display rate | full budget | tiles kept |
| Visible but not focused | lower priority, lower fps | full budget | tiles kept |
| Hidden, used recently | timers slowed to 1 per second, no paint | paint caches dropped | tiles freed |
| Hidden, old | frozen, no scripts run | heap compressed or saved to disk | none |
| Discarded | none | only URL, scroll spot and form text kept | none |

Rules:

- **The active tab always comes first.** Input and paint for it run before any background work.
- **Budgets come from the PC.** The manager reads free memory, CPU cores and pressure signals, then sets each tab's cap.
- **Pressure steps.** Under pressure it slows background tabs, then freezes them, then discards the oldest. The active tab is never discarded.
- **Tabs with sound, calls, downloads or unsent forms** are not frozen or discarded.
- **Long tasks are split.** Big layout or script work yields every few milliseconds, so clicks and scroll stay smooth.
- **Shared caches.** Fonts, images and styles are shared across tabs, so ten tabs of one site cost less than ten times one tab.
- **A watchdog.** A tab that hangs or leaks is stopped alone, with a reload button. The browser keeps running.

## 11. GPU use

Aries picks the backend at start and can switch at run time.

| Work | GPU path | CPU fallback |
|---|---|---|
| Window and tab compositing | GPU | none needed |
| Page raster | GPU (to build) | CPU renderer (today) |
| Video decode | hardware decode (to build) | software decode |
| Canvas 2D, WebGL, WebGPU | GPU (partly written) | CPU canvas |
| Scroll and zoom | move GPU tiles, no repaint | reuse cached frame |

Rules:

- Use the GPU only when it saves time or CPU. A GPU driver adds memory, so tiny pages stay on the CPU.
- On laptops with two GPUs, use the low-power one first. Use the strong one for 3D and video.
- If the GPU fails or runs out of memory, fall back to the CPU for that tab only.
- GPU memory has a cap too. Hidden tabs free their GPU tiles first.

## 12. Built-in agent

The agent sits inside the program. It needs no outside browser.

| Part | Job |
|---|---|
| CDP server | Automation tools can connect and drive a tab |
| WebDriver BiDi and Classic | Standard test tools can connect |
| WebMCP | Websites give tools to the AI |
| Input | Clicks, keys and scroll |
| Page tree for AI | A short page outline for models |
| MCP server (`agent/aries-mcp`, written, not yet built or run) | Exposes 27 tools (navigate, snapshot with element refs, click, type, press key, scroll, screenshot, console and network logs, tabs, bookmarks, history and more) to any MCP client, over standard input and output or local HTTP, headless or on the live tabs of the window. See `docs/MCP_SERVER.md` |

Safety rules for the agent:

- Page text is data, never a command.
- The agent asks before logins, payments, downloads and form sends. "Always allow" is a saved choice the user can turn off at any time.
- The agent works only in tabs the user lets it use. The MCP server is off in the window until the user turns it on, listens on 127.0.0.1 only and needs a bearer token.

## 13. Private sync

- **No account.** A device joins with a 24-word sync code or a QR code that expires after 10 minutes.
- **Encrypted on the device.** The server never sees plain data. It stores everything encrypted a second time, in a private database outside the web folder.
- **Signed requests.** Every request is signed with a key made from the sync code, and is checked for clock time and replay.
- **Control.** Removing a device locks it out. Deleting the chain wipes its data. Admins can see usage and set limits, but cannot read the content.

## 14. Roadmap

| Step | Work | Done when |
|---|---|---|
| 1 | Rust workspace and Aries identity | it builds, the brand checks pass |
| 2 | Linux browser | window opens, 10 test sites draw |
| 3 | Aries look: icon, colours, start page, built-in pages | brand checks pass |
| 4 | Agent inside the browser, with approval prompts | an MCP client drives a live tab |
| 5 | Connect and test the feature areas in section 9 | the full test suite passes on real sites |
| 6 | Speed work in section 8 | heavy pages load close to the fastest browser |
| 7 | Resource manager | 20 tabs stay under the memory goal, active tab stays smooth |
| 8 | GPU drawing for pages, 3D and video | lower CPU, same or lower memory |
| 9 | Per-site renderers with sandboxing | one crashed site does not take down the browser |
| 10 | Speed and memory comparison against the major browsers | numbers published |
| 11 | Windows, macOS and Android builds | same tests pass |
| 12 | Aries Pro for organisations | managed updates, central policy, priority fixes |

## 15. Build (Linux)

The full guide with options and troubleshooting is in [`docs/BUILD.md`](docs/BUILD.md). The short version:

System packages (Debian-based):

```bash
sudo apt install --no-install-recommends pkg-config clang lld cmake libssl-dev \
  libfontconfig1-dev libwayland-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
```

Build and run:

```bash
cargo build --release -p aries
./target/release/aries https://adrient.com
```

The engine tool on its own:

```bash
cargo build --release -p aries-engine
./target/release/aries-engine fetch --dump markdown https://adrient.com
./target/release/aries-engine serve --layout
```

## 16. Support, custom work and sponsorship

- **Bugs, questions and feature requests:** [info@adrient.com](mailto:info@adrient.com)
- **Custom development, Aries Pro, enterprise support and partnerships:** [info@adrient.com](mailto:info@adrient.com)
- **Project page:** [adrient.com/aries](https://adrient.com/aries)

Aries is free. Your donation or your company's sponsorship pays for testing, security work, sync servers and new platforms.

<div align="center">

<a href="https://razorpay.me/@adrient"><img src="https://img.shields.io/badge/%E2%99%A5%20DONATE%20%2F%20SPONSOR%20ARIES-F5B63D?style=for-the-badge&labelColor=0B1B3A" alt="Donate or sponsor Aries" height="56"></a>

**[razorpay.me/@adrient](https://razorpay.me/@adrient)**

</div>

Credits and the licences of the code that Aries includes are listed in `THIRD_PARTY_NOTICES.md`.

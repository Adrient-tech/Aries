<div align="center">

<img src="browser/aries/resources/brand/aries-cover.webp" alt="Aries, a light web browser by Adrient" width="100%">

# Aries

### A light, fast, private web browser with its own engine and a built-in AI agent.

Version **0.1.0** — first public release. Linux x64 is the supported platform today.

Made in Rust by [Adrient](https://adrient.com).

<a href="https://razorpay.me/@adrient"><img src="https://img.shields.io/badge/%E2%99%A5%20DONATE%20%2F%20SPONSOR%20ARIES-F5B63D?style=for-the-badge&labelColor=0B1B3A" alt="Donate or sponsor Aries" height="64"></a>

**[Donate or sponsor: razorpay.me/@adrient](https://razorpay.me/@adrient)**

[Website](https://adrient.com/aries) · [Open source page](https://adrient.com/open-source/aries) · [Report an issue](mailto:info@adrient.com) · [Architecture](ARCHITECTURE.md)

</div>

---

## What is Aries?

Aries is a desktop web browser. It has three parts that ship as one program:

1. **The browser.** Window, tabs, address bar, bookmarks, history, downloads, settings, notes and tasks.
2. **The Aries Engine.** The part that loads a page, works out how it looks, runs its scripts and draws it.
3. **The Aries Agent.** An AI helper inside the browser. It reads pages, clicks, types and fills forms for you, and it asks before it acts.

Adrient is the company. Aries is the browser. The Aries Engine is the engine inside it.

## Our goal

Most browsers today are heavy. A few tabs can eat several gigabytes of memory, and an old laptop or a second-hand PC starts to hang. We want a browser that:

- **Stays light.** Few hundred megabytes for a normal page, a hard memory limit for each tab, and background tabs that sleep.
- **Loads fast.** Pages show up quickly, scroll smoothly and keep the tab you are using responsive.
- **Respects you.** Your data is encrypted before it leaves your device. No account is needed. The ad and tracker blocker is built in.
- **Works with AI, safely.** The agent is part of the browser, not a plugin. It shows what it wants to do and waits for your OK.
- **Belongs to everyone.** The code is open. Anyone can read it, build it and improve it.

## What we have built so far

Aries is under active development. This is the honest state today.

**Working in the last build**

| Area | What works |
|---|---|
| Browser window | Tabs, address bar, back, forward, reload, downloads, menu, site info, tab search |
| New tab page | Start page with your default search engine |
| Web pages | HTML, CSS (flex, grid), JavaScript, WebAssembly, SVG, images, video, fonts |
| Settings, Notes, Tasks, AI assist | Built-in `aries://` pages |
| AI panel | Streaming replies, Allow / Always allow / Deny for every action |
| Sandbox | The browser limits what it can read and write on your PC |
| Private sync (sign-in) | Create or join a sync chain with a 24-word code or QR code. The sync server is live. Connecting bookmarks, history and passwords to it is being finished |
| Automation | CDP, WebDriver BiDi, WebDriver Classic and WebMCP servers in `aries-engine serve`, so test and automation tools can drive Aries. An MCP server (`aries-engine mcp`, `aries --mcp-server`) lets any AI agent drive Aries; it builds and its stdio path has end-to-end tests |
| Developer tools | Elements, Console, Network and Sources panels, opened from the page menu or F12 |

**Written and being connected into the browser** (the code exists; each part is being joined, built and tested)

| Area | What it adds |
|---|---|
| Library | Bookmarks bar, history, pinned tabs, tab groups and spaces, import from other browsers |
| Shell | Command palette, find in page, private windows, shortcuts |
| Side panels | Split view, reader mode, media dock, mini player, site panel, ad-block controls |
| Passwords | Vault, autofill, passkeys, breach check, import and export |
| Extensions | Install browser extensions from a web store link or ID, toolbar icons, background workers |
| Canvas | A full 2D canvas: real text, gradients, blend modes, shadows, filters, image export |
| Web Animations | `element.animate()`, timelines and CSS animation control |
| SVG animation | SMIL timing and motion paths |
| Audio and video calls | Web Audio, camera, microphone, screen share, WebRTC |
| Devices | USB, HID, serial, Bluetooth and WebXR sessions |
| Media | WebCodecs, media session controls, picture-in-picture, recording |
| Speed | Layout work batched during load, image cache, shared layout data, script code cache |
| Fonts | Web font loading rules (`font-display`) and fallback for more languages |
| Updates and access | Update checks, screen reader support, spellcheck, install script |

**Planned**

| Area | Plan |
|---|---|
| Layout on its own thread | The page keeps running while layout works |
| Split of work | Separate renderer for each site, with sandboxing |
| GPU | Draw 3D and video frames on the GPU with CPU fallback |
| Resource manager | One manager for CPU, memory and GPU across all tabs |
| More platforms | Windows, macOS and Android after Linux |

## What we are fixing right now

We test Aries on heavy modern sites and fix what is slow or broken. The current list:

- Make page load faster. We found that full layouts ran on every frame during load, and we are removing that work.
- Make canvas, 3D and animation-heavy sites smooth.
- Support the newest CSS features: anchor positioning, `@scope`, container style queries, masonry layout, view transitions.
- Finish worklets, WebTransport, speculation rules and encrypted media.
- Connect every finished part into the window and run the full test suite on real sites.

The full list is in [`docs/AUDIT.md`](docs/AUDIT.md).

## Documentation

| Guide | What is in it |
|---|---|
| [`docs/BUILD.md`](docs/BUILD.md) | Full build guide, packages, options, troubleshooting |
| [`docs/BROWSER_GUIDE.md`](docs/BROWSER_GUIDE.md) | How to use the browser |
| [`docs/SHORTCUTS.md`](docs/SHORTCUTS.md) | Every keyboard shortcut |
| [`docs/SETTINGS.md`](docs/SETTINGS.md) | Settings, environment variables, file locations |
| [`docs/CLI.md`](docs/CLI.md) | Every command and flag |
| [`docs/AI_AGENT.md`](docs/AI_AGENT.md) | The built-in AI agent |
| [`docs/MCP_SERVER.md`](docs/MCP_SERVER.md) | The Aries MCP server for AI agents: start commands, tools, safety |
| [`docs/AUTOMATION.md`](docs/AUTOMATION.md) | CDP, WebDriver and WebMCP, with plain examples |
| [`docs/AUDIT.md`](docs/AUDIT.md) | Known limitations and web platform status |
| [`docs/THREADING.md`](docs/THREADING.md) | Which threads the engine runs and why |
| [`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md) | How the code is laid out and how to add features |
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | The design and roadmap |

## Private sync

Aries can sync bookmarks, history, passwords and settings between your devices without an account.

- You get a **24-word sync code** or a **QR code** that expires after 10 minutes.
- Everything is **encrypted on your device** before it is uploaded. The server only ever stores scrambled data.
- Every request is signed with a key made from your sync code. Without the code, nobody can read or change your data.
- Removing a device locks it out. Deleting the chain wipes the data.

## Build Aries on Linux

One command from a fresh clone installs the system packages, Rust, FFmpeg (with the codecs Aries needs, LGPL only) and builds the browser:

```bash
git clone <repository-url> Aries
cd Aries
./install.sh
```

Look at the plan first with `./install.sh --dry-run`. Useful flags: `--yes` (no questions), `--jobs N` (default: half your CPU cores), `--no-ffmpeg-build` (use your system FFmpeg), `--prefix DIR` (where FFmpeg goes), `--desktop` (menu entry). It supports apt, dnf, pacman and zypper, asks for `sudo` once and only to install packages, and keeps machine-specific settings in the git-ignored `.aries-env`. `scripts/doctor.sh` lists anything that is missing. All flags and troubleshooting are in [`docs/BUILD.md`](docs/BUILD.md).

To install the packages by hand instead (Debian-based, required groups):

```bash
sudo apt install --no-install-recommends build-essential pkg-config cmake nasm perl clang lld libclang-dev \
  git curl python3 tar xz-utils libssl-dev libfontconfig1-dev libfreetype6-dev libwayland-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-dev libasound2-dev \
  libva-dev libdrm-dev libdav1d-dev libvpx-dev libaom-dev libopus-dev libwebp-dev
scripts/build_ffmpeg.sh && scripts/build.sh
```

Build and run the browser (`scripts/build.sh` runs the release build with the right FFmpeg settings):

```bash
scripts/build.sh
./target/release/aries
```

`aries-engine --version` prints the version. The browser binary opens a URL directly, and the engine has the headless tools:

```bash
./target/release/aries https://adrient.com
./target/release/aries-engine --version
./target/release/aries-engine fetch --dump markdown https://adrient.com
```

Inside the browser, `aries://version` shows the same version and build details.

Open a page directly:

```bash
./target/release/aries https://adrient.com
```

Build the engine tool on its own:

```bash
cargo build --release -p aries-engine
./target/release/aries-engine fetch --dump markdown https://adrient.com
./target/release/aries-engine serve --layout
```

Browser automation tools can connect to `aries-engine serve` at `http://127.0.0.1:9222`.

The build needs a lot of memory. Close other programs first.

## Support and bug reports

We want to hear from you.

- **Report a bug, ask for a feature or get help:** write to **[info@adrient.com](mailto:info@adrient.com)**.
- Say which version you use, what you did, what you expected and what happened. A screenshot or the page address helps.
- **Project page and guides:** [adrient.com/aries](https://adrient.com/aries)
- **Open source listing:** [adrient.com/open-source/aries](https://adrient.com/open-source/aries)

## Work with Adrient

Adrient builds software for organisations. For Aries we offer:

| Offer | What you get |
|---|---|
| **Custom development** | Features, integrations or a branded Aries built for your company |
| **Aries Pro** (planned) | Managed updates, central settings and policies, priority fixes |
| **Enterprise support** | A support contract with response times and a direct contact |
| **Partnerships** | Search, privacy, education and device partners, and OEM bundles |
| **Training and review** | Help for your team to build, audit or extend the engine |

To ask for a quote or a call, write to **[info@adrient.com](mailto:info@adrient.com)** and tell us your use case, your team size and your timeline.

## Support the project

Aries is free and open. Building a browser engine takes a lot of time and money: testing on many sites, security work, servers for sync, and new platforms. Your donation or your company's sponsorship pays for that work and keeps Aries independent.

- **Individuals:** any amount helps.
- **Companies:** sponsor Aries and we will list your name and logo on the project page. Write to [info@adrient.com](mailto:info@adrient.com) for sponsor details.

<div align="center">

<a href="https://razorpay.me/@adrient"><img src="https://img.shields.io/badge/%E2%99%A5%20DONATE%20%2F%20SPONSOR%20ARIES-F5B63D?style=for-the-badge&labelColor=0B1B3A" alt="Donate or sponsor Aries" height="64"></a>

**[razorpay.me/@adrient](https://razorpay.me/@adrient)**

Thank you for helping us build a lighter, more private web.

</div>

## Contribute

Fixes and ideas are welcome. Read [`ARCHITECTURE.md`](ARCHITECTURE.md) first to see how the project is laid out, then pick an area. Keep changes small, add tests where you can and describe what you tested. To discuss a larger change first, write to [info@adrient.com](mailto:info@adrient.com).

## License

Aries is released under **MIT OR Apache-2.0**. See [`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE).

Credits and the licences of the code that Aries includes are listed in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

&copy; Adrient Pvt Ltd.

<div align="center">

<img src="browser/aries/resources/brand/aries-cover.webp" alt="Aries, a light web browser by Adrient" width="100%">

# Aries

### A light, fast, private web browser with its own engine and a built-in AI agent.

Made in Rust by [Adrient](https://adrient.com).

<a href="https://razorpay.me/@adrient"><img src="https://img.shields.io/badge/%E2%99%A5%20DONATE%20%2F%20SPONSOR%20ARIES-F5B63D?style=for-the-badge&labelColor=0B1B3A" alt="Donate or sponsor Aries" height="64"></a>

**[Donate or sponsor: razorpay.me/@adrient](https://razorpay.me/@adrient)**

[Website](https://adrient.com/aries) · [Open source page](https://adrient.com/open-source/aries) · [Support](mailto:info@adrient.com) · [Architecture](ARCHITECTURE.md)

</div>

---

## What is Aries?

Aries is a desktop web browser. It ships as one program with three parts:

1. **The browser.** Window, tabs, address bar, bookmarks, history, downloads, settings, notes and tasks.
2. **The Aries Engine.** It loads a page, works out how it looks, runs its scripts and draws it.
3. **The Aries Agent.** An AI helper inside the browser. It reads pages, clicks, types and fills forms for you, and it asks before it acts.

Aries stays light on memory, keeps the tab you are using responsive, and respects your privacy. No account is needed.

## Highlights

- **Engine in Rust.** HTML, CSS (flexbox, grid), SVG, canvas, WebAssembly, fonts, images and video, with JavaScript run by the V8 JavaScript engine.
- **GPU drawing and a compositor thread.** Pages are drawn in tiles on the GPU. Scrolling and animation run on a separate compositor thread, so they stay smooth while a page is busy.
- **One process per site, with a sandbox.** Each site runs in its own renderer process. Network, image decoding and media decoding run in separate helper processes. Every process is limited to the files and system calls it needs.
- **Fast networking.** HTTP/3, HTTP/2, zstd and Brotli compression, a shared HTTP cache, and a load order that puts HTML, CSS, fonts and scripts before images and media.
- **Streaming video up to 8K.** Adaptive quality, hardware decode where available, and HDR to screen mapping. Fullscreen, picture-in-picture and media keys are built in.
- **Print to PDF.** Print any page or save it as a PDF.
- **Developer tools.** Elements, Console, Network and Sources panels, opened with F12.
- **Built-in AI agent and MCP server.** The agent works inside the browser and asks before every action. The MCP server lets other AI tools drive Aries.
- **Automation.** CDP, WebDriver BiDi, WebDriver Classic and WebMCP servers for test and automation tools.
- **Extensions.** Install extensions from a web store link or ID. Toolbar icons and background workers are supported.
- **Privacy.** Built-in ad and tracker blocker, private windows, a password vault with autofill and passkeys, and encrypted sync with a 24-word code or QR code.
- **Import from other browsers.** Bring in bookmarks, history, passwords and cookies.
- **Signed updates.** Updates are checked against a signature before they are installed.

## Install

On Linux x86_64, from a clone of this repository, run one command:

```bash
./install.sh
```

It installs the system packages, the Rust toolchain and FFmpeg, then builds Aries. Use `./install.sh --dry-run` to see the plan first. Options and troubleshooting are in [`docs/BUILD.md`](docs/BUILD.md).

## Quick start

1. Start Aries from your application menu, or run the `aries` command.
2. Type an address or a search in the address bar and press Enter.
3. Press `Ctrl+L` to jump to the address bar, `Ctrl+T` for a new tab and `F12` for developer tools.
4. Open the AI panel from the toolbar to ask the agent for help with the page you are on.

The full guide is [`docs/BROWSER_GUIDE.md`](docs/BROWSER_GUIDE.md).

## Documentation

| Guide | What is in it |
|---|---|
| [`docs/BROWSER_GUIDE.md`](docs/BROWSER_GUIDE.md) | How to use the browser |
| [`docs/SHORTCUTS.md`](docs/SHORTCUTS.md) | Every keyboard shortcut |
| [`docs/SETTINGS.md`](docs/SETTINGS.md) | Settings, environment variables, file locations |
| [`docs/BUILD.md`](docs/BUILD.md) | Install and build options |
| [`docs/CLI.md`](docs/CLI.md) | Every command and flag |
| [`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md) | How the code is laid out and how to add features |
| [`docs/AI_AGENT.md`](docs/AI_AGENT.md) | The built-in AI agent |
| [`docs/MCP_SERVER.md`](docs/MCP_SERVER.md) | The Aries MCP server for AI tools |
| [`docs/AUTOMATION.md`](docs/AUTOMATION.md) | CDP, WebDriver and WebMCP |
| [`docs/SECURITY.md`](docs/SECURITY.md) | Sandbox, process isolation and data protection |
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | Processes, threads and the rendering pipeline |

## Platforms

| Platform | Availability |
|---|---|
| Linux x86_64 | Available now |
| Windows | Planned |
| macOS | Planned |

## Support and donate

- **Help, questions and feedback:** [info@adrient.com](mailto:info@adrient.com). Tell us your Aries version, what you did and what you expected. A screenshot or the page address helps.
- **Website and guides:** [adrient.com/aries](https://adrient.com/aries)
- **Donate or sponsor:** [razorpay.me/@adrient](https://razorpay.me/@adrient). Aries is free and open. Donations pay for engineering, security work, sync servers and new platforms. Companies that sponsor Aries are listed on the project page.

### Work with Adrient

| Offer | What you get |
|---|---|
| **Custom development** | Features, integrations or a branded Aries built for your company |
| **Aries Pro** | Managed updates, central settings and policies, priority fixes |
| **Enterprise support** | A support contract with response times and a direct contact |
| **Partnerships** | Search, privacy, education and device partners, and OEM bundles |
| **Training and review** | Help for your team to build, audit or extend the engine |

To ask for a quote or a call, write to [info@adrient.com](mailto:info@adrient.com) with your use case, team size and timeline.

## License

Aries is released under **MIT OR Apache-2.0**. See [`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE). Credits for included libraries are in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

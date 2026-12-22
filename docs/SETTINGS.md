# Aries settings

This page lists every section of the Settings page, every key in `settings.json`, the environment switches you can use to tune Aries, and where Aries keeps its files on Linux.

## Contents

1. [Open Settings](#1-open-settings)
2. [Settings page sections](#2-settings-page-sections)
3. [settings.json](#3-settingsjson)
4. [Other settings files](#4-other-settings-files)
5. [Environment variables](#5-environment-variables)
6. [Command line](#6-command-line)
7. [File locations on Linux](#7-file-locations-on-linux)
8. [Support](#8-support)

## 1. Open Settings

Press Ctrl+, , choose Settings in the menu, or open `aries://settings/`. A section opens directly with its address:

| Address | Opens |
|---|---|
| `aries://settings/` | Settings |
| `aries://settings/#shortcuts` (also `aries://shortcuts/`, `keyboard`, `keymap`) | Shortcuts |
| `aries://settings/#privacy` (also `aries://privacy/`, `permissions`, `site-data`, `sitedata`, `cookies`, `passwords`) | Privacy |
| `aries://settings/#appearance` (also `aries://appearance/`, `themes`) | Appearance |
| `aries://settings/#search` (also `aries://search/`) | Search |
| `aries://settings/#profiles` (also `aries://profiles/`, `profile`) | Profiles |
| `aries://settings/#about` (also `aries://about/`) | About |

Settings save as you change them. A search box at the top of the page finds any option.

## 2. Settings page sections

### General

| Option | What it does |
|---|---|
| Default browser | Opens links from other apps in Aries. |
| Open Aries at login | Starts Aries when you log in. Aries writes `~/.config/autostart/org.adrient.aries.desktop`. |
| Home page | Where the Home command (Alt+Home) goes. An empty value uses the Aries start page. Only `http://` and `https://` addresses are accepted. |
| Proxy | Use the system proxy, an HTTP(S) proxy or a SOCKS5 proxy, with an address such as `proxy.example.com:3128`. |
| Download location | The folder for downloads. |
| Ask where to save each file | Shows a save dialog for each download. |
| Import browser data | Brings bookmarks, history, cookies and passwords from another browser on this computer. |
| Export browser data | Saves bookmarks (HTML) or history (CSV) to a file you choose. |

### Appearance

| Option | What it does |
|---|---|
| Appearance | System, Light or Dark. |
| Theme | One of 17 color palettes. |
| Colors, Contrast, Window tint | Fine-tune the colors of the theme. |
| Interface font, Interface size, Code font | Fonts for the sidebar, menus and Settings, and for code. |
| Interface density | Comfortable or Compact. |
| Default zoom | The zoom level for pages (50% to 200%). Sites you zoomed keep their own level, and you can reset each one. |
| Reduce motion | Keeps transitions subtle. |
| Sidebar, Window material | How the sidebar and the window surface look. |

### Tabs

New tab position, what happens after you close a tab, switching to an existing tab instead of opening a copy, where links from other apps open, when the close button shows, and automatic picture-in-picture.

### New tab

New tab address, background (sky or your own image), dimming, wordmark, greeting, clock and clock format, and what to show from Tasks.

### Search

| Option | What it does |
|---|---|
| Default search engine | Bing, DuckDuckGo or Google, used for the address bar and new tab. |
| Search suggestions | Shows suggestions from your search provider. |
| Include browsing history | Finds visited pages from the address bar. |
| Search engines | Add an engine with a search URL that contains `%s`. |

### Privacy

| Option | What it does |
|---|---|
| Ad & tracker protection | Turns ad and tracker blocking on or off. |
| One process per site | Runs each site in its own sandboxed process (more isolation, more memory). Applies after a restart. |
| Clear browsing data | Removes history, cookies, cache and the download list for a time range. |
| Manage site data | Lists sites that stored cookies and data, and removes them one by one or all at once. |
| Passkeys | Turns passkeys on or off. |

Site permissions are set per site from the lock icon in the address bar. See [BROWSER_GUIDE.md](BROWSER_GUIDE.md).

### Focus

Count time on websites, how long to keep it (30 days, 90 days or a year), a daily focus goal, focus round length, and repeating rounds with breaks. Time is counted on this device only, and private windows keep nothing.

### Performance

Put inactive tabs to sleep, how long to wait, memory mode, and sites to always keep awake.

### Profiles

Create and open extra profiles. Each opens in its own window with its own data.

### AI and work

| Section | What it holds |
|---|---|
| Work | Work mode, its agents, and what they may see of the pages they read. |
| AI | Providers, keys, models, voice engine and language, and how decisions are approved. |
| Skills | Reusable instructions for the assistant. |
| Memory | What the assistant remembers. |
| Sites | Sites the assistant may use. |
| MCP | Connections for MCP clients. The **MCP server** switch lets any MCP client drive the tabs of this window over local HTTP (127.0.0.1 only). It is off by default and applies after a restart. See [MCP_SERVER.md](MCP_SERVER.md) and [AI_AGENT.md](AI_AGENT.md). |

### Features

Switches to show or hide the AI panel, work mode, Notes, Tasks and Time.

### Shortcuts

Every keyboard shortcut, with a recorder to change it, and an "Increase contrast" switch. See [SHORTCUTS.md](SHORTCUTS.md).

### Account (Sync)

Private sync between your devices with a 24-word code. See [BROWSER_GUIDE.md](BROWSER_GUIDE.md), section "Sync".

### About

| Option | What it does |
|---|---|
| Updates | Checks for a new version of Aries. |
| Check for updates automatically | Checks in the background. |
| Diagnostic information | Collects the version, system and recent log with web addresses, searches, page titles, accounts and file locations removed. Nothing is sent. |
| Reset settings | Appearance, tabs, search, new tab, language and shortcuts go back to how Aries ships. Bookmarks, history and your data stay. |

## 3. settings.json

Aries keeps these keys in `~/.config/aries/settings.json`. A missing file or key uses the default. Changes are written at once.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `theme` | `"system"`, `"light"`, `"dark"` | `"system"` | Light or dark appearance. |
| `palette` | text | `"aries"` | Color palette: `aries`, `graphite`, `adrient`, `ocean`, `sunset`, `paper`, `midnight`, `sand`, `nord`, `catppuccin`, `dracula`, `gruvbox`, `rosepine`, `solarized`, `tokyonight`, `everforest`, `github`. |
| `wallpaper` | object | `{"kind":"mountain"}` | New tab wallpaper. Kinds: `mountain`, `plain`, `custom` (your image, kept as `~/.config/aries/wallpaper.jpg`), `auto` with `"source": "bing"` or `"picsum"`, and `bundled` with the index of a bundled photo. Choose it in menu > Customize Aries. |
| `auto_wallpaper_minutes` | number | `60` | Minutes between automatic wallpaper changes (at least 5). |
| `search_engine` | `"bing"`, `"duckduckgo"`, `"google"` | `"bing"` | Engine for text that is not an address. |
| `startup` | `"newtab"`, `"home"` | `"newtab"` | What a new Aries process opens when no URL is given. |
| `home_url` | text | the Aries start page | Home page for `startup = "home"` and for Alt+Home. |
| `block_ads` | true or false | `true` | Ad and tracker blocking with EasyList and EasyPrivacy. |
| `ai_panel_open` | true or false | `false` | The AI panel is open. Saved when you open or close it. |
| `ai_panel_width` | number (pixels) | `360` | Width of the AI panel. Saved when you drag its edge. |
| `ai_auto_approve` | true or false | `false` | "Always allow": the assistant acts without asking each time. |
| `process_per_site` | true or false | `true` | One sandboxed renderer process per site. Read at start. |
| `mcp_server` | true or false | `false` | Lets MCP clients drive this window. Read at start. `aries --mcp-server` turns it on for one run. |
| `mcp_port` | number | `0` | Port of the MCP endpoint on 127.0.0.1. `0` picks a free port at each start. |
| `crlset_url` | https address | `https://adrient.com/aries/revocation/crlset.json` | Where the signed certificate revocation list is downloaded from, at start and every six hours. Empty turns the download off. |
| `ct_log_list_url` | https address | `https://adrient.com/aries/revocation/ct_log_list.json` | Where a newer signed Certificate Transparency log list is downloaded from. Empty keeps the list that ships with Aries. |

Example:

```json
{
  "theme": "dark",
  "palette": "ocean",
  "search_engine": "duckduckgo",
  "startup": "home",
  "home_url": "https://adrient.com",
  "block_ads": true
}
```

The Settings page also saves its other preferences in `~/.config/aries/internal-pages.json`.

## 4. Other settings files

All of these are in `~/.config/aries/`.

| File | Content |
|---|---|
| `keymap.json` | Your shortcut changes: `{ "command.id": "Ctrl+Shift+X" }`. Empty text means no key. See [SHORTCUTS.md](SHORTCUTS.md). |
| `search_keywords.json` | Your own address bar keywords: `{ "kw": "https://example.com/?q=%s" }`. Use them as `kw your words`. Yours win over the built-in ones (`g`, `ddg`, `b`, `yt`, `w`, `gh`, `so`, `maps`, `npm`, `crates`). |
| `start.html` | Your own new tab page, used instead of the built-in one. |
| `ai.json` | AI providers and the active model, `max_page_chars` (1,000 to 200,000) and `page_actions_enabled`. It holds no keys. |
| `ai-keys/` | Key files (mode 0600), used when no desktop keyring is available. |
| `ai-work/`, `notes/` | Assistant preferences, memory, skills, audit log and usage, and your Markdown notes. |
| `site-permissions.json` | Your answers to site permission prompts. |
| `blocker-sites.json`, `blocker-stats.json` | Per-site blocker switches and counters. |
| `downloads.json` | Download history. |
| `page-styles.json` | Per-site page styles. |
| `extensions/` | Installed extensions and their data. |
| `passwords/` | Password vault files. |
| `sync/` | Sync state for this device. |
| `voice/` | Voice dictation engine files. |
| `push.json`, `push-subscriptions.json` | Push server address and subscriptions. |
| `profiles.json`, `profiles/` | Extra profiles. |
| `models/speech/` | Speech recognition model. |
| `mcp/token` | Bearer token of the MCP server (owner access only). |

## 5. Environment variables

Set these before starting Aries. Unless noted, `0` turns off something that is on by default, and `1` turns on something that is off by default.

### 5.1 Browser and processes

| Variable | Default | Meaning |
|---|---|---|
| `ARIES_SANDBOX` | on | `0` turns off the file (Landlock) and system call (seccomp) sandbox. |
| `ARIES_SANDBOX_EXTRA_READ` | none | Colon-separated folders the sandbox may also read. |
| `ARIES_SANDBOX_EXTRA_WRITE` | none | Colon-separated folders the sandbox may also write. |
| `ARIES_SANDBOX_READ_HOME` | off | `1` lets the sandbox read your home folder. |
| `ARIES_NO_PROCESSES` | off | `1` runs everything in one process, with no helper or renderer processes. |
| `ARIES_PROCESS_PER_SITE` | on | `0` runs pages in the browser process. It overrides the `process_per_site` setting. |
| `ARIES_NET_PROCESS` | on | `0` turns off the network helper. `1` keeps only the socket broker. |
| `ARIES_DECODE_PROCESS` | on | `0` decodes images and media in the page process. |
| `ARIES_MEDIA_PROCESS` | on | `0` keeps audio and video decoding out of the helper. |
| `ARIES_RESOURCES` | none | Folder with the `resources/` content (pages, brand, wallpapers). |
| `ARIES_FONT_DIR` | none | Colon-separated extra font folders. Aries also reads `~/.local/share/aries/fonts`. |
| `ARIES_MCP_DIR` | `~/.config/aries` | Folder for the MCP server files. |

### 5.2 Graphics and performance

| Variable | Default | Meaning |
|---|---|---|
| `ARIES_GPU_LAYERS` | auto | `0` turns off the shared GPU device and zero-copy WebGL and video. `1` forces zero-copy on. Unset: a check at start decides. |
| `ARIES_GPU_VIDEO` | on with zero-copy | `0` turns off zero-copy video frames. |
| `ARIES_GPU_RASTER` | on | `0` draws pages with the CPU renderer. |
| `ARIES_GPU_MEMORY_MB` | computed | Total GPU memory Aries may hold on purpose. |
| `ARIES_COMPOSITOR` | on | `0` draws on the page thread instead of the compositor thread. |
| `ARIES_ASYNC_SCROLL` | on | `0` turns off asynchronous scrolling. |
| `ARIES_RASTER_THREADS` | cores - 1 | Number of raster worker threads. |
| `ARIES_STYLE_THREADS` | cores - 1, at most 4 | Threads for parallel style resolution. `0` is sequential. |
| `ARIES_STYLE_WARM_PARALLEL` | on | `0` turns off parallel restyling. |
| `ARIES_NO_LAYOUT_THREAD` | off | Any value keeps layout on the page thread. |
| `ARIES_NO_PAINT_THREAD` | off | Any value keeps painting on the page thread. |
| `ARIES_HDR_TONEMAP` | on | `0` shows HDR images and video as the decoder produced them. |
| `ARIES_HW_DECODE` | on | `0` forces software video decoding. |
| `ARIES_IDLE_30FPS` | off | `1` limits pages with animations to 30 frames per second. |
| `ARIES_V8_CODE_CACHE` | on | `0` turns off the compiled-script cache. |
| `ARIES_V8_CODE_CACHE_DIR` | `~/.cache/aries/v8-code-cache` | Cache folder. It must be inside a folder the sandbox may write. |
| `ARIES_V8_CODE_CACHE_MB` | `128` | Size limit of that cache in MiB. |
| `ARIES_V8_SNAPSHOT` | on | `0` turns off the startup snapshot. |
| `ARIES_V8_BACKGROUND_COMPILE` | on | `0` turns off background compilation. |
| `ARIES_V8_PERF_FLAGS` | on | `0` turns off the set of V8 speed flags. |

### 5.3 Network and media

| Variable | Default | Meaning |
|---|---|---|
| `ARIES_HTTP3` | on | `0` turns off HTTP/3. Aries uses HTTP/3 for sites that announce it with `Alt-Svc`, and not behind a proxy. |
| `ARIES_TLS_MIMIC` | on | `0` uses the TLS library's own handshake instead of the browser-style one. |
| `ARIES_DISABLE_WEBTRANSPORT` | off | Any value turns off WebTransport. |
| `ARIES_ACCEPT_LANGUAGE` | system | Ordered language list such as `en-US,en`. |
| `ARIES_WEBRTC_VIDEO_CODEC` | built-in order | `vp8`, `vp9`, `av1` or `h264` moves that codec to the front when sending video. |
| `ARIES_MEDIA_PERMISSION` | ask | `allow` grants camera and microphone requests without a prompt. |
| `ARIES_PUSH_SERVER` | none | Address of the push server. |
| `ARIES_PERIODIC_SYNC_MIN_INTERVAL_MS` | 1 hour | Smallest interval for periodic background sync. |
| `ARIES_SPEECH_MODEL` | `~/.config/aries/models/speech` | Folder of the speech recognition model. |
| `ARIES_WHISPER_BIN` | search in the voice folder | Path of the voice dictation program. |
| `ARIES_WHISPER_MODEL` | search in the voice folder | Path of a `ggml-*.bin` model for dictation. |
| `ARIES_AI_KEY_<NAME>` | none | API key for a provider, for example `ARIES_AI_KEY_OPENAI` or `ARIES_AI_KEY_ANTHROPIC`. |

### 5.4 Engine tool

These apply to the `aries-engine` command (see [CLI.md](CLI.md)). Each takes `1`, `true`, `0` or `false`.

| Variable | Same as | Meaning |
|---|---|---|
| `ARIES_LAYOUT` | `--lazy` (`--layout`) | Real layout on demand. Needed for screenshots and PDF. |
| `ARIES_REALTIME` | `--realtime` | Real layout kept current. |
| `ARIES_SCROLLBARS` | `--scrollbars` | Show native scrollbars. Needs layout. |
| `ARIES_RESOURCE` | `--resource` | Fetch every optional image, font, audio and video resource. |
| `ARIES_BLOCK_PRIVATE_NETWORKS` | `--block-private-networks` | Refuse requests to private addresses. |
| `ARIES_BLOCK_HOST_FILE_ACCESS` | `--block-host-file-access` | Refuse file URLs and host paths chosen by automation. |

### 5.5 Diagnostics

| Variable | Meaning |
|---|---|
| `ARIES_TRACE` | `info` or `debug` prints the engine's timing events to the terminal. |
| `ARIES_CPU_PROFILE` | `1` adds CPU profile timing events (use with `ARIES_TRACE`). |
| `ARIES_DEBUG_ANIM` | Prints animation and style reuse output. |
| `ARIES_DEBUG_MEDIA` | Prints media pipeline output. |

## 6. Command line

```text
aries [--profile-dir DIRECTORY] [--max-fps HZ] [--mcp-server [--mcp-port PORT]] [URL]
```

| Option | Meaning |
|---|---|
| `--profile-dir DIRECTORY` | Keep cookies, site storage and cache in this folder. |
| `--max-fps HZ` | Maximum frame rate (`0` for unlimited). Without it Aries follows the display clock. |
| `--mcp-server` | Let an MCP client drive this window over local HTTP (127.0.0.1 only). |
| `--mcp-port PORT` | Port for `--mcp-server` (default: a free port). |
| `URL` | Page to open at start. |

More: [CLI.md](CLI.md).

## 7. File locations on Linux

| What | Path |
|---|---|
| Settings | `~/.config/aries/` (`$XDG_CONFIG_HOME/aries`) |
| Caches and logs | `~/.cache/aries/` (`$XDG_CACHE_HOME/aries`) |
| Profile folder (with `--profile-dir DIR`) | `DIR` |
| Extra profiles | `~/.config/aries/profiles/<name>` |
| Private window profile | `~/.cache/aries/private/` (deleted when the window closes) |
| New window profile | `~/.cache/aries/windows/` (deleted when that window closes) |
| Downloads | Your Downloads folder (`~/Downloads` if none is set). Ctrl+S saves there too. |
| Download history | `~/.config/aries/downloads.json` |
| Logs | `~/.cache/aries/logs/session-<time>.log` and `crash-<time>.log`. The newest 20 of each are kept. |
| Compiled-script cache | `~/.cache/aries/v8-code-cache/` |
| Startup snapshot | `~/.cache/aries/v8-snapshot/` |
| Ad blocker filter lists | `~/.cache/aries/content-blocking/` |
| Revocation lists | `~/.cache/aries/revocation/` |
| Wallpaper cache | `~/.cache/aries/auto-wallpaper.jpg`, `~/.cache/aries/wallpapers/` |
| Currency rates | `~/.cache/aries/ecb-rates.xml` |
| Fallback fonts | `~/.local/share/aries/fonts/` |
| Autostart entry | `~/.config/autostart/org.adrient.aries.desktop` |
| Installed files | `~/.local/bin/aries`, `~/.local/share/aries/resources/`, `~/.local/share/applications/org.adrient.aries.desktop`, icons under `~/.local/share/icons/hicolor/` |

## 8. Support

Questions and feedback: info@adrient.com

More: [BROWSER_GUIDE.md](BROWSER_GUIDE.md) · [SHORTCUTS.md](SHORTCUTS.md) · [BUILD.md](BUILD.md) · [SECURITY.md](SECURITY.md)

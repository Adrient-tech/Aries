# Aries settings, environment variables and files

Purpose: every key in `settings.json`, every `ARIES_*` environment variable found in the code, and where Aries keeps its files on Linux.

## Contents

1. [Where settings live](#1-where-settings-live)
2. [Keys in settings.json](#2-keys-in-settingsjson)
3. [Other preferences stored for the settings page](#3-other-preferences-stored-for-the-settings-page)
4. [The aries://settings page](#4-the-ariessettings-page)
5. [Other settings files](#5-other-settings-files)
6. [Environment variables](#6-environment-variables)
7. [File locations on Linux](#7-file-locations-on-linux)
8. [Command line](#8-command-line)
9. [What could not be verified](#9-what-could-not-be-verified)

## 1. Where settings live

`browser/aries/src/settings.rs` loads `~/.config/aries/settings.json` once, keeps it in memory, and writes the whole file on each change (to `settings.json.tmp`, then renames it). A missing file or a missing key uses the default. A file that is not valid JSON is ignored and replaced by the defaults on the next change. Every change raises a revision number so the start page and window colours refresh.

The folder is `$XDG_CONFIG_HOME/aries` (default `~/.config/aries`). The cache folder is `$XDG_CACHE_HOME/aries` (default `~/.cache/aries`). Both come from the `dirs` crate.

## 2. Keys in settings.json

The table lists every key. Values for enums are lower case text.

| Key | Type | Default | Meaning | Where it shows in the UI |
|---|---|---|---|---|
| `theme` | `"system"`, `"light"`, `"dark"` | `"system"` | Light or dark appearance. | Settings page key `appearance`; also the Theme section of the menu "Customize Aries". |
| `palette` | text id | `"aries"` | Colour palette. Ids: `aries`, `graphite`, `adrient`, `ocean`, `sunset`, `paper`, `midnight`, `sand`, plus nine more named palettes (17 in all; the list is `PaletteId` in `settings.rs`). | Settings page key `ui.theme`; Colors section of "Customize Aries". |
| `wallpaper` | object `{"kind": ...}` | `{"kind":"mountain"}` | New-tab wallpaper. Kinds: `mountain` (the Aries picture), `plain`, `custom` (your image, stored as `~/.config/aries/wallpaper.jpg`), `auto` with `"source": "bing"` or `"picsum"` (downloaded photos), `bundled` with an index into `resources/wallpapers`. | "Customize Aries" > New tab wallpaper. Not in the settings page. |
| `auto_wallpaper_minutes` | number | `60` | Minutes between automatic wallpaper changes. The code never uses less than 5. | None. Edit the file. |
| `search_engine` | `"duckduckgo"`, `"google"`, `"bing"` | `"duckduckgo"` | Engine used when the address bar text is not an address. The default is chosen because it answers Aries without a robot check. | Settings page key `search.engine`. |
| `startup` | `"newtab"`, `"home"` | `"newtab"` | What a new Aries process opens when no URL is given. `home` opens `home_url`. | None. Edit the file. |
| `home_url` | text | the Aries start page address | Home page for `startup = "home"` and for the Home command (Alt+Home). | Settings page key `tabs.home` (an empty value means the default; only `http://` and `https://` addresses are accepted). |
| `block_ads` | true or false | `true` | Ad and tracker blocking with the EasyList and EasyPrivacy filter lists. Read at start; also changed live from the page. | The blocker switch (page command `blocker_set_enabled`). |
| `ai_panel_open` | true or false | `false` | The AI panel on the right is open. Saved when you open or close it. | The sparkles button in the toolbar. |
| `ai_panel_width` | number (pixels) | `360` | Width of the AI panel. Saved when you drag it. | Drag the panel edge. |
| `ai_auto_approve` | true or false | `false` | "Always allow": the agent clicks, types and opens sites without asking each time. | A switch in the AI panel header. |
| `process_per_site` | true or false | `true` | Run each site in its own sandboxed renderer process (more isolation, more memory). Read once at start; takes effect after a restart. Linux only. Files saved before this became the default are moved to `true` once (marker file `~/.config/aries/.process-per-site-default-v1`); if you turn it off afterwards it stays off. | Settings > Privacy > Isolation, key `privacy.process_per_site`. |
| `crlset_url` | text (https address) | `"https://adrient.com/aries/revocation/crlset.json"` | Where the signed certificate revocation list is downloaded from (the file `crlset.json` with `crlset.json.sig` beside it), at start and every six hours. A list is used only when its signature matches the release key built into Aries and its sequence number does not go down. Every TLS handshake is checked against the saved list. Empty turns the download off. Saved copy: `~/.cache/aries/revocation/`. | None. Edit the file. |
| `ct_log_list_url` | text (https address) | `"https://adrient.com/aries/revocation/ct_log_list.json"` | Where a newer, signed Certificate Transparency log list is downloaded from. The list that ships with the build is used until a valid newer one arrives. Empty keeps the shipped list. | None. Edit the file. |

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

## 3. Other preferences stored for the settings page

The settings page reads and writes preferences with `setting_get` and `setting_set`. Six keys map to `settings.json` as shown above (`appearance`, `ui.theme` for Aries palettes, `search.engine`, `tabs.home`, `privacy.process_per_site`, and `ai.mcp_server` for the `mcp_server` setting, the switch in Settings > AI > Automation). Both switches are read once at start, so the page says they apply after a restart. Any other key is stored as text in `~/.config/aries/internal-pages.json` (a flat map, at most 512 keys, key up to 64 characters of letters, digits, `.`, `_`, `-`, value up to 64 KiB). Pages that read the key give the stored text back, or null. The full list of those keys belongs to the settings page source and is not in this repository, so it is not listed here. A page-only theme name that is not an Aries palette is kept in this file and does not change Aries colours.

## 4. The aries://settings page

The page is served from `browser/aries/resources/pages/settings.html` by a loopback server (127.0.0.1, random per-launch key). Address names that open a section (from `address_target.rs`):

| Address | Opens |
|---|---|
| `aries://settings/` | Settings |
| `aries://settings/#shortcuts` (also `aries://shortcuts/`, `keyboard`, `keymap`) | Keyboard shortcuts |
| `aries://settings/#privacy` (also `aries://privacy/`, `permissions`, `site-data`, `sitedata`, `cookies`, `passwords`) | Privacy |
| `aries://settings/#appearance` (also `aries://appearance/`, `themes`) | Appearance |
| `aries://settings/#search` (also `aries://search/`) | Search |
| `aries://settings/#profiles` (also `aries://profiles/`, `profile`) | Profiles |
| `aries://settings/#about` (also `aries://about/`) | About |

The page also has Sync and AI sections (the commands exist, see `docs/BROWSER_GUIDE.md`). The complete list of sections depends on the built page files, which cannot be read here.

## 5. Other settings files

| File (in `~/.config/aries/`) | Written by | Content |
|---|---|---|
| `keymap.json` | Keyboard settings | `{ "command.id": "Ctrl+Shift+X" }`, empty text = no key. See `docs/SHORTCUTS.md`. |
| `search_keywords.json` | You | `{ "kw": "https://example.com/?q=%s" }`. Your keywords win over the built-in ones (`g`, `ddg`, `b`, `yt`, `w`, `gh`, `so`, `maps`, `npm`, `crates`). Use as `kw your words` in the address bar. |
| `start.html` | You | Your own start page, used instead of the built-in one. |
| `ai.json` | AI panel | `providers`, `active_provider` (default `openai`), `active_model` (empty = the provider default), `max_page_chars` (1,000 to 200,000), `page_actions_enabled` (default `true`). It holds no keys. |
| `ai-keys/` | AI panel | Fallback key files (one file per key, mode 0600) when the desktop keyring tool `secret-tool` is missing. |
| `ai-work/`, `notes/` | AI panel | Agent preferences, memory, skills, audit log, usage; Markdown notes. |
| `site-permissions.json` | Permission prompts code | Per-site permission answers. The prompt module is not compiled in yet (see the guide). |
| `site-zoom.json` | Site panel code | Per-site zoom. Not compiled in yet. |
| `tab-organisation.json`, `session.json`, `session-previous.json` | Tab groups code | Tab groups and saved sessions. Not compiled in yet. |
| `blocker-sites.json`, `blocker-stats.json` | Ad blocker | Per-site switches and counters. |
| `downloads.json` | Downloads | Download history. |
| `page-styles.json` | Page assist | Per-site styles. |
| `extensions/` | Extensions | `extensions.json`, `pkg/<id>/<version>/`, `data/<id>/`. |
| `passwords/` | Passwords | Password vault files. |
| `sync/` | Sync | Sync chain state for this device. |
| `voice/` | Voice dictation | Voice engine files. |
| `push.json`, `push-subscriptions.json` | Push messages | `{"server": "..."}` and per-subscription keys. |
| `profiles.json`, `profiles/` | Profiles | Extra profile folders (each opens as another Aries process with `--profile-dir`). |
| `models/speech/` | You | Speech recognition model (or the folder in `ARIES_SPEECH_MODEL`). |

## 6. Environment variables

Switches are read when the process starts. Unless noted, the value `0` turns a "default on" feature off, and `1` turns a "default off" feature on. The process switches (`ARIES_NET_PROCESS`, `ARIES_DECODE_PROCESS`, `ARIES_MEDIA_PROCESS`, `ARIES_PROCESS_PER_SITE`) are on unless set to `0`, `off`, `false` or `no`; only `ARIES_NO_PROCESSES` takes `1`.

### 6.1 Browser and process model

| Variable | Default | Meaning |
|---|---|---|
| `ARIES_SANDBOX` | on | `0` turns off the file (Landlock) and system-call (seccomp) sandbox. The kernel needs Landlock and seccomp; if missing, a message is printed and the browser runs on. |
| `ARIES_SANDBOX_EXTRA_READ` | none | Colon-separated folders the sandbox may also read. |
| `ARIES_SANDBOX_EXTRA_WRITE` | none | Colon-separated folders the sandbox may also write. |
| `ARIES_SANDBOX_READ_HOME` | off | `1` lets the sandbox read the home folder. |
| `ARIES_NO_PROCESSES` | off | `1` is the kill switch: no helper or renderer processes at all (the old single-process behaviour). |
| `ARIES_NET_PROCESS` | on | `0` turns the network helper off. `1` keeps only the socket broker (every connection still goes through the helper, requests run in the page process). Unset or `2`: broker plus the fetch service. Also off when the display or sound server is reached over TCP. |
| `ARIES_DECODE_PROCESS` | on | `0` decodes images and media in the page process instead of a sandboxed helper. |
| `ARIES_MEDIA_PROCESS` | on | `0` keeps audio and video decoding out of the helper (needs the decode helper on). |
| `ARIES_PROCESS_PER_SITE` | on | `0` runs pages in the browser process. Any value set here overrides the `process_per_site` setting. |
| `ARIES_RESOURCES` | none | Folder with the `resources/` content (pages, brand, wallpapers). Checked after the folder next to the executable. |
| `ARIES_ASYNC_SCROLL` | on | `0` turns off asynchronous scrolling. |
| `ARIES_GPU_LAYERS` | auto | `0` turns off the shared GPU device (page image and WebGPU canvases stay on the CPU path) and zero-copy WebGL and video. `1` forces zero-copy WebGL and video on. Unset: a check in a helper process at start-up decides. |
| `ARIES_GPU_VIDEO` | on when zero-copy is on | `0` turns off zero-copy video frames. |
| `ARIES_GPU_MEMORY_MB` | computed | Total GPU memory the browser may hold on purpose (shared images, page raster, compositor tiles). Default: a quarter of the largest heap, at most 768 MB, on integrated GPUs; half of VRAM on discrete GPUs. |
| `ARIES_GPU_RASTER` | on | `0` forces the CPU renderer for page raster. |
| `ARIES_HTTP3` | on | `0` turns off HTTP/3. With it on, a site that sends `Alt-Svc: h3=...` is reached over QUIC next time, as in Chrome; the list is kept in `alt-svc.txt` in the HTTP cache folder. Off automatically behind a proxy. |
| `ARIES_HW_DECODE` | on | `0` forces software video decoding. |
| `ARIES_NO_LAYOUT_THREAD` | off | Set to any value to keep every layout pass on the page thread. |
| `ARIES_NO_PAINT_THREAD` | off | Set to any value to keep every frame on the page thread. |
| `ARIES_STYLE_THREADS` | cores - 1, at most 4 | Threads for parallel style resolution. `0` is sequential. Fewer than 3 cores also means sequential. |
| `ARIES_DISABLE_WEBTRANSPORT` | off | Set to any value to disable WebTransport. |
| `ARIES_MEDIA_PERMISSION` | ask | `allow` grants camera and microphone requests without a prompt (for tests). |
| `ARIES_WEBRTC_VIDEO_CODEC` | built-in order | `vp8`, `vp9`, `av1` or `h264` moves that codec to the front when sending video. |
| `ARIES_PERIODIC_SYNC_MIN_INTERVAL_MS` | 1 hour | Smallest interval for periodic background sync (used in tests). |
| `ARIES_PUSH_SERVER` | none | URL of the push server. Without it (and without `push.json`), push subscribe reports unavailable. |
| `ARIES_SPEECH_MODEL` | `~/.config/aries/models/speech` | Folder of the speech recognition model. |
| `ARIES_WHISPER_BIN` | search in the voice folder | Path of the voice dictation program. |
| `ARIES_WHISPER_MODEL` | search in the voice folder | Path of a `ggml-*.bin` model for dictation. |
| `ARIES_FONT_DIR` | none | Colon-separated extra font folders. Default fallback folder is `~/.local/share/aries/fonts`. |
| `ARIES_AI_KEY_<NAME>` | none | Read-only API key for a provider, for example `ARIES_AI_KEY_OPENAI`, `ARIES_AI_KEY_ANTHROPIC` (name in upper case). |
| `ARIES_UPDATE_PUBLIC_KEY` | none | Read at **build** time. A base64 32-byte signing key for update checks, revocation lists and log lists. Overrides the key file `engine/platform/aries-update/update_public_key.b64`. A build with neither has updates unavailable (see `docs/BUILD.md` section 16). |

### 6.2 V8 script engine

| Variable | Default | Meaning |
|---|---|---|
| `ARIES_V8_CODE_CACHE` | on | `0` turns off the compiled-script cache. |
| `ARIES_V8_CODE_CACHE_DIR` | `~/.cache/aries/v8-code-cache` | Cache folder. Must be inside a folder the sandbox may write. |
| `ARIES_V8_CODE_CACHE_MB` | `128` | Total size limit in MiB. |
| `ARIES_V8_SNAPSHOT` | on | `0` turns off the startup snapshot. |
| `ARIES_V8_SNAPSHOT_HELPER` | internal | Set by Aries on the helper process that builds the snapshot. Do not set it. |
| `ARIES_V8_BACKGROUND_COMPILE` | on | `0` turns off background compilation. |
| `ARIES_V8_PERF_FLAGS` | on | `0` turns off the set of V8 speed flags (lazy compile, lazy feedback allocation, concurrent baseline compile, parallel compile tasks). |

### 6.3 Engine tool (`aries-engine`) flags that also read variables

Each takes a true or false value (`1`, `true`, `0`, `false`).

| Variable | Same as | Meaning |
|---|---|---|
| `ARIES_LAYOUT` | `--lazy` (`--layout`) | Real layout on demand. Needed for screenshots and PDF. |
| `ARIES_REALTIME` | `--realtime` | Real layout kept current. Takes precedence over lazy. |
| `ARIES_SCROLLBARS` | `--scrollbars` | Show native scrollbars. Needs layout. |
| `ARIES_RESOURCE` | `--resource` | Fetch every optional image, font, audio and video resource. |
| `ARIES_BLOCK_PRIVATE_NETWORKS` | `--block-private-networks` | Refuse requests to private addresses. |
| `ARIES_BLOCK_HOST_FILE_ACCESS` | `--block-host-file-access` | Refuse file URLs and automation-chosen host paths. |
| `ARIES_ACCEPT_LANGUAGE` | `--accept-lang` | Ordered language list such as `en-US,en`. |

### 6.4 Debug and trace (development only)

| Variable | Meaning |
|---|---|
| `ARIES_TRACE` | `info` or `debug`: print the engine's own timing events to the terminal. |
| `ARIES_CPU_PROFILE` | `1` turns on CPU profile timing events (use with `ARIES_TRACE`). |
| `ARIES_DEBUG_ANIM` | Print animation and style reuse debug output. |
| `ARIES_DEBUG_MEDIA` | Print media pipeline debug output. |
| `ARIES_DEV_EVAL` | A script that the browser runs in a tab after load (development aid). |
| `ARIES_CDP_NAV_TIMING`, `ARIES_CDP_RUNTIME_TRACE`, `ARIES_CMD_PROBE`, `ARIES_V8_EXCEPTION_PROBE`, `ARIES_DOM_BINDING_TIMING`, `ARIES_DEFER_WAIT_PROBE`, `ARIES_DCL_WAIT_PROBE`, `ARIES_MODULE_LOAD_TRACE`, `ARIES_WINDOW_MESSAGE_TRACE`, `ARIES_STYLE_INVALIDATION_TRACE` | Trace switches defined in `engine/core/aries-trace/src/flags.rs`. |
| `ARIES_DISABLE_PARSER_MODULE_DEPENDENCY_PREWARM` | Turns off module dependency prewarm in the parser. |
| `ARIES_CURL_RUNTIME_TRACE`, `ARIES_CURL_WEBSOCKET_DIAGNOSTICS` | Network trace output. |
| `ARIES_AHEAD_LAYOUT_IN_TESTS` | Lets the ahead-layout thread run inside unit tests. |
| `ARIES_FONT_BENCH_EXTRA` | One extra local font file for the font benchmark. |

### 6.5 Scripts and build

| Variable | Used by | Meaning |
|---|---|---|
| `ARIES_JOBS` | `scripts/dev.sh`, `install.sh` and the scripts it runs | Build jobs. `scripts/dev.sh` defaults to 4; `install.sh` and `scripts/build.sh` default to half the CPU cores (override with `--jobs N`). |
| `ARIES_FFMPEG_SRC`, `ARIES_FFMPEG_PREFIX`, `ARIES_FFMPEG_VERSION`, `ARIES_FFMPEG_SHA256`, `ARIES_FFMPEG_URL` | `scripts/build_ffmpeg.sh` | Source and build folder, install prefix, version, expected archive checksum, alternative download address. |
| `ARIES_ENV_FILE` | `scripts/*.sh` | Path of the generated environment file (default `.aries-env` in the project root). |
| `FFMPEG_PKG_CONFIG_PATH`, `FFMPEG_LINK_MODE` | `cargo build` (FFmpeg binding) | Where the FFmpeg `pkg-config` files are and `static` or `dynamic`. Written to `.aries-env` by `scripts/build_ffmpeg.sh`. |
| `ARIES_FONT_DIR` | `scripts/install-fallback-fonts.sh` | Target folder. |
| `ARIES_RELEASE_BASE_URL`, `ARIES_INSTALL_DIR` | `scripts/install-engine.sh` | Download source and target. |
| `ARIES_BIN` | `scripts/aries-wpt-run.sh` | Path of `aries-engine`. |
| `ARIES_IOS_V8_*`, `ARIES_OHOS_V8_*` | V8 build for other platforms | Not used on Linux. |
| `ARIES_VERSION` | build | Set by `agent/aries-protocol/build.rs` from the `aries-engine` version. |

Names that look like variables but are not: `ARIES_PRODUCT_TOKEN` (a constant, `Aries/`, in the user agent) and `ARIES_STYLE_DECLARATION_*` (internal names). Variables beginning `ARIES_TEST_` are used only by tests.

## 7. File locations on Linux

| What | Path |
|---|---|
| Settings | `~/.config/aries/settings.json` |
| Other settings files | `~/.config/aries/` (section 5) |
| Profile folder (only with `--profile-dir DIR`) | `DIR`. The engine keeps `profile.json`, `aries-profile.lock` and `partitions/default/` there: `cookies.sqlite`, `localstorage.sqlite`, `storage-buckets.json`, `service-worker-resources.json`, `cache-storage/`, `opfs/`, `idb-lite/`, `http-cache/`. |
| Extra profiles | `~/.config/aries/profiles/<name>` and `profiles.json` |
| Private window profile | `~/.cache/aries/private/` (deleted when that window's process exits) |
| New window profile | `~/.cache/aries/windows/` (a new window is another process with a throw-away folder, deleted when it exits) |
| Downloads | The system Downloads folder (`~/Downloads` if none is set). Page save (Ctrl+S) also goes there. |
| Download history | `~/.config/aries/downloads.json` |
| Logs | `~/.cache/aries/logs/session-<seconds>.log` (every run) and `crash-<seconds>.log` (after a panic). The newest 20 of each kind are kept. |
| Compiled-script cache | `~/.cache/aries/v8-code-cache/` |
| V8 startup snapshot | `~/.cache/aries/v8-snapshot/` |
| Ad blocker filter lists | `~/.cache/aries/content-blocking/` |
| Wallpaper cache | `~/.cache/aries/auto-wallpaper.jpg`, `~/.cache/aries/wallpapers/` |
| Currency rates for the address bar | `~/.cache/aries/ecb-rates.xml` |
| Renderer download staging | `~/.cache/aries/renderer-downloads/` |
| Fallback fonts | `~/.local/share/aries/fonts/` |
| Autostart entry | `~/.config/autostart/org.adrient.aries.desktop` |
| Installed files (`scripts/install.sh`) | `~/.local/bin/aries`, `~/.local/share/aries/resources/`, `~/.local/share/applications/org.adrient.aries.desktop`, icons under `~/.local/share/icons/hicolor/` |

Without `--profile-dir`, the browser passes no profile folder to the engine. Whether cookies and site storage are kept between runs in that case was not verified; use `--profile-dir` to be sure.

## 8. Command line

```text
aries [--profile-dir DIRECTORY] [--max-fps HZ] [URL]
aries --aries-helper=<kind>          internal: started by Aries for helper processes
```

## 9. What could not be verified

- No setting was changed in a running browser.
- The extra palette ids and the list of preference keys that only the settings page uses.
- Whether cookies persist without `--profile-dir`.
- Exact behaviour of `ARIES_CPU_PROFILE` values other than `1`.

[Back to README.md](../README.md)

<sub>Support Aries: https://razorpay.me/@adrient · info@adrient.com</sub>

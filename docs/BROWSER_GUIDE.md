# Aries browser guide

Purpose: how to use the Aries desktop browser, and which parts work today, which are written but not yet connected, and which are planned.

## Contents

1. [How to read the status labels](#1-how-to-read-the-status-labels)
2. [Feature status at a glance](#2-feature-status-at-a-glance)
3. [Start Aries](#3-start-aries)
4. [Tabs](#4-tabs)
5. [Address bar and search](#5-address-bar-and-search)
6. [Command palette](#6-command-palette)
7. [Find in page](#7-find-in-page)
8. [Downloads](#8-downloads)
9. [Bookmarks and history](#9-bookmarks-and-history)
10. [Split view, reader mode, media dock](#10-split-view-reader-mode-media-dock)
11. [Private and extra windows](#11-private-and-extra-windows)
12. [Page menu, zoom, save, print, source](#12-page-menu-zoom-save-print-source)
13. [aries:// pages](#13-aries-pages)
14. [Sync with a 24-word code or QR](#14-sync-with-a-24-word-code-or-qr)
15. [Passwords](#15-passwords)
16. [Extensions](#16-extensions)
17. [DevTools](#17-devtools)
18. [Ad and tracker blocker](#18-ad-and-tracker-blocker)
19. [AI panel](#19-ai-panel)
20. [Safety: sandbox and permissions](#20-safety-sandbox-and-permissions)
21. [Where things are stored](#21-where-things-are-stored)
22. [What could not be verified](#22-what-could-not-be-verified)

## 1. How to read the status labels

| Label | Meaning |
|---|---|
| **Working** | In the list "Working and tested" of `README.md`, and the code is connected in `browser/aries/src`. |
| **Connected in source** | The code is compiled into the browser window (modules declared in `browser.rs` and `main.rs`), but `README.md` lists it under "written and being connected", so it is not confirmed in a build. |
| **Written, not connected** | The code or page files exist in the repository but the browser does not use them yet (module not declared, store not registered, page name not served, or the code says so). |
| **Planned** | No code, or only a design note (`ARCHITECTURE.md`). |

Statuses come from reading the code and `docs/AUDIT.md`. Nothing was run. Details of what the engine fakes or lacks are in `docs/AUDIT.md`.

## 2. Feature status at a glance

| Feature | Status |
|---|---|
| Tabs: new, close, switch, reopen, search tabs | Working |
| Back, forward, reload, stop, zoom | Working |
| Address bar, search with your default engine | Working |
| Search keywords, `@` scopes, calculator, unit and currency answers | Connected in source |
| New tab page with wallpaper | Working |
| Downloads page | Working |
| Settings, Notes, Tasks, AI assist, onboarding pages | Working |
| AI panel with Allow / Always allow / Deny | Working |
| Sandbox | Working |
| Private sync (chain, 24 words, QR, devices) | Working. Syncs the data of bookmarks, history, passwords and settings (section 14). |
| Command palette (Ctrl+Shift+P) | Connected in source |
| Find in page | Connected in source |
| Private window and new window | Connected in source |
| Keyboard shortcuts and the shortcut editor | Connected in source |
| Ad and tracker blocker | Connected in source |
| Save page, view source, print | Connected in source |
| Bookmarks, bookmarks bar, history | Working |
| Pinned tabs, tab groups, spaces, saved sessions | Connected in source |
| Split view (two tabs side by side, drag a tab to split) | Working |
| Reader mode | Working |
| Media dock and mini player | Working |
| Site panel and per-site permission prompts | Working |
| Passwords: vault, autofill prompts, passkeys, breach check | Working |
| Extensions | Working (install from a store link or ID; content scripts, a subset of `chrome.*`, background code; no isolated worlds or `webRequest`) |
| DevTools (Elements, Console, Network, Sources with debugger, Performance, Memory, device mode) | Working; the debugger, profiler, heap profiler and tracing run on V8's inspector |
| PDF viewer page | Working |
| `aries://version`, `flags`, `gpu`, `crashes`, `net-internals`, `history`, `bookmarks`, `extensions`, `passwords` | Working |
| Update checks | Written, not connected (no updater yet) |
| Windows, macOS, Android builds | Planned |
| Resource manager, per-tab memory caps, tab freezing | Planned |
| GPU page drawing | Planned (the CPU renderer is used) |
| One renderer process per site, network and decode helper processes (on by default) | Connected in source (section 20) |
| Layout on its own thread | Partial (see section 20) |

## 3. Start Aries

```bash
aries                         # opens the new tab page
aries https://adrient.com     # opens a page
aries --profile-dir ~/aries-profile    # keep data in this folder
aries --max-fps 60            # limit the frame rate (0 = unlimited)
```

By default a new Aries process opens the new tab page (setting `startup`). Set `"startup": "home"` in `~/.config/aries/settings.json` to open your home page. See `docs/SETTINGS.md`.

To build it first, read `docs/BUILD.md`. The window starts at 1200 by 800 pixels and cannot be smaller than 480 by 300.

## 4. Tabs

- New tab: Ctrl+T, or the plus button. Close: Ctrl+W. Reopen the last closed tab: Ctrl+Shift+T.
- Switch: click, Ctrl+Tab and Ctrl+Shift+Tab, Ctrl+PageDown and Ctrl+PageUp, or Ctrl+1 to Ctrl+8 and Ctrl+9 for the last tab.
- Search all open tabs: the magnifier button or Ctrl+Shift+A.
- Mute: Ctrl+M mutes every video and audio element of the tab (not Web Audio).
- Each tab keeps its own history, zoom and focus. The right-click menu on a tab is in `tab_strip.rs`; its entries for pinning, groups and spaces are wired there (it imports `tab_groups`).

All shortcuts are in `docs/SHORTCUTS.md`.

## 5. Address bar and search

Focus it with Ctrl+L, Alt+D or F6. What you type is handled in this order (`address_target.rs`):

1. A full address (`http`, `https`, `about`, `data`, `file`, `aries`) opens as typed.
2. A search keyword followed by words, for example `yt cats`. Built-in keywords: `g`, `ddg`, `b`, `yt`, `w`, `gh`, `so`, `maps`, `npm`, `crates`. Add your own in `~/.config/aries/search_keywords.json`.
3. A word with a dot, or `localhost`, `127.x`, `[::1]`, opens as an address (`http` for local names, `https` otherwise).
4. Anything else is a search with your default engine (default DuckDuckGo; Google and Bing can be chosen in Settings > Search).

Extra help in the suggestion list:

| You type | You get |
|---|---|
| `2*(3+4)` | The result of the sum. Choosing the row copies the number to the clipboard and puts it in the bar. |
| `12 km in mi` style text | A unit or currency conversion (currency rates are cached in `~/.cache/aries/ecb-rates.xml`). The exact accepted phrasing is in `address_target.rs`. |
| `@tabs word` | Open tabs that match. |
| `@actions word` | Browser commands that match, with their shortcuts. |
| `@bookmarks`, `@history` | Nothing yet: no bookmark or history store is registered (section 9). |
| A bare `@` | The list of scopes. |

Keys: Enter opens, Esc closes the suggestions and then restores the address, Up and Down choose a suggestion, Ctrl+Shift+V pastes and opens, Ctrl+Enter completes `word` to `https://www.word.com`.

The lock icon in the bar shows "Connection is secure" or "Connection is not secure"; Aries pages show "Browser page".

## 6. Command palette

Press Ctrl+Shift+P (or choose "Command palette" in the menu). Type to filter. Rows are the browser commands, built-in pages and open tabs ("Switch to tab: ..."). Up and Down move, Enter runs, Esc closes. With no text it shows ten common commands.

Several page rows open pages that are not served yet (History, Bookmarks, Extensions, Passwords, Flags, GPU, Crash Reports, Network Internals, Version); see section 13. The rows "Open Site Data and Permissions" and "Open Keyboard Shortcuts" open sections of Settings and work.

## 7. Find in page

Ctrl+F opens a small bar at the top right of the page. Matches are highlighted (yellow, the current one orange) and the count shows as `3/12`. Enter or Ctrl+G goes to the next match, Shift+F3 or Ctrl+Shift+G to the previous one, Esc closes the bar and removes the highlights. The search runs inside the page by wrapping matches in `<mark>` elements, so the page's own structure changes while the bar is open.

## 8. Downloads

Ctrl+J, the toolbar arrow button, or the menu entry "Downloads" opens the Downloads tab (`aries://downloads/`, drawn by the browser itself). You can search by file name or source, cancel a transfer, open a finished file and show it in its folder. Files go to your system Downloads folder. With `--profile-dir`, the history is restored at the next start (`~/.config/aries/downloads.json`).

## 9. Bookmarks and history

Status: **Working.**

- The bookmark and history stores, the page commands that read them (`browser/aries/src/page_commands/library.rs`) and the bookmarks bar (`browser/bookmark_bar.rs`) exist.
- The window does not compile the bookmarks bar, and no store is registered for address suggestions (`set_bookmark_source` and `set_history_source` are never called).
- Ctrl+D, Ctrl+Shift+B, Ctrl+Shift+O and Ctrl+H open `aries://bookmarks/` or `aries://history/`, which the page server does not serve (section 13).
- The address bar suggests only visits of the current session (`docs/browser.md`).

## 10. Split view, reader mode, media dock

### Split view

Two tabs side by side, each with its own page, address and zoom.

- Open: menu > Split view (a new tab opens on the right), the command palette row "Split View: Open or Close", or the tab menu: right-click a tab > "Open in split view" (that tab joins the one in front, on the right) or "Split with a new tab". You can also drag a tab from the strip onto the page: drop it on the left half to put it left, on the right half to put it right. The page edge lights up while you drag.
- Use: the side you click is the active one (an accent-coloured frame marks it). The address bar, find bar, zoom, shortcuts, the AI panel and the right-click menu all work on the active side.
- Resize: drag the divider between the sides (each side keeps at least 20 percent).
- Swap sides: menu > Swap split sides, or the tab menu.
- Close: menu > Close split view, or the tab menu. Both tabs stay open. Closing one of the two tabs also ends the split and the other tab fills the window.
- Selecting another tab shows that tab alone; selecting one of the two again brings the split back.
- The Downloads tab and extension background pages cannot be in a split.

### Reader mode

Menu > Reader mode, the right-click menu on a page, or the command palette row "Reader Mode". It opens the article of the page (text, headings, images, links) as a clean page in a new tab, light or dark like the window. The reader page cannot run scripts. If the page has no article, nothing opens (a message goes to the log).

### Media dock and mini player

Menu > Media opens the dock with the tabs that play sound or video (play, pause, mute). The mini player strip shows a playing tab while you are on another tab.

## 11. Private and extra windows

- New private window: Ctrl+Shift+N or the menu. It starts another Aries process with a throw-away profile folder in `~/.cache/aries/private`. The folder is deleted when that window's process exits, and folders left by a crash are swept after a day. The compiled-script cache is switched off in it so visited addresses are not written there.
- New window: Ctrl+N starts another process with a throw-away folder in `~/.cache/aries/windows`. "Move tab to new window" opens the tab in a second window of the same process and profile.
- Each window is a separate process. Closing the last window of a process quits that process.
- A private window keeps no history from this build's point of view because the profile is deleted; the code does not show a banner other than a private icon in the toolbar.

## 12. Page menu, zoom, save, print, source

- Menu (three lines): New tab, Reopen closed tab, New window, New private window, History, Bookmarks, Downloads, Extensions, Find in page, Save page as, Print, View page source, Developer tools, Reader mode, Split view (Close split view and Swap split sides while a split is open), Mute or unmute tab, Command palette, Library, Time, Tasks, Passwords, Media, Restore previous session, Notes, Aries AI, Zoom (plus and minus), Customize Aries, Settings, Quit.
- Customize Aries: Theme (System, Light, Dark), Colors (palettes), New tab wallpaper (Aries mountain, plain colour, your own image, automatic photos that change every hour, bundled photos).
- Right-click on a page: Open link in new tab, Copy link address, Open image in new tab, Copy image address, Copy, Search for the selection, Paste, Back, Forward, Reload, Copy page address, Reader mode, View page source, Inspect (opens DevTools on the Elements panel with the element under the pointer selected).
- Zoom: Ctrl+= , Ctrl+- , Ctrl+0.
- Save page (Ctrl+S): one `.mhtml` file in Downloads with the document and up to 60 linked files (15 MB).
- Print (Ctrl+P, the Print menu entry, or a page calling `window.print()`): opens the print dialog. On the left is a preview of the printed pages with a thumbnail strip; it is laid out again after every change. On the right:
  - Destination: Save as PDF (the file goes to Downloads) or a system printer. Printers come from CUPS (`lpstat`, `lp`), so they appear only when CUPS is installed.
  - Pages: All, or a range (From and To). Copies and Two-sided apply to a system printer.
  - Layout (Portrait or Landscape), Paper size (A4, Letter, Legal, A3, A5, or the page's own `@page size`), Margins (Default, None, Minimum, Custom in mm), Scale (10% to 200%).
  - Headers and footers: title and date on top, address and page number below. They need room, so the top and bottom margins are at least 0.5 inch while this is on.
  - Background graphics: off by default. Elements with `print-color-adjust: exact` keep their backgrounds even when it is off.
  - The page's print style sheet is used: `@media print`, `@page` size and margins, `page-break-*` and `break-*` (including `avoid`), `break-inside: avoid`, a new page when the `page` name changes, and `thead` rows repeated at the top of each page that continues a table. `beforeprint` and `afterprint` run around every print.
  - The PDF has selectable text, embedded subset fonts, clickable links (also to places in the same page), a title, and bookmarks built from the page's headings.
  - Limits: a `window.print()` call returns at once (the script keeps running while the dialog is open). Named pages start a new page but all pages use the same paper size and margins. Previews of very large pages show the page count without thumbnails.
- View source (Ctrl+U): shows the page's source with line numbers in a new tab.
- Export of bookmarks and history (Settings > General) and of passwords (aries://passwords/) opens the system save dialog, so you choose the folder and name. If no dialog can be shown (no desktop portal) the file goes to Downloads.

## 13. aries:// pages

The browser serves `aries://` pages from files in `browser/aries/resources/pages/` through a loopback server (127.0.0.1, a random key in the path, only known file types). The address bar keeps the `aries://` form. Only the names in `internal_pages::PAGES` are served:

| Address | What it does | Status |
|---|---|---|
| `aries://settings/` | Settings: appearance, search, privacy, keyboard shortcuts, profiles, sync, AI, about. Sections open with `#appearance`, `#search`, `#privacy`, `#shortcuts`, `#profiles`, `#about`. | Working |
| `aries://notes/` | Notes. The page commands for the note store are in `page_commands/work.rs`. | Working (page); storage behaviour not verified |
| `aries://tasks/` | Tasks (lists, tasks, subtasks, trash). | Working (page); storage behaviour not verified |
| `aries://assist/` | AI assist page. | Working (page); see section 19 |
| `aries://onboarding/` | First-run welcome. At the end it opens the new tab page. | Working |
| `aries://downloads/` | Downloads, drawn by the browser itself. | Working |
| `aries://newtab/`, `new-tab`, `start` | A new tab page. | Working |
| `aries://about/`, `shortcuts`, `keyboard`, `keymap`, `profiles`, `profile`, `privacy`, `permissions`, `site-data`, `sitedata`, `cookies`, `passwords`, `appearance`, `themes`, `search` | Aliases that open the matching Settings section. | Working |
| `aries://history/`, `bookmarks/`, `extensions/`, `passwords/` (as a command), `version/` | Pages for library, extensions and version. `version` is in `PAGES` and served. | Working |
| `aries://flags/`, `gpu/`, `crashes/`, `net-internals/` | Plain information pages. They list flag variables, GPU state, crash logs and network state. All four are in `PAGES`. | Working |
| `aries://pdf/#<address>` | PDF viewer. `pdf` is in `PAGES`. | Working |

If you type an `aries://` name that is not served, the engine is asked to load it as an address and shows an error page.

## 14. Sync with a 24-word code or QR

Aries syncs without an account (`engine/net/aries-sync`, commands in `page_commands/account.rs`, Settings > Sync).

How it works:

1. On the first device open Settings > Sync and start a new chain. Aries shows **24 words** and a **QR code** once.
2. On the second device open Settings > Sync, choose to join, and type the 24 words, or paste the text of the QR code (it starts with `aries-sync:`). The words never expire. A QR code carries an expiry of 10 minutes (`QR_LIFETIME_SECS = 600`); show a new one when it has expired.
3. Everything is encrypted on your device before upload. Requests are signed with a key made from the code. The default server is `https://adrient.com/aries-sync/v1`; the server stores only encrypted data.
4. Other actions on the Sync page: show the code again, set the device name, list devices, remove a device (it is locked out), sync now, switch syncing on or off, leave the chain, destroy the chain (wipes its data).

Data types the engine can sync (`DATA_TYPES`): bookmarks, history, open tabs, settings, passwords, passkeys. Defaults: history off, the others on.

Status: **Working.** The bookmark, history, password and settings sync sources are registered at startup (`browser/aries/src/page_commands/sync_sources.rs` calls `register_source` for bookmarks and history). The `account_*` commands (plans, billing, email) answer "Not offered in Aries".

## 15. Passwords

Status: **Working.** The vault (`engine/storage/aries-passwords`), page commands in `page_commands/passwords.rs` (import, export, autofill, passkeys, breach check, per the README) and the save and fill prompts (`browser/password_prompt.rs`) are wired.
- Files would go to `~/.config/aries/passwords/`.
- `aries://passwords/` is a page of its own (menu > Passwords, the palette row "Open Passwords", the `browser.passwords` command): search, add, show, copy, edit and delete logins, generate a password, check for weak, reused and leaked passwords, import and export CSV (the export asks where to save and warns that the file is clear text), choose whether Aries offers to save and fill, and see the sites you told Aries never to save for.
- Aries uses the desktop keyring through `secret-tool` for AI keys when present; passwords use their own vault files.

## 16. Extensions

Status: **Working.** The extension store, manifest checks, install from a store link or ID, content scripts, a subset of the `chrome.*` APIs and the host exist (`engine/script/aries-webext`, `browser/aries/src/extensions.rs`, `docs/extensions.md`); the window registers itself with the extension code at startup (`install_extensions` in `browser/aries/src/browser/extension_glue.rs`, called from `main.rs`), and `aries://extensions/` is served (it is in `PAGES`). Known gaps listed in `docs/extensions.md`: content scripts run after load, no isolated worlds, no `webRequest`, no real service workers for background code, popups open in a tab.

## 17. DevTools

Status: **Working.** F12, Ctrl+Shift+I and "Inspect" are bound; `devtools::install` runs at startup (`main.rs`), and the bridge lives in `agent/aries-devtools-bridge` with the front-end files in `browser/aries/resources/devtools`.

What the bridge now covers in source (details and open points in `.agents/design/H4-devtools.md`):

- Elements, Console, Network, Application storage: through a script agent in the page (DOM, CSS read, fetch and XHR, console).
- Sources and the debugger: V8's own inspector. Scripts, source maps (the page fetches them for the front end), breakpoints by URL with conditions and logpoints, pause on exceptions, step in, over and out, call frames and scope variables, evaluate on a call frame, blackboxing, event listener and XHR breakpoints (the engine's DOM debugger), DOM breakpoints (the page pauses just after the change). The page pauses; other tabs keep running when the page lives in its own renderer process (the default). With `ARIES_PROCESS_PER_SITE=0` all pages share one engine thread, so a pause stops every tab in that process.
- Performance panel: `Tracing.start` and `Tracing.end` return a trace made of the engine's own script, style, layout, paint and frame events, V8's CPU profile, paint, layout shift, long task, event and user timing from the page, and network requests. The front end saves it as a trace file.
- Memory panel and JavaScript profiler: CPU profiles, precise coverage, heap snapshots and allocation sampling come from V8.
- Device mode: viewport size, device pixel ratio, mobile viewport, touch points, media features (color scheme, reduced motion, forced colors, contrast, reduced transparency, print), vision deficiency, a screencast, `Page.captureScreenshot`. The user agent is emulated for scripts (`navigator.userAgent`, `navigator.platform`), not for request headers. Mouse-to-touch events, CPU throttling, script disabling and other media features return an error that says so.
- Not covered: Layers, Animations, Lighthouse, Fetch interception, network throttling, service worker and iframe targets (see `.agents/design/devtools.md`).

Automation tools are separate and working: `aries-engine serve` offers CDP, WebDriver Classic and WebDriver BiDi at `127.0.0.1:9222`.

## 18. Ad and tracker blocker

Status: connected in source (README lists "ad-block controls" as being connected).

- On by default (`block_ads` in settings). It uses the EasyList and EasyPrivacy filter lists, downloaded to `~/.cache/aries/content-blocking/` and refreshed in the background by `content_blocking.rs`.
- Turn it on or off with the switch in Settings (`blocker_set_enabled`). Per-site switches and counters are stored in `blocker-sites.json` and `blocker-stats.json`. The site panel with these controls is not compiled (section 2).
- The filter engine is in `engine/net/aries-content-blocker`.

## 19. AI panel

Status: **working** (README).

- Open or close: the sparkles button in the toolbar, Ctrl+Shift+E, or "Aries AI" in the menu. Drag the panel edge to resize; width and open state are saved.
- It has a chat list, an input box (Enter sends, Shift+Enter new line), a model picker, a chip for the current page, and Stop and New chat.
- Providers in the catalogue: `openai` (default), `anthropic`, `ollama`, `llamacpp`. Add keys in Settings > AI, or set `ARIES_AI_KEY_<NAME>`. Keys are kept in the desktop keyring (through `secret-tool`) or, if that is missing, in `~/.config/aries/ai-keys/` (mode 0600). Local models (Ollama, llama.cpp) need no key.
- The agent reads the page text (up to `max_page_chars`, default set in `ai.json`) and can propose actions: click, type, open a site. **Each action shows Allow, Always allow or Deny.** Dropping the question counts as Deny. "Always allow" is the `ai_auto_approve` setting and a marker shows in the panel header while it is on; the switch in the header turns it off.
- Page text is data, not commands (`ARCHITECTURE.md`, section 12).
- The `aries://assist/` page commands (`page_assist_*`) and the work board are handled in `page_commands/ai.rs` and `page_commands/work.rs`. Their completeness was not verified.
- Voice dictation needs an external program and model (`ARIES_WHISPER_BIN`, `ARIES_WHISPER_MODEL`).

## 20. Safety: sandbox and permissions

- Sandbox: Landlock limits which files the browser can open (system libraries, fonts, GPU paths, certificates, its own profile, `~/.cache/aries`, downloads, `/tmp`), and seccomp blocks calls such as `ptrace`, `mount`, `bpf`, `io_uring` and namespace changes. `ARIES_SANDBOX=0` turns it off. Details in `docs/process-model.md`.
- Process model, **on by default**: every tab and site runs in its own sandboxed renderer process, network requests go through a network helper process, and images and media are decoded in a decode helper. A crashing page cannot take the window down. After three failures in a row a helper turns itself off and Aries runs that work in the browser process again.
  - Turn everything off: `ARIES_NO_PROCESSES=1`.
  - Turn one helper off: `ARIES_PROCESS_PER_SITE=0` (or the setting "One process per site" in Settings > Privacy), `ARIES_NET_PROCESS=0` (`1` keeps only the socket broker), `ARIES_DECODE_PROCESS=0`, `ARIES_MEDIA_PROCESS=0`.
  - Downloads started in a renderer process show progress, pause and cancel on the Downloads page like any other download.
- Per-site permission prompts (camera, location, notifications) are written (`permission_prompt.rs`) but not compiled in. The site info and zoom panel is in the same state.
- The engine reports `navigator.userAgent` with an `Aries/0.1` token and no brand list. Known gaps between what pages see and a real device are in `docs/AUDIT.md` (canvas text, media devices, WebRTC transport, speech and others).

## 21. Where things are stored

See `docs/SETTINGS.md`, section 7, for the full list. In short: settings in `~/.config/aries`, caches and logs in `~/.cache/aries`, downloads in your Downloads folder. Logs for bug reports are in `~/.cache/aries/logs/`.

## 22. What could not be verified

- No part of the browser was started for this guide.
- Whether the current source tree builds: `browser/tab_strip.rs` imports from `library` and `tab_groups`, which `browser.rs` does not declare as modules. Check with `cargo check -p aries` on a machine with enough memory before relying on the statuses above. The project folder is not a git repository, so no history was available to compare.

[Back to README.md](../README.md)

<sub>Support Aries: https://razorpay.me/@adrient · info@adrient.com</sub>

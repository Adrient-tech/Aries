# Aries browser guide

Aries is a fast, private desktop web browser by Adrient. It runs on Linux today. Windows and macOS versions are planned.

This guide shows how to use the browser, from tabs to the AI panel. Every keyboard shortcut is in [SHORTCUTS.md](SHORTCUTS.md), and every option is in [SETTINGS.md](SETTINGS.md).

## Contents

1. [Start Aries](#1-start-aries)
2. [Tabs](#2-tabs)
3. [Split view](#3-split-view)
4. [Address bar and search](#4-address-bar-and-search)
5. [Command palette](#5-command-palette)
6. [Find in page](#6-find-in-page)
7. [Bookmarks, history and library](#7-bookmarks-history-and-library)
8. [Downloads](#8-downloads)
9. [Reader mode](#9-reader-mode)
10. [Print and save as PDF](#10-print-and-save-as-pdf)
11. [Save page and view source](#11-save-page-and-view-source)
12. [Full screen and picture-in-picture](#12-full-screen-and-picture-in-picture)
13. [Site permissions and site data](#13-site-permissions-and-site-data)
14. [Cookie manager and browsing data](#14-cookie-manager-and-browsing-data)
15. [Passwords and passkeys](#15-passwords-and-passkeys)
16. [Import from other browsers](#16-import-from-other-browsers)
17. [Ad and tracker blocker](#17-ad-and-tracker-blocker)
18. [Extensions](#18-extensions)
19. [Developer tools](#19-developer-tools)
20. [AI panel](#20-ai-panel)
21. [Themes, wallpapers and customizing](#21-themes-wallpapers-and-customizing)
22. [Private and extra windows](#22-private-and-extra-windows)
23. [Sync](#23-sync)
24. [Notes, tasks and time](#24-notes-tasks-and-time)
25. [Built-in pages](#25-built-in-pages)
26. [Security and crash recovery](#26-security-and-crash-recovery)
27. [Where Aries keeps your data](#27-where-aries-keeps-your-data)
28. [Support](#28-support)

## 1. Start Aries

```bash
aries                                  # opens the new tab page
aries https://adrient.com              # opens a page
aries --profile-dir ~/aries-profile    # keeps your data in this folder
aries --max-fps 60                     # limits the frame rate (0 = unlimited)
aries --mcp-server                     # lets an MCP client drive this window
```

A new Aries window opens the new tab page. To open your home page instead, set `startup` to `home` as described in [SETTINGS.md](SETTINGS.md). The window opens at 1200 by 800 pixels and can be resized down to 480 by 300.

To install Aries, see [BUILD.md](BUILD.md).

## 2. Tabs

- **New tab:** Ctrl+T or the plus button. **Close:** Ctrl+W. **Reopen the last closed tab:** Ctrl+Shift+T.
- **Switch:** click a tab, press Ctrl+Tab and Ctrl+Shift+Tab, Ctrl+PageDown and Ctrl+PageUp, Ctrl+1 to Ctrl+8, or Ctrl+9 for the last tab.
- **Search tabs:** the magnifier button or Ctrl+Shift+A.
- **Recently closed and session:** the clock button in the tab strip lists closed tabs and offers "Restore tabs when Aries starts".
- **Mute:** Ctrl+M mutes or unmutes every video and audio element on the page.
- **Tab menu** (right-click a tab): New tab, Reload, Duplicate, Open in split view, Pin tab, Mute site, Add to essentials, Bookmark tab, Add to new group, Move to space, Move to new window, Close tab, Close other tabs, Close tabs to the right, Reopen closed tab.
- **Pinned tabs and essentials:** pinned tabs stay at the start of the strip. Essentials are sites you keep one click away.
- **Groups:** add tabs to a named group, rename it, ungroup it or close the whole group.
- **Spaces:** keep sets of tabs apart, for example work and home. Create a space from the tab strip and move tabs between spaces from the tab menu.

## 3. Split view

Split view shows two tabs side by side. Each side has its own page, address and zoom.

- **Open:** menu > Split view, the command palette row "Split View: Open or Close", or right-click a tab and choose "Open in split view" or "Split with a new tab". You can also drag a tab from the strip onto the page. Drop it on the left half to put it left, on the right half to put it right.
- **Work in it:** the side you click is the active side, marked with an accent frame. The address bar, find bar, zoom, shortcuts, AI panel and right-click menu act on the active side.
- **Resize:** drag the divider. Each side keeps at least 20 percent of the width.
- **Swap sides:** menu > Swap split sides.
- **Close:** menu > Close split view. Both tabs stay open. Closing one of the two tabs also ends the split.

## 4. Address bar and search

Focus the address bar with Ctrl+L, Alt+D or F6. What you type is handled in this order:

1. A full address (`http`, `https`, `about`, `data`, `file`, `aries`) opens as typed.
2. A search keyword followed by words, for example `yt cats`. Built-in keywords: `g`, `ddg`, `b`, `yt`, `w`, `gh`, `so`, `maps`, `npm`, `crates`. Add your own in `~/.config/aries/search_keywords.json`.
3. A word with a dot, or `localhost`, `127.x` or `[::1]`, opens as an address.
4. Anything else is a search with your default engine (Bing, DuckDuckGo or Google, chosen in Settings > Search).

Suggestions in the list:

| You type | You get |
|---|---|
| `2*(3+4)` | The result. Choosing the row copies the number and puts it in the bar. |
| A unit or currency question such as `12 km in mi` | A conversion. Currency rates are cached in `~/.cache/aries/ecb-rates.xml`. |
| `@tabs word` or `@t word` | Open tabs that match. |
| `@bookmarks word` or `@b word` | Bookmarks that match. |
| `@history word` or `@h word` | History entries that match. |
| `@actions word` or `@a word` | Browser commands that match, with their shortcuts. |
| `@` | The list of scopes. |

Keys: Enter opens, Esc closes the suggestions and then restores the address, Up and Down choose a suggestion, Ctrl+Shift+V pastes and opens, Ctrl+Enter completes `word` to `https://www.word.com`.

The lock icon shows "Connection is secure" or "Connection is not secure". Aries pages show "Browser page". Click it to open the site panel (section 13). The star button bookmarks the page (Ctrl+D).

## 5. Command palette

Press Ctrl+Shift+P. Type to filter. Rows are browser commands, built-in pages and open tabs ("Switch to tab: ..."). Up and Down move, Enter runs, Esc closes. With no text it shows common commands.

## 6. Find in page

Ctrl+F opens the find bar at the top right of the page. Matches are highlighted, the current one in orange, and the count shows as `3/12`. Enter or Ctrl+G goes to the next match. Shift+F3 or Ctrl+Shift+G goes to the previous one. Esc closes the bar and clears the highlights.

## 7. Bookmarks, history and library

- **Bookmarks:** Ctrl+D bookmarks or un-bookmarks the page. Ctrl+Shift+O (or Ctrl+Shift+B) opens `aries://bookmarks/`, where you organize bookmarks in folders, search, rename, move and remove them. Bookmarks also appear as suggestions in the address bar.
- **History:** Ctrl+H opens `aries://history/`. Search it, remove single entries or clear a time range. Visited pages feed the address bar suggestions.
- **Library:** menu > Library opens `aries://library/`, a page with panels for bookmarks, history, time, notes and tasks.
- **Time:** menu > Time opens `aries://time/`, which shows time spent per site. Private windows record nothing.
- **Export:** Settings > General exports bookmarks (HTML) and history (CSV). A save dialog lets you pick the folder and name.

## 8. Downloads

Ctrl+J, the toolbar arrow or menu > Downloads opens the Downloads tab. Search by file name or source, pause, resume or cancel a transfer, open a finished file or show it in its folder, and clear the list. Files go to your Downloads folder. In Settings > General you can choose another folder or have Aries ask where to save each file. The download list is kept in `~/.config/aries/downloads.json`.

## 9. Reader mode

Menu > Reader mode, the page's right-click menu, or the palette row "Reader Mode" opens the article of the page as a clean page in a new tab. It shows text, headings, images and links, follows the light or dark look of the window and runs no scripts. A page without an article does not open a reader tab.

## 10. Print and save as PDF

Ctrl+P, menu > Print, or a page calling `window.print()` opens the print dialog with a live preview and a thumbnail strip. The preview updates after every change.

| Option | Choices |
|---|---|
| Destination | Save as PDF (the file goes to Downloads) or a system printer. Printers are found through CUPS, so they appear when CUPS is installed. |
| Pages | All, or a range. |
| Copies | For system printers. |
| Layout | Portrait or Landscape. |
| Paper size | A4, Letter, Legal, A3, A5, or the page's own `@page` size. |
| Margins | Default, None, Minimum, Custom in millimetres. |
| Scale | 10% to 200%. |
| Options | Headers and footers (title and date on top, address and page number below). Background graphics (off by default; elements with `print-color-adjust: exact` keep their backgrounds). |

Aries applies the page's print style sheet: `@media print`, `@page` size and margins, `page-break-*` and `break-*` rules, `break-inside: avoid`, a new page when the `page` name changes, and table header rows repeated on each page that continues a table. `beforeprint` and `afterprint` events run around every print.

A saved PDF has selectable text, embedded fonts, clickable links (also to places in the same page), a title, and bookmarks built from the page headings.

## 11. Save page and view source

- **Save page (Ctrl+S):** writes one `.mhtml` file to Downloads with the document and up to 60 linked files (15 MB in total).
- **View source (Ctrl+U):** opens the source of the page with line numbers in a new tab.

## 12. Full screen and picture-in-picture

- **Browser full screen:** F11 toggles it. Pages can also go full screen (video players, presentations); Esc leaves page full screen.
- **Picture-in-picture:** a page can float a video in the mini player with `requestPictureInPicture()`. The mini player strip shows a playing tab while you are on another tab.
- **Media dock:** menu > Media lists the tabs that play sound or video, with play, pause and mute.

## 13. Site permissions and site data

Click the lock icon in the address bar to open the site panel for the current site. It shows the connection state and lets you:

- turn ad and tracker blocking on or off for this site,
- set each permission to Allow or Block,
- set a zoom level for this site,
- choose "Clear cookies and site data",
- choose "Reset permissions".

When a site asks for a permission, a prompt appears with **Always allow**, **Allow this time**, **Don't allow** and **Never allow**. Aries asks for these permissions: camera, microphone, location, notifications, clipboard, MIDI devices, motion sensors, installed fonts, automatic downloads, pop-ups, downloads, opening apps, sound and autoplay, and USB, HID and serial devices. Your answers are saved per site in `~/.config/aries/site-permissions.json`.

Settings > Privacy lists the sites that stored data, with one-by-one removal.

## 14. Cookie manager and browsing data

Settings > Privacy has two tools:

- **Manage site data** lists every site that stored cookies or data in this profile. Search the list, remove one site, or remove all.
- **Clear browsing data** (Ctrl+Shift+Delete) removes what you choose for a time range: last hour, last 24 hours, last 7 days, last 4 weeks or all time. Choices are browsing history, cookies and site data, cached images and files, and the download list. Clearing the download list does not delete the files.

## 15. Passwords and passkeys

`aries://passwords/` (menu > Passwords) is the password manager.

- Search, add, show, copy, edit and delete logins.
- Generate strong passwords.
- Check for weak, reused and leaked passwords.
- Import and export CSV. The export asks where to save and warns that the file is plain text.
- Choose whether Aries offers to save and fill passwords, and review the sites you told Aries never to save for.

On a login form Aries offers to save or update the password ("Save", "Never for this site", "Not now") and fills saved logins from a suggestion list that also offers "Suggest strong password". Passkeys: Aries can create and use passkeys, and it supports security keys over USB.

## 16. Import from other browsers

Settings > General > Import browser data brings bookmarks, history, cookies and passwords from browsers on your computer. Aries finds profiles of: Chrome, Chromium, Brave, Edge, Vivaldi, Opera, Opera GX, Helium, Dia, Comet, Firefox, Zen, Floorp, LibreWolf and Waterfox. Choose the browser and profile, choose what to import, and start. You can cancel while it runs. Aries only reads the other browser's files and never changes them.

## 17. Ad and tracker blocker

Ad and tracker blocking is on by default. Aries uses the EasyList and EasyPrivacy filter lists, which it downloads to `~/.cache/aries/content-blocking/` and refreshes in the background.

- Turn it on or off for everything in Settings > Privacy.
- Turn it off for one site from the site panel.
- The Settings > Privacy status shows whether the rules are current and offers a refresh.

## 18. Extensions

`aries://extensions/` (menu > Extensions) lists installed extensions.

- **Install:** open an extension's page in the Chrome Web Store, or paste its listing address or 32-letter ID. The store page shows "Add to Aries". Aries verifies the package, shows what it asks for, and installs it once you approve. Firefox `.xpi` files and unpacked folders also install.
- **What runs:** content scripts, the `chrome.*` and `browser.*` APIs for runtime, storage, tabs, scripting, alarms, action, i18n, permissions and declarativeNetRequest, and background pages and service workers.
- **Toolbar:** pinned extensions show their icon and badge. A click opens the popup or fires the extension's action.

## 19. Developer tools

Press F12 or Ctrl+Shift+I, choose menu > Developer tools, or right-click and choose Inspect (which selects the element under the pointer).

| Panel | What it does |
|---|---|
| Elements | Inspect and edit the DOM and CSS. |
| Console | Run script and read messages. |
| Network | Watch requests and responses. |
| Sources | Debug script: breakpoints (with conditions and logpoints), pause on exceptions, step in, over and out, call frames and scope variables, source maps, blackboxing, and event listener, XHR and DOM breakpoints. |
| Performance | Record a trace of script, style, layout, paint and frames. |
| Memory | Heap snapshots, allocation sampling, CPU profiles and coverage. |
| Application | Inspect storage. |
| Device mode | Emulate viewport size, pixel ratio, touch, media features, color scheme, reduced motion, vision deficiency and screenshots. |

Pausing at a breakpoint stops only that tab's process. Other tabs keep running.

For scripted control, see [AUTOMATION.md](AUTOMATION.md) and [MCP_SERVER.md](MCP_SERVER.md).

## 20. AI panel

Open or close the panel with the sparkles button, Ctrl+Shift+E, or menu > Aries AI. Drag its edge to resize. Aries remembers the width and whether it is open.

- The panel has a chat list, an input box (Enter sends, Shift+Enter starts a new line), a model picker, a chip for the current page, and Stop and New chat.
- **Providers:** OpenAI, Anthropic, Ollama and llama.cpp. Add keys in Settings > AI, or set `ARIES_AI_KEY_<NAME>`. Keys are stored in the desktop keyring (`secret-tool`), or in `~/.config/aries/ai-keys/` (mode 0600) when no keyring is available. Local models need no key.
- **Actions:** the assistant reads the page text and can propose to click, type or open a site. Each action asks **Allow**, **Always allow** or **Deny**. A marker in the panel header shows while "Always allow" is on, and the switch there turns it off.
- Page text is treated as data, never as instructions.
- Voice dictation works with a speech model or `whisper` program that you provide (see [SETTINGS.md](SETTINGS.md)).

More: [AI_AGENT.md](AI_AGENT.md).

## 21. Themes, wallpapers and customizing

Menu > **Customize Aries** changes the look at once:

- **Theme:** System, Light or Dark.
- **Colors:** 17 palettes: Aries, Graphite, Adrient, Ocean, Sunset, Paper, Midnight, Sand, Nord, Catppuccin, Dracula, Gruvbox, Rosé Pine, Solarized, Tokyo Night, Everforest and GitHub.
- **New tab wallpaper:** the Aries mountain, a plain color, your own image, automatic photos that change on a timer (Bing or Picsum photos, with "Change photo now"), or a photo from the bundled set.

Settings > Appearance adds interface font and size, code font, density, window tint, contrast, default zoom and reduced motion. Zoom with Ctrl+=, Ctrl+- and Ctrl+0.

You can replace the new tab page with your own file at `~/.config/aries/start.html`.

## 22. Private and extra windows

- **New private window** (Ctrl+Shift+N): runs as its own process with a temporary profile in `~/.cache/aries/private/`. The folder is deleted when the window closes. A "Private" badge shows in the toolbar. Private windows keep no history, time on sites or saved data.
- **New window** (Ctrl+N): starts another Aries process with its own temporary profile. "Move to new window" in the tab menu opens a tab in a second window of the same profile.
- **Profiles:** Settings > Profiles creates extra profiles, each in its own window.

## 23. Sync

Aries syncs without an account. Settings > Account holds the Sync page. On the first device, start a new chain and Aries shows a 24-word code and a QR code. On a second device, choose to join and type the words or paste the QR text (it starts with `aries-sync:`). A QR code is valid for 10 minutes. Data is encrypted on your device before it is uploaded, so the server stores only encrypted data.

Synced data types: bookmarks, history, open tabs, settings, passwords and passkeys. History is off by default and the others are on. On the Sync page you can show the code again, name this device, list and remove devices, sync now, switch syncing on or off, leave the chain, or destroy it.

## 24. Notes, tasks and time

- **Notes** (`aries://notes/`): Markdown notes saved on your device.
- **Tasks** (`aries://tasks/`): lists, tasks, subtasks and a trash.
- **Time** (`aries://time/`): time spent per site and focus rounds.

## 25. Built-in pages

| Address | Shows |
|---|---|
| `aries://settings/` | Settings. Sections open with `#appearance`, `#search`, `#privacy`, `#shortcuts`, `#profiles` and `#about`. |
| `aries://history/`, `aries://bookmarks/`, `aries://library/` | History, bookmarks, and the library. |
| `aries://passwords/` | Password manager. |
| `aries://extensions/` | Extensions. |
| `aries://notes/`, `aries://tasks/`, `aries://time/` | Notes, tasks and time. |
| `aries://assist/` | AI assist page. |
| `aries://downloads/` | Downloads. |
| `aries://pdf/` | PDF viewer. Aries opens PDF files in it. |
| `aries://version/` | Version and build information. |
| `aries://flags/` | Environment switches and their state. |
| `aries://gpu/` | Graphics status. |
| `aries://crashes/` | Crash logs. |
| `aries://net-internals/` | Network state. |
| `aries://onboarding/` | First-run welcome. |

## 26. Security and crash recovery

- **Sandbox:** Landlock limits which files the browser can open, and seccomp blocks dangerous system calls. Set `ARIES_SANDBOX=0` to turn it off.
- **Process isolation:** every site runs in its own sandboxed renderer process. Network requests go through a network helper process, and images and media are decoded in a decode helper process. Details are in [SECURITY.md](SECURITY.md) and [ARCHITECTURE.md](../ARCHITECTURE.md).
- **Certificates:** Aries checks every TLS handshake against a signed revocation list and Certificate Transparency logs.
- **Crash recovery:** when a page's process ends, only that tab shows **"This page crashed. Reload to try again."** Reload (Ctrl+R) starts a new process for the tab. Other tabs and the window keep running.
- **Unresponsive pages:** when a page stops answering for several seconds, a bar shows **"Page unresponsive"** with **Wait** and **Close page**.
- **Logs:** each run writes `~/.cache/aries/logs/session-<time>.log`, and `crash-<time>.log` after a crash. Open `aries://crashes/` to read them. Settings > About > Diagnostic information collects the version, system and recent log with addresses, searches, page titles, accounts and file locations removed. Nothing is sent.

## 27. Where Aries keeps your data

Settings live in `~/.config/aries`, caches and logs in `~/.cache/aries`, and downloads in your Downloads folder. The full list is in [SETTINGS.md](SETTINGS.md).

## 28. Support

Questions and feedback: info@adrient.com

Other guides: [SHORTCUTS.md](SHORTCUTS.md) · [SETTINGS.md](SETTINGS.md) · [CLI.md](CLI.md) · [AI_AGENT.md](AI_AGENT.md) · [MCP_SERVER.md](MCP_SERVER.md) · [AUTOMATION.md](AUTOMATION.md) · [SECURITY.md](SECURITY.md) · [BUILD.md](BUILD.md)

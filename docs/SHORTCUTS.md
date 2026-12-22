# Aries keyboard shortcuts

Purpose: every keyboard shortcut in the Aries desktop browser on Linux, how to change them, and which ones are not connected yet.

## Contents

1. [How shortcuts work](#1-how-shortcuts-work)
2. [Status words](#2-status-words)
3. [Tabs and windows](#3-tabs-and-windows)
4. [Page](#4-page)
5. [Find in page](#5-find-in-page)
6. [Navigation and view](#6-navigation-and-view)
7. [Address bar](#7-address-bar)
8. [Bookmarks, history, downloads and tools](#8-bookmarks-history-downloads-and-tools)
9. [Keys fixed inside fields and panels](#9-keys-fixed-inside-fields-and-panels)
10. [Change a shortcut](#10-change-a-shortcut)
11. [What could not be verified](#11-what-could-not-be-verified)

## 1. How shortcuts work

The table of default shortcuts is `COMMANDS` in `browser/aries/src/page_commands/shell.rs`. One app-wide key interceptor in `browser/aries/src/browser/commands.rs` turns each key press into a text such as `ctrl+shift+t`, looks it up in the table and runs the command. Menus, the command palette, the address bar `@actions` and the settings pages call the same commands, so a shortcut and a menu entry do the same thing.

Keys are shown for Linux (`Ctrl`). A `Meta` (Super) key can be bound but no default uses it. Shortcuts only run while the Aries window is active.

## 2. Status words

| Status | Meaning |
|---|---|
| Working | The command is handled in `run_command` and the code does what the name says. |
| Partly | Handled, but with a limit described in the Notes column. |
| Not connected | The key is bound and the command is recognized, but the target does not exist yet in the browser (the code says so, or the page is not served). |

This status is from reading the code. No shortcut was tried in a running browser.

## 3. Tabs and windows

| Shortcut | Command id | Action | Status | Notes |
|---|---|---|---|---|
| Ctrl+T | `tab.new` | New tab | Working | |
| Ctrl+N | `window.new` | New window | Working | Starts another Aries process with a throw-away profile folder under `~/.cache/aries/windows` (deleted when that process exits), so it does not share your saved profile. |
| Ctrl+Shift+N | `window.private` | New private window | Working | Another process with a throw-away profile under `~/.cache/aries/private`; deleted when that window's process exits. Compiled-script cache is off in it. |
| Ctrl+W | `tab.close` | Close tab | Working | |
| Ctrl+Shift+W | `window.close` | Close window | Working | |
| Ctrl+Shift+T | `tab.reopen` | Reopen closed tab | Working | |
| Ctrl+PageDown | `tab.next` | Next tab | Working | |
| Ctrl+PageUp | `tab.previous` | Previous tab | Working | |
| Ctrl+Tab | `tab.next.alt` | Next tab (alternate) | Working | |
| Ctrl+Shift+Tab | `tab.previous.alt` | Previous tab (alternate) | Working | |
| Ctrl+1 to Ctrl+8 | `tab.select.1` to `tab.select.8` | Go to tab 1 to 8 | Working | |
| Ctrl+9 | `tab.select.last` | Go to last tab | Working | |
| Ctrl+M | `tab.mute` | Mute or unmute tab | Partly | Mutes every `<video>` and `<audio>` element. Sound made by Web Audio is not muted. |
| Ctrl+Shift+A | `tab.search` | Search tabs | Working | |
| F11 | `window.fullscreen` | Full screen on or off | Working | |
| Ctrl+Q | `app.quit` | Quit Aries | Working | |

## 4. Page

| Shortcut | Command id | Action | Status | Notes |
|---|---|---|---|---|
| Ctrl+S | `page.save` | Save page as | Working | Writes one `.mhtml` file to the Downloads folder (document plus up to 60 linked files, 15 MB). If the page scripts cannot collect files, it saves the HTML only. |
| Ctrl+P | `page.print` | Print | Partly | Asks the page to call `window.print()`. No native print dialog or PDF command is connected (`TabCommand::PrintPdf` is not there yet). |
| none | `page.pdf` | Save page as PDF | Partly | Same as Print. No default key. |
| Ctrl+U | `page.source` | View page source | Working | Opens the current document (the DOM as it is now, not the downloaded bytes) as text in a new tab. Cut at 900,000 bytes. |
| F12 | `page.devtools` | Developer tools | Not connected | The code prints "developer tools are not connected to the engine yet". |
| Ctrl+Shift+I | `page.devtools.alt` | Developer tools (alternate) | Not connected | Same. |

## 5. Find in page

| Shortcut | Command id | Action | Status | Notes |
|---|---|---|---|---|
| Ctrl+F | `find.show` | Find in page | Working | Highlights all matches, shows `current/total`. It wraps matches in `<mark>` elements inside the page while the bar is open. |
| Ctrl+G or F3 | `find.next`, `find.next.alt` | Next match | Working | |
| Ctrl+Shift+G or Shift+F3 | `find.previous`, `find.previous.alt` | Previous match | Working | |
| Enter (in the find field) | | Next match | Working | |
| Esc | `nav.stop` | Closes the find bar first | Working | See section 6. |

## 6. Navigation and view

| Shortcut | Command id | Action | Status | Notes |
|---|---|---|---|---|
| Ctrl+R or F5 | `nav.reload`, `nav.reload.alt` | Reload | Working | |
| Ctrl+Shift+R or Ctrl+F5 | `nav.reload.hard`, `nav.reload.hard.alt` | Hard reload | Partly | Same as a normal reload. The engine has no cache-bypass switch yet. |
| Esc | `nav.stop` | Close find bar, then close an open menu or popup, then stop loading | Working | While the address bar has focus, Esc belongs to the address bar. |
| Alt+Left | `nav.back` | Back | Working | |
| Alt+Right | `nav.forward` | Forward | Working | |
| Alt+Home | `nav.home` | Open the home page | Working | Home page is `home_url` in settings. |
| Ctrl+= (also Ctrl+Shift+=) | `zoom.in` | Zoom in | Working | |
| Ctrl+- | `zoom.out` | Zoom out | Working | |
| Ctrl+0 | `zoom.reset` | Actual size | Working | |

## 7. Address bar

| Shortcut | Command id | Action | Status | Notes |
|---|---|---|---|---|
| Ctrl+L, Alt+D or F6 | `url.focus`, `url.focus.alt`, `url.focus.f6` | Focus the address bar | Working | |
| Ctrl+K | `url.search` | Clear the bar and focus it to search | Working | |
| Ctrl+Enter | `url.complete` | Complete a bare word as `https://www.<word>.com` | Working | Only when the address bar has focus. Text that has a dot, space, slash or colon is opened as typed. |

## 8. Bookmarks, history, downloads and tools

| Shortcut | Command id | Action | Status | Notes |
|---|---|---|---|---|
| Ctrl+D | `bookmark.add` | Bookmark this page | Not connected | Opens `aries://bookmarks/` instead. The bookmark store is not registered with the window, and that page name is not served (see `docs/BROWSER_GUIDE.md`). |
| Ctrl+Shift+B | `bookmark.bar` | Show bookmarks bar | Not connected | Same as above. The bookmarks bar code (`browser/bookmark_bar.rs`) is not compiled into the browser. |
| Ctrl+Shift+O | `tool.bookmarks` | Bookmark manager | Not connected | Same as Ctrl+D. |
| Ctrl+H | `browser.history` | History | Not connected | Opens `aries://history/`, which is not served. |
| Ctrl+J | `browser.downloads` | Downloads | Working | Opens the Downloads tab. |
| Ctrl+Shift+Delete | `browser.clear_data` | Clear browsing data | Partly | Opens `aries://settings/#privacy`. Whether the page can clear data in the current build was not checked. |
| Ctrl+, | `browser.settings` | Settings | Working | |
| Ctrl+Shift+P | `command.palette` | Command palette | Working | |
| Ctrl+Shift+E | `tool.ai` | Ask Aries (show or hide the AI panel) | Working | |
| none | `tool.notes` | Notes | Working | No default key. Opens `aries://notes/`. |
| none | `tool.tasks` | Tasks | Working | No default key. Opens `aries://tasks/`. |
| none | `browser.extensions` | Extensions | Not connected | Opens `aries://extensions/`, which is not served. |
| none | `browser.passwords` | Passwords | Working | Opens `aries://passwords/`. |
| none | `browser.version` | About Aries | Not connected | Opens `aries://version/`, which is not served. |

Other command ids that the code accepts but that have no row in the shortcut table (reachable from menus, the palette or page buttons): `tabs.close`, `browser.bookmarks`, `tool.history`, `tool.downloads`, `browser.notes`, `browser.tasks`, `browser.work`, `settings.ai`, `settings.shortcuts`, `launcher.toggle`.

### Commands without a default key

These commands are in the menu, the command palette and the shortcut editor, where you can give them a key.

| Command id | Title | What it does |
|---|---|---|
| `page.reader` | Reader Mode | Opens the article of the page as a clean page in a new tab. |
| `tab.split` | Split View: Open or Close | Opens a new tab on the right of the active one, or closes the split. |
| `tab.split.swap` | Split View: Swap Sides | Swaps the two sides. |
| `tab.split.close` | Split View: Close | Ends the split; both tabs stay open. |
| `browser.library` | Library | Opens `aries://library/`. |
| `browser.time` | Time | Opens `aries://time/` (time spent per site; not recorded in private windows). |
| `session.restore` | Restore Previous Session | Opens the tabs the last run left. |
| `tool.media` | Media Controls | Shows or hides the media dock. |
| `browser.passwords` | Passwords | Opens `aries://passwords/`. |

## 9. Keys fixed inside fields and panels

These are not in the keymap and cannot be changed.

| Where | Keys |
|---|---|
| Address bar | Enter opens the typed text or the highlighted suggestion. Esc closes suggestions, then restores the address. Up and Down move through suggestions. Ctrl+A select all. Ctrl+C copy. Ctrl+X cut. Ctrl+V paste. Ctrl+Shift+V paste and go. Left, Right, Home, End move the cursor (Shift extends the selection). Backspace and Delete erase. |
| Page | Ctrl+C copies the page selection. Ctrl+V pastes into a focused text field. Other Ctrl keys, and all normal keys, go to the page. |
| Command palette | Up and Down move the highlight. Enter runs the highlighted row. Esc closes it. |
| Find bar | Enter goes to the next match. Esc closes the bar. |
| AI panel | Enter sends. Shift+Enter makes a new line. Arrow keys, Home, End, Backspace and Delete edit. |
| Reserved from rebinding | Ctrl+C, Ctrl+V, Ctrl+X, Ctrl+A, Ctrl+Z, Ctrl+Y, Ctrl+Shift+Z, Ctrl+Shift+V. |

Address bar prefixes (typed, not keys): `@bookmarks`, `@history`, `@tabs`, `@actions` (short forms `@b`, `@h`, `@t`, `@a`) limit the suggestions to that source. `@bookmarks` and `@history` return nothing because no store is registered yet.

## 10. Change a shortcut

- Open `aries://settings/#shortcuts` (also reachable as `aries://shortcuts/`, `aries://keyboard/` or `aries://keymap/`). The page calls `keymap_entries`, `keymap_bind`, `keymap_reset` and `keymap_record`, all answered in `shell.rs`.
- Changes are saved in `~/.config/aries/keymap.json` as `{ "command.id": "Ctrl+Shift+X" }`. An empty text means "no key". Delete the file to go back to the defaults.
- Rules: a bindable shortcut needs Ctrl, Alt or Meta, or it must be a function key or Escape, so that a bound key never types text. A shortcut already in use gives a conflict answer unless the page asks to replace it. The reserved keys in section 9 are refused.
- A key that is unbound really stops working, because the key interceptor reads the same table.
- Accepted modifier names: `Ctrl`, `Control`, `CmdOrCtrl`, `Alt`, `Option`, `Shift`, `Meta`, `Super`, `Cmd`, `Win`.

## 11. What could not be verified

- No shortcut was run in a live window. Status comes from reading `commands.rs` and the modules compiled in `browser.rs`.
- Whether the settings page shows the shortcuts section in the current built pages (the page files are built from a source that is not in this repository).
- Behaviour of `window.print()` in the engine.

[Back to README.md](../README.md)

<sub>Support Aries: https://razorpay.me/@adrient · info@adrient.com</sub>

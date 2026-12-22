# Aries keyboard shortcuts

Every keyboard shortcut in Aries on Linux, and how to change them. Shortcuts work while an Aries window is active. Menus, the command palette and the address bar `@actions` scope run the same commands, so a shortcut and a menu entry do the same thing.

## Contents

1. [Tabs and windows](#1-tabs-and-windows)
2. [Page](#2-page)
3. [Find in page](#3-find-in-page)
4. [Navigation and zoom](#4-navigation-and-zoom)
5. [Address bar](#5-address-bar)
6. [Bookmarks, history, downloads and tools](#6-bookmarks-history-downloads-and-tools)
7. [Commands without a default key](#7-commands-without-a-default-key)
8. [Keys inside fields and panels](#8-keys-inside-fields-and-panels)
9. [Change a shortcut](#9-change-a-shortcut)

## 1. Tabs and windows

| Shortcut | Action |
|---|---|
| Ctrl+T | New tab |
| Ctrl+W | Close tab |
| Ctrl+Shift+T | Reopen closed tab |
| Ctrl+N | New window |
| Ctrl+Shift+N | New private window |
| Ctrl+Shift+W | Close window |
| Ctrl+PageDown or Ctrl+Tab | Next tab |
| Ctrl+PageUp or Ctrl+Shift+Tab | Previous tab |
| Ctrl+1 to Ctrl+8 | Go to tab 1 to 8 |
| Ctrl+9 | Go to the last tab |
| Ctrl+M | Mute or unmute the tab (every video and audio element) |
| Ctrl+Shift+A | Search tabs |
| F11 | Full screen on or off |
| Ctrl+Q | Quit Aries |

## 2. Page

| Shortcut | Action |
|---|---|
| Ctrl+S | Save page as (one `.mhtml` file in Downloads) |
| Ctrl+P | Print, or save as PDF |
| Ctrl+U | View page source |
| F12 or Ctrl+Shift+I | Developer tools |

## 3. Find in page

| Shortcut | Action |
|---|---|
| Ctrl+F | Find in page |
| Ctrl+G or F3 | Next match |
| Ctrl+Shift+G or Shift+F3 | Previous match |
| Enter (in the find field) | Next match |
| Esc | Close the find bar |

## 4. Navigation and zoom

| Shortcut | Action |
|---|---|
| Ctrl+R or F5 | Reload |
| Ctrl+Shift+R or Ctrl+F5 | Hard reload |
| Esc | Leave page full screen, then close the find bar, then close an open menu or popup, then stop loading |
| Alt+Left | Back |
| Alt+Right | Forward |
| Alt+Home | Open the home page |
| Ctrl+= (also Ctrl+Shift+=) | Zoom in |
| Ctrl+- | Zoom out |
| Ctrl+0 | Actual size |

While the address bar has focus, Esc belongs to the address bar.

## 5. Address bar

| Shortcut | Action |
|---|---|
| Ctrl+L, Alt+D or F6 | Focus the address bar |
| Ctrl+K | Clear the address bar and focus it to search |
| Ctrl+Enter | Complete a bare word as `https://www.<word>.com` (address bar only) |

Text that contains a dot, space, slash or colon is opened as typed.

## 6. Bookmarks, history, downloads and tools

| Shortcut | Action |
|---|---|
| Ctrl+D | Bookmark or un-bookmark this page |
| Ctrl+Shift+B | Open bookmarks |
| Ctrl+Shift+O | Open the bookmark manager |
| Ctrl+H | Open history |
| Ctrl+J | Open downloads |
| Ctrl+Shift+Delete | Clear browsing data (opens Settings > Privacy) |
| Ctrl+, | Open Settings |
| Ctrl+Shift+P | Command palette |
| Ctrl+Shift+E | Show or hide the AI panel (Ask Aries) |

## 7. Commands without a default key

These commands are in the menu, the command palette and the shortcut editor. You can give each one a key.

| Command | What it does |
|---|---|
| Reader Mode | Opens the article of the page as a clean page in a new tab. |
| Save Page as PDF | Opens the print dialog with "Save as PDF" as the destination. |
| Split View: Open or Close | Opens a new tab on the right of the active one, or closes the split. |
| Split View: Swap Sides | Swaps the two sides. |
| Split View: Close | Ends the split. Both tabs stay open. |
| Notes | Opens `aries://notes/`. |
| Tasks | Opens `aries://tasks/`. |
| Extensions | Opens `aries://extensions/`. |
| Passwords | Opens `aries://passwords/`. |
| Library | Opens `aries://library/`. |
| Time | Opens `aries://time/`. |
| Restore Previous Session | Opens the tabs the last run left. |
| Media Controls | Shows or hides the media dock. |
| About Aries | Opens `aries://version/`. |

## 8. Keys inside fields and panels

These keys belong to the field or panel that has focus. They are not in the shortcut table and cannot be changed.

| Where | Keys |
|---|---|
| Address bar | Enter opens the typed text or the highlighted suggestion. Esc closes suggestions, then restores the address. Up and Down move through suggestions. Ctrl+A selects all. Ctrl+C copies. Ctrl+X cuts. Ctrl+V pastes. Ctrl+Shift+V pastes and opens. Left, Right, Home and End move the cursor (Shift extends the selection). Backspace and Delete erase. |
| Page | Ctrl+C copies the selection. Ctrl+V pastes into a focused text field. Other keys go to the page. |
| Command palette | Up and Down move the highlight. Enter runs the highlighted row. Esc closes it. |
| Find bar | Enter goes to the next match. Esc closes the bar. |
| AI panel | Enter sends. Shift+Enter starts a new line. Arrow keys, Home, End, Backspace and Delete edit. |
| Page full screen | Esc leaves full screen. |

Reserved keys that cannot be rebound: Ctrl+C, Ctrl+V, Ctrl+X, Ctrl+A, Ctrl+Z, Ctrl+Y, Ctrl+Shift+Z and Ctrl+Shift+V.

## 9. Change a shortcut

1. Open Settings > Shortcuts (`aries://settings/#shortcuts`, also reachable as `aries://shortcuts/`, `aries://keyboard/` or `aries://keymap/`).
2. Pick a command, press the new keys, and confirm.
3. Reset one command or all of them to go back to the defaults.

Rules:

- A shortcut needs Ctrl, Alt or Meta, or it must be a function key or Esc, so that a bound key never types text.
- A shortcut already in use shows a conflict. You can choose to replace it.
- An empty shortcut means "no key". The command still works from the menu and the palette.
- Accepted modifier names: `Ctrl`, `Control`, `CmdOrCtrl`, `Alt`, `Option`, `Shift`, `Meta`, `Super`, `Cmd`, `Win`.

Your choices are saved in `~/.config/aries/keymap.json` as `{ "command.id": "Ctrl+Shift+X" }`. Delete the file to return to the defaults.

More: [BROWSER_GUIDE.md](BROWSER_GUIDE.md) · [SETTINGS.md](SETTINGS.md) · Support: info@adrient.com

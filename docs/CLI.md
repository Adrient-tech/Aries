# Aries command line reference

Purpose: every command, subcommand, flag, default and environment variable of the `aries` (browser window) and `aries-engine` (headless tool) programs, taken from the argument parsers in the source code.

## Contents

1. [How this was checked](#1-how-this-was-checked)
2. [The two programs](#2-the-two-programs)
3. [`aries` (the browser window)](#3-aries-the-browser-window)
4. [`aries-engine` overview and shortcuts](#4-aries-engine-overview-and-shortcuts)
5. [`aries-engine fetch`](#5-aries-engine-fetch)
6. [`aries-engine serve`](#6-aries-engine-serve)
7. [`aries-engine import`](#7-aries-engine-import)
8. [Shared options (fetch, serve and mcp)](#8-shared-options-fetch-serve-and-mcp)
9. [Environment variables](#9-environment-variables)
10. [Exit codes and error output](#10-exit-codes-and-error-output)
11. [Examples](#11-examples)
12. [Things not verified](#12-things-not-verified)

## 1. How this was checked

Everything below comes from reading the parser code:

- `engine/aries-engine/src/cli.rs` (flags, defaults, value names, conflicts)
- `engine/aries-engine/src/config.rs` and `src/app.rs` (what each flag does after parsing)
- `browser/aries/src/main.rs` (the browser window's own small parser)

Status words used in the automation docs:

| Word | Meaning |
|---|---|
| **Working** | The code path is complete, is reached from the program's entry point, and has tests in the repository. Not re-run for this document. |
| **Written, not connected** | The code exists but nothing in the shipped program calls it. |
| **Planned** | Named in `ARCHITECTURE.md` or `PLAN.md`, no code. |

`docs/AUDIT.md` covers web API fidelity inside pages (canvas, WebGL, audio and similar). It has no entry for the command line, so it does not change any status here.

## 2. The two programs

| Program | Built with | What it is | Status |
|---|---|---|---|
| `aries` | `cargo build --release -p aries` | The desktop browser window. Opens one window, optionally on a URL. | Working |
| `aries-engine` | `cargo build --release -p aries-engine` | Headless engine tool with four subcommands: `fetch`, `serve`, `import`, `mcp`. No window. | Working |

Note: the clap parser inside `aries-engine` calls itself `aries` (`name = "aries"` in `cli.rs`), so `--help` and error messages print `aries`, not `aries-engine`. The binary file is still `target/release/aries-engine`.

## 3. `aries` (the browser window)

```
aries [--profile-dir DIRECTORY] [--max-fps HZ] [--mcp-server [--mcp-port PORT]] [URL]
```

The parser is hand written in `browser/aries/src/main.rs`.

| Argument | Value | Default | Meaning |
|---|---|---|---|
| `-h`, `--help` | none | | Print the usage text and exit. |
| `--profile-dir` | directory | none (default profile location) | Use this folder for the browser profile. The value must be a separate argument: `--profile-dir /path`, not `--profile-dir=/path`. |
| `--max-fps` | integer >= 0 | follows the window's display clock | Maximum realtime frame rate. `0` means unlimited. A non-integer stops with `--max-fps must be a nonnegative integer`. |
| `--mcp-server` | none | off (also the setting `mcp_server`) | Let any MCP client drive the tabs of this window over local HTTP: 127.0.0.1 only, bearer token printed on standard error and stored in `<config dir>/mcp/token`. See [MCP_SERVER.md](MCP_SERVER.md). |
| `--mcp-port` | 0-65535 | the setting `mcp_port`, else a free port | Port for the MCP server of the window. |
| `URL` | any text | start page or home page (from Settings) | The first argument that is not one of the options above becomes the page to open. A second such argument stops with `unexpected argument <arg>`. |
| `--aries-helper=KIND` | `image-decode`, `network`, `renderer`, `v8-snapshot` | | Internal. The browser starts itself with this to run a restricted helper process. Do not use by hand. Any other `KIND` fails with `unknown helper`. |

Things to know:

- There is no `--version`. Because any unknown first argument is taken as the URL, `aries --version` tries to open a page called `--version`.
- Startup page: if no URL is given, the setting "startup" decides: home page, or new tab.
- Where files go: settings in the user's config folder under `aries/` (on Linux `~/.config/aries`), caches under `aries/` in the user's cache folder (on Linux `~/.cache/aries`). These come from `settings::config_dir()` and `settings::cache_dir()`.
- The browser window does **not** open an automation port (CDP, WebDriver). It can offer an MCP port when started with `--mcp-server`. See [AUTOMATION.md](AUTOMATION.md) and [MCP_SERVER.md](MCP_SERVER.md).

Environment variables read by the window are listed in [section 9](#9-environment-variables).

## 4. `aries-engine` overview and shortcuts

```
aries-engine [OPTIONS] <COMMAND>
aries-engine fetch [OPTIONS] <URL>
aries-engine serve [OPTIONS]
aries-engine import [OPTIONS] --profile-dir <PATH> ...
aries-engine mcp [OPTIONS]
```

Description printed by `--help`: "A structured-first headless browser engine for AI agents".

| Global option | Meaning |
|---|---|
| `-h`, `--help` | Help. The built-in `help` subcommand is disabled (`aries-engine help` is not a command). |
| `-V`, `--version` | Prints the program name and version (crate version of `aries-engine`, `1.1.30` in the source). |

A subcommand is required, with two shortcuts applied before parsing (`normalize_args_for_compat` in `cli.rs`):

| You type | It is treated as |
|---|---|
| `aries-engine` (no arguments) | `aries-engine serve` |
| `aries-engine https://example.com ...` or `http://...` as the first argument | `aries-engine fetch https://example.com ...` |
| `-d` or `--dump` followed by anything that is not a dump format name | `--dump html` (the word `html` is inserted) |

The URL shortcut only works when the URL is the very first argument. `aries-engine --dump markdown https://example.com` fails because the first argument is `--dump`; write `aries-engine fetch --dump markdown https://example.com`.

## 5. `aries-engine fetch`

Loads one URL, runs its scripts, waits until the page is ready, then writes the result to standard output and exits. Status: **Working**.

```
aries-engine fetch [OPTIONS] <URL>
```

`<URL>` is required. Options specific to `fetch`:

### Output

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-d`, `--dump` | `json`, `html`, `markdown` (alias `md`), `screenshot` (alias `png`), `screenshot_full` (alias `png_full`), `pdf`, `semantic_tree` (alias `semtree`), `semantic_tree_text` (alias `semtree_text`) | not set | Choose the output format. With no `--dump`, an HTML page is written as serialized HTML and a non-HTML response (PDF, video, image and so on) is written byte for byte. `screenshot` is a PNG of the viewport, `screenshot_full` a PNG of the whole document, `pdf` a paginated PDF with CSS backgrounds. These three need real layout: add `--lazy` (or `--realtime`). Bare `-d` means `html`. Dump output is quiet by default. |
| `--with-base` | flag | off | In HTML output, insert (or rewrite) a `<base>` element with the document URL so relative links still resolve when the saved file is opened elsewhere. |
| `--with-frames` | flag | off | In HTML output, embed iframe documents inside the output as `srcdoc` attributes. |
| `--strip-mode` | comma list of `js`, `ui`, `css`, `full` | none | Remove parts of the page from HTML or Markdown output. `js` drops script nodes and `on*` attributes. `css` drops style nodes and `style` attributes. `ui` drops user-interface nodes (the exact set was not verified). `full` is all three. |
| `--trace-network` | flag | off | Add a structured network trace to the output. Requires `--dump json`. |
| `--trace-matched-response-body` | flag | off | Include the body of the response matched by a `--wait-response-*` option in the trace. Requires `--trace-network`. |

`--with-base`, `--with-frames` and `--strip-mode` have no help text in the parser. The descriptions above come from `fetch_dump/dom.rs` and `runtime/html_serialization.rs`.

JSON output (`--dump json`) is one pretty-printed object with the keys `final_url`, `status`, `title`, `headers` (list of `{name, value}`), `redirect_chain`, `html`, and `network` (only with `--trace-network`). For a non-HTML response, `html` is `null` and `body_base64` holds the body.

### Failing on HTTP errors

| Option | Meaning |
|---|---|
| `--fail` | If the final main-document HTTP status is 400 or more, write nothing to stdout, report the status on stderr, exit with code 22. Conflicts with `--fail-with-body`. |
| `--fail-with-body` | Same exit code 22, but the selected output is still written. Conflicts with `--fail`. |

### Running JavaScript

| Option | Value | Meaning |
|---|---|---|
| `--eval` | expression | Run one expression after the page is ready. Promises are awaited. A string result is written as text; other results as JSON. With `--dump`, the value is discarded and the resulting page is dumped instead. Conflicts with `--eval-file`. |
| `--eval-file` | path, or `-` for stdin | Same, with the script read from a UTF-8 file. Conflicts with `--eval`. |
| `--disable-js` | flag | Do not run the page's own scripts. Stylesheets still load. `--eval` still works. Conflicts with `--document-start-script` and `--document-start-script-file`. |
| `--disable-css` | flag | Ignore the page's own CSS. External stylesheets and `@import` files are not fetched. Style nodes and attributes stay in the DOM. |

Rules: `--with-base`, `--with-frames`, `--strip-mode` together with `--eval` or `--eval-file` need `--dump` (otherwise: "page output options with --eval or --eval-file require --dump"). `--eval-file -` cannot be combined with `--wait-script-file -` or `--cookie -` (only one thing can read stdin). A non-HTML response rejects `--eval`.

### Waiting for the page

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--wait`, `--wait-until` | `domcontentloaded` (alias `dcl`), `load`, `networkidle`, `domstable`, `idle`, `done` | `done` | Which lifecycle stage to wait for. `idle` waits for the page's first async work and callbacks; active intervals, Workers, WebSockets and receiving message ports keep it pending. `done` is the default completion strategy. `idle` fails with a timeout error when the deadline expires; `networkidle` and `domstable` return the current page instead. |
| `--redirect-wait-ms` | milliseconds | `1000` | Minimum time from fetch start to allow a 3xx-5xx page to start a script-driven replacement navigation. Applies to the `domcontentloaded`, `load` and `done` waits. `0` disables extra waiting. |
| `--wait-selector` | CSS selector | none | Also wait until the selector matches. |
| `--wait-script` | expression | none | Also wait until the expression is truthy. A function result is called each polling turn as the predicate. |
| `--wait-script-file` | path, or `-` | none | Same, read from a file. |
| `--delay-ms` | milliseconds | `0` | Extra fixed delay after readiness. |
| `--wait-response-url` | substring | none | Wait for a response whose original or final URL contains this text. Conflicts with `--wait-response-url-regex`. |
| `--wait-response-url-regex` | regex | none | Same with a regular expression. |
| `--wait-response-body` | substring | none | Wait for a response body containing this text. Conflicts with `--wait-response-body-regex`. |
| `--wait-response-body-regex` | regex | none | Same with a regular expression. |
| `--wait-response-json` | `PATH=VALUE` | none | Wait for a JSON response whose field (dotted path, for example `data.status`) equals the value. Conflicts with `--wait-response-json-regex`. |
| `--wait-response-json-regex` | `PATH=REGEX` | none | Wait for a JSON scalar field whose text matches the regex. |
| `-t`, `--timeout-ms` (aliases `--timeout`, `--wait-ms`) | milliseconds | `25000` | One absolute deadline shared by the redirect wait, the lifecycle stage, response match, selector and script waits. |

### Request and window

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-H`, `--header` | `Name: Value` | none, repeatable | Add a request header. It applies to the first document request only. |
| `--cookie-jar` | file, or `-` for stdout | none | When done, write the final unpartitioned cookies in the cookie-jar text format. |
| `--viewport`, `--window-size` | `WIDTHxHEIGHT` or `WIDTH,HEIGHT` | `1920x1080` | Window size in CSS pixels. Sets `innerWidth`, `innerHeight` and media queries. With `--lazy` or `--realtime` it is also the layout viewport: screenshots capture it and PDF scales its width to the paper. |
| `--force-device-scale-factor` | number > 0 | `1` | Sets `devicePixelRatio`. Screenshots render at this many device pixels per CSS pixel. |

## 6. `aries-engine serve`

Starts the automation server (CDP, WebDriver Classic, WebDriver BiDi, WebMCP through CDP) and runs until stopped. Status: **Working**. How to talk to it is in [AUTOMATION.md](AUTOMATION.md).

```
aries-engine serve [OPTIONS]
```

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--host` | address | `127.0.0.1` | Address to listen on. |
| `-p`, `--port` | 0-65535 | `9222` | TCP port. |
| `-t`, `--timeout` | integer | `10` | Stored as the server timeout in seconds. In the code read, nothing outside the option parser uses this value, so its effect is not confirmed. |
| `--remote-allow-origins` | comma list (repeatable) | none | Origins allowed to call the server from a browser page. Requests with no `Origin` header and requests from the server's own address are always allowed. `*` allows every origin. |
| `--enable-automation` | flag | off | Let CDP clients read the process command line. Also makes `navigator.webdriver` report automation (see `docs/AUDIT.md`). |
| `--debugger` | flag | off | Let `debugger` statements and breakpoints pause execution. Off by default. |
| `--remote-debugging-pipe` | flag, Unix only | off | Serve one CDP session over inherited pipes instead of TCP: the client writes NUL-terminated JSON messages to file descriptor 3 and reads replies from descriptor 4. Stops at end of input on descriptor 3 or on `Browser.close`. Conflicts with `--host` and `--port`. The parent must pass two pipes or sockets as descriptors 3 and 4, otherwise the program stops with "--remote-debugging-pipe needs the parent to pass pipes as file descriptors 3 and 4". |
| `--cookie-jar` | file, or `-` | none | On graceful shutdown, write the final cookies. A signal-driven stop does not export. |
| `--screencast-interval-ms` (alias `--screencast-interval`) | integer >= 1 | `1000` | Frame interval for screencasts. Requires `--lazy` or `--realtime`. |

`serve` also takes every option in [section 8](#8-shared-options-fetch-serve-and-mcp). `--obey-robots` is accepted but is enforced for `fetch` only; `serve` prints a warning saying so.

## 7. `aries-engine import`

Copies session state from another browser profile or a cookie file into an Aries profile folder. The parser labels it "[Beta feature]". Status: **Working**, beta.

```
aries-engine import --profile-dir <PATH> [--includes KINDS] [SOURCE...]
```

At least one source is required: `--chrome-profile-dir`, `--firefox-profile-dir` or `--cookie-jar`. More than one can be given.

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-P`, `--profile-dir` | path | required | Destination Aries profile folder. |
| `--includes` | comma list of `cookies`, `storage` (alias `localstorage`), `indexeddb`, `all` | `all` | What to import. `all` means `cookies` plus `storage`. It does **not** include `indexeddb`; name `indexeddb` yourself. Unknown words fail with `unknown import kind`. |
| `--chrome-profile-dir` | path | none | Profile folder of another browser whose cookie format this option reads (for example its `Default` profile folder). The option name is fixed in the code. |
| `--chrome-crypto-key` | `system` or `base64:<raw-key>` | none | How to decrypt cookies from that profile. Requires `--chrome-profile-dir`. |
| `--firefox-profile-dir` | path | none | Profile folder of another browser whose profile format this option reads. The option name is fixed in the code. |
| `--cookie-jar` | path (repeatable) | none | A cookie-jar text file (the format `curl` writes). |

On success it prints `Imported session state: <summary>` to standard output.

### `aries-engine mcp`

Starts the Aries MCP server so any MCP client can drive the browser: over standard input and output, or with `--http PORT` over local HTTP. Status: working (58 tests in `agent/aries-mcp`). Options: `--http`, `--attach`, `--yes`, `--policy`, `--allow-evaluate`, `--confirm-all`, `--allow-site`, `--rate-limit`, `--allow-origin`, plus every shared option of section 8 (real layout `--lazy` is on unless you pass `--mock` or `--realtime`; logs stay off unless `-L` is given). Full guide: [MCP_SERVER.md](MCP_SERVER.md).

## 8. Shared options (fetch, serve and mcp)

These come from `CommonArgs` in `cli.rs` and are accepted by both `fetch` and `serve`.

### Page rendering and layout

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--mock` | flag | on (this is the default mode) | Deterministic compatibility geometry, no real layout. Cannot be combined with `--lazy` or `--realtime`. |
| `-l`, `--lazy` (alias `--layout`) | boolean flag | off | Real layout on demand. Needed for geometry, screenshots, PDF. Native scrollbars stay hidden unless `--scrollbars`. With `fetch --eval`, layout is refreshed once before the script runs. Env: `ARIES_LAYOUT`. |
| `--realtime` | boolean flag | off | Experimental. Keeps geometry current and runs rendering callbacks without needing screenshots. Takes precedence over `--lazy`. Env: `ARIES_REALTIME`. |
| `--scrollbars` | boolean flag | off | Show native scrollbars. Requires `--lazy` or `--realtime`. Env: `ARIES_SCROLLBARS`. |
| `-r`, `--resource` | boolean flag | off | Fetch every optional resource family: images, fonts, audio, video, media, text tracks. Env: `ARIES_RESOURCE`. |
| `--image`, `--font`, `--audio`, `--video`, `--media`, `--text-track` | flags | off | Fetch one optional resource family. Without them (and without `--resource`) these are not loaded. |
| `--disable-subframes` | flag | off | Do not load iframes. |
| `--document-start-script` | script text (repeatable) | none | Run this script in every document before page scripts. |
| `--document-start-script-file` | path (repeatable) | none | Same, read from a file. |
| `-A`, `--user-agent` | text | built-in Aries user agent | Replace the user agent string. Conflicts with `--user-agent-suffix`. |
| `--user-agent-suffix` | text | none | Append text to the user agent. |
| `--accept-lang` | comma list such as `zh-CN,en-US` | host display language, else `en-US,en` | Ordered language preferences for `navigator.languages` and the `Accept-Language` header. Env: `ARIES_ACCEPT_LANGUAGE`. |

### Storage and cookies

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-P`, `--profile-dir` | path | none (temporary) | Keep browser storage in this folder. Without it IndexedDB and OPFS use temporary files. If `--http-cache-dir` is not given, the HTTP cache goes inside this folder. |
| `--cookie`, `--cookie-file` | `name=value` data or a file, `-` for stdin (repeatable) | none | Send cookie data or load a cookie-jar file. In `serve`, literal data applies to the first HTTP(S) top-level navigation host. Use `--cookie-jar` to choose an output. |
| `--http-cache-dir` | path | none | Folder for the HTTP cache. |

### Network and security

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--disable-web-security` | flag | off | Turn off same-origin checks, CORS and ORB for this instance. CSP, CORP, TLS verification and credential policy stay on. |
| `--insecure-disable-tls-host-verification` | flag | off | Skip TLS host name verification. |
| `--ca-cert` | PEM file | system | CA bundle used to verify HTTPS servers. |
| `--client-cert` | `CERT[:PASSWORD]` | none | Client certificate (PEM, DER or PKCS#12). `.p12` and `.pfx` are read as PKCS#12. A colon in the path is written `\:`. |
| `--client-key` | PEM file | none | Private key when it is separate from the certificate. Requires `--client-cert`. |
| `--obey-robots` | flag | off | `fetch` only: refuse a URL that the origin's `/robots.txt` disallows. An unreachable robots file (5xx, network error) disallows the whole origin. Sub-resources and `serve` navigations are not checked. |
| `--http-proxy` | URL | none | Send HTTP(S) and WebSocket traffic through an HTTP, HTTPS, SOCKS5 or SOCKS4 proxy. SOCKS always resolves names at the proxy. |
| `--http-no-proxy` | comma list | none | Hosts, domains, IPs or CIDRs that skip the proxy. No port suffixes. A lone `*` skips the proxy for every host. |
| `--proxy-bearer-token` | text | none | Bearer token sent to the proxy. |
| `--http-host-resolve` | `HOST:PORT:ADDR` (repeatable) | none | Pin a host to an IP address. |
| `--block-private-networks` | boolean flag | off | Refuse direct connections to private addresses. Env: `ARIES_BLOCK_PRIVATE_NETWORKS`. |
| `--block-cidrs` | comma list of CIDRs | none | Refuse direct connections to these ranges. An empty entry is an error. |
| `--block-host-file-access` | flag | off | Block `file:` URLs and automation-selected host paths. Also on when `ARIES_BLOCK_HOST_FILE_ACCESS` is truthy. |
| `--http-max-concurrent` | integer > 0 | engine default | Total active transfers. |
| `--http-max-host-open` | integer > 0 | engine default | Active transfers per origin (scheduler limit). |
| `--http-max-host-connections` | 0-255 | 6 | Shared HTTP and WebSocket connections per host group. |
| `--http-max-total-connections` | 0-65535 | engine default | Total connections across hosts. |
| `--http2-max-concurrent-streams` | 0-65535 | engine default | Concurrent HTTP/2 streams. |
| `--http-connect-timeout`, alias `--http-connect-timeout-ms` | milliseconds | page loads: transport default; sub-resources: 10 s | Connect timeout for every request. |
| `--http-timeout`, alias `--http-timeout-ms` | milliseconds | `0` (no limit) | Maximum time for one transfer. |
| `--http-max-response-size` | bytes | engine default | Largest response body kept. |

### Signed requests

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--web-bot-auth-key-file` | path | none | Unencrypted PKCS#8 Ed25519 private key used to sign requests. Requires `--web-bot-auth-domain`. |
| `--web-bot-auth-domain` | domain | none | Operator domain that publishes `/.well-known/http-message-signatures-directory`. Requires the key file. |
| `--web-bot-auth-keyid` | thumbprint | derived from key | Asserts the RFC 7638 thumbprint of the key. Requires the key file. |
| `--web-bot-auth-profile` | `cloudflare`, `ietf-01` | `cloudflare` | Wire format of the `Signature-Agent` header (the value names are fixed in the code). Requires the key file. |

### Logging

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-L`, `--log-level` | `debug`, `info`, `warn`, `error`, `fatal` | `fetch`: logging off; `serve`: `info` | Log level on stderr. `fatal` behaves like `error`. |
| `--log-filter-scopes` | optional text | none | Limit which log scopes are printed. Given without a value it means an empty filter. The exact scope names are not documented in the parser. |

## 9. Environment variables

| Variable | Read by | Meaning |
|---|---|---|
| `ARIES_LAYOUT` | `aries-engine` | Same as `--lazy`. Accepts true/false style values. |
| `ARIES_REALTIME` | `aries-engine` | Same as `--realtime`. |
| `ARIES_SCROLLBARS` | `aries-engine` | Same as `--scrollbars`. |
| `ARIES_RESOURCE` | `aries-engine` | Same as `--resource`. |
| `ARIES_BLOCK_PRIVATE_NETWORKS` | `aries-engine` | Same as `--block-private-networks`. |
| `ARIES_BLOCK_HOST_FILE_ACCESS` | `aries-engine` | Same as `--block-host-file-access`. An invalid value stops the program. |
| `ARIES_ACCEPT_LANGUAGE` | `aries-engine` | Same as `--accept-lang`. |
| `ARIES_AI_KEY_<NAME>` | `aries` | API key for the AI agent. See [AI_AGENT.md](AI_AGENT.md). |
| `ARIES_SANDBOX` | `aries` | `0` turns the process sandbox off. |
| `ARIES_TRACE` | `aries` | `info` or `debug` prints the engine's timing events to stderr. |
| `ARIES_RESOURCES` | `aries` | Folder that holds the `resources` directory (wallpapers, internal pages). |
| `ARIES_ASYNC_SCROLL` | `aries` | `0` turns asynchronous scrolling off. On by default. |
| `ARIES_DEV_EVAL` | `aries` | Development aid. A script that runs about 4 seconds after each page load. Its result goes to the session log. |

## 10. Exit codes and error output

| Code | When |
|---|---|
| `0` | Success. |
| `22` | `fetch --fail` or `--fail-with-body` and the final main document status was 400 or more. |
| `1` | Any other error. |

A failed fetch prints two lines to stderr:

```
Error: failed to fetch `https://example.com/`
Reason: <one-line reason>
```

Other errors print `Error: <message chain>`. Argument errors come from the parser and use its standard format.

## 11. Examples

Build (from the README; needs a lot of memory, close other programs first):

```bash
cargo build --release -p aries
cargo build --release -p aries-engine
```

Open the browser on a page:

```bash
./target/release/aries https://adrient.com
./target/release/aries --profile-dir "$HOME/aries-test" --max-fps 60
```

Read a page as Markdown:

```bash
./target/release/aries-engine fetch --dump markdown https://adrient.com
```

Same thing with the URL shortcut and the default stage:

```bash
./target/release/aries-engine https://adrient.com
```

Wait for content that loads late, then save JSON with the network trace:

```bash
./target/release/aries-engine fetch --dump json --trace-network \
  --wait-selector "main article" --timeout-ms 40000 https://example.com/news > page.json
```

Screenshot and PDF (layout is required):

```bash
./target/release/aries-engine fetch --layout --dump screenshot https://example.com > viewport.png
./target/release/aries-engine fetch --layout --dump screenshot_full https://example.com > full.png
./target/release/aries-engine fetch --layout --dump pdf https://example.com > page.pdf
```

Run a script and print its result:

```bash
./target/release/aries-engine fetch --eval 'document.title' https://example.com
echo 'document.querySelectorAll("a").length' | ./target/release/aries-engine fetch --eval-file - https://example.com
```

Fail like curl on a bad status:

```bash
./target/release/aries-engine fetch --fail --dump html https://example.com/missing; echo "exit=$?"
```

Start the automation server on another port, with real layout, and block private networks:

```bash
./target/release/aries-engine serve --port 9333 --layout --block-private-networks
```

Import cookies and local storage from a cookie file into a profile:

```bash
./target/release/aries-engine import --profile-dir "$HOME/aries-profile" --includes cookies,storage --cookie-jar cookies.txt
```

## 12. Things not verified

- No command here was run. Flag behaviour is read from the parser and from `app.rs` and `config.rs`.
- `serve --timeout`: parsed and stored, but no use found in the server crate.
- `--log-filter-scopes`: valid scope names were not found.
- `--strip-mode ui`: the exact set of removed nodes is defined in `runtime/content_filter.rs` and was not read.
- Default values shown as "engine default" for the connection-limit options are not set in the parser; the numbers live in the fetch crate and were not read (only `--http-max-host-connections` documents 6).
- The `ace-protocol` Cargo feature of `aries-engine` exists; what it enables was not checked.

[Back to README](../README.md)

<sub>Donate: https://razorpay.me/@adrient | Contact: info@adrient.com</sub>

# Aries command line reference

Every command, subcommand, flag, default and environment variable of the two programs: `aries` (the browser window) and `aries-engine` (the headless tool).

## Contents

1. [The two programs](#1-the-two-programs)
2. [aries](#2-aries)
3. [aries-engine overview](#3-aries-engine-overview)
4. [aries-engine fetch](#4-aries-engine-fetch)
5. [aries-engine serve](#5-aries-engine-serve)
6. [aries-engine import](#6-aries-engine-import)
7. [aries-engine mcp](#7-aries-engine-mcp)
8. [Shared options](#8-shared-options)
9. [Environment variables](#9-environment-variables)
10. [Exit codes and error output](#10-exit-codes-and-error-output)
11. [Examples](#11-examples)

## 1. The two programs

| Program | Built with | What it is |
|---|---|---|
| `aries` | `cargo build --release -p aries` | The desktop browser. Opens one window, optionally on a URL. |
| `aries-engine` | `cargo build --release -p aries-engine` | The headless engine tool with four subcommands: `fetch`, `serve`, `import`, `mcp`. No window. |

The help text of `aries-engine` prints the program name as `aries`. The binary file is `target/release/aries-engine`.

## 2. aries

```text
aries [--profile-dir DIRECTORY] [--max-fps HZ] [--mcp-server [--mcp-port PORT]] [URL]
```

| Argument | Value | Default | Meaning |
|---|---|---|---|
| `-h`, `--help` | none | | Print the usage text and exit. |
| `--profile-dir` | directory | the default profile folder | Use this folder for the browser profile. Write the value as a separate argument: `--profile-dir /path`. |
| `--max-fps` | integer 0 or more | follows the window's display clock | Maximum realtime frame rate. `0` means unlimited. |
| `--mcp-server` | none | off (also the setting `mcp_server`) | Let an MCP client drive the tabs of this window over local HTTP, on 127.0.0.1 only. A bearer token is printed on standard error and stored in `<config dir>/mcp/token`. See [MCP_SERVER.md](MCP_SERVER.md). |
| `--mcp-port` | 0 to 65535 | the setting `mcp_port`, else a free port | Port of the window's MCP server. |
| `URL` | any text | the start page or home page from Settings | The first argument that is not an option is the page to open. A second one stops with `unexpected argument <arg>`. |

Notes:

- Any unknown first argument is read as the URL. `aries --version` therefore tries to open a page named `--version`.
- Without a URL, the setting "startup" decides: home page or new tab.
- Settings live in the user's config folder under `aries/` (on Linux `~/.config/aries`). Caches live under `aries/` in the user's cache folder (on Linux `~/.cache/aries`).
- The browser window does not open a CDP or WebDriver port. For automation, use `aries-engine serve` ([AUTOMATION.md](AUTOMATION.md)) or `aries --mcp-server`.
- The browser starts itself with `--aries-helper=KIND` (`image-decode`, `network`, `renderer`, `v8-snapshot`) to run its restricted helper processes. This is internal; do not use it by hand.

Environment variables read by the window are in [section 9](#9-environment-variables).

## 3. aries-engine overview

```text
aries-engine [OPTIONS] <COMMAND>
aries-engine fetch [OPTIONS] <URL>
aries-engine serve [OPTIONS]
aries-engine import [OPTIONS] --profile-dir <PATH> ...
aries-engine mcp [OPTIONS]
```

`aries-engine` is "a structured-first headless browser engine for AI agents".

| Global option | Meaning |
|---|---|
| `-h`, `--help` | Help. The `help` subcommand is disabled. |
| `-V`, `--version` | Print the program name and version. |

Shortcuts applied before parsing:

| You type | It is treated as |
|---|---|
| `aries-engine` with no arguments | `aries-engine serve` |
| `aries-engine https://example.com ...` or `http://...` as the first argument | `aries-engine fetch https://example.com ...` |
| `-d` or `--dump` followed by anything that is not a dump format name | `--dump html` |

The URL shortcut works only when the URL is the first argument. Write `aries-engine fetch --dump markdown https://example.com`.

## 4. aries-engine fetch

Loads one URL, runs its scripts, waits until the page is ready, writes the result to standard output and exits.

```text
aries-engine fetch [OPTIONS] <URL>
```

### Output

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-d`, `--dump` | `json`, `html`, `markdown` (alias `md`), `screenshot` (alias `png`), `screenshot_full` (alias `png_full`), `pdf`, `semantic_tree` (alias `semtree`), `semantic_tree_text` (alias `semtree_text`) | not set | Output format. With no `--dump`, an HTML page is written as serialized HTML and any other response (PDF, video, image) is written byte for byte. `screenshot` is a PNG of the viewport, `screenshot_full` a PNG of the whole document, `pdf` a paginated PDF with CSS backgrounds. These three need real layout: add `--lazy` or `--realtime`. Bare `-d` means `html`. |
| `--with-base` | flag | off | In HTML output, insert or rewrite a `<base>` element with the document URL so relative links resolve when the file is opened elsewhere. |
| `--with-frames` | flag | off | In HTML output, embed iframe documents as `srcdoc` attributes. |
| `--strip-mode` | comma list of `js`, `ui`, `css`, `full` | none | Remove parts of the page from HTML or Markdown output. `js` drops script nodes and `on*` attributes. `css` drops style nodes and `style` attributes. `ui` drops user-interface nodes. `full` is all three. |
| `--trace-network` | flag | off | Add a structured network trace to the output. Needs `--dump json`. |
| `--trace-matched-response-body` | flag | off | Include the body of the response matched by a `--wait-response-*` option in the trace. Needs `--trace-network`. |

`--dump json` writes one pretty-printed object with the keys `final_url`, `status`, `title`, `headers` (a list of `{name, value}`), `redirect_chain`, `html` and, with `--trace-network`, `network`. For a non-HTML response, `html` is `null` and `body_base64` holds the body.

### Failing on HTTP errors

| Option | Meaning |
|---|---|
| `--fail` | If the final main-document status is 400 or more, write nothing to standard output, report the status on standard error and exit with code 22. Conflicts with `--fail-with-body`. |
| `--fail-with-body` | Same exit code 22, but the selected output is still written. Conflicts with `--fail`. |

### Running JavaScript

| Option | Value | Meaning |
|---|---|---|
| `--eval` | expression | Run one expression after the page is ready. Promises are awaited. A string result is written as text; other results as JSON. With `--dump`, the value is discarded and the resulting page is dumped. Conflicts with `--eval-file`. |
| `--eval-file` | path, or `-` for standard input | Same, with the script read from a UTF-8 file. Conflicts with `--eval`. |
| `--disable-js` | flag | Do not run the page's own scripts. Stylesheets still load. `--eval` still works. Conflicts with `--document-start-script` and `--document-start-script-file`. |
| `--disable-css` | flag | Ignore the page's CSS. External stylesheets and `@import` files are not fetched. |

Rules: `--with-base`, `--with-frames` and `--strip-mode` together with `--eval` or `--eval-file` need `--dump`. `--eval-file -` cannot be combined with `--wait-script-file -` or `--cookie -`, because only one option can read standard input. A non-HTML response rejects `--eval`.

### Waiting for the page

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--wait`, `--wait-until` | `domcontentloaded` (alias `dcl`), `load`, `networkidle`, `domstable`, `idle`, `done` | `done` | Lifecycle stage to wait for. `idle` waits for the page's first async work and callbacks; active intervals, Workers, WebSockets and receiving message ports keep it pending. `idle` fails with a timeout error when the deadline passes; `networkidle` and `domstable` return the current page instead. |
| `--redirect-wait-ms` | milliseconds | `1000` | Minimum time from fetch start to allow a 3xx to 5xx page to start a script-driven replacement navigation. Applies to the `domcontentloaded`, `load` and `done` waits. `0` disables the extra wait. |
| `--wait-selector` | CSS selector | none | Also wait until the selector matches. |
| `--wait-script` | expression | none | Also wait until the expression is truthy. A function result is called on each polling turn as the predicate. |
| `--wait-script-file` | path, or `-` | none | Same, read from a file. |
| `--delay-ms` | milliseconds | `0` | Extra fixed delay after readiness. |
| `--wait-response-url` | substring | none | Wait for a response whose original or final URL contains this text. Conflicts with `--wait-response-url-regex`. |
| `--wait-response-url-regex` | regular expression | none | Same with a regular expression. |
| `--wait-response-body` | substring | none | Wait for a response body containing this text. Conflicts with `--wait-response-body-regex`. |
| `--wait-response-body-regex` | regular expression | none | Same with a regular expression. |
| `--wait-response-json` | `PATH=VALUE` | none | Wait for a JSON response whose field (dotted path such as `data.status`) equals the value. Conflicts with `--wait-response-json-regex`. |
| `--wait-response-json-regex` | `PATH=REGEX` | none | Wait for a JSON scalar field whose text matches the regular expression. |
| `-t`, `--timeout-ms` (aliases `--timeout`, `--wait-ms`) | milliseconds | `25000` | One absolute deadline shared by the redirect wait, the lifecycle stage, the response match, and the selector and script waits. |

### Request and window

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-H`, `--header` | `Name: Value` | none, repeatable | Add a request header. It applies to the first document request only. |
| `--cookie-jar` | file, or `-` for standard output | none | When done, write the final unpartitioned cookies in the cookie-jar text format. |
| `--viewport`, `--window-size` | `WIDTHxHEIGHT` or `WIDTH,HEIGHT` | `1920x1080` | Window size in CSS pixels. Sets `innerWidth`, `innerHeight` and media queries. With `--lazy` or `--realtime` it is also the layout viewport: screenshots capture it and PDF scales its width to the paper. |
| `--force-device-scale-factor` | number above 0 | `1` | Sets `devicePixelRatio`. Screenshots render at this many device pixels per CSS pixel. |

`fetch` also takes every option in [section 8](#8-shared-options). `--obey-robots` is enforced by `fetch`.

## 5. aries-engine serve

Starts the automation server (DevTools protocol, WebDriver Classic, WebDriver BiDi and WebMCP through the DevTools protocol) and runs until stopped. How to use it is in [AUTOMATION.md](AUTOMATION.md).

```text
aries-engine serve [OPTIONS]
```

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--host` | address | `127.0.0.1` | Address to listen on. |
| `-p`, `--port` | 0 to 65535 | `9222` | TCP port. |
| `-t`, `--timeout` | integer | `10` | Server timeout in seconds. |
| `--remote-allow-origins` | comma list, repeatable | none | Origins allowed to call the server from a web page. Requests with no `Origin` header and requests from the server's own address are always allowed. `*` allows every origin. |
| `--enable-automation` | flag | off | Let DevTools protocol clients read the process command line. Also makes `navigator.webdriver` report automation. |
| `--debugger` | flag | off | Let `debugger` statements and breakpoints pause execution. |
| `--remote-debugging-pipe` | flag, Unix only | off | Serve one DevTools protocol session over inherited pipes instead of TCP: the client writes NUL-terminated JSON messages to file descriptor 3 and reads replies from descriptor 4. Stops at end of input on descriptor 3 or on `Browser.close`. Conflicts with `--host` and `--port`. The parent must pass the two pipes. |
| `--cookie-jar` | file, or `-` | none | On graceful shutdown, write the final cookies. A signal-driven stop does not export. |
| `--screencast-interval-ms` (alias `--screencast-interval`) | integer 1 or more | `1000` | Frame interval for screencasts. Needs `--lazy` or `--realtime`. |

`serve` also takes every option in [section 8](#8-shared-options). `--obey-robots` applies to `fetch` only; `serve` prints a warning if you pass it.

## 6. aries-engine import

Copies session state from another browser profile or a cookie file into an Aries profile folder.

```text
aries-engine import --profile-dir <PATH> [--includes KINDS] SOURCE...
```

At least one source is required: `--chrome-profile-dir`, `--firefox-profile-dir` or `--cookie-jar`. You can give more than one.

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-P`, `--profile-dir` | path | required | Destination Aries profile folder. |
| `--includes` | comma list of `cookies`, `storage` (alias `localstorage`), `indexeddb`, `all` | `all` | What to import. `all` means `cookies` plus `storage`; name `indexeddb` yourself. An unknown word fails with `unknown import kind`. |
| `--chrome-profile-dir` | path | none | Profile folder of another browser whose cookie format this option reads, for example its `Default` profile folder. |
| `--chrome-crypto-key` | `system` or `base64:<raw-key>` | none | How to decrypt cookies from that profile. Needs `--chrome-profile-dir`. |
| `--firefox-profile-dir` | path | none | Profile folder of another browser whose profile format this option reads. |
| `--cookie-jar` | path, repeatable | none | A cookie-jar text file, the format `curl` writes. |

On success it prints `Imported session state: <summary>` to standard output.

## 7. aries-engine mcp

Starts the Aries MCP server so an MCP client can drive the browser: over standard input and output, or with `--http PORT` over local HTTP.

```text
aries-engine mcp [OPTIONS]
```

| Option | Value | Meaning |
|---|---|---|
| `--http` | port | Serve streamable HTTP on 127.0.0.1:PORT instead of standard input and output. Port 0 picks a free port. A random bearer token is printed on standard error and stored in the profile folder. |
| `--attach` | port | Use the pages of a running `aries-engine serve` on this DevTools port instead of starting an engine in this process. |
| `--yes` | flag | Approve questions about logins, payments, downloads and form sends without asking. Deny rules in the policy file still win. |
| `--policy` | file | Policy file. Default `<profile>/mcp/policy.json`. |
| `--allow-evaluate` | flag | Turn on the `evaluate` tool. |
| `--confirm-all` | flag | Ask before every action that changes a page. |
| `--allow-site` | comma list, repeatable | Only use these sites and their subdomains. |
| `--rate-limit` | integer | Tool calls per minute over all tools. `0` turns the limit off. Default 120. |
| `--allow-origin` | comma list | Web origins allowed to call the HTTP endpoint. |
| `--no-image` | flag | Do not fetch images. |
| `--no-font` | flag | Do not fetch web fonts. |

It also takes every shared option in [section 8](#8-shared-options). Real layout (`--lazy`) is on unless you pass `--mock` or `--realtime`, and logs stay off unless you pass `-L`. The full guide is [MCP_SERVER.md](MCP_SERVER.md).

## 8. Shared options

Accepted by `fetch`, `serve` and `mcp`.

### Page rendering and layout

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--mock` | flag | on (the default mode) | Deterministic compatibility geometry, no real layout. Cannot be combined with `--lazy` or `--realtime`. |
| `-l`, `--lazy` (alias `--layout`) | boolean flag | off | Real layout on demand. Needed for geometry, screenshots and PDF. Native scrollbars stay hidden unless `--scrollbars`. With `fetch --eval`, layout is refreshed once before the script runs. Env: `ARIES_LAYOUT`. |
| `--realtime` | boolean flag | off | Keeps geometry current and runs rendering callbacks without needing screenshots. Takes precedence over `--lazy`. Env: `ARIES_REALTIME`. |
| `--scrollbars` | boolean flag | off | Show native scrollbars. Needs `--lazy` or `--realtime`. Env: `ARIES_SCROLLBARS`. |
| `-r`, `--resource` | boolean flag | off | Fetch every optional resource family: images, fonts, audio, video, media, text tracks. Env: `ARIES_RESOURCE`. |
| `--image`, `--font`, `--audio`, `--video`, `--media`, `--text-track` | flags | off | Fetch one optional resource family. |
| `--disable-subframes` | flag | off | Do not load iframes. |
| `--document-start-script` | script text, repeatable | none | Run this script in every document before the page's scripts. |
| `--document-start-script-file` | path, repeatable | none | Same, read from a file. |
| `-A`, `--user-agent` | text | the built-in Aries user agent | Replace the user agent string. Conflicts with `--user-agent-suffix`. |
| `--user-agent-suffix` | text | none | Append text to the user agent. |
| `--accept-lang` | comma list such as `zh-CN,en-US` | the host display language, else `en-US,en` | Ordered language preferences for `navigator.languages` and the `Accept-Language` header. Env: `ARIES_ACCEPT_LANGUAGE`. |

### Storage and cookies

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-P`, `--profile-dir` | path | none (temporary) | Keep browser storage in this folder. Without it, IndexedDB and OPFS use temporary files. If `--http-cache-dir` is not given, the HTTP cache goes inside this folder. |
| `--cookie`, `--cookie-file` | `name=value` data or a file, `-` for standard input; repeatable | none | Send cookie data or load a cookie-jar file. In `serve`, literal data applies to the first HTTP(S) top-level navigation host. |
| `--http-cache-dir` | path | none | Folder for the HTTP cache. |

### Network and security

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--disable-web-security` | flag | off | Turn off same-origin checks, CORS and ORB for this instance. CSP, CORP, TLS verification and credential policy stay on. |
| `--insecure-disable-tls-host-verification` | flag | off | Skip TLS host name verification. |
| `--ca-cert` | PEM file | system store | CA bundle used to verify HTTPS servers. |
| `--client-cert` | `CERT[:PASSWORD]` | none | Client certificate (PEM, DER or PKCS#12). `.p12` and `.pfx` files are read as PKCS#12. Write a colon in the path as `\:`. |
| `--client-key` | PEM file | none | Private key when it is separate from the certificate. Needs `--client-cert`. |
| `--obey-robots` | flag | off | `fetch` only: refuse a URL that the origin's `/robots.txt` disallows. An unreachable robots file (5xx or network error) disallows the whole origin. Sub-resources are not checked. |
| `--http-proxy` | URL | none | Send HTTP(S) and WebSocket traffic through an HTTP, HTTPS, SOCKS5 or SOCKS4 proxy. SOCKS always resolves names at the proxy. |
| `--http-no-proxy` | comma list | none | Hosts, domains, IPs or CIDRs that skip the proxy. No port suffixes. A lone `*` skips the proxy for every host. |
| `--proxy-bearer-token` | text | none | Bearer token sent to the proxy. |
| `--http-host-resolve` | `HOST:PORT:ADDR`, repeatable | none | Pin a host to an IP address. |
| `--block-private-networks` | boolean flag | off | Refuse direct connections to private addresses. Env: `ARIES_BLOCK_PRIVATE_NETWORKS`. |
| `--block-cidrs` | comma list of CIDRs | none | Refuse direct connections to these ranges. An empty entry is an error. |
| `--block-host-file-access` | flag | off | Block `file:` URLs and automation-selected host paths. Also on when `ARIES_BLOCK_HOST_FILE_ACCESS` is truthy. |
| `--http-max-concurrent` | integer above 0 | engine default | Total active transfers. |
| `--http-max-host-open` | integer above 0 | engine default | Active transfers per origin. |
| `--http-max-host-connections` | 0 to 255 | 6 | Shared HTTP and WebSocket connections per host group. |
| `--http-max-total-connections` | 0 to 65535 | engine default | Total connections across hosts. |
| `--http2-max-concurrent-streams` | 0 to 65535 | engine default | Concurrent HTTP/2 streams. |
| `--http-connect-timeout` (alias `--http-connect-timeout-ms`) | milliseconds | page loads: the transport default; sub-resources: 10 s | Connect timeout for every request. |
| `--http-timeout` (alias `--http-timeout-ms`) | milliseconds | `0` (no limit) | Maximum time for one transfer. |
| `--http-max-response-size` | bytes | engine default | Largest response body kept. |

### Signed requests

| Option | Value | Default | Meaning |
|---|---|---|---|
| `--web-bot-auth-key-file` | path | none | Unencrypted PKCS#8 Ed25519 private key used to sign requests. Needs `--web-bot-auth-domain`. |
| `--web-bot-auth-domain` | domain | none | Operator domain that publishes `/.well-known/http-message-signatures-directory`. Needs the key file. |
| `--web-bot-auth-keyid` | thumbprint | derived from the key | Asserts the RFC 7638 thumbprint of the key. Needs the key file. |
| `--web-bot-auth-profile` | `cloudflare`, `ietf-01` | `cloudflare` | Wire format of the `Signature-Agent` header. Needs the key file. |

### Logging

| Option | Value | Default | Meaning |
|---|---|---|---|
| `-L`, `--log-level` | `debug`, `info`, `warn`, `error`, `fatal` | `fetch`: logging off; `serve`: `info` | Log level on standard error. `fatal` behaves like `error`. |
| `--log-filter-scopes` | optional text | none | Limit which log scopes are printed. |

## 9. Environment variables

| Variable | Read by | Meaning |
|---|---|---|
| `ARIES_LAYOUT` | `aries-engine` | Same as `--lazy`. |
| `ARIES_REALTIME` | `aries-engine` | Same as `--realtime`. |
| `ARIES_SCROLLBARS` | `aries-engine` | Same as `--scrollbars`. |
| `ARIES_RESOURCE` | `aries-engine` | Same as `--resource`. |
| `ARIES_BLOCK_PRIVATE_NETWORKS` | `aries-engine` | Same as `--block-private-networks`. |
| `ARIES_BLOCK_HOST_FILE_ACCESS` | `aries-engine` | Same as `--block-host-file-access`. An invalid value stops the program. |
| `ARIES_ACCEPT_LANGUAGE` | `aries-engine` | Same as `--accept-lang`. |
| `ARIES_MCP_DIR` | `aries-engine mcp` | Profile folder of the MCP server when `--profile-dir` is not given. |
| `ARIES_AI_KEY_<NAME>` | `aries` | API key for the AI agent. See [AI_AGENT.md](AI_AGENT.md). |
| `ARIES_SANDBOX` | `aries` | `0` turns the process sandbox off. |
| `ARIES_TRACE` | `aries` | `info` or `debug` prints the engine's timing events to standard error. |
| `ARIES_RESOURCES` | `aries` | Folder that holds the `resources` directory (wallpapers, internal pages). |
| `ARIES_ASYNC_SCROLL` | `aries` | `0` turns asynchronous scrolling off. On by default. |

Process-model switches are listed in [DEVELOPMENT.md](DEVELOPMENT.md).

## 10. Exit codes and error output

| Code | When |
|---|---|
| `0` | Success. |
| `22` | `fetch --fail` or `--fail-with-body`, and the final main document status was 400 or more. |
| `1` | Any other error. |

A failed fetch prints two lines to standard error:

```text
Error: failed to fetch `https://example.com/`
Reason: <one-line reason>
```

Other errors print `Error: <message chain>`. Argument errors use the parser's standard format.

## 11. Examples

Open the browser on a page:

```bash
./target/release/aries https://adrient.com
./target/release/aries --profile-dir "$HOME/aries-test" --max-fps 60
```

Read a page as Markdown:

```bash
./target/release/aries-engine fetch --dump markdown https://adrient.com
./target/release/aries-engine https://adrient.com          # URL shortcut
```

Wait for late content, then save JSON with the network trace:

```bash
./target/release/aries-engine fetch --dump json --trace-network \
  --wait-selector "main article" --timeout-ms 40000 https://example.com/news > page.json
```

Screenshot and PDF (layout required):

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

Fail on a bad status, like `curl --fail`:

```bash
./target/release/aries-engine fetch --fail --dump html https://example.com/missing; echo "exit=$?"
```

Start the automation server on another port, with real layout, and block private networks:

```bash
./target/release/aries-engine serve --port 9333 --layout --block-private-networks
```

Start the MCP server for an MCP client:

```bash
./target/release/aries-engine mcp
./target/release/aries-engine mcp --http 8765 --allow-site example.com
```

Import cookies and local storage from a cookie file into a profile:

```bash
./target/release/aries-engine import --profile-dir "$HOME/aries-profile" --includes cookies,storage --cookie-jar cookies.txt
```

[Back to README](../README.md)

Support: info@adrient.com

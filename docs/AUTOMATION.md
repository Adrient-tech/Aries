# Automating Aries: CDP, WebDriver BiDi, WebDriver Classic and WebMCP

Purpose: how any automation client (a script, a test runner, an AI program) can drive Aries over plain HTTP and WebSocket, with no extra library.

## Contents

1. [Status](#1-status)
2. [Start the server](#2-start-the-server)
3. [Security: what protects the port](#3-security-what-protects-the-port)
4. [Endpoints](#4-endpoints)
5. [A tiny WebSocket client (Python, standard library)](#5-a-tiny-websocket-client-python-standard-library)
6. [CDP](#6-cdp)
7. [WebDriver BiDi](#7-webdriver-bidi)
8. [WebDriver Classic](#8-webdriver-classic)
9. [CDP over pipes (Unix)](#9-cdp-over-pipes-unix)
10. [WebMCP](#10-webmcp)
11. [The browser window's own DevTools server](#11-the-browser-windows-own-devtools-server)
12. [Limits and things not verified](#12-limits-and-things-not-verified)

## 1. Status

How this was checked: by reading the code under `agent/aries-protocol-server`, `agent/aries-protocol*`, `agent/aries-webmcp`, `engine/aries-engine` and `engine/script/aries-renderer-v8/src/context_bootstrap/web_mcp`. Nothing was built or run. "Working" means the code is complete, reachable from the program's entry point and has tests in the repository. The same words are used in [CLI.md](CLI.md).

| Feature | Where it runs | Status |
|---|---|---|
| CDP over HTTP discovery and WebSocket | `aries-engine serve` | Working (selected coverage, not the full protocol) |
| CDP over pipes (descriptors 3 and 4) | `aries-engine serve --remote-debugging-pipe`, Unix only | Working |
| WebDriver BiDi over WebSocket | `aries-engine serve` | Working |
| WebDriver Classic over HTTP | `aries-engine serve` | Working |
| WebMCP page API (`document.modelContext`) | any page, in the browser window and in `aries-engine` | Working |
| WebMCP in CDP (`WebMCP.*` domain) | `aries-engine serve` | Working |
| Automation server inside the `aries` browser window | `aries` | **Not present.** `aries` does not start the protocol server. |
| Small DevTools server for window tabs | `aries`, started when DevTools is opened | Working, limited (section 11) |
| MCP server for AI programs | `aries-engine mcp` (headless), `aries --mcp-server` (window, off by default) | **Working.** See [MCP_SERVER.md](MCP_SERVER.md). It uses the CDP port of this server in headless mode. |

`README.md` lists "CDP, WebDriver BiDi, WebDriver Classic and WebMCP servers" as working. That is true for `aries-engine serve`. The browser window itself has no such port. The window can offer an MCP port instead, if you start it with `--mcp-server` ([MCP_SERVER.md](MCP_SERVER.md)).

`docs/AUDIT.md` (web API fidelity) lists faults that affect automation results, for example: `getUserMedia` always rejects, canvas text uses a bitmap font, WebGL calls are no-ops in places, `navigator.connection` is constant. Read it before trusting a page's behaviour under test.

## 2. Start the server

```bash
aries-engine serve                     # 127.0.0.1:9222, mock layout
aries-engine serve --layout            # real layout: screenshots, PDF, element geometry
aries-engine serve --layout --resource # also load images, fonts, audio and video
aries-engine serve --port 9333 --profile-dir "$HOME/aries-profile"
```

All options are in [CLI.md](CLI.md#6-aries-engine-serve). The important ones:

| Need | Option |
|---|---|
| Screenshots, PDF, coordinates, screencast | `--layout` (also `-l`, or `ARIES_LAYOUT=1`). The default mode is "mock" geometry. |
| Images, fonts, media | `--resource` or `--image` `--font` ... |
| Keep cookies and storage | `--profile-dir PATH` |
| Let a web page call the server | `--remote-allow-origins https://your.site` |
| Another port or address | `--port N`, `--host ADDR` |
| Stop untrusted pages reaching private addresses | `--block-private-networks`, `--block-cidrs`, `--block-host-file-access` |

Check that it is up:

```bash
curl -s http://127.0.0.1:9222/json/version
curl -s http://127.0.0.1:9222/status
```

Stop it with Ctrl+C or by sending a CDP `Browser.close`. With `--cookie-jar FILE`, cookies are written only on a graceful stop.

## 3. Security: what protects the port

What the code does (`protocol_server/request_guard.rs`):

- Binds to `127.0.0.1` unless `--host` says otherwise.
- Every HTTP request and WebSocket upgrade is checked first. The `Host` header must be an IP address or `localhost` (this blocks DNS rebinding). Otherwise the answer is `403 Forbidden: Host must be an IP literal or localhost`.
- `Origin` must be absent (curl, scripts, non-browser clients) or equal to the server's own `http://IP:PORT`. A web page on another origin gets `403` unless its origin is in `--remote-allow-origins` (`*` allows all).

What the code does **not** do: there is no token, password or other authentication in the code read. Anyone who can open a TCP connection to the port controls the browser: navigate anywhere, read cookies, run scripts. Keep the default loopback address. If you bind to another address, put your own network control in front of it. Run untrusted pages with `--block-private-networks` and `--block-host-file-access`.

## 4. Endpoints

All on the same port (default `9222`). Source: `build_router` in `protocol_server/mod.rs`.

| Method and path | Protocol | What it does |
|---|---|---|
| `GET /json/version` | CDP | Browser name, versions, user agent, `webSocketDebuggerUrl` of the browser endpoint. |
| `GET /json`, `GET /json/list` | CDP | List of page targets with `id`, `title`, `url`, `type`, `webSocketDebuggerUrl`. Adding `?for_tab` lists tab targets. The first call also creates the default `about:blank` page. |
| `GET /json/protocol` | CDP | The protocol description (JSON) that this build advertises. |
| `PUT /json/new?URL` | CDP | Open a new page target on URL (default `about:blank`). `?url=URL` also works. Returns the target object. |
| `GET /json/activate/{id}` | CDP | Bring a target to the front. |
| `GET /json/close/{id}` | CDP | Close a target. |
| `WS /devtools/browser/{browser-uuid}` | CDP | Browser-level session. Take the exact URL from `/json/version`. |
| `WS /devtools/page/{id}` | CDP | Session on one page target. |
| `WS /session` | BiDi | Open a BiDi connection, then send `session.new`. |
| `WS /session/{sessionId}` | BiDi | Attach BiDi to an existing Classic session (needs `"webSocketUrl": true` when the Classic session was created). Unknown id: 404. Already attached: 409. |
| `GET /status` | Classic | Readiness. |
| `POST /session` | Classic | New session. |
| `DELETE /session/{id}` | Classic | End the session. |
| `/session/{id}/...` | Classic | Navigation, windows, frames, alerts, execute, elements, actions, cookies, screenshot, print. See section 8. |

All paths with a final `{param}` also accept a trailing slash. `/json` accepts a trailing slash. HTTP responses for Classic paths carry `Cache-Control: no-cache` and a JSON content type.

## 5. A tiny WebSocket client (Python, standard library)

Python's standard library has no WebSocket client. This file is the whole client (about 100 lines). Save it as `aries_ws.py`; the Python examples below import it. It was syntax-checked and tried against a local test server for framing, 64-bit lengths, events and ping/close; it was not tried against Aries.

```python
"""Minimal WebSocket client (client side of RFC 6455), Python standard library only."""
import base64, json, os, socket, struct, urllib.parse


class WebSocket:
    def __init__(self, url):
        u = urllib.parse.urlparse(url)
        self.sock = socket.create_connection((u.hostname, u.port or 80), timeout=30)
        self.buf = b""
        path = (u.path or "/") + ("?" + u.query if u.query else "")
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((
            f"GET {path} HTTP/1.1\r\nHost: {u.hostname}:{u.port or 80}\r\n"
            "Upgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        head = self._until(b"\r\n\r\n")
        if b" 101 " not in head.split(b"\r\n")[0]:
            raise RuntimeError("upgrade refused: " + head.decode(errors="replace"))

    def _fill(self):
        chunk = self.sock.recv(65536)
        if not chunk:
            raise ConnectionError("connection closed")
        self.buf += chunk

    def _until(self, marker):
        while marker not in self.buf:
            self._fill()
        head, _, self.buf = self.buf.partition(marker)
        return head

    def _read(self, n):
        while len(self.buf) < n:
            self._fill()
        data, self.buf = self.buf[:n], self.buf[n:]
        return data

    def _send_frame(self, opcode, payload):
        header = bytes([0x80 | opcode])
        n = len(payload)
        if n < 126:
            header += bytes([0x80 | n])
        elif n < 65536:
            header += bytes([0x80 | 126]) + struct.pack(">H", n)
        else:
            header += bytes([0x80 | 127]) + struct.pack(">Q", n)
        mask = os.urandom(4)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(header + mask + masked)

    def send(self, text):
        self._send_frame(0x1, text.encode())

    def recv(self):
        message = b""
        while True:
            b0, b1 = self._read(2)
            opcode, fin, n = b0 & 0x0F, b0 & 0x80, b1 & 0x7F
            if n == 126:
                n = struct.unpack(">H", self._read(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self._read(8))[0]
            payload = self._read(n)
            if opcode == 0x8:
                raise ConnectionError("server closed the WebSocket")
            if opcode == 0x9:
                self._send_frame(0xA, payload)
                continue
            if opcode == 0xA:
                continue
            message += payload
            if fin:
                return message.decode()

    def close(self):
        try:
            self._send_frame(0x8, b"")
        finally:
            self.sock.close()


class Session:
    """Sends {"id","method","params"} messages and waits for the reply with the same id.
    Messages without that id (events) are kept in self.events."""

    def __init__(self, url, session_id=None):
        self.ws, self.next_id, self.events = WebSocket(url), 0, []
        self.session_id = session_id

    def call(self, method, params=None):
        self.next_id += 1
        message = {"id": self.next_id, "method": method, "params": params or {}}
        if self.session_id:
            message["sessionId"] = self.session_id
        self.ws.send(json.dumps(message))
        while True:
            reply = json.loads(self.ws.recv())
            if reply.get("id") == self.next_id:
                if "error" in reply:
                    raise RuntimeError(reply["error"])
                return reply.get("result", reply)
            self.events.append(reply)

    def wait(self, method):
        """Return the next event with this method name (waits if needed)."""
        while True:
            for i, event in enumerate(self.events):
                if event.get("method") == method:
                    return self.events.pop(i)
            self.events.append(json.loads(self.ws.recv()))
```

The client sends no `Origin` header, which the server accepts. It uses `127.0.0.1` in the `Host` header when you connect to that address.

## 6. CDP

CDP (the DevTools-style protocol) is JSON messages over a WebSocket: `{"id": 1, "method": "Page.navigate", "params": {...}}`; replies carry the same `id` and a `result` or `error`; events have a `method` and no `id`.

Domains the server routes (from the action tables in `agent/aries-protocol-cdp-defs/src/actions.rs`): Accessibility, Audits, Autofill, Browser, Schema, Console, CSS, DOM, DOMDebugger, Overlay, DOMSnapshot, DOMStorage, Emulation, Fetch, HeapProfiler, Input, Inspector, IO, Log, Network, Page, Performance, Runtime, Security, ServiceWorker, Storage, SystemInfo, Target, Tracing, WebAuthn, WebMCP, Profiler. A domain being routed does not mean every method of it is complete; unknown methods answer `-32601 UnknownMethod`. The server states its own list at `GET /json/protocol`.

### With curl

```bash
# 1. Find the page target and its WebSocket address
curl -s http://127.0.0.1:9222/json/list
# 2. Open another page
curl -s -X PUT 'http://127.0.0.1:9222/json/new?https://example.com'
# 3. Close it by id
curl -s http://127.0.0.1:9222/json/close/TARGET_ID
```

curl cannot speak the message protocol itself; use the client from section 5 (or any WebSocket client).

### Python: navigate, read, screenshot

Needs `aries-engine serve --layout` for the screenshot.

```python
import base64, json, urllib.request
from aries_ws import Session

targets = json.load(urllib.request.urlopen("http://127.0.0.1:9222/json/list"))
page = Session(targets[0]["webSocketDebuggerUrl"])

page.call("Page.enable")
page.call("Page.navigate", {"url": "https://example.com"})
page.wait("Page.loadEventFired")

title = page.call("Runtime.evaluate", {"expression": "document.title", "returnByValue": True})
print(title["result"]["value"])

shot = page.call("Page.captureScreenshot", {"format": "png"})
open("shot.png", "wb").write(base64.b64decode(shot["data"]))
```

Full-document screenshot (layout required): `Page.captureScreenshot` with `{"format": "png", "captureBeyondViewport": true}` and no `clip`. The existing guide in `docs/skills/aries-cdp-server/references/protocols.md` states the size limits: the whole document must be under 131,072 CSS pixels in width and height.

### Node: the same, with the built-in WebSocket

Node 22 or newer has a global `WebSocket`. Older Node needs a library, which this document avoids.

```js
const list = await (await fetch("http://127.0.0.1:9222/json/list")).json();
const ws = new WebSocket(list[0].webSocketDebuggerUrl);
let id = 0;
const pending = new Map();
ws.onmessage = (e) => {
  const m = JSON.parse(e.data);
  if (m.id && pending.has(m.id)) pending.get(m.id)(m);
};
const call = (method, params = {}) =>
  new Promise((resolve) => { const n = ++id; pending.set(n, resolve); ws.send(JSON.stringify({ id: n, method, params })); });
await new Promise((r) => (ws.onopen = r));
await call("Page.navigate", { url: "https://example.com" });
await new Promise((r) => setTimeout(r, 2000));   // simple wait; listen for Page.loadEventFired for a precise one
console.log((await call("Runtime.evaluate", { expression: "document.title", returnByValue: true })).result.result.value);
ws.close();
```

### Input and other useful calls

| Goal | Method and params |
|---|---|
| Run JavaScript | `Runtime.evaluate` `{"expression": "...", "returnByValue": true, "awaitPromise": true}` |
| Click at a point (needs `--layout`) | `Input.dispatchMouseEvent` `{"type":"mousePressed","x":100,"y":200,"button":"left","clickCount":1}` then `"mouseReleased"` |
| Type text | `Input.insertText` `{"text":"hello"}` or `Input.dispatchKeyEvent` |
| Read the DOM | `DOM.getDocument`, `DOM.querySelector`, `DOM.getOuterHTML` |
| Cookies | `Network.getCookies`, `Network.setCookie` |
| Accessibility tree | `Accessibility.getFullAXTree` |
| Print to PDF (needs `--layout`) | `Page.printToPDF` |
| Close the browser | `Browser.close` |

Parameter shapes follow the protocol description served at `/json/protocol`. Whether each method is fully implemented was not audited here.

## 7. WebDriver BiDi

BiDi is a second WebSocket protocol. Messages are `{"id": N, "method": "module.command", "params": {...}}`. Replies are `{"type": "success", "id": N, "result": {...}}` or `{"type": "error", "id": N, "error": "...", "message": "..."}`. Events are `{"type": "event", "method": "...", "params": {...}}`.

Commands that the code maps (from `agent/aries-protocol-webdriver-bidi/src/commands.rs`): `session.*` (new, status, end, subscribe, unsubscribe), `browser.createUserContext`, `getUserContexts`, `getClientWindows`, `setClientWindowState`, `removeUserContext`, `setDownloadBehavior`, `permissions.setPermission`, `browsingContext.create`, `close`, `activate`, `getTree`, `locateNodes`, `navigate`, `reload`, `traverseHistory`, `handleUserPrompt`, `captureScreenshot`, `print`, `setViewport`, `emulation.setUserAgentOverride`, `setLocaleOverride`, `setTimezoneOverride`, `setGeolocationOverride`, `setNetworkConditions`, `network.addIntercept`, `removeIntercept`, `addDataCollector`, `removeDataCollector`, `disownData`, `getData`, `setCacheBehavior`, `setExtraHeaders`, `continueRequest`, `continueResponse`, `continueWithAuth`, `failRequest`, `provideResponse`, `storage.getCookies`, `setCookie`, `deleteCookies`, `script.evaluate`, `callFunction`, `getRealms`, `disown`, `addPreloadScript`, `removePreloadScript`. Events `log.entryAdded` and `input.fileDialogOpened` are named in the code. (Per-command completeness was not audited.)

```python
from aries_ws import Session

bidi = Session("ws://127.0.0.1:9222/session")
print(bidi.call("session.new", {"capabilities": {}}))

tree = bidi.call("browsingContext.getTree", {})
context = tree["contexts"][0]["context"]

bidi.call("browsingContext.navigate",
          {"context": context, "url": "https://example.com", "wait": "complete"})

result = bidi.call("script.evaluate",
                   {"expression": "document.title", "target": {"context": context}, "awaitPromise": True})
print(result)          # {"type": "success", "realm": ..., "result": {"type": "string", "value": "Example Domain"}}

shot = bidi.call("browsingContext.captureScreenshot", {"context": context})   # needs --layout
```

Subscribe to events before they happen:

```python
bidi.call("session.subscribe", {"events": ["log.entryAdded"]})
event = bidi.wait("log.entryAdded")     # events arrive as {"type": "event", "method": ..., "params": ...}
```

BiDi on top of a Classic session: create the Classic session with `"webSocketUrl": true` (section 8), then connect to `ws://127.0.0.1:9222/session/{sessionId}`.

## 8. WebDriver Classic

Classic is plain HTTP with JSON bodies. Everything works with curl. Responses are `{"value": ...}`; errors are `{"value": {"error": "...", "message": "...", "stacktrace": ""}}` with an HTTP error status.

```bash
BASE=http://127.0.0.1:9222

# Create a session. Add "webSocketUrl": true to also get a BiDi socket.
curl -s -X POST $BASE/session -H 'Content-Type: application/json' \
  -d '{"capabilities":{"alwaysMatch":{}}}'
# -> {"value":{"sessionId":"...","capabilities":{...}}}
SID=...paste the sessionId...

curl -s -X POST $BASE/session/$SID/url -H 'Content-Type: application/json' -d '{"url":"https://example.com"}'
curl -s $BASE/session/$SID/url
curl -s $BASE/session/$SID/title

# Find an element, read its text
curl -s -X POST $BASE/session/$SID/element -H 'Content-Type: application/json' \
  -d '{"using":"css selector","value":"h1"}'
# -> {"value":{"element-6066-11e4-a52e-4f735466cecf":"ELEMENT_ID"}}
curl -s $BASE/session/$SID/element/ELEMENT_ID/text

# Click, type
curl -s -X POST $BASE/session/$SID/element/ELEMENT_ID/click -H 'Content-Type: application/json' -d '{}'
curl -s -X POST $BASE/session/$SID/element/ELEMENT_ID/value -H 'Content-Type: application/json' -d '{"text":"hello"}'

# Run a script
curl -s -X POST $BASE/session/$SID/execute/sync -H 'Content-Type: application/json' \
  -d '{"script":"return document.title;","args":[]}'

# Screenshot (needs --layout): the value is base64 PNG
curl -s $BASE/session/$SID/screenshot | python3 -c 'import sys,json,base64; open("shot.png","wb").write(base64.b64decode(json.load(sys.stdin)["value"]))'

# End the session
curl -s -X DELETE $BASE/session/$SID
```

The element identifier key `element-6066-11e4-a52e-4f735466cecf` is the one fixed by the W3C WebDriver specification; the request and response shapes above follow that specification. The code was checked for the routes, not for each response body.

Routes that exist (`build_router`):

| Group | Routes under `/session/{id}` |
|---|---|
| Session | `GET /status`, `POST /session`, `DELETE /session/{id}`, `GET`/`POST timeouts` |
| Navigation | `GET`/`POST url`, `GET title`, `GET source`, `POST refresh`, `POST back`, `POST forward` |
| Windows | `GET`/`POST`/`DELETE window`, `GET window/handles`, `GET`/`POST window/rect`, `POST window/maximize`, `minimize`, `fullscreen`, `new` |
| Frames | `POST frame`, `POST frame/parent` |
| Alerts | `GET`/`POST alert/text`, `POST alert/accept`, `POST alert/dismiss` |
| Script | `POST execute/sync`, `POST execute/async` |
| Elements | `POST element`, `POST elements`, `GET element/active`, `POST element/{eid}/element`, `.../elements`, `GET element/{eid}/shadow`, `POST shadow/{sid}/element`, `.../elements`, `GET element/{eid}/` followed by `attribute/{name}`, `property/{name}`, `css/{name}`, `text`, `name`, `rect`, `enabled`, `displayed`, `selected`, `computedlabel`, `computedrole`, `equals/{other}`, `screenshot`; `POST element/{eid}/clear`, `click`, `value` |
| Input | `POST actions`, `DELETE actions` |
| Cookies | `GET`/`POST`/`DELETE cookie`, `GET`/`DELETE cookie/{name}` |
| Capture | `GET screenshot`, `POST print` |
| Files | `POST file`, `POST se/file`, `GET`/`POST`/`DELETE se/files` (upload and downloaded-file helpers) |
| Aries only | `GET aries/service-workers` |

Capabilities read from `POST /session`: `pageLoadStrategy`, `unhandledPromptBehavior`, downloads enable, `webSocketUrl` (must be a boolean).

## 9. CDP over pipes (Unix)

For a parent program that starts Aries itself and does not want a TCP port:

```bash
aries-engine serve --remote-debugging-pipe --layout
```

The parent must pass two pipes as file descriptors 3 (Aries reads) and 4 (Aries writes). Messages are JSON text ended by a NUL byte (`\0`) in both directions. The largest inbound message is 64 MiB. It stops at end of input on descriptor 3 or on `Browser.close`. There is no HTTP discovery in this mode.

```python
import json, os, subprocess

r_in, w_in = os.pipe()      # parent writes -> child descriptor 3
r_out, w_out = os.pipe()    # child writes  -> parent descriptor 4

def child_setup():
    os.dup2(r_in, 3)
    os.dup2(w_out, 4)
    os.set_inheritable(3, True)
    os.set_inheritable(4, True)

proc = subprocess.Popen(["aries-engine", "serve", "--remote-debugging-pipe"],
                        close_fds=False, preexec_fn=child_setup)
os.close(r_in); os.close(w_out)

def send(obj): os.write(w_in, json.dumps(obj).encode() + b"\0")
def read_one():
    buf = b""
    while not buf.endswith(b"\0"):
        buf += os.read(r_out, 1)
    return json.loads(buf[:-1])

send({"id": 1, "method": "Browser.getVersion"})
print(read_one())
send({"id": 2, "method": "Browser.close"})
proc.wait()
```

The pipe plumbing of this example was tried with a stand-in child program that reads descriptor 3 and writes descriptor 4; it was not run against Aries. `Browser.getVersion` is a routed Browser method; whether the server answers it over the pipe was not confirmed.

## 10. WebMCP

WebMCP lets a web page offer tools to an AI program. The page registers tools; an automation client lists and calls them. Status: **Working** (renderer code in `engine/script/aries-renderer-v8/.../web_mcp/`, CDP domain in `agent/aries-protocol/src/domains/web_mcp.rs`, algorithms in `agent/aries-webmcp`).

Important: the built-in AI agent of the browser window does **not** use WebMCP tools (no reference in `agent/aries-ai`). WebMCP is reachable through CDP only, which exists in `aries-engine serve`.

### Page side

Only in a secure context (HTTPS or localhost); in an insecure context `Document.modelContext` is removed.

```js
// A tool registered from JavaScript
await document.modelContext.registerTool({
  name: "add_item",                       // letters, digits, _ - . only; at most 128 bytes
  description: "Add an item to the cart", // required, not empty
  title: "Add item",                      // optional
  inputSchema: { type: "object", properties: { sku: { type: "string" } }, required: ["sku"] },
  annotations: { readOnlyHint: false, untrustedContentHint: false },
  execute: async (input) => ({ ok: true, sku: input.sku }),
}, { signal: someAbortSignal, exposedTo: ["https://agent.example"] });

const tools = await document.modelContext.getTools();
const result = await document.modelContext.executeTool(tools[0], { sku: "A1" });
```

Rules from the code: a duplicate name rejects with `InvalidStateError: Duplicate tool name`; an invalid name rejects with `Invalid tool name`; an empty description with `Description is required`. An aborted signal removes the tool.

A form can also be a tool, with no script:

```html
<form toolname="search_site" tooldescription="Search this site" toolautosubmit>
  <input name="q" required>
  <button>Search</button>
</form>
```

`toolname` and `tooldescription` are both required; `tooltitle` is optional; `toolautosubmit` lets the browser submit the form after the tool fills it. The input schema is built from the form controls.

### Automation side (CDP)

Domain `WebMCP` (marked experimental in the protocol description):

| Method | Params | Result |
|---|---|---|
| `WebMCP.enable`, `WebMCP.disable` | none | `{}` |
| `WebMCP.invokeTool` | `frameId`, `toolName`, `input` (object) | `{"invocationId": "..."}` |
| `WebMCP.cancelInvocation` | `invocationId` | `{}` |

Events: `WebMCP.toolsAdded` (`tools`: name, description, inputSchema, annotations, frameId, backendNodeId), `WebMCP.toolsRemoved`, `WebMCP.toolInvoked`, `WebMCP.toolResponded`.

Errors: `-32000 WebMCP domain is not enabled`, `-32602 Invalid parameters`, `-32000 NoDocumentLoaded` (no document yet), `-32000 Tool invocation could not be scheduled`.

```python
import json, urllib.request
from aries_ws import Session

page = Session(json.load(urllib.request.urlopen("http://127.0.0.1:9222/json/list"))[0]["webSocketDebuggerUrl"])
page.call("Page.enable")
page.call("WebMCP.enable")
page.call("Page.navigate", {"url": "https://example.com/page-with-tools"})
added = page.wait("WebMCP.toolsAdded")
tool = added["params"]["tools"][0]
invocation = page.call("WebMCP.invokeTool",
                       {"frameId": tool["frameId"], "toolName": tool["name"], "input": {"sku": "A1"}})
responded = page.wait("WebMCP.toolResponded")
print(invocation, responded["params"])
```

The page URL above is a placeholder: any page that registers a tool.

## 11. The browser window's own DevTools server

When you open DevTools in `aries` (F12, Ctrl+Shift+I, or "Inspect"), the window starts a small loopback server (`agent/aries-devtools-bridge`) on a random free port of `127.0.0.1`. It serves the DevTools front end and a CDP WebSocket for each window tab:

| Route | Meaning |
|---|---|
| `GET /json/version`, `GET /json`, `GET /json/list` | Discovery. Targets are named `tab-<number>`. |
| `WS /devtools/page/tab-<n>` | CDP for one tab. |
| `GET /devtools/...` | The DevTools front-end files. |

The port is not printed. It appears in the front-end address (`http://127.0.0.1:<port>/devtools/inspector.html?ws=...`). The same Host and Origin checks apply (loopback only, no `Origin` or its own). `docs/devtools.md` lists what is supported (Runtime, DOM, CSS, Network from the page's own view, Page navigate and reload, storage read) and what is missing. Missing includes `Input`, `Emulation`, `Page.captureScreenshot`, request interception and the Target domain. Because `Input` and screenshots are missing, this server is not a replacement for `aries-engine serve` as an automation endpoint.

## 12. Limits and things not verified

- No server was started for this document. Every example is written from the route table, the message handlers and the tests' message shapes, not from a captured session. Run `curl http://127.0.0.1:9222/json/version` first to confirm the server answers.
- CDP coverage is selective. The route tables list domains; they do not prove that every method of a domain works.
- Screenshots, PDF, element geometry, coordinate input and screencasts need real layout (`--layout`). Without it the default is deterministic "mock" geometry.
- No authentication on the automation port (section 3).
- `serve --timeout` has no confirmed effect (see [CLI.md](CLI.md#12-things-not-verified)).
- The optional `ace-protocol` Cargo feature of the protocol server was not examined.
- WebDriver BiDi event and command lists above are what the code names; module-level completeness against the specification was not audited.
- Page-level faults listed in `docs/AUDIT.md` (canvas text, WebGL, media devices, speech, constant `navigator.connection` and others) apply to automated pages as well.

[Back to README](../README.md)

<sub>Donate: https://razorpay.me/@adrient | Contact: info@adrient.com</sub>

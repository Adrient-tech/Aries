# Automating Aries

How a script, a test runner or an AI program drives Aries over plain HTTP and WebSocket with no extra library: the DevTools protocol (CDP), WebDriver BiDi, WebDriver Classic and WebMCP.

## Contents

1. [Ways to automate Aries](#1-ways-to-automate-aries)
2. [Start the server](#2-start-the-server)
3. [Security: what protects the port](#3-security-what-protects-the-port)
4. [Endpoints](#4-endpoints)
5. [A small WebSocket client (Python, standard library)](#5-a-small-websocket-client-python-standard-library)
6. [CDP](#6-cdp)
7. [WebDriver BiDi](#7-webdriver-bidi)
8. [WebDriver Classic](#8-webdriver-classic)
9. [CDP over pipes (Unix)](#9-cdp-over-pipes-unix)
10. [WebMCP](#10-webmcp)
11. [The browser window's DevTools server](#11-the-browser-windows-devtools-server)
12. [Notes for test authors](#12-notes-for-test-authors)

## 1. Ways to automate Aries

| Goal | Use |
|---|---|
| Fetch a page, script it, take a screenshot or PDF once | `aries-engine fetch` ([CLI.md](CLI.md#4-aries-engine-fetch)) |
| Drive a headless browser from a test library or script | `aries-engine serve`: CDP, WebDriver BiDi and WebDriver Classic on one port |
| Parent process that starts Aries and wants no TCP port | `aries-engine serve --remote-debugging-pipe` (section 9) |
| Give an AI program tools to read and operate pages | `aries-engine mcp` or `aries --mcp-server` ([MCP_SERVER.md](MCP_SERVER.md)) |
| Let a web page offer tools to an AI program | WebMCP (section 10) |
| Inspect a tab of the browser window | The window's DevTools server (section 11) |

The `aries` window itself does not open a CDP or WebDriver port. It can open an MCP port with `--mcp-server`.

## 2. Start the server

```bash
aries-engine serve                     # 127.0.0.1:9222, mock layout
aries-engine serve --layout            # real layout: screenshots, PDF, element geometry
aries-engine serve --layout --resource # also load images, fonts, audio and video
aries-engine serve --port 9333 --profile-dir "$HOME/aries-profile"
```

All options are in [CLI.md](CLI.md#5-aries-engine-serve). The important ones:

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

The server is meant for local use.

- It binds to `127.0.0.1` unless `--host` says otherwise.
- Every HTTP request and WebSocket upgrade is checked first. The `Host` header must be an IP address or `localhost`, which blocks DNS rebinding. Otherwise the answer is `403 Forbidden: Host must be an IP literal or localhost`.
- `Origin` must be absent (curl, scripts and other non-browser clients) or equal to the server's own `http://IP:PORT`. A web page on another origin gets `403` unless its origin is listed in `--remote-allow-origins` (`*` allows all).
- Whoever can open a TCP connection to the port controls the browser: navigate, read cookies, run scripts. Keep the default loopback address. If you bind to another address, put your own network control in front of it.
- For untrusted pages, start the server with `--block-private-networks` and `--block-host-file-access`.

For a control channel with a bearer token and approval questions, use the MCP server ([MCP_SERVER.md](MCP_SERVER.md)).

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

## 5. A small WebSocket client (Python, standard library)

Python's standard library has no WebSocket client. This file is the whole client (about 100 lines). Save it as `aries_ws.py`; the Python examples below import it.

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

Domains the server routes (from the action tables in `agent/aries-protocol-cdp-defs/src/actions.rs`): Accessibility, Audits, Autofill, Browser, Schema, Console, CSS, DOM, DOMDebugger, Overlay, DOMSnapshot, DOMStorage, Emulation, Fetch, HeapProfiler, Input, Inspector, IO, Log, Network, Page, Performance, Runtime, Security, ServiceWorker, Storage, SystemInfo, Target, Tracing, WebAuthn, WebMCP, Profiler. Unknown methods answer `-32601 UnknownMethod`. The server states its own list at `GET /json/protocol`.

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

Full-document screenshot (layout required): `Page.captureScreenshot` with `{"format": "png", "captureBeyondViewport": true}` and no `clip`. The whole document must be under 131,072 CSS pixels in width and height.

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

Parameter shapes follow the protocol description served at `/json/protocol`.

## 7. WebDriver BiDi

BiDi is a second WebSocket protocol. Messages are `{"id": N, "method": "module.command", "params": {...}}`. Replies are `{"type": "success", "id": N, "result": {...}}` or `{"type": "error", "id": N, "error": "...", "message": "..."}`. Events are `{"type": "event", "method": "...", "params": {...}}`.

Commands (from `agent/aries-protocol-webdriver-bidi/src/commands.rs`): `session.*` (new, status, end, subscribe, unsubscribe), `browser.createUserContext`, `getUserContexts`, `getClientWindows`, `setClientWindowState`, `removeUserContext`, `setDownloadBehavior`, `permissions.setPermission`, `browsingContext.create`, `close`, `activate`, `getTree`, `locateNodes`, `navigate`, `reload`, `traverseHistory`, `handleUserPrompt`, `captureScreenshot`, `print`, `setViewport`, `emulation.setUserAgentOverride`, `setLocaleOverride`, `setTimezoneOverride`, `setGeolocationOverride`, `setNetworkConditions`, `network.addIntercept`, `removeIntercept`, `addDataCollector`, `removeDataCollector`, `disownData`, `getData`, `setCacheBehavior`, `setExtraHeaders`, `continueRequest`, `continueResponse`, `continueWithAuth`, `failRequest`, `provideResponse`, `storage.getCookies`, `setCookie`, `deleteCookies`, `script.evaluate`, `callFunction`, `getRealms`, `disown`, `addPreloadScript`, `removePreloadScript`. Events include `log.entryAdded` and `input.fileDialogOpened`.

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

The element identifier key `element-6066-11e4-a52e-4f735466cecf` is the one fixed by the W3C WebDriver specification. The request and response shapes above follow that specification.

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

## 10. WebMCP

WebMCP lets a web page offer tools to an AI program. The page registers tools; an automation client lists and calls them. The renderer code is in `engine/script/aries-renderer-v8/.../web_mcp/`, the CDP domain in `agent/aries-protocol/src/domains/web_mcp.rs` and the algorithms in `agent/aries-webmcp`.

WebMCP tools are reached through CDP, which `aries-engine serve` provides.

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

Domain `WebMCP` :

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

## 11. The browser window's DevTools server

When you open DevTools in `aries` (F12, Ctrl+Shift+I, or "Inspect"), the window starts a small loopback server (`agent/aries-devtools-bridge`) on a random free port of `127.0.0.1`. It serves the DevTools front end and a CDP WebSocket for each window tab:

| Route | Meaning |
|---|---|
| `GET /json/version`, `GET /json`, `GET /json/list` | Discovery. Targets are named `tab-<number>`. |
| `WS /devtools/page/tab-<n>` | CDP for one tab. |
| `GET /devtools/...` | The DevTools front-end files. |

The port is not printed. It appears in the front-end address (`http://127.0.0.1:<port>/devtools/inspector.html?ws=...`). The same Host and Origin checks apply: loopback only, and no `Origin` or its own. The window's DevTools server serves the DevTools front end (Runtime, DOM, CSS, Network, Page navigate and reload, storage). For automation with input events, screenshots and request interception, use `aries-engine serve`.

## 12. Notes for test authors

- Screenshots, PDF, element geometry, coordinate input and screencasts need real layout (`--layout`). Without it the default is deterministic "mock" geometry.
- CDP domains routed by the server are listed at `GET /json/protocol`. A method that the server does not provide answers `-32601 UnknownMethod`.
- `--enable-automation` lets CDP clients read the process command line and makes `navigator.webdriver` report automation.
- Use `--profile-dir` to keep cookies and storage between runs, and a fresh folder for isolated runs.
- Use `--cookie-jar FILE` to export cookies when the server stops gracefully.

[Back to README](../README.md)

Support: info@adrient.com

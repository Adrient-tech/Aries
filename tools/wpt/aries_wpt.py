#!/usr/bin/env python3
"""Aries WPT runner.

Runs upstream web-platform-tests testharness tests through the headless
`aries-engine serve` binary over CDP and writes a results summary.

Why not `wpt run`: upstream `wpt run` has a hosts-file preflight tied to its
built-in products (see tools/wptrunner-aries/README.md), and the wdspec-only
wptrunner product does not run testharness pages. This runner talks CDP
directly, uses the *real* upstream testharness.js served by `wpt serve`
(not the reduced harness in tools/aries-wpt-compat/fixtures), and maps WPT
hosts to 127.0.0.1 with `--http-host-resolve` so no /etc/hosts edit is needed.

Standard library only (Python 3.9+): the WebSocket client is built in.

Usage (from the repository root):
  python3 tools/wpt/aries_wpt.py --wpt-root ../wpt --aries-bin target/release/aries-engine \
      --area canvas --area web-animations --out target/wpt/run1
  python3 tools/wpt/aries_wpt.py --list-areas
  python3 tools/wpt/aries_wpt.py ... --baseline target/wpt/run0/results.json --fail-on-regression

See tools/wpt/README.md for the results format.
"""

from __future__ import annotations

import argparse
import base64
import collections
import hashlib
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
AREAS_FILE = HERE / "areas.json"

WPT_HOSTS = (
    "web-platform.test",
    "www.web-platform.test",
    "www1.web-platform.test",
    "www2.web-platform.test",
    "not-web-platform.test",
    "www.not-web-platform.test",
    "www1.not-web-platform.test",
    "www2.not-web-platform.test",
    "xn--n8j6ds53lwwkrqhv28a.web-platform.test",
    "xn--lve-6lad.web-platform.test",
)
HTTP_PORT = 8000
HTTPS_PORT = 8443
# Ports `wpt serve` opens by default (http, https, ws, wss, h2, ...).
WPT_PORTS = (8000, 8001, 8081, 8082, 8083, 8443, 8444, 8445, 9000, 9001)

HARNESS_STATUS = {0: "OK", 1: "ERROR", 2: "TIMEOUT", 3: "PRECONDITION_FAILED"}
SUBTEST_STATUS = {0: "PASS", 1: "FAIL", 2: "TIMEOUT", 3: "NOTRUN", 4: "PRECONDITION_FAILED"}

# Runs before any page script (Page.addScriptToEvaluateOnNewDocument). It hooks
# testharness.js's completion callback right after that script has executed,
# and publishes the result on window.__ariesWpt for the runner to poll.
REPORTER_JS = r"""
(function () {
  if (window.__ariesWptInstalled) return;
  window.__ariesWptInstalled = true;
  function install() {
    if (typeof add_completion_callback !== "function" || window.__ariesWptHooked) {
      return window.__ariesWptHooked === true;
    }
    window.__ariesWptHooked = true;
    add_completion_callback(function (tests, status) {
      window.__ariesWpt = {
        done: true,
        harness: {
          status: status.status,
          message: status.message || null,
          stack: status.stack || null
        },
        tests: tests.map(function (t) {
          return { name: String(t.name), status: t.status, message: t.message || null };
        })
      };
    });
    return true;
  }
  if (typeof document !== "undefined" && document.addEventListener) {
    document.addEventListener("load", function (event) {
      if (event.target && event.target.tagName === "SCRIPT") install();
    }, true);
  }
  var attempts = 0;
  var timer = setInterval(function () {
    if (install() || ++attempts > 4000) clearInterval(timer);
  }, 5);
})();
"""


# ---------------------------------------------------------------------------
# Minimal WebSocket client (RFC 6455, text frames, client masking).
# ---------------------------------------------------------------------------


class WsClosed(Exception):
    pass


class WebSocket:
    def __init__(self, url: str, timeout: float = 10.0):
        parsed = urllib.parse.urlparse(url)
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or 80
        path = parsed.path or "/"
        if parsed.query:
            path += "?" + parsed.query
        self.sock = socket.create_connection((host, port), timeout=timeout)
        key = base64.b64encode(os.urandom(16)).decode()
        request = (
            f"GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n"
            f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(request.encode())
        header = b""
        while b"\r\n\r\n" not in header:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise WsClosed("handshake closed")
            header += chunk
        head, _, rest = header.partition(b"\r\n\r\n")
        if b" 101 " not in head.split(b"\r\n", 1)[0]:
            raise WsClosed("websocket upgrade refused: " + head.decode(errors="replace"))
        accept = base64.b64encode(
            hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
        ).decode()
        if accept.lower().encode() not in head.lower():
            raise WsClosed("bad Sec-WebSocket-Accept")
        self.buffer = rest

    def _read(self, count: int, deadline: float) -> bytes:
        while len(self.buffer) < count:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError
            self.sock.settimeout(remaining)
            try:
                chunk = self.sock.recv(65536)
            except socket.timeout as error:
                raise TimeoutError from error
            if not chunk:
                raise WsClosed("connection closed")
            self.buffer += chunk
        data, self.buffer = self.buffer[:count], self.buffer[count:]
        return data

    def send(self, text: str) -> None:
        payload = text.encode()
        mask = os.urandom(4)
        length = len(payload)
        header = bytearray([0x81])
        if length < 126:
            header.append(0x80 | length)
        elif length < 65536:
            header.append(0x80 | 126)
            header += struct.pack(">H", length)
        else:
            header.append(0x80 | 127)
            header += struct.pack(">Q", length)
        masked = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
        self.sock.settimeout(10)
        self.sock.sendall(bytes(header) + mask + masked)

    def recv(self, timeout: float) -> str:
        deadline = time.monotonic() + timeout
        message = b""
        while True:
            first, second = self._read(2, deadline)
            opcode = first & 0x0F
            fin = bool(first & 0x80)
            length = second & 0x7F
            if length == 126:
                (length,) = struct.unpack(">H", self._read(2, deadline))
            elif length == 127:
                (length,) = struct.unpack(">Q", self._read(8, deadline))
            masked = bool(second & 0x80)
            mask = self._read(4, deadline) if masked else b""
            payload = self._read(length, deadline) if length else b""
            if masked:
                payload = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
            if opcode == 0x8:
                raise WsClosed("close frame")
            if opcode == 0x9:  # ping -> pong
                self.sock.sendall(bytes([0x8A, 0x80 | len(payload)]) + os.urandom(4))
                continue
            if opcode == 0xA:
                continue
            message += payload
            if fin:
                return message.decode("utf-8", errors="replace")

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


class Cdp:
    """One CDP page session over a page-level WebSocket."""

    def __init__(self, ws_url: str):
        self.ws = WebSocket(ws_url)
        self.next_id = 0

    def call(self, method: str, params: dict | None = None, timeout: float = 15.0) -> dict:
        self.next_id += 1
        ident = self.next_id
        self.ws.send(json.dumps({"id": ident, "method": method, "params": params or {}}))
        deadline = time.monotonic() + timeout
        while True:
            message = json.loads(self.ws.recv(max(0.05, deadline - time.monotonic())))
            if message.get("id") == ident:
                if "error" in message:
                    raise RuntimeError(f"{method}: {message['error']}")
                return message.get("result", {})

    def evaluate(self, expression: str, timeout: float = 15.0):
        result = self.call(
            "Runtime.evaluate",
            {"expression": expression, "returnByValue": True},
            timeout=timeout,
        )
        return result.get("result", {}).get("value")

    def close(self) -> None:
        self.ws.close()


# ---------------------------------------------------------------------------
# Process helpers.
# ---------------------------------------------------------------------------


def port_open(host: str, port: int) -> bool:
    try:
        with socket.create_connection((host, port), timeout=0.3):
            return True
    except OSError:
        return False


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class WptServer:
    def __init__(self, wpt_root: Path, log: Path):
        self.wpt_root = wpt_root
        self.log = log
        self.proc: subprocess.Popen | None = None

    def start(self) -> None:
        if port_open("127.0.0.1", HTTP_PORT):
            print(f"using wpt server already listening on :{HTTP_PORT}")
            return
        python = shutil.which("python3") or sys.executable
        handle = open(self.log, "w")
        # `wpt serve` needs no hosts-file entries when the client resolves the
        # WPT hostnames itself, which aries-engine does via --http-host-resolve.
        self.proc = subprocess.Popen(
            [python, "./wpt", "serve", "--no-h2"],
            cwd=self.wpt_root,
            stdout=handle,
            stderr=subprocess.STDOUT,
        )
        for _ in range(240):
            if port_open("127.0.0.1", HTTP_PORT):
                time.sleep(1.0)
                return
            if self.proc.poll() is not None:
                raise SystemExit(f"wpt serve exited early, see {self.log}")
            time.sleep(0.5)
        raise SystemExit(f"wpt serve did not open :{HTTP_PORT}, see {self.log}")

    def stop(self) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                self.proc.kill()


class Engine:
    """An `aries-engine serve` process plus one CDP page session."""

    def __init__(self, binary: Path, log: Path, extra_args: list[str]):
        self.binary = binary
        self.log = log
        self.extra_args = extra_args
        self.proc: subprocess.Popen | None = None
        self.cdp: Cdp | None = None
        self.profile = Path(tempfile.mkdtemp(prefix="aries-wpt-profile-"))
        self.port = 0

    def start(self) -> None:
        self.port = free_port()
        args = [
            str(self.binary), "serve",
            "--host", "127.0.0.1", "--port", str(self.port),
            "--timeout", "120",
            "--http-no-proxy", "*",
            "--insecure-disable-tls-host-verification",
            "--profile-dir", str(self.profile),
            "--layout", "--resource",
        ]
        for host in WPT_HOSTS:
            for port in WPT_PORTS:
                args += ["--http-host-resolve", f"{host}:{port}:127.0.0.1"]
        args += self.extra_args
        handle = open(self.log, "a")
        self.proc = subprocess.Popen(args, stdout=handle, stderr=subprocess.STDOUT)
        for _ in range(120):
            if port_open("127.0.0.1", self.port):
                break
            if self.proc.poll() is not None:
                raise RuntimeError(f"aries-engine exited early, see {self.log}")
            time.sleep(0.25)
        else:
            raise RuntimeError("aries-engine did not open its CDP port")
        self._new_page()

    def _new_page(self) -> None:
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.port}/json/new?about:blank", method="PUT"
        )
        with urllib.request.urlopen(request, timeout=10) as response:
            target = json.loads(response.read().decode())
        self.cdp = Cdp(target["webSocketDebuggerUrl"])
        self.cdp.call("Page.enable")
        self.cdp.call("Runtime.enable")
        self.cdp.call("Page.addScriptToEvaluateOnNewDocument", {"source": REPORTER_JS})

    def alive(self) -> bool:
        return self.proc is not None and self.proc.poll() is None

    def stop(self) -> None:
        if self.cdp:
            self.cdp.close()
            self.cdp = None
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        shutil.rmtree(self.profile, ignore_errors=True)

    def restart(self) -> None:
        if self.cdp:
            self.cdp.close()
            self.cdp = None
        if self.proc and self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()
        self.start()

    def run_test(self, url: str, timeout: float) -> dict:
        assert self.cdp is not None
        cdp = self.cdp
        try:
            cdp.call("Page.navigate", {"url": "about:blank"})
            cdp.call("Page.navigate", {"url": url}, timeout=timeout)
        except Exception as error:  # navigation failed or engine died
            return {"harness": "CRASH" if not self.alive() else "ERROR", "message": str(error), "tests": []}
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                raw = cdp.evaluate(
                    "window.__ariesWpt && window.__ariesWpt.done ? JSON.stringify(window.__ariesWpt) : null",
                    timeout=10,
                )
            except (WsClosed, TimeoutError, OSError, RuntimeError) as error:
                if not self.alive():
                    return {"harness": "CRASH", "message": f"engine died: {error}", "tests": []}
                raw = None
            if raw:
                report = json.loads(raw)
                harness = report["harness"]
                return {
                    "harness": HARNESS_STATUS.get(harness["status"], str(harness["status"])),
                    "message": harness.get("message"),
                    "tests": [
                        {
                            "name": test["name"],
                            "status": SUBTEST_STATUS.get(test["status"], str(test["status"])),
                            "message": test.get("message"),
                        }
                        for test in report["tests"]
                    ],
                }
            time.sleep(0.1)
        return {"harness": "TIMEOUT", "message": "no completion within runner timeout", "tests": []}


# ---------------------------------------------------------------------------
# Test selection.
# ---------------------------------------------------------------------------

SKIP_DIR_NAMES = {"resources", "support", "tools", "reference", "references", "images", "fonts-data", "common"}
HTML_SUFFIX = (".html", ".htm", ".xhtml", ".svg")


def load_areas() -> dict:
    with open(AREAS_FILE) as handle:
        return json.load(handle)["areas"]


def any_js_globals(path: Path) -> set[str]:
    """Read `// META: global=window,worker` lines of a .any.js test."""
    globals_: set[str] = set()
    try:
        head = path.read_text(errors="replace").splitlines()[:40]
    except OSError:
        return {"window", "dedicatedworker"}
    for line in head:
        match = re.match(r"\s*//\s*META:\s*global=(\S+)", line)
        if match:
            globals_.update(item.strip() for item in match.group(1).split(",") if item.strip())
    if not globals_:
        return {"window", "dedicatedworker"}
    return globals_


def expand_entry(wpt_root: Path, entry: str) -> list[str]:
    """Turn one list entry (file or directory) into served WPT paths."""
    target = wpt_root / entry
    if target.is_file():
        return [entry]
    if not target.is_dir():
        return []
    found: list[str] = []
    for path in sorted(target.rglob("*")):
        if not path.is_file() or any(part in SKIP_DIR_NAMES for part in path.relative_to(wpt_root).parts[:-1]):
            continue
        name = path.name
        if any(marker in name for marker in ("-manual", "-ref.", "-notref", ".tentative-manual")):
            continue
        relative = path.relative_to(wpt_root).as_posix()
        if name.endswith(".any.js"):
            stem = relative[: -len(".any.js")]
            globals_ = any_js_globals(path)
            if "window" in globals_ or "*" in globals_:
                found.append(stem + ".any.html")
            if globals_ & {"dedicatedworker", "worker", "*"}:
                found.append(stem + ".any.worker.html")
        elif name.endswith(".window.js"):
            found.append(relative[: -len(".window.js")] + ".window.html")
        elif name.endswith(HTML_SUFFIX):
            try:
                text = path.read_text(errors="replace")
            except OSError:
                continue
            if "testharness.js" in text and 'rel="match"' not in text and "rel=match" not in text:
                found.append(relative)
    return found


def test_url(path: str) -> str:
    scheme_port = (
        ("https", HTTPS_PORT) if (".https." in path or ".serviceworker." in path) else ("http", HTTP_PORT)
    )
    return f"{scheme_port[0]}://web-platform.test:{scheme_port[1]}/{path}"


def select_tests(wpt_root: Path, areas: dict, chosen: list[str], per_area_limit: int, explicit: list[str]) -> list[tuple[str, str]]:
    selected: list[tuple[str, str]] = []
    seen: set[str] = set()
    if explicit:
        for entry in explicit:
            for path in expand_entry(wpt_root, entry):
                if path not in seen:
                    seen.add(path)
                    selected.append(("custom", path))
        return selected
    names = chosen or list(areas)
    for name in names:
        if name not in areas:
            raise SystemExit(f"unknown area '{name}', see --list-areas")
        count = 0
        for entry in areas[name]["paths"]:
            for path in expand_entry(wpt_root, entry):
                if path in seen:
                    continue
                if per_area_limit and count >= per_area_limit:
                    break
                seen.add(path)
                selected.append((name, path))
                count += 1
    return selected


# ---------------------------------------------------------------------------
# Results.
# ---------------------------------------------------------------------------


def summarize(results: list[dict], areas: dict) -> dict:
    per_area: dict[str, dict] = collections.OrderedDict()
    for result in results:
        area = per_area.setdefault(
            result["area"],
            {
                "task": areas.get(result["area"], {}).get("task", ""),
                "tests": 0,
                "harness": collections.Counter(),
                "subtests": collections.Counter(),
            },
        )
        area["tests"] += 1
        area["harness"][result["harness"]] += 1
        for subtest in result["tests"]:
            area["subtests"][subtest["status"]] += 1
    for area in per_area.values():
        total = sum(area["subtests"].values())
        area["subtests"]["TOTAL"] = total
        area["pass_rate"] = round(area["subtests"]["PASS"] / total, 4) if total else 0.0
        area["harness"] = dict(area["harness"])
        area["subtests"] = dict(area["subtests"])
    return per_area


def markdown_summary(summary: dict, meta: dict, regressions: list[str]) -> str:
    lines = [
        "# Aries WPT results",
        "",
        f"- date: {meta['date']}",
        f"- aries-engine: `{meta['aries_bin']}`",
        f"- wpt checkout: `{meta['wpt_root']}` ({meta['wpt_commit']})",
        f"- tests run: {meta['tests_run']}",
        "",
        "| area | task | tests | harness OK | harness not OK | subtests | PASS | FAIL | TIMEOUT/NOTRUN | pass rate |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    total_pass = total_sub = 0
    for name, area in summary.items():
        harness_ok = area["harness"].get("OK", 0)
        sub = area["subtests"]
        total_pass += sub.get("PASS", 0)
        total_sub += sub.get("TOTAL", 0)
        lines.append(
            f"| {name} | {area['task']} | {area['tests']} | {harness_ok} | {area['tests'] - harness_ok} | "
            f"{sub.get('TOTAL', 0)} | {sub.get('PASS', 0)} | {sub.get('FAIL', 0)} | "
            f"{sub.get('TIMEOUT', 0) + sub.get('NOTRUN', 0)} | {area['pass_rate'] * 100:.1f}% |"
        )
    rate = (total_pass / total_sub * 100) if total_sub else 0.0
    lines += ["", f"Overall subtest pass rate: {total_pass}/{total_sub} ({rate:.1f}%)", ""]
    if regressions:
        lines += ["## Regressions against baseline", ""] + [f"- {line}" for line in regressions[:200]] + [""]
    return "\n".join(lines)


def find_regressions(baseline_path: Path, results: list[dict]) -> list[str]:
    with open(baseline_path) as handle:
        baseline = {item["path"]: item for item in json.load(handle)["results"]}
    regressions = []
    for result in results:
        old = baseline.get(result["path"])
        if not old:
            continue
        if old["harness"] == "OK" and result["harness"] != "OK":
            regressions.append(f"{result['path']}: harness OK -> {result['harness']}")
            continue
        old_pass = {t["name"] for t in old["tests"] if t["status"] == "PASS"}
        new_pass = {t["name"] for t in result["tests"] if t["status"] == "PASS"}
        lost = sorted(old_pass - new_pass)
        if lost:
            regressions.append(f"{result['path']}: {len(lost)} subtest(s) stopped passing, e.g. {lost[0]!r}")
    return regressions


def wpt_commit(wpt_root: Path) -> str:
    try:
        return subprocess.check_output(
            ["git", "-C", str(wpt_root), "rev-parse", "--short", "HEAD"], text=True, stderr=subprocess.DEVNULL
        ).strip()
    except Exception:
        return "unknown"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--wpt-root", type=Path, default=Path(os.environ.get("WPT_ROOT", "../wpt")))
    parser.add_argument("--aries-bin", type=Path, default=Path(os.environ.get("ARIES_BIN", "target/release/aries-engine")))
    parser.add_argument("--area", action="append", default=[], help="area from areas.json (repeatable); default all")
    parser.add_argument("--test", action="append", default=[], help="explicit WPT file or directory (repeatable); overrides --area")
    parser.add_argument("--limit-per-area", type=int, default=0, help="max tests per area (0 = no limit)")
    parser.add_argument("--timeout", type=float, default=30.0, help="seconds per test")
    parser.add_argument("--out", type=Path, default=Path("target/wpt/latest"))
    parser.add_argument("--baseline", type=Path, help="results.json of an earlier run to compare against")
    parser.add_argument("--fail-on-regression", action="store_true")
    parser.add_argument("--list-areas", action="store_true")
    parser.add_argument("--dry-run", action="store_true", help="print the selected tests and exit")
    parser.add_argument("--engine-arg", action="append", default=[], help="extra argument passed to aries-engine serve")
    args = parser.parse_args()

    areas = load_areas()
    if args.list_areas:
        for name, area in areas.items():
            print(f"{name:24} {area['task']:5} {area['title']}")
        return 0

    wpt_root = args.wpt_root.resolve()
    if not (wpt_root / "wpt").is_file():
        raise SystemExit(
            f"no web-platform-tests checkout at {wpt_root}. Clone it first:\n"
            "  git clone --depth 1 https://github.com/web-platform-tests/wpt ../wpt\n"
            "and pass --wpt-root (or set WPT_ROOT)."
        )
    selected = select_tests(wpt_root, areas, args.area, args.limit_per_area, args.test)
    if args.dry_run:
        for area, path in selected:
            print(f"{area}\t{path}")
        print(f"{len(selected)} tests", file=sys.stderr)
        return 0
    if not selected:
        raise SystemExit("no tests selected")
    if not args.aries_bin.is_file():
        raise SystemExit(f"aries-engine binary not found: {args.aries_bin} (build it first, or pass --aries-bin)")

    args.out.mkdir(parents=True, exist_ok=True)
    server = WptServer(wpt_root, args.out / "wpt-serve.log")
    engine = Engine(args.aries_bin.resolve(), args.out / "aries-engine.log", args.engine_arg)
    results: list[dict] = []
    try:
        server.start()
        engine.start()
        for index, (area, path) in enumerate(selected, 1):
            started = time.monotonic()
            report = engine.run_test(test_url(path), args.timeout)
            if report["harness"] in ("CRASH", "TIMEOUT") or not engine.alive():
                engine.restart()
            entry = {"area": area, "path": path, "seconds": round(time.monotonic() - started, 2), **report}
            results.append(entry)
            passed = sum(1 for t in entry["tests"] if t["status"] == "PASS")
            print(f"[{index}/{len(selected)}] {entry['harness']:8} {passed}/{len(entry['tests'])} {path}", flush=True)
    except KeyboardInterrupt:
        print("interrupted, writing partial results", file=sys.stderr)
    finally:
        engine.stop()
        server.stop()

    summary = summarize(results, areas)
    meta = {
        "date": time.strftime("%Y-%m-%d %H:%M:%S"),
        "aries_bin": str(args.aries_bin),
        "wpt_root": str(wpt_root),
        "wpt_commit": wpt_commit(wpt_root),
        "tests_run": len(results),
    }
    regressions = find_regressions(args.baseline, results) if args.baseline else []
    with open(args.out / "results.json", "w") as handle:
        json.dump({"meta": meta, "summary": summary, "results": results}, handle, indent=1)
    with open(args.out / "SUMMARY.md", "w") as handle:
        handle.write(markdown_summary(summary, meta, regressions))
    print(f"\nwrote {args.out / 'results.json'} and {args.out / 'SUMMARY.md'}")
    if regressions:
        print(f"{len(regressions)} regression(s) against baseline")
        if args.fail_on_regression:
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

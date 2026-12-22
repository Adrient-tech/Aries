#!/usr/bin/env python3
"""Download the prebuilt Chrome DevTools frontend for one Chromium revision.

Starts from the entry pages and follows every static and dynamic import,
stylesheet and url(...) reference. Writes files under OUT with their served paths.

Usage: fetch_devtools.py <chromium-revision-hash> <out-dir> [file-list-hint]
"""
import concurrent.futures as cf
import os
import posixpath
import re
import sys
import threading
import urllib.error
import urllib.request

REV, OUT = sys.argv[1], sys.argv[2]
HINT = sys.argv[3] if len(sys.argv) > 3 else None
BASE = f"https://chrome-devtools-frontend.appspot.com/serve_rev/@{REV}/"
ENTRIES = ["inspector.html", "devtools_app.html", "worker_app.html", "js_app.html", "node_app.html",
           "ndb_app.html", "device_mode_emulation_frame.html", "rehydrated_devtools_app.html",
           "entrypoints/inspector/inspector.js", "entrypoints/devtools_app/devtools_app.js",
           "entrypoints/worker_app/worker_app.js", "entrypoints/js_app/js_app.js",
           "entrypoints/formatter_worker/formatter_worker-entrypoint.js",
           "entrypoints/heap_snapshot_worker/heap_snapshot_worker-entrypoint.js",
           "entrypoints/lighthouse_worker/lighthouse_worker.js",
           "core/i18n/locales/en-US.json", "application_tokens.css", "design_system_tokens.css",
           "favicon.ico"]
# Panels the user chose to leave out.
# Markdown files are never kept in the tree (project rule: markdown only in the root and docs/).
SKIP = re.compile(r"(^|/)(ai_assistance|freestyler|layer_viewer|layers|web_audio)(/|$)|"
                  r"/locales/(?!en-US\.json$)[^/]+\.json$|\.md$")

JS_RE = re.compile(r"""(?:\bimport\s*(?:[\w*{}\s,$]+\s*from\s*)?|\bexport\s*[\w*{}\s,$]*\s*from\s*|\bimport\s*\(\s*)['"]([^'"\n]+)['"]""")
URL_RE = re.compile(r"""new\s+URL\(\s*['"]([^'"]+)['"]\s*,\s*import\.meta\.url""")
CSS_RE = re.compile(r"""url\(\s*['"]?([^'")\s]+)['"]?\s*\)""")
HTML_RE = re.compile(r"""(?:src|href)\s*=\s*['"]([^'"]+)['"]""")
STR_ASSET_RE = re.compile(r"""['"]((?:\.\./|\./)?[\w./-]+\.(?:svg|png|css|json|js|avif|woff2?|wasm))['"]""")

seen, lock = set(), threading.Lock()
stats = {"ok": 0, "miss": 0, "bytes": 0}


def norm(ref, parent):
    if re.match(r"^[a-z]+:", ref) or ref.startswith("//") or ref.startswith("#"):
        return None
    ref = ref.split("?")[0].split("#")[0]
    if not ref:
        return None
    if ref.startswith("/"):
        p = ref.lstrip("/")
    else:
        p = posixpath.normpath(posixpath.join(posixpath.dirname(parent), ref))
    if p.startswith("..") or not re.fullmatch(r"[A-Za-z0-9_./@+-]+", p):
        return None
    return p


def fetch(path):
    dest = os.path.join(OUT, path)
    if os.path.isfile(dest):
        with open(dest, "rb") as f:
            return path, f.read()
    url = BASE + path
    try:
        with urllib.request.urlopen(url, timeout=20) as r:
            data = r.read()
    except Exception:
        return path, None
    return path, data


def refs_of(path, data):
    out = set()
    if path.endswith((".js", ".mjs")):
        t = data.decode("utf-8", "replace")
        for m in JS_RE.finditer(t):
            out.add(m.group(1))
        for m in URL_RE.finditer(t):
            out.add(m.group(1))
        for m in STR_ASSET_RE.finditer(t):
            s = m.group(1)
            if s.startswith(("./", "../")) or "/" in s:
                out.add(s)
        for m in CSS_RE.finditer(t):
            out.add(m.group(1))
    elif path.endswith(".css"):
        for m in CSS_RE.finditer(data.decode("utf-8", "replace")):
            out.add(m.group(1))
    elif path.endswith(".html"):
        for m in HTML_RE.finditer(data.decode("utf-8", "replace")):
            out.add(m.group(1))
    res = set()
    for r in out:
        p = norm(r, path)
        if p:
            res.add(p)
        # bare root-relative asset strings such as "Images/foo.svg"
        if not r.startswith(("./", "../", "/")):
            q = posixpath.normpath(r)
            if re.fullmatch(r"[A-Za-z0-9_./@+-]+", q):
                res.add(q)
    return res


def main():
    queue = list(ENTRIES)
    if HINT:
        with open(HINT) as f:
            for line in f:
                line = line.strip()
                if line:
                    queue.append(line)
    with cf.ThreadPoolExecutor(16) as pool:
        while queue:
            batch = []
            for p in queue:
                if p in seen or SKIP.search(p):
                    continue
                seen.add(p)
                batch.append(p)
            queue = []
            for path, data in pool.map(fetch, batch):
                if data is None:
                    stats["miss"] += 1
                    continue
                dest = os.path.join(OUT, path)
                os.makedirs(os.path.dirname(dest), exist_ok=True)
                with open(dest, "wb") as f:
                    f.write(data)
                stats["ok"] += 1
                stats["bytes"] += len(data)
                queue.extend(refs_of(path, data))
            print(f"fetched={stats['ok']} missing={stats['miss']} MB={stats['bytes']/1e6:.1f}", flush=True)


def patch_whats_new():
    """The What's New panel reads a markdown file that is not kept in the tree; show a
    fixed line instead of throwing when it is missing."""
    path = os.path.join(OUT, "panels/whats_new/whats_new.js")
    if not os.path.isfile(path):
        return
    text = open(path, encoding="utf-8").read()
    start = text.find("static async getFileContent")
    marker = "`)}}"
    end = text.find(marker, start)
    if start < 0 or end < 0:
        return
    end += len(marker)
    new = ('static async getFileContent(){let t=new URL("./resources/WNDT.md",import.meta.url);'
           'try{let e=await fetch(t.toString());if(!e.ok)throw new Error("missing");return await e.text()}'
           'catch{return"# What\'s new\\n\\nRelease notes are not bundled with Aries DevTools.\\n"}}')
    with open(path, "w", encoding="utf-8") as f:
        f.write(text[:start] + new + text[end:])


main()
patch_whats_new()

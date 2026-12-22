#!/usr/bin/env python3
"""Build browser/aries/resources/start.html from start.src.html.

Each {{path}} placeholder is replaced with a base64 data URI of the file under
browser/aries/resources/, so the new tab page needs no network or file access.
"""
import base64
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[2]
RES = ROOT / "browser/aries/resources"
TYPES = {".svg": "image/svg+xml", ".png": "image/png", ".ico": "image/x-icon"}


def inline(match: re.Match) -> str:
    path = RES / match.group(1)
    data = base64.b64encode(path.read_bytes()).decode("ascii")
    return f"data:{TYPES[path.suffix]};base64,{data}"


src = (RES / "start.src.html").read_text(encoding="utf-8")
out = re.sub(r"\{\{([^}]+)\}\}", inline, src)
(RES / "start.html").write_text(out, encoding="utf-8")
print(f"start.html {len(out) / 1024:.1f} KB")

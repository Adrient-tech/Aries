#!/usr/bin/env python3
"""Rebrands a copy of the upstream UI source (MPL-2.0) to Aries / Adrient.

Usage: rebrand.py <work dir> <aries brand dir>

Only touches the copy built by build_pages.sh, never the upstream source.
Modified files stay MPL-2.0 (see resources/pages/NOTICE-MPL.md and
THIRD_PARTY_NOTICES.md).

The upstream project id is read from the copied package.json ("@<id>/frame"),
so this file does not depend on the upstream name.

What changes:
  * the visible product name -> "Aries" in messages and UI strings
  * links and the support address -> adrient.com
  * logos in public/ -> Aries icon and wordmark
  * the default theme -> "aries"; Aries palettes added as presets
  * every remaining upstream identifier (event prefixes, store keys, CSS
    classes, ids) -> "aries" / "Aries", so the built pages carry Aries names
    only. browser/aries (Rust) uses the same "aries:" event names.
"""
import json
import pathlib
import re
import shutil
import sys

work = pathlib.Path(sys.argv[1])
brand = pathlib.Path(sys.argv[2])

package_name = json.loads((work / "package.json").read_text(encoding="utf-8"))["name"]
UP = package_name.lstrip("@").split("/")[0].lower()   # upstream project id
UPC = UP[:1].upper() + UP[1:]
if not UP or UP == "aries":
    sys.exit("rebrand: could not read the upstream project id from package.json")

# Capitalised product name as a standalone word. Skips identifiers (a letter
# follows or precedes) and member or path positions (a dot, slash or dash
# precedes); those are handled by the identifier pass at the end.
NAME = re.compile(r"(?<![A-Za-z0-9_$./-])" + re.escape(UPC) + r"(?![A-Za-z0-9_])")

# Ordered: longer URLs first. Hosts are built from the id.
LINKS = [
    (f"mailto:support@{UP}.app", "mailto:support@adrient.com"),
    (f"support@{UP}.app", "support@adrient.com"),
    (f"https://github.com/{UP}-browser/{UPC}", "https://github.com/Adrient-tech/Aries"),
    (f"https://github.com/{UP}/{UP}", "https://github.com/Adrient-tech/Aries"),
    (f"https://github.com/{UP}/browser", "https://github.com/Adrient-tech/Aries"),
    (f"https://api.{UP}.app", "https://api.adrient.com"),
    (f"status.{UP}.app", "status.adrient.com"),
    (f"https://{UP}.app", "https://adrient.com/aries"),
    (f"{UP}.example.org", "aries.example.org"),
]


def rebrand_text(text: str) -> str:
    for old, new in LINKS:
        text = text.replace(old, new)
    return NAME.sub("Aries", text)


def rename_identifiers(text: str) -> str:
    """Case-preserving rename of every remaining upstream id."""
    return text.replace(UP.upper(), "ARIES").replace(UPC, "Aries").replace(UP, "aries")


# 1. Messages (all locales): values only; keys keep their names.
for path in sorted((work / "messages").glob("*.json")):
    data = json.loads(path.read_text(encoding="utf-8"))
    data = {k: (rebrand_text(v) if isinstance(v, str) else v) for k, v in data.items()}
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

# 2. Logos: replace public/ files; the source refers to them by new names.
public = work / "public"
for old in public.glob(f"{UP}-*"):
    old.unlink()
shutil.copy(brand / "aries-128.png", public / "aries-icon.png")
shutil.copy(brand / "aries-256.png", public / "aries-icon@2x.png")
shutil.copy(brand / "aries-wordmark.svg", public / "aries-wordmark.svg")
shutil.copy(brand / "aries-wordmark.svg", public / "aries-text.svg")

# 3. Source: names, links, logo paths.
ASSET_NAMES = r"(icon@2x\.png|icon\.png|wordmark\.svg|text\.svg)"
ASSET = re.compile(re.escape(UP) + "-" + ASSET_NAMES)
for path in sorted((work / "src").rglob("*")):
    if path.suffix not in {".svelte", ".ts", ".css"} or "/i18n/" in path.as_posix():
        continue
    original = path.read_text(encoding="utf-8")
    text = rebrand_text(original)
    # Root-absolute public URLs do not resolve under the pages' path prefix.
    # In markup and scripts make them relative to the page; in CSS Vite
    # rewrites public URLs itself.
    if path.suffix == ".css":
        text = ASSET.sub(lambda m: "aries-" + m.group(1), text)
    else:
        text = re.sub(r"([\"'` ])/" + re.escape(UP) + "-" + ASSET_NAMES,
                      lambda m: m.group(1) + "./aries-" + m.group(2), text)
    if text != original:
        path.write_text(text, encoding="utf-8")


def sub_once(rel: str, old: str, new: str) -> None:
    path = work / rel
    text = path.read_text(encoding="utf-8")
    if old not in text:
        sys.exit(f"rebrand: expected text not found in {rel}: {old!r}")
    path.write_text(text.replace(old, new, 1), encoding="utf-8")


# 4. Default theme is Aries.
sub_once("src/domain/appearance/palette.ts", f'DEFAULT_THEME = "{UP}"', 'DEFAULT_THEME = "aries"')
sub_once("src/domain/appearance/theme.ts", f'theme: "{UP}",', 'theme: "aries",')
sub_once("src/domain/preferences/preferences.svelte.ts", f'"ui.theme": "{UP}"', '"ui.theme": "aries"')

# 5. Aries palettes (browser/aries/src/settings.rs PaletteId) as the first
#    presets; the upstream's own default preset is replaced by "aries".
def preset(pid, name, accent_light, accent_dark, light, dark, ground):
    return {
        "id": pid,
        "name": name,
        "light": {"accent": accent_light, "bg": light[0], "fg": light[1]},
        "dark": {"accent": accent_dark, "bg": dark[0], "fg": dark[1]},
        "ground": {"light": ground[0], "dark": ground[1]},
    }

aries_presets = [
    preset("aries", "Aries", "#3b82d6", "#54a7f2", ("#f3f6fb", "#14181f"), ("#14171d", "#eef2f8"), ("#e6ecf5", "#191d25")),
    preset("adrient", "Adrient", "#1a8269", "#1f9a7e", ("#f1f7f5", "#13201c"), ("#121a18", "#ecf5f2"), ("#e3efeb", "#18221f")),
    preset("ocean", "Ocean", "#1f8fb3", "#22b8cf", ("#f0f7fa", "#102028"), ("#101a20", "#ebf5f8"), ("#e1eef3", "#16222a")),
    preset("sunset", "Sunset", "#d97706", "#f59e0b", ("#fbf5f0", "#2a1a14"), ("#1e1614", "#f8efe9"), ("#f3e6dc", "#251b18")),
    preset("graphite", "Graphite", "#475569", "#64748b", ("#f1f3f5", "#1b1f24"), ("#181b1f", "#eceff2"), ("#e4e7ea", "#1e2227")),
]
presets_path = work / "src/shared/ipc/theme-presets.json"
presets = [p for p in json.loads(presets_path.read_text(encoding="utf-8")) if p["id"] != UP]
presets_path.write_text(json.dumps(aries_presets + presets, indent=2) + "\n", encoding="utf-8")

# 6. Every remaining upstream identifier, in all text the build reads
#    (sources, messages, html shells, build config). Imports never use the
#    upstream package name, so module paths are unaffected.
TEXT = {".svelte", ".ts", ".js", ".mjs", ".css", ".json", ".html", ".inlang"}
for path in sorted(work.rglob("*")):
    if not path.is_file() or "node_modules" in path.parts or path.suffix not in TEXT:
        continue
    if path.name in {"package.json", "pnpm-lock.yaml"}:
        continue
    try:
        original = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        continue
    text = rename_identifiers(original)
    if text != original:
        path.write_text(text, encoding="utf-8")

# 7. Step 6 renamed the upstream id inside import paths, so rename the files
#    and folders that carry it too (deepest first, so parents move last).
for path in sorted(work.rglob("*"), key=lambda p: len(p.parts), reverse=True):
    if "node_modules" in path.parts or path.parent == work / "public":
        continue
    new_name = rename_identifiers(path.name)
    if new_name != path.name:
        path.rename(path.with_name(new_name))

print("rebrand done")

#!/usr/bin/env bash
# Builds the upstream Svelte UI (MPL-2.0, see THIRD_PARTY_NOTICES.md) into
# static files for Aries' built-in pages (aries://settings, notes, tasks,
# assist, onboarding).
#
# What it does:
#   1. copies the upstream frame sources (read-only) into a work dir
#   2. overlays Aries' page entry, Tauri shims and theme (tools/pages/overlay)
#   3. rebrands names, logos, links and ids to Aries / Adrient (rebrand.py)
#   4. installs the dependencies with pnpm and runs a vite build (relative base)
#   5. copies the result into browser/aries/resources/pages/
#
# Usage:  UI_SOURCE=/path/to/upstream/frame tools/pages/build_pages.sh
# Env:    UI_SOURCE   path to the upstream frame dir (required)
#         WORK_DIR    scratch dir for the copy (default: $TMPDIR/aries-pages-build)
#         KEEP_WORK=1 keep the work dir afterwards (default: delete it, it is large)
#
# The modified files in the work dir stay MPL-2.0; see
# browser/aries/resources/pages/NOTICE-MPL.md for where the source is.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
OUT="$ROOT/browser/aries/resources/pages"
FRAME="${UI_SOURCE:?set UI_SOURCE to the upstream frame dir}"
WORK="${WORK_DIR:-${TMPDIR:-/tmp}/aries-pages-build}"

command -v pnpm >/dev/null || { echo "pnpm is required (corepack enable)" >&2; exit 1; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }
[ -f "$FRAME/package.json" ] || { echo "upstream frame not found: $FRAME" >&2; exit 1; }

echo "==> copy frame sources to $WORK"
rm -rf "$WORK"
mkdir -p "$WORK"
# Sources only: no node_modules, no old build output, no tests (they are not
# part of a production bundle and the build refuses test modules).
(cd "$FRAME" && tar --exclude=node_modules --exclude=dist --exclude=.svelte-kit -cf - .) | (cd "$WORK" && tar -xf -)
find "$WORK/src" -type d -name tests -prune -exec rm -rf {} +

echo "==> overlay Aries entry, shims and pages"
cp -R "$HERE/overlay/." "$WORK/"

echo "==> rebrand to Aries / Adrient"
python3 "$HERE/rebrand.py" "$WORK" "$ROOT/browser/aries/resources/brand"

echo "==> install dependencies"
cd "$WORK"
# The lockfile is part of the upstream workspace root, not the frame dir; resolve
# from package.json versions (all pinned) instead.
# No dependency needs its install script for a static build; newer pnpm
# versions stop with an error on skipped scripts unless told otherwise.
pnpm install --no-frozen-lockfile --ignore-workspace --config.strict-dep-builds=false

echo "==> compile messages (paraglide)"
pnpm exec paraglide-js compile --project ./project.inlang --outdir ./src/shared/i18n --emit-ts-declarations --strategy baseLocale

echo "==> vite build"
pnpm exec vite build --config vite.aries.config.ts

echo "==> install into $OUT"
mkdir -p "$OUT"
# Keep the hand-written files (bridge, notices, command list); replace the rest.
find "$OUT" -mindepth 1 -maxdepth 1 \
  ! -name aries-bridge.js \
  -exec rm -rf {} +
cp -R "$WORK/dist/." "$OUT/"

# Plain information pages (version, flags, crashes, gpu, net-internals) and
# the PDF viewer are hand-written: copy them, then pdf.js (Apache-2.0) from npm.
echo "==> plain pages and the PDF viewer"
cp "$HERE"/static/*.html "$HERE"/static/*.js "$HERE"/static/*.css "$OUT/"
(cd "$WORK" && pnpm add --ignore-workspace pdfjs-dist@^4 >/dev/null)
mkdir -p "$OUT/pdfjs"
cp "$WORK/node_modules/pdfjs-dist/build/pdf.min.mjs" "$OUT/pdfjs/pdf.min.js"
cp "$WORK/node_modules/pdfjs-dist/build/pdf.worker.min.mjs" "$OUT/pdfjs/pdf.worker.min.js"

# The pages load the bridge as a classic script before any module.
for page in settings notes tasks assist onboarding history bookmarks library time extensions version flags crashes gpu net-internals pdf passwords; do
  [ -f "$OUT/$page.html" ] || { echo "missing built page: $page.html" >&2; exit 1; }
  grep -q "aries-bridge.js" "$OUT/$page.html" || { echo "$page.html does not load aries-bridge.js" >&2; exit 1; }
done

if [ "${KEEP_WORK:-0}" != "1" ]; then
  echo "==> remove work dir"
  rm -rf "$WORK"
fi
echo "done: $OUT"

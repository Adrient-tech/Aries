#!/bin/sh
# Aries development run, like `npm run dev`.
#
#   scripts/dev.sh [URL]
#
# Builds the dev-fast profile (only changed Aries crates rebuild), runs Aries
# with full logging, and prints where the session and crash logs are saved.
# CPU and RAM are capped so the build cannot freeze the PC.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
TARGET=${CARGO_TARGET_DIR:-"$HOME/.cache/aries-target"}
JOBS=${ARIES_JOBS:-4}

cd "$ROOT"
echo "== Building Aries (dev-fast, $JOBS jobs)"
systemd-run --user --scope -q -p CPUQuota=400% -p MemoryMax=12G --nice=10 \
    env CARGO_TARGET_DIR="$TARGET" cargo build --profile dev-fast -p aries -j "$JOBS"

echo "== Running Aries. Logs: ${XDG_CACHE_HOME:-$HOME/.cache}/aries/logs"
export RUST_BACKTRACE=1
export RUST_LOG=${RUST_LOG:-warn,aries=info}
exec "$TARGET/dev-fast/aries" "$@"

#!/bin/sh
# Runs tools/dev/probe.js in the dev build and prints the result.
#   tools/dev/probe.sh [binary]
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BIN=${1:-"${CARGO_TARGET_DIR:-$HOME/.cache/aries-target}/dev-fast/aries"}
LOGS="${XDG_CACHE_HOME:-$HOME/.cache}/aries/logs"
export ARIES_DEV_EVAL="$(cat "$ROOT/tools/dev/probe.js")"
"$BIN" 'data:text/html,<title>probe</title><h1>Aries probe</h1>' >/dev/null 2>&1 &
PID=$!
sleep "${PROBE_WAIT:-40}"
kill "$PID" 2>/dev/null || true
LOG=$(ls -t "$LOGS"/session-*.log | head -1)
grep 'dev eval' "$LOG" | tail -1 | sed 's/.*String("//; s/")})$//; s/\\"/"/g' | python3 -m json.tool

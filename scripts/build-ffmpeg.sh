#!/bin/sh
# Old name kept so existing notes and habits still work. The FFmpeg build is
# now scripts/build_ffmpeg.sh (installs through your package manager, builds
# into a per-user prefix, writes the git-ignored .aries-env). The old JOBS
# variable is still honoured.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if [ -n "${JOBS:-}" ]; then
    set -- --jobs "$JOBS" "$@"
fi
exec bash "$here/build_ffmpeg.sh" "$@"

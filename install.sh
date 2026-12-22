#!/usr/bin/env bash
# One command from a fresh clone to a built Aries:
#
#   ./install.sh
#
# Steps: system packages and Rust (scripts/install_deps.sh), FFmpeg built from
# source with the needed codecs (scripts/build_ffmpeg.sh), a dependency check
# (scripts/doctor.sh), the release build (scripts/build.sh) and, with
# --desktop, the menu entry (scripts/install_desktop.sh).
#
# Every flag is passed to each step. Run ./install.sh --dry-run first to see
# every step and command without anything being changed.
set -euo pipefail

ROOT=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"

usage() {
    cat <<'EOF'
Usage: ./install.sh [flags]

Installs everything Aries needs and builds it:
  1. system packages and the pinned Rust toolchain   (scripts/install_deps.sh)
  2. FFmpeg with decoders and encoders, LGPL only     (scripts/build_ffmpeg.sh)
  3. a check of every dependency                      (scripts/doctor.sh)
  4. cargo build --release                            (scripts/build.sh)
  5. menu entry, with --desktop                       (scripts/install_desktop.sh)

Each step can also be run alone. Sudo is used once, only to install system
packages, and only when a package is missing.

EOF
    usage_common
}

aries_parse_args "$@"

if [ "$UNINSTALL_DESKTOP" = 1 ]; then
    exec bash "$ROOT/scripts/install_desktop.sh" "$@"
fi

if [ "$(uname -s)" != Linux ]; then
    die "this installer supports Linux only"
fi
if [ "$(id -u)" = 0 ] && [ "$DRY_RUN" != 1 ]; then
    warn "running as root builds Aries as root. Run it as your normal user; it asks for sudo when needed."
    confirm "Continue as root anyway?" || exit 1
fi

say "Aries installer (jobs: $JOBS, FFmpeg prefix: $PREFIX)"
if [ "$DRY_RUN" = 1 ]; then say "Dry run: nothing will be changed."; fi

bash "$ROOT/scripts/install_deps.sh" "$@"
bash "$ROOT/scripts/build_ffmpeg.sh" "$@"

if [ "$DRY_RUN" = 1 ]; then
    step "Doctor"
    note "[dry-run] would check every dependency before the long build"
else
    bash "$ROOT/scripts/doctor.sh" "$@"
fi

bash "$ROOT/scripts/build.sh" "$@"

if [ "$DESKTOP" = 1 ]; then
    bash "$ROOT/scripts/install_desktop.sh" "$@"
fi

step "All done"
say "    Check again any time:  scripts/doctor.sh"
say "    Rebuild after changes: scripts/build.sh"

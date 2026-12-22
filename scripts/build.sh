#!/usr/bin/env bash
# Builds the Aries browser in release mode and prints where the binary is.
# Sources .aries-env (written by scripts/build_ffmpeg.sh) so cargo finds FFmpeg.
#
# Without .aries-env, FFmpeg is found through the environment variable
# FFMPEG_PKG_CONFIG_PATH (a pkg-config folder, no spaces) and FFMPEG_LINK_MODE
# (static or dynamic); with neither, the system FFmpeg is used when pkg-config
# knows it.
set -euo pipefail

# shellcheck source=lib/common.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    cat <<'EOF'
Usage: scripts/build.sh [flags]

Runs: cargo build --release -p aries -j JOBS   (and -p aries-engine with --engine)
Set ARIES_LOCKED=1 to add --locked once Cargo.lock is up to date.
Prints the path of the finished binary. The default job count is half the CPU
cores, because this workspace needs a lot of memory.

EOF
    usage_common
}

aries_parse_args "$@"

use_cargo_env
step "Build environment"
if load_env_file; then
    note "loaded $ARIES_ENV_FILE"
elif [ -n "${FFMPEG_PKG_CONFIG_PATH:-}" ]; then
    note "using FFMPEG_PKG_CONFIG_PATH from the environment"
    export FFMPEG_LINK_MODE=${FFMPEG_LINK_MODE:-static}
elif [ "$DRY_RUN" != 1 ] && command -v pkg-config >/dev/null 2>&1 && pkg-config --exists libavcodec 2>/dev/null; then
    warn "no .aries-env found; using the system FFmpeg (dynamic). Run ./install.sh or scripts/build_ffmpeg.sh for the full codec set."
    export FFMPEG_LINK_MODE=${FFMPEG_LINK_MODE:-dynamic}
elif [ "$DRY_RUN" = 1 ]; then
    note "[dry-run] no .aries-env yet; a real run would stop here unless FFmpeg is configured"
else
    die "FFmpeg is not set up. Run ./install.sh (or scripts/build_ffmpeg.sh), or export FFMPEG_PKG_CONFIG_PATH=<prefix>/lib/pkgconfig."
fi

if [ -n "${FFMPEG_PKG_CONFIG_PATH:-}" ]; then
    case "$FFMPEG_PKG_CONFIG_PATH" in
        *' '*) die "FFMPEG_PKG_CONFIG_PATH contains a space; pkg-config cannot use it: $FFMPEG_PKG_CONFIG_PATH" ;;
    esac
    if [ "$DRY_RUN" != 1 ] && [ ! -d "$FFMPEG_PKG_CONFIG_PATH" ]; then
        die "FFMPEG_PKG_CONFIG_PATH does not exist: $FFMPEG_PKG_CONFIG_PATH. Run scripts/build_ffmpeg.sh."
    fi
fi

if [ "$DRY_RUN" != 1 ]; then
    command -v cargo >/dev/null 2>&1 || die "cargo not found. Run scripts/install_deps.sh (installs rustup), or add ~/.cargo/bin to PATH."
fi

step "cargo build --release (jobs: $JOBS)"
cd "$ARIES_ROOT"
PKGS=(-p aries)
if [ "$BUILD_ENGINE" = 1 ]; then PKGS+=(-p aries-engine); fi
# The first build after new crates were added has to update Cargo.lock, so
# --locked is opt-in (ARIES_LOCKED=1).
run nice -n 10 cargo build --release ${ARIES_LOCKED:+--locked} "${PKGS[@]}" -j "$JOBS"

TARGET_DIR=${CARGO_TARGET_DIR:-$ARIES_ROOT/target}
case "$TARGET_DIR" in
    /*) ;;
    *) TARGET_DIR=$ARIES_ROOT/$TARGET_DIR ;;
esac
BIN=$TARGET_DIR/release/aries
if [ "$DRY_RUN" != 1 ] && [ ! -x "$BIN" ]; then
    die "the build finished but $BIN was not found"
fi

step "Done"
say "    Aries binary: $BIN"
if [ "$BUILD_ENGINE" = 1 ]; then
    say "    Engine tool:  $TARGET_DIR/release/aries-engine"
fi
say "    Run it:       \"$BIN\""
say "    Menu entry:   scripts/install_desktop.sh   (add --set-default for the default browser)"

if [ "$WITH_FONTS" = 1 ]; then
    step "Fallback fonts"
    run "$ARIES_ROOT/scripts/install-fallback-fonts.sh"
fi

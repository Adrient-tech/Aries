#!/usr/bin/env bash
# Checks every dependency the Aries build needs and prints what is missing,
# with the package to install on your distribution. Changes nothing.
# Exit code 0: nothing required is missing. 1: something required is missing
# (with --strict, also something optional).
set -euo pipefail

# shellcheck source=lib/common.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/lib/common.sh"
# shellcheck source=lib/packages.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/lib/packages.sh"

usage() {
    cat <<'EOF'
Usage: scripts/doctor.sh [--strict] [--with-openh264] [--with-svtav1] [--with-node]

Checks commands, libraries, the Rust toolchain, FFmpeg and machine resources.
Changes nothing and installs nothing.

EOF
    usage_common
}

aries_parse_args "$@"

if [ "$DRY_RUN" = 1 ]; then
    step "Doctor (dry run)"
    note "[dry-run] would check every row of the package table, the Rust toolchain, FFmpeg and memory and disk space"
    exit 0
fi

detect_pm
use_cargo_env

REQ_MISSING=()
OPT_MISSING=()
WARNINGS=0

ok() { printf '  [ok]       %s\n' "$*"; }
bad() { printf '  [MISSING]  %s\n' "$*"; }
meh() { printf '  [optional] %s\n' "$*"; }
wrn() {
    printf '  [warning]  %s\n' "$*"
    WARNINGS=$((WARNINGS + 1))
}

step "System ($PM, distribution: $DISTRO_NAME)"
arch=$(uname -m)
if [ "$arch" = x86_64 ]; then
    ok "CPU architecture x86_64"
else
    wrn "CPU architecture $arch: the link flags in .cargo/config.toml are tuned for x86_64 only"
fi
if mem_kb=$(awk '/MemAvailable/ {print $2}' /proc/meminfo 2>/dev/null) && [ -n "$mem_kb" ]; then
    mem_gb=$((mem_kb / 1024 / 1024))
    if [ "$mem_gb" -ge 8 ]; then
        ok "free memory about ${mem_gb} GB"
    else
        wrn "free memory about ${mem_gb} GB; a release build can need more. Close other programs and use --jobs 1 or 2."
    fi
fi
free_kb=$(df -Pk "$ARIES_ROOT" | awk 'NR==2 {print $4}')
free_gb=$((free_kb / 1024 / 1024))
if [ "$free_gb" -ge 20 ]; then
    ok "free disk space where the project lives: about ${free_gb} GB"
else
    wrn "free disk space where the project lives: about ${free_gb} GB; target/ grows to many gigabytes (20 GB or more advised)"
fi
case "$ARIES_ROOT" in
    *' '*) ok "project path contains spaces ($ARIES_ROOT); the scripts handle that, FFmpeg lives elsewhere" ;;
esac

step "Commands and libraries"
while IFS= read -r row; do
    [ -n "$row" ] || continue
    parse_row "$row"
    level_wanted "$ROW_LEVEL" || continue
    [ "$ROW_CHECK" != none ] || continue
    pkgname=$ROW_PKG
    [ "$pkgname" != - ] || pkgname="(no package name for $PM)"
    if check_ok "$ROW_CHECK"; then
        ok "$ROW_CHECK"
    elif [ "$ROW_LEVEL" = req ]; then
        bad "$ROW_CHECK: $ROW_WHY. Package: $pkgname"
        REQ_MISSING+=("$pkgname")
    else
        meh "$ROW_CHECK: $ROW_WHY. Package: $pkgname"
        OPT_MISSING+=("$pkgname")
    fi
done <<<"$PKG_TABLE"

step "Rust toolchain"
tc=$(toolchain_version)
if command -v rustup >/dev/null 2>&1; then
    ok "rustup: $(command -v rustup)"
    if rustup toolchain list 2>/dev/null | grep -q "^$tc"; then
        ok "toolchain $tc is installed"
    else
        bad "toolchain $tc is not installed (scripts/install_deps.sh installs it)"
        REQ_MISSING+=("rust toolchain $tc")
    fi
elif command -v rustc >/dev/null 2>&1; then
    have=$(rustc --version | awk '{print $2}')
    if [ "$have" = "$tc" ]; then
        ok "rustc $have (no rustup)"
    else
        wrn "rustc $have is not the pinned $tc and rustup is missing"
    fi
else
    bad "rustup and rustc are missing (scripts/install_deps.sh installs them)"
    REQ_MISSING+=("rustup")
fi

step "FFmpeg"
if load_env_file; then
    ok "environment file: $ARIES_ENV_FILE"
    case "${ARIES_FFMPEG_MODE:-}" in
        static)
            pc=${FFMPEG_PKG_CONFIG_PATH:-}
            if [ -n "$pc" ] && PKG_CONFIG_PATH=$pc pkg-config --exists libavcodec 2>/dev/null; then
                ok "own build: libavcodec $(PKG_CONFIG_PATH=$pc pkg-config --modversion libavcodec) in ${ARIES_FFMPEG_PREFIX:-$pc}"
                lib=${ARIES_FFMPEG_PREFIX:-}/lib/libavcodec.a
                if [ -f "$lib" ]; then
                    for name in libvpx libaom-av1 libopus libdav1d; do
                        if grep -aq "$name" "$lib"; then ok "codec present: $name"; else bad "codec missing in the built FFmpeg: $name (rebuild with scripts/build_ffmpeg.sh --force-ffmpeg)"; REQ_MISSING+=("ffmpeg:$name"); fi
                    done
                    for name in libvorbis libmp3lame libsvtav1 libopenh264; do
                        if grep -aq "$name" "$lib"; then ok "codec present: $name"; else meh "codec not built in: $name"; fi
                    done
                fi
                build_note=${ARIES_FFMPEG_PREFIX:-}/aries-ffmpeg-build.txt
                if [ -f "$build_note" ] && grep -Eq -- '--enable-(gpl|nonfree|version3)' "$build_note"; then
                    bad "this FFmpeg was configured with a GPL or nonfree option; rebuild it with scripts/build_ffmpeg.sh --force-ffmpeg"
                    REQ_MISSING+=("lgpl-only ffmpeg")
                elif [ -f "$build_note" ]; then
                    ok "FFmpeg licence: LGPL only"
                fi
            else
                bad "FFMPEG_PKG_CONFIG_PATH ($pc) has no libavcodec.pc. Run scripts/build_ffmpeg.sh."
                REQ_MISSING+=("ffmpeg build")
            fi
            ;;
        system)
            if command -v pkg-config >/dev/null 2>&1 && pkg-config --exists libavcodec 2>/dev/null; then
                ver=$(pkg-config --modversion libavcodec)
                if [ "${ver%%.*}" -ge 62 ]; then
                    ok "system libavcodec $ver"
                else
                    bad "system libavcodec $ver is too old; Aries needs FFmpeg 8.1 (libavcodec 62 or newer)"
                    REQ_MISSING+=("newer system ffmpeg")
                fi
            else
                bad "the system FFmpeg development files are missing"
                REQ_MISSING+=("system ffmpeg")
            fi
            ;;
        *) wrn "$ARIES_ENV_FILE has no ARIES_FFMPEG_MODE; rerun scripts/build_ffmpeg.sh" ;;
    esac
elif [ -n "${FFMPEG_PKG_CONFIG_PATH:-}" ]; then
    ok "FFMPEG_PKG_CONFIG_PATH is set in the environment: $FFMPEG_PKG_CONFIG_PATH"
else
    bad "no .aries-env and no FFMPEG_PKG_CONFIG_PATH. Run scripts/build_ffmpeg.sh (or ./install.sh)."
    REQ_MISSING+=("ffmpeg setup")
fi

step "Summary"
if [ "${#REQ_MISSING[@]}" -eq 0 ]; then
    say "  Nothing required is missing."
else
    say "  Required items missing: ${#REQ_MISSING[@]}"
    say "  Fix with: scripts/install_deps.sh   (and scripts/build_ffmpeg.sh for FFmpeg)"
fi
if [ "${#OPT_MISSING[@]}" -gt 0 ]; then
    say "  Optional items missing: ${#OPT_MISSING[@]} (some features are lost; see the lines above)"
fi
if [ "$WARNINGS" -gt 0 ]; then
    say "  Warnings: $WARNINGS"
fi

if [ "${#REQ_MISSING[@]}" -gt 0 ]; then exit 1; fi
if [ "$STRICT" = 1 ] && [ "${#OPT_MISSING[@]}" -gt 0 ]; then exit 1; fi
exit 0

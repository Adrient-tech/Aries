# shellcheck shell=bash
# Shared helpers for install.sh and the scripts in scripts/ (install_deps.sh,
# build_ffmpeg.sh, doctor.sh, build.sh, install_desktop.sh). Source this file;
# do not run it.
#
# Every script accepts the same flag set (see usage_common) so install.sh can
# pass its own arguments to each step unchanged. A flag that a step does not
# use is ignored by that step.

if [ -n "${ARIES_COMMON_LOADED:-}" ]; then return 0; fi
ARIES_COMMON_LOADED=1

ARIES_ROOT=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
ARIES_ENV_FILE=${ARIES_ENV_FILE:-$ARIES_ROOT/.aries-env}

# Defaults. aries_parse_args overwrites them.
YES=0
DRY_RUN=0
JOBS=${ARIES_JOBS:-}
PREFIX=${ARIES_FFMPEG_PREFIX:-}
BUILD_FFMPEG=1
FORCE_FFMPEG=0
INSTALL_DEPS=1
INSTALL_RUST=1
WITH_OPENH264=0
WITH_SVTAV1=0
WITH_NODE=0
WITH_FONTS=0
BUILD_ENGINE=0
DESKTOP=0
SET_DEFAULT=0
UNINSTALL_DESKTOP=0
INSTALL_PREFIX=
STRICT=0

# ---------------------------------------------------------------- messages

say() { printf '%s\n' "$*"; }
step() { printf '\n==> %s\n' "$*"; }
note() { printf '    %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# Prints the command and, unless --dry-run, runs it.
run() {
    if [ "$DRY_RUN" = 1 ]; then
        printf '    [dry-run] '
        printf '%q ' "$@"
        printf '\n'
        return 0
    fi
    "$@"
}

# Runs a command as root: directly when already root, through sudo otherwise.
as_root() {
    if [ "$(id -u)" = 0 ]; then
        run "$@"
    else
        run sudo "$@"
    fi
}

# Asks a yes/no question. --yes and --dry-run answer yes.
confirm() {
    if [ "$YES" = 1 ] || [ "$DRY_RUN" = 1 ]; then return 0; fi
    if [ ! -t 0 ]; then
        die "$1 (not an interactive terminal; run again with --yes to accept)"
    fi
    local answer
    printf '%s [y/N] ' "$1"
    read -r answer || answer=n
    case "$answer" in
        y | Y | yes | YES) return 0 ;;
        *) return 1 ;;
    esac
}

# ------------------------------------------------------------------- flags

usage_common() {
    cat <<'EOF'
Flags (every script accepts all of them; a script ignores flags it does not use):
  -y, --yes               answer yes to every question (needed without a terminal)
  -n, --dry-run           print every step and command, run nothing
  -j, --jobs N            parallel jobs for make and cargo (default: half the CPU cores)
      --prefix DIR        FFmpeg install prefix (default: ~/.local/share/aries/ffmpeg;
                          must not contain spaces)
      --no-ffmpeg-build   do not build FFmpeg; use the system FFmpeg (8.1 or newer)
      --force-ffmpeg      rebuild FFmpeg even when the installed build is current
      --no-deps           skip the system packages (you installed them yourself)
      --no-rust           skip rustup and the pinned toolchain
      --with-openh264     also build the H.264 encoder (libopenh264, BSD licence)
      --with-svtav1       also build the SVT-AV1 encoder (BSD licence)
      --with-node         also install Node.js (only for rebuilding the built-in pages)
      --with-fonts        also download the fallback fonts after the build
      --engine            also build aries-engine
      --desktop           add the menu entry and icons after the build
      --set-default       make Aries the default web browser (implies --desktop)
      --install-prefix D  where --desktop installs (default: ~/.local)
      --uninstall-desktop remove the menu entry and installed files
      --strict            doctor: treat missing optional items as failures
  -h, --help              show this help
EOF
}

need_value() {
    # $1 = flag name, $2 = remaining argument count
    [ "$2" -ge 2 ] || die "$1 needs a value (try --help)"
}

# Usage: aries_parse_args "$@". Each script defines its own usage() before
# calling this, and --help prints it.
aries_parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            -y | --yes) YES=1 ;;
            -n | --dry-run) DRY_RUN=1 ;;
            -j | --jobs)
                need_value "$1" "$#"
                JOBS=$2
                shift
                ;;
            --jobs=*) JOBS=${1#*=} ;;
            --prefix)
                need_value "$1" "$#"
                PREFIX=$2
                shift
                ;;
            --prefix=*) PREFIX=${1#*=} ;;
            --no-ffmpeg-build) BUILD_FFMPEG=0 ;;
            --force-ffmpeg) FORCE_FFMPEG=1 ;;
            --no-deps) INSTALL_DEPS=0 ;;
            --no-rust) INSTALL_RUST=0 ;;
            --with-openh264) WITH_OPENH264=1 ;;
            --with-svtav1) WITH_SVTAV1=1 ;;
            --with-node) WITH_NODE=1 ;;
            --with-fonts) WITH_FONTS=1 ;;
            --engine) BUILD_ENGINE=1 ;;
            --desktop) DESKTOP=1 ;;
            --set-default)
                DESKTOP=1
                SET_DEFAULT=1
                ;;
            --install-prefix)
                need_value "$1" "$#"
                INSTALL_PREFIX=$2
                shift
                ;;
            --install-prefix=*) INSTALL_PREFIX=${1#*=} ;;
            --uninstall-desktop) UNINSTALL_DESKTOP=1 ;;
            --strict) STRICT=1 ;;
            -h | --help)
                usage
                exit 0
                ;;
            *) die "unknown option: $1 (try --help)" ;;
        esac
        shift
    done

    if [ -z "$JOBS" ]; then
        JOBS=$(default_jobs)
    fi
    case "$JOBS" in
        '' | *[!0-9]* | 0) die "--jobs must be a whole number of 1 or more (got '$JOBS')" ;;
    esac
    if [ -z "$PREFIX" ]; then
        PREFIX=${XDG_DATA_HOME:-$HOME/.local/share}/aries/ffmpeg
    fi
    case "$PREFIX" in
        /*) ;;
        *) PREFIX=$PWD/$PREFIX ;;
    esac
    case "$PREFIX" in
        *' '*) die "the FFmpeg prefix must not contain spaces (pkg-config cannot pass such paths): $PREFIX" ;;
    esac
}

# Half the CPU cores, at least 1. A release build of this workspace is memory
# hungry, so the default stays low on purpose.
default_jobs() {
    local cores half
    cores=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 2)
    half=$((cores / 2))
    [ "$half" -ge 1 ] || half=1
    printf '%s' "$half"
}

# ------------------------------------------------------------- environment

# Puts rustup's cargo on PATH when it is installed in the default place.
use_cargo_env() {
    local cargo_home=${CARGO_HOME:-$HOME/.cargo}
    if [ -f "$cargo_home/env" ]; then
        # shellcheck disable=SC1091
        . "$cargo_home/env"
    elif [ -d "$cargo_home/bin" ]; then
        case ":$PATH:" in
            *":$cargo_home/bin:"*) ;;
            *) PATH=$cargo_home/bin:$PATH ;;
        esac
    fi
    export PATH
}

# Loads the generated environment file when present.
load_env_file() {
    if [ -f "$ARIES_ENV_FILE" ]; then
        # shellcheck disable=SC1090
        . "$ARIES_ENV_FILE"
        return 0
    fi
    return 1
}

# Writes the generated environment file. $1 = static (own FFmpeg build in $2)
# or system.
write_env_file() {
    local mode=$1 prefix=${2:-} tmp
    local content
    content="# Generated by scripts/build_ffmpeg.sh on this machine. Not tracked by git.
# Sourced by scripts/build.sh. To build by hand: . ./.aries-env && cargo build --release -p aries
export ARIES_FFMPEG_MODE=\"$mode\"
case \":\$PATH:\" in
    *\":\${CARGO_HOME:-\$HOME/.cargo}/bin:\"*) ;;
    *) export PATH=\"\${CARGO_HOME:-\$HOME/.cargo}/bin:\$PATH\" ;;
esac"
    if [ "$mode" = static ]; then
        content="$content
export FFMPEG_PKG_CONFIG_PATH=\"$prefix/lib/pkgconfig\"
export FFMPEG_LINK_MODE=\"static\"
export ARIES_FFMPEG_PREFIX=\"$prefix\""
    else
        content="$content
unset FFMPEG_PKG_CONFIG_PATH
export FFMPEG_LINK_MODE=\"dynamic\""
    fi
    if [ "$DRY_RUN" = 1 ]; then
        note "[dry-run] would write $ARIES_ENV_FILE:"
        printf '%s\n' "$content" | sed 's/^/        | /'
        return 0
    fi
    tmp=$ARIES_ENV_FILE.tmp.$$
    printf '%s\n' "$content" >"$tmp"
    mv -f "$tmp" "$ARIES_ENV_FILE"
    note "wrote $ARIES_ENV_FILE"
}

# ------------------------------------------------------------------ distro

# Sets PM to apt, dnf, pacman or zypper.
detect_pm() {
    local id='' like=''
    if [ -r /etc/os-release ]; then
        id=$(. /etc/os-release && printf '%s' "${ID:-}")
        like=$(. /etc/os-release && printf '%s' "${ID_LIKE:-}")
    fi
    PM=''
    case " $id $like " in
        *" debian "* | *" ubuntu "*) PM=apt ;;
        *" fedora "* | *" rhel "* | *" centos "*) PM=dnf ;;
        *" arch "*) PM=pacman ;;
        *" suse "* | *" opensuse "* | *" sles "*) PM=zypper ;;
    esac
    if [ -z "$PM" ]; then
        if command -v apt-get >/dev/null 2>&1; then
            PM=apt
        elif command -v dnf >/dev/null 2>&1; then
            PM=dnf
        elif command -v pacman >/dev/null 2>&1; then
            PM=pacman
        elif command -v zypper >/dev/null 2>&1; then
            PM=zypper
        else
            die "no supported package manager found (apt, dnf, pacman or zypper). Install the packages listed in docs/BUILD.md by hand and run again with --no-deps."
        fi
    fi
    DISTRO_NAME=${id:-unknown}
}

# ------------------------------------------------------------ toolchain info

# Prints the toolchain named in rust-toolchain (or rust-toolchain.toml).
toolchain_version() {
    local f=$ARIES_ROOT/rust-toolchain ch=''
    [ -f "$f" ] || f=$ARIES_ROOT/rust-toolchain.toml
    if [ ! -f "$f" ]; then
        printf 'stable'
        return 0
    fi
    ch=$(sed -n 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$f" | head -n1)
    if [ -z "$ch" ]; then
        ch=$(grep -v '^[[:space:]]*\(#\|$\)' "$f" | head -n1 | tr -d '[:space:]')
    fi
    case "$ch" in
        '' | '['*) ch=stable ;;
    esac
    printf '%s' "$ch"
}

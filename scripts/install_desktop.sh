#!/usr/bin/env bash
# Adds Aries to the application menu (binary, resources, icons, desktop entry,
# URL handlers). It reuses scripts/install.sh, which does the actual work.
#
#   scripts/install_desktop.sh                   # install under ~/.local
#   scripts/install_desktop.sh --set-default     # also make Aries the default browser
#   scripts/install_desktop.sh --uninstall-desktop
#   scripts/install_desktop.sh --install-prefix /opt/aries
#
# Nothing needs root with the default prefix. A system prefix such as /usr/local
# needs write access to it, and the script then asks to use sudo once.
set -euo pipefail

# shellcheck source=lib/common.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    cat <<'EOF'
Usage: scripts/install_desktop.sh [flags]

Installs the built browser (target/release/aries) with its resources, icons and
menu entry. Make Aries the default browser with --set-default. Remove everything
this installed with --uninstall-desktop (your profile and settings are kept).

EOF
    usage_common
}

aries_parse_args "$@"

PREFIX_DIR=${INSTALL_PREFIX:-$HOME/.local}
INSTALLER=$ARIES_ROOT/scripts/install.sh
[ -f "$INSTALLER" ] || die "missing $INSTALLER"

AS=()
if [ "$UNINSTALL_DESKTOP" = 1 ]; then
    step "Removing the Aries menu entry from $PREFIX_DIR"
    ARGS=(--prefix "$PREFIX_DIR" --uninstall)
else
    TARGET_DIR=${CARGO_TARGET_DIR:-$ARIES_ROOT/target}
    case "$TARGET_DIR" in
        /*) ;;
        *) TARGET_DIR=$ARIES_ROOT/$TARGET_DIR ;;
    esac
    BIN=$TARGET_DIR/release/aries
    if [ "$DRY_RUN" != 1 ] && [ ! -f "$BIN" ]; then
        die "no built browser at $BIN. Run scripts/build.sh first."
    fi
    step "Installing Aries into $PREFIX_DIR"
    ARGS=(--prefix "$PREFIX_DIR" --binary "$BIN")
    if [ "$SET_DEFAULT" = 1 ]; then
        note "Aries will be registered as the default web browser for http, https and html."
        ARGS+=(--set-default)
    else
        note "Aries will be selectable as a browser. Add --set-default to make it the default."
    fi
fi

# A prefix the current user cannot write to needs root, once.
probe=$PREFIX_DIR
while [ ! -e "$probe" ] && [ "$probe" != / ]; do probe=$(dirname -- "$probe"); done
if [ "$DRY_RUN" != 1 ] && [ ! -w "$probe" ]; then
    note "$PREFIX_DIR is not writable by you; the installer will run with sudo."
    command -v sudo >/dev/null 2>&1 || die "sudo is missing and $PREFIX_DIR is not writable. Use --install-prefix with a folder you own."
    confirm "Run the installer with sudo?" || die "stopped by you"
    AS=(sudo)
fi

run ${AS[@]+"${AS[@]}"} sh "$INSTALLER" "${ARGS[@]}"

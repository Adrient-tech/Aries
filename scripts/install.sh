#!/bin/sh
# Install the Aries browser: binary, resources, icons, desktop entry, URL handlers.
#
# Usage: scripts/install.sh [options]
#   --binary PATH     built aries binary (default: ./aries next to this script's
#                     project, else target/release/aries)
#   --resources DIR   resources folder (default: browser/aries/resources)
#   --prefix DIR      install under DIR (default: ~/.local)
#   --system          shortcut for --prefix /usr/local (needs write access)
#   --set-default     also make Aries the default web browser (xdg-settings)
#   --uninstall       remove what this script installed
#
# Layout: PREFIX/bin/aries, PREFIX/share/aries/resources/ (where the binary
# looks for them), PREFIX/share/applications/org.adrient.aries.desktop,
# PREFIX/share/icons/hicolor/*/apps/org.adrient.aries.png.
# The previous release-download installer for the headless engine is
# scripts/install-engine.sh.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ID=org.adrient.aries
PREFIX=${HOME:?HOME is not set}/.local
BIN=
RES=
SET_DEFAULT=0
UNINSTALL=0

fail() {
    printf 'aries installer: %s\n' "$*" >&2
    exit 1
}

while [ $# -gt 0 ]; do
    case "$1" in
        --binary) [ $# -ge 2 ] || fail "--binary needs a value"; BIN=$2; shift 2 ;;
        --resources) [ $# -ge 2 ] || fail "--resources needs a value"; RES=$2; shift 2 ;;
        --prefix) [ $# -ge 2 ] || fail "--prefix needs a value"; PREFIX=$2; shift 2 ;;
        --system) PREFIX=/usr/local; shift ;;
        --set-default) SET_DEFAULT=1; shift ;;
        --uninstall) UNINSTALL=1; shift ;;
        -h | --help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) fail "unknown option: $1" ;;
    esac
done

DEST_BIN="$PREFIX/bin/aries"
DEST_RES="$PREFIX/share/aries/resources"
DEST_APPS="$PREFIX/share/applications"
DEST_ICONS="$PREFIX/share/icons/hicolor"
DEST_META="$PREFIX/share/metainfo"

refresh_caches() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$DEST_APPS" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -f "$DEST_ICONS" >/dev/null 2>&1 || true
    fi
}

if [ "$UNINSTALL" = 1 ]; then
    rm -f "$DEST_BIN" "$DEST_APPS/$ID.desktop" "$DEST_META/$ID.metainfo.xml"
    for size in 16 32 48 64 128 180 192 256 512; do
        rm -f "$DEST_ICONS/${size}x${size}/apps/$ID.png"
    done
    # Only the folder this script created; user data in ~/.config and ~/.local/share/aries stays.
    rm -rf "$DEST_RES"
    rmdir "$PREFIX/share/aries" 2>/dev/null || true
    refresh_caches
    printf 'Aries removed from %s (your profile and settings were kept).\n' "$PREFIX"
    exit 0
fi

if [ -z "$BIN" ]; then
    for candidate in "$ROOT/aries" "$ROOT/target/release/aries"; do
        if [ -f "$candidate" ]; then BIN=$candidate; break; fi
    done
fi
[ -n "$BIN" ] && [ -f "$BIN" ] || fail "no aries binary found; build it or pass --binary PATH"
[ -n "$RES" ] || RES="$ROOT/browser/aries/resources"
[ -d "$RES" ] || fail "resources folder not found: $RES"
[ -f "$RES/brand/aries-128.png" ] || fail "resources look incomplete (no brand/aries-128.png in $RES)"
TEMPLATE="$ROOT/packaging/linux/$ID.desktop.in"
[ -f "$TEMPLATE" ] || fail "missing $TEMPLATE"

mkdir -p "$PREFIX/bin" "$DEST_APPS" "$DEST_META" "$PREFIX/share/aries"

# Binary: write beside the target, then rename, so a running Aries is not cut off.
install -m 0755 "$BIN" "$PREFIX/bin/.aries.install.$$"
mv -f "$PREFIX/bin/.aries.install.$$" "$DEST_BIN"

# Resources: copy to a fresh folder, then swap it in.
rm -rf "$DEST_RES.new"
cp -R "$RES" "$DEST_RES.new"
rm -rf "$DEST_RES"
mv "$DEST_RES.new" "$DEST_RES"

for size in 16 32 48 64 128 180 192 256 512; do
    if [ -f "$RES/brand/aries-$size.png" ]; then
        mkdir -p "$DEST_ICONS/${size}x${size}/apps"
        cp "$RES/brand/aries-$size.png" "$DEST_ICONS/${size}x${size}/apps/$ID.png"
    fi
done

# Desktop entry: Exec holds the absolute binary path. The path is quoted for the
# Exec key and escaped for sed's replacement text.
quoted=$(printf '%s' "$DEST_BIN" | sed 's/[\\"`$]/\\&/g')
escaped=$(printf '"%s"' "$quoted" | sed 's/[&|\\]/\\&/g')
sed "s|@EXEC@|$escaped|" "$TEMPLATE" >"$DEST_APPS/$ID.desktop"
chmod 0644 "$DEST_APPS/$ID.desktop"
if [ -f "$ROOT/packaging/linux/$ID.metainfo.xml" ]; then
    cp "$ROOT/packaging/linux/$ID.metainfo.xml" "$DEST_META/$ID.metainfo.xml"
fi
refresh_caches

# Default browser registration. Without --set-default the entry only becomes
# selectable; the person can pick it in Aries settings or the desktop settings.
if [ "$SET_DEFAULT" = 1 ]; then
    if command -v xdg-settings >/dev/null 2>&1; then
        xdg-settings set default-web-browser "$ID.desktop" || printf 'xdg-settings could not set the default browser.\n' >&2
    fi
    if command -v xdg-mime >/dev/null 2>&1; then
        for type in x-scheme-handler/http x-scheme-handler/https text/html application/xhtml+xml; do
            xdg-mime default "$ID.desktop" "$type" || true
        done
    fi
fi

printf 'Installed Aries to %s\n' "$PREFIX"
case ":${PATH:-}:" in
    *":$PREFIX/bin:"*) ;;
    *) printf 'Add %s/bin to PATH to run "aries" from a terminal.\n' "$PREFIX" ;;
esac

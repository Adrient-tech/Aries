#!/bin/sh
# Add Aries to the Linux app menu for the current user: icons and a .desktop entry.
# Usage: scripts/install-linux-desktop.sh [path-to-aries-binary]
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BIN=${1:-"$ROOT/target/release/aries"}
BRAND="$ROOT/browser/aries/resources/brand"
DATA=${XDG_DATA_HOME:-"$HOME/.local/share"}

for size in 16 32 48 64 128 180 192 256 512; do
    mkdir -p "$DATA/icons/hicolor/${size}x${size}/apps"
    cp "$BRAND/aries-$size.png" "$DATA/icons/hicolor/${size}x${size}/apps/org.adrient.aries.png"
done
rm -f "$DATA/icons/hicolor/scalable/apps/org.adrient.aries.svg"

mkdir -p "$DATA/applications"
cat > "$DATA/applications/org.adrient.aries.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Aries
GenericName=Web Browser
Comment=The AI Browser that Thinks Ahead, by Adrient
Exec="$BIN" %U
Icon=org.adrient.aries
Terminal=false
Categories=Network;WebBrowser;
MimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;
StartupWMClass=org.adrient.aries
EOF

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$DATA/applications" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q "$DATA/icons/hicolor" || true
echo "Aries added to the app menu."

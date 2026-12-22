# shellcheck shell=bash
# The system package table. scripts/install_deps.sh installs from it and
# scripts/doctor.sh checks against it, so the two never disagree.
#
# Row format (fields split on |):
#   check | apt package | dnf package | pacman package | zypper package | level | why
#
# check:  cmd:NAME     a command on PATH
#         mod:NAME     a pkg-config module
#         hdr:PATH     a C header the compiler can find
#         libclang     libclang shared library (bindgen)
#         none         no automatic check (decided by the package manager)
# level:  req          the build fails without it
#         opt          a feature or a speed-up is lost without it
#         feat:NAME    only wanted with a flag (openh264, svtav1, node)
# A "-" means this distro has no such package (or it is not needed there).

# shellcheck disable=SC2034
PKG_TABLE=$(
    cat <<'EOF'
cmd:cc|build-essential|gcc|gcc|gcc|req|C compiler (AWS-LC, SQLite, libcurl, V8 bridge, FFmpeg)
cmd:c++|build-essential|gcc-c++|gcc|gcc-c++|req|C++ compiler (V8 bridge, Opus)
cmd:make|build-essential|make|make|make|req|FFmpeg and C dependencies
cmd:pkg-config|pkg-config|pkgconf-pkg-config|pkgconf|pkg-config|req|finds the system libraries
cmd:cmake|cmake|cmake|cmake|cmake|req|AWS-LC, libopus bindings
cmd:nasm|nasm|nasm|nasm|nasm|req|assembly for FFmpeg and codecs
cmd:perl|perl|perl|perl|perl|req|AWS-LC build scripts
cmd:clang|clang|clang|clang|clang|req|C compiler for bindgen and the V8 bridge
cmd:ld.lld|lld|lld|lld|lld|req|linker (.cargo/config.toml uses --icf=safe)
libclang|libclang-dev|clang-devel|clang|clang-devel|req|bindgen (FFmpeg and V8 bindings)
cmd:git|git|git|git|git|req|git dependencies in Cargo.toml
cmd:curl|curl|curl|curl|curl|req|downloads (rustup, FFmpeg source, prebuilt V8)
cmd:python3|python3|python3|python|python3|req|build and page tools
cmd:tar|tar|tar|tar|tar|req|unpacking sources
cmd:xz|xz-utils|xz|xz|xz|req|FFmpeg source archive
mod:openssl|libssl-dev|openssl-devel|openssl|libopenssl-devel|req|some crates look for system TLS headers
mod:libcurl|libcurl4-openssl-dev|libcurl-devel|curl|libcurl-devel|opt|libcurl headers (the build also has a bundled copy)
mod:zlib|zlib1g-dev|zlib-devel|zlib|zlib-devel|opt|zlib headers
mod:sqlite3|libsqlite3-dev|sqlite-devel|sqlite|sqlite3-devel|opt|SQLite headers (the build also has a bundled copy)
mod:fontconfig|libfontconfig1-dev|fontconfig-devel|fontconfig|fontconfig-devel|req|font lookup
mod:freetype2|libfreetype6-dev|freetype-devel|freetype2|freetype2-devel|req|font rendering
mod:wayland-client|libwayland-dev|wayland-devel|wayland|wayland-devel|req|Wayland window
mod:xkbcommon|libxkbcommon-dev|libxkbcommon-devel|libxkbcommon|libxkbcommon-devel|req|keyboard layouts
mod:xkbcommon-x11|libxkbcommon-x11-dev|libxkbcommon-x11-devel|libxkbcommon-x11|libxkbcommon-x11-devel|req|keyboard layouts on X11
mod:xcb|libxcb1-dev|libxcb-devel|libxcb|libxcb-devel|req|X11 window
mod:x11|libx11-dev|libX11-devel|libx11|libX11-devel|req|X11 window
mod:x11-xcb|libx11-xcb-dev|libX11-devel|libx11|libX11-devel|opt|X11 and XCB bridge
mod:xcb-xkb|libxcb-xkb-dev|libxcb-devel|libxcb|libxcb-devel|opt|X11 keyboard extension
mod:xcb-render|libxcb-render0-dev|libxcb-devel|libxcb|libxcb-devel|opt|X11 render extension
mod:xcb-shape|libxcb-shape0-dev|libxcb-devel|libxcb|libxcb-devel|opt|X11 shape extension
mod:xcb-xfixes|libxcb-xfixes0-dev|libxcb-devel|libxcb|libxcb-devel|opt|X11 xfixes extension
mod:xcb-randr|libxcb-randr0-dev|libxcb-devel|libxcb|libxcb-devel|opt|X11 monitor information
mod:xcursor|libxcursor-dev|libXcursor-devel|libxcursor|libXcursor-devel|opt|X11 cursors
mod:xi|libxi-dev|libXi-devel|libxi|libXi-devel|opt|X11 input
mod:xrandr|libxrandr-dev|libXrandr-devel|libxrandr|libXrandr-devel|opt|X11 monitor setup
mod:vulkan|libvulkan-dev|vulkan-loader-devel|vulkan-icd-loader|vulkan-devel|opt|Vulkan loader for GPU painting
none|mesa-vulkan-drivers|mesa-vulkan-drivers|-|-|opt|Vulkan driver for Intel and AMD GPUs (Arch: install vulkan-intel or vulkan-radeon)
mod:egl|libegl-dev|mesa-libEGL-devel|libglvnd|Mesa-libEGL-devel|opt|EGL for GPU painting
mod:gbm|libgbm-dev|mesa-libgbm-devel|mesa|Mesa-libgbm-devel|opt|GPU buffers
mod:alsa|libasound2-dev|alsa-lib-devel|alsa-lib|alsa-devel|req|sound output (default linux-audio feature)
mod:libpulse-simple|libpulse-dev|pulseaudio-libs-devel|libpulse|libpulse-devel|opt|PulseAudio and PipeWire-pulse sound
mod:libpipewire-0.3|libpipewire-0.3-dev|pipewire-devel|pipewire|pipewire-devel|opt|screen sharing (screen-share feature)
mod:libspa-0.2|libspa-0.2-dev|pipewire-devel|pipewire|pipewire-devel|opt|screen sharing (screen-share feature)
mod:dbus-1|libdbus-1-dev|dbus-devel|dbus|dbus-1-devel|opt|D-Bus (notifications, portals)
mod:libudev|libudev-dev|systemd-devel|systemd-libs|libudev-devel|opt|device lookup
mod:libv4l2|libv4l-dev|libv4l-devel|v4l-utils|libv4l-devel|opt|camera input (Video4Linux)
mod:libva|libva-dev|libva-devel|libva|libva-devel|req|VA-API hardware video decoding in FFmpeg
mod:libva-drm|libva-dev|libva-devel|libva|libva-devel|req|VA-API over DRM in FFmpeg
mod:libdrm|libdrm-dev|libdrm-devel|libdrm|libdrm-devel|req|DRM headers for FFmpeg VA-API
mod:dav1d|libdav1d-dev|dav1d-devel|dav1d|dav1d-devel|req|AV1 decoder
mod:vpx|libvpx-dev|libvpx-devel|libvpx|libvpx-devel|req|VP8 and VP9 decoder and encoder
mod:aom|libaom-dev|libaom-devel|aom|aom-devel|req|AV1 encoder
mod:opus|libopus-dev|opus-devel|opus|libopus-devel|req|Opus encoder
mod:libwebp|libwebp-dev|libwebp-devel|libwebp|libwebp-devel|req|WebP encoder
mod:vorbisenc|libvorbis-dev|libvorbis-devel|libvorbis|libvorbis-devel|opt|Vorbis encoder
hdr:lame/lame.h|libmp3lame-dev|lame-devel|lame|libmp3lame-devel|opt|MP3 encoder (LGPL)
cmd:update-desktop-database|desktop-file-utils|desktop-file-utils|desktop-file-utils|desktop-file-utils|opt|menu entry refresh
cmd:xdg-settings|xdg-utils|xdg-utils|xdg-utils|xdg-utils|opt|default browser setting
mod:SvtAv1Enc|libsvtav1enc-dev|svt-av1-devel|svt-av1|svt-av1-devel|feat:svtav1|SVT-AV1 encoder
mod:openh264|libopenh264-dev|openh264-devel|openh264|openh264-devel|feat:openh264|H.264 encoder
cmd:node|nodejs|nodejs|nodejs|nodejs|feat:node|rebuilding the built-in pages
cmd:npm|npm|npm|npm|npm-default|feat:node|rebuilding the built-in pages
EOF
)

# Sets the globals ROW_CHECK ROW_PKG ROW_LEVEL ROW_WHY for a table line
# (uses PM, which detect_pm sets).
parse_row() {
    local apt dnf pac zyp
    IFS='|' read -r ROW_CHECK apt dnf pac zyp ROW_LEVEL ROW_WHY <<<"$1"
    case "$PM" in
        apt) ROW_PKG=$apt ;;
        dnf) ROW_PKG=$dnf ;;
        pacman) ROW_PKG=$pac ;;
        zypper) ROW_PKG=$zyp ;;
        *) ROW_PKG=- ;;
    esac
}

# True when the thing the row checks for is present.
check_ok() {
    local kind=${1%%:*} name=${1#*:}
    case "$kind" in
        cmd) command -v "$name" >/dev/null 2>&1 ;;
        mod) command -v pkg-config >/dev/null 2>&1 && pkg-config --exists "$name" 2>/dev/null ;;
        hdr) printf '#include <%s>\n' "$name" | "${CC:-cc}" -E -x c - >/dev/null 2>&1 ;;
        libclang) check_libclang ;;
        *) return 1 ;;
    esac
}

check_libclang() {
    if [ -n "${LIBCLANG_PATH:-}" ] && ls "$LIBCLANG_PATH"/libclang*.so* >/dev/null 2>&1; then
        return 0
    fi
    local f
    for f in /usr/lib/llvm-*/lib/libclang.so* /usr/lib*/libclang.so* /usr/lib/*/libclang*.so* /usr/lib64/llvm*/lib/libclang.so*; do
        [ -e "$f" ] && return 0
    done
    return 1
}

# True when the distro package is installed.
pkg_installed() {
    case "$PM" in
        apt) dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -q 'install ok installed' ;;
        dnf | zypper) rpm -q --whatprovides "$1" >/dev/null 2>&1 ;;
        pacman) pacman -Qq "$1" >/dev/null 2>&1 ;;
    esac
}

# True when the repositories offer the package.
pkg_available() {
    case "$PM" in
        apt) apt-cache policy "$1" 2>/dev/null | awk '/Candidate:/ {print $2}' | grep -qv '^(none)$' ;;
        dnf) dnf -q list --available "$1" >/dev/null 2>&1 ;;
        pacman) pacman -Si "$1" >/dev/null 2>&1 ;;
        zypper) zypper -q -n info "$1" 2>/dev/null | grep -q '^Name' ;;
    esac
}

# True when a table level applies to this run.
level_wanted() {
    case "$1" in
        req | opt) return 0 ;;
        feat:openh264) [ "$WITH_OPENH264" = 1 ] ;;
        feat:svtav1) [ "$WITH_SVTAV1" = 1 ] ;;
        feat:node) [ "$WITH_NODE" = 1 ] ;;
        *) return 1 ;;
    esac
}

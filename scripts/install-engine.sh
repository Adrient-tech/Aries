#!/bin/sh
set -eu

aries_release_base_url=${ARIES_RELEASE_BASE_URL:-https://github.com/Adrient-tech/Aries/releases/latest/download}
aries_install_dir=${ARIES_INSTALL_DIR:-${HOME:?HOME is not set}/.local/bin}
aries_tmp_dir=
aries_staged_binary=

aries_fail() {
    printf 'aries-engine installer: %s\n' "$*" >&2
    exit 1
}

aries_cleanup() {
    if [ -n "$aries_staged_binary" ] && \
        { [ -e "$aries_staged_binary" ] || [ -L "$aries_staged_binary" ]; }; then
        rm -f "$aries_staged_binary"
    fi
    if [ -n "$aries_tmp_dir" ] && [ -d "$aries_tmp_dir" ]; then
        rm -rf "$aries_tmp_dir"
    fi
}

aries_download() {
    aries_download_url=$1
    aries_download_output=$2
    case "$aries_download_url" in
        https://*)
            curl --proto '=https' --tlsv1.2 -fsSL \
                "$aries_download_url" -o "$aries_download_output"
            ;;
        *)
            curl -fsSL "$aries_download_url" -o "$aries_download_output"
            ;;
    esac
}

aries_system=$(uname -s)
aries_machine=$(uname -m)
case "$aries_system:$aries_machine" in
    Linux:x86_64 | Linux:amd64)
        aries_target=x86_64-unknown-linux-gnu
        ;;
    Linux:arm64 | Linux:aarch64)
        aries_target=aarch64-unknown-linux-gnu
        ;;
    Darwin:x86_64 | Darwin:amd64)
        aries_target=x86_64-apple-darwin
        ;;
    Darwin:arm64 | Darwin:aarch64)
        aries_target=aarch64-apple-darwin
        ;;
    *)
        aries_fail "unsupported platform: $aries_system $aries_machine"
        ;;
esac

aries_archive_name="aries-$aries_target.tar.gz"
aries_release_base_url=${aries_release_base_url%/}
aries_tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/aries-install.XXXXXX")
trap aries_cleanup EXIT HUP INT TERM

aries_archive_path="$aries_tmp_dir/$aries_archive_name"
aries_package_dir="$aries_tmp_dir/package"

printf 'Downloading %s...\n' "$aries_archive_name"
aries_download "$aries_release_base_url/$aries_archive_name" "$aries_archive_path"

mkdir "$aries_package_dir"
tar -xzf "$aries_archive_path" -C "$aries_package_dir" --strip-components=1
if [ ! -f "$aries_package_dir/aries-engine" ]; then
    aries_fail "downloaded archive does not contain aries-engine"
fi

mkdir -p "$aries_install_dir"
aries_staged_binary="$aries_install_dir/.aries-engine.install.$$"
install -m 0755 "$aries_package_dir/aries-engine" "$aries_staged_binary"
mv -f "$aries_staged_binary" "$aries_install_dir/aries-engine"
printf 'Installed aries-engine to %s/aries-engine\n' "$aries_install_dir"

case ":${PATH:-}:" in
    *":$aries_install_dir:"*) ;;
    *)
        printf 'Add %s to PATH, then run: aries-engine --version\n' "$aries_install_dir"
        ;;
esac

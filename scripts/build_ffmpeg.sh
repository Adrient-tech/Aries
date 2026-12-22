#!/usr/bin/env bash
# Builds the small static FFmpeg that Aries links for audio and video, into a
# per-user prefix, and writes .aries-env (git-ignored) so build.sh finds it.
#
# Licence: LGPL only. No --enable-gpl, no --enable-nonfree, no --enable-version3.
# Every codec library used (libvpx, libaom, libdav1d, libopus, libwebp, libvorbis,
# libmp3lame, SVT-AV1, OpenH264) is BSD or LGPL licensed.
#
# Decoders:  H.264, H.265, VP8, VP9, AV1 (libdav1d), Theora, AAC, MP3, Opus,
#            Vorbis, FLAC, ALAC, WebP, PCM. Hardware decoding through VA-API.
# Encoders:  VP8/VP9 (libvpx), AV1 (libaom, SVT-AV1 with --with-svtav1),
#            H.264 (OpenH264 with --with-openh264), Opus, Vorbis, MP3 (when the
#            library is installed), AAC, FLAC, WebP.
# Muxers:    WebM, MP4, Ogg, Matroska (MediaRecorder output).
# libavdevice and libavfilter are built empty because the Rust binding expects
# all seven FFmpeg libraries.
#
# With --no-ffmpeg-build nothing is compiled: the system FFmpeg (8.1 or newer)
# is used through pkg-config and linked dynamically.
set -euo pipefail

# shellcheck source=lib/common.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    cat <<'EOF'
Usage: scripts/build_ffmpeg.sh [flags]

Builds FFmpeg from source into --prefix (default ~/.local/share/aries/ffmpeg)
and writes .aries-env in the project root. The build is skipped when the
installed copy already matches this script (use --force-ffmpeg to rebuild).

Environment: ARIES_FFMPEG_VERSION (default below), ARIES_FFMPEG_SRC (source and
build folder, default ~/.cache/aries-ffmpeg-src), ARIES_FFMPEG_SHA256 (checks the
downloaded archive when set), ARIES_FFMPEG_URL (alternative download address).

EOF
    usage_common
}

aries_parse_args "$@"

VERSION=${ARIES_FFMPEG_VERSION:-8.1.3}
SRC_ROOT=${ARIES_FFMPEG_SRC:-${XDG_CACHE_HOME:-$HOME/.cache}/aries-ffmpeg-src}
case "$SRC_ROOT" in
    *' '*) die "ARIES_FFMPEG_SRC must not contain spaces: $SRC_ROOT" ;;
esac
URL=${ARIES_FFMPEG_URL:-https://ffmpeg.org/releases/ffmpeg-$VERSION.tar.xz}
TARBALL=$SRC_ROOT/ffmpeg-$VERSION.tar.xz
SRC_DIR=$SRC_ROOT/ffmpeg-$VERSION
BUILD_DIR=$SRC_ROOT/build-$VERSION

# --------------------------------------------------------------- system mode

use_system_ffmpeg() {
    step "FFmpeg: using the system copy (--no-ffmpeg-build)"
    if [ "$DRY_RUN" != 1 ]; then
        command -v pkg-config >/dev/null 2>&1 || die "pkg-config is missing. Run scripts/install_deps.sh first."
        local missing='' mod
        for mod in libavcodec libavformat libavutil libswscale libswresample libavdevice libavfilter; do
            pkg-config --exists "$mod" 2>/dev/null || missing="$missing $mod"
        done
        [ -z "$missing" ] || die "system FFmpeg development files not found (missing:$missing). Install them (Debian: libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev libavdevice-dev libavfilter-dev) or drop --no-ffmpeg-build to build FFmpeg here."
        local ver major
        ver=$(pkg-config --modversion libavcodec)
        major=${ver%%.*}
        note "system libavcodec version: $ver"
        # FFmpeg 8.x ships libavcodec 62.
        if [ "$major" -lt 62 ]; then
            die "system FFmpeg is too old (libavcodec $ver). Aries needs FFmpeg 8.1 or newer (libavcodec 62 or newer). Drop --no-ffmpeg-build to build it from source."
        fi
        if ! pkg-config --libs libavcodec 2>/dev/null | grep -q .; then
            die "pkg-config cannot describe libavcodec"
        fi
        warn "the system FFmpeg may lack the encoders Aries uses for recording and WebRTC (libvpx, libaom, libopus). scripts/doctor.sh checks the ones it can see."
    fi
    write_env_file system
}

# ------------------------------------------------------------ source build

preflight() {
    step "Checking build tools and libraries"
    local missing=() mod
    for cmd in curl tar xz make nasm pkg-config cc; do
        command -v "$cmd" >/dev/null 2>&1 || missing+=("command $cmd")
    done
    if [ "$DRY_RUN" != 1 ]; then
        for mod in libva libva-drm libdrm dav1d vpx aom opus libwebp; do
            pkg-config --exists "$mod" 2>/dev/null || missing+=("library $mod")
        done
        if [ "$WITH_SVTAV1" = 1 ] && ! pkg-config --exists SvtAv1Enc 2>/dev/null; then
            missing+=("library SvtAv1Enc (needed by --with-svtav1)")
        fi
        if [ "$WITH_OPENH264" = 1 ] && ! pkg-config --exists openh264 2>/dev/null; then
            missing+=("library openh264 (needed by --with-openh264)")
        fi
    fi
    if [ "${#missing[@]}" -gt 0 ] && [ "$DRY_RUN" != 1 ]; then
        printf 'missing: %s\n' "${missing[@]}" >&2
        die "install the missing items with scripts/install_deps.sh (or by hand) and run again"
    fi
    note "tools and libraries are present"
}

build_configure_args() {
    CONF=(
        "--prefix=$PREFIX"
        "--libdir=$PREFIX/lib"
        --disable-everything
        --disable-programs --disable-doc --disable-network --disable-autodetect
        --disable-debug --disable-shared --enable-static --enable-pic
        --disable-iconv
        --enable-avcodec --enable-avformat --enable-swscale --enable-swresample
        --enable-pthreads
        --enable-vaapi --enable-libdrm
        --enable-libdav1d --enable-libvpx --enable-libaom --enable-libopus --enable-libwebp
    )
    local encoders=libvpx_vp8,libvpx_vp9,libaom_av1,libopus,aac,flac,libwebp

    # Optional libraries: used when present (or when asked for).
    if [ "$DRY_RUN" = 1 ] || pkg-config --exists vorbisenc 2>/dev/null; then
        CONF+=(--enable-libvorbis)
        encoders=$encoders,libvorbis
    fi
    if [ "$DRY_RUN" = 1 ] || printf '#include <lame/lame.h>\n' | cc -E -x c - >/dev/null 2>&1; then
        CONF+=(--enable-libmp3lame)
        encoders=$encoders,libmp3lame
    fi
    if [ "$WITH_SVTAV1" = 1 ]; then
        CONF+=(--enable-libsvtav1)
        encoders=$encoders,libsvtav1
    fi
    if [ "$WITH_OPENH264" = 1 ]; then
        CONF+=(--enable-libopenh264)
        encoders=$encoders,libopenh264
    fi

    CONF+=(
        --enable-decoder=h264,hevc,vp8,vp9,av1,libdav1d,theora
        --enable-decoder=aac,aac_latm,mp3,mp3float,opus,vorbis,flac,alac,webp
        --enable-decoder=pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_u8,pcm_alaw,pcm_mulaw
        --enable-demuxer=mov,matroska,ogg,mp3,flac,wav,aac
        --enable-muxer=webm,mp4,ogg,matroska
        --enable-parser=h264,hevc,vp8,vp9,av1,aac,aac_latm,opus,vorbis,flac,mpegaudio
        --enable-bsf=h264_mp4toannexb,hevc_mp4toannexb,vp9_superframe_split,av1_frame_split
        --enable-bsf=aac_adtstoasc,extract_extradata,vp9_superframe,av1_frame_merge
        --enable-hwaccel=h264_vaapi,hevc_vaapi,vp8_vaapi,vp9_vaapi,av1_vaapi
        "--enable-encoder=$encoders"
        --enable-protocol=file
    )
}

fingerprint() {
    # Same inputs give the same fingerprint, so a current build is skipped.
    {
        printf 'version=%s\n' "$VERSION"
        printf '%s\n' "${CONF[@]}"
    } | sha256sum | cut -d' ' -f1
}

download_source() {
    if [ -d "$SRC_DIR" ]; then
        note "source already unpacked: $SRC_DIR"
        return 0
    fi
    run mkdir -p "$SRC_ROOT"
    if [ ! -f "$TARBALL" ]; then
        note "downloading $URL"
        if [ "$DRY_RUN" = 1 ]; then
            note "[dry-run] curl -fL --retry 3 -o $TARBALL.part $URL"
        else
            curl -fL --retry 3 --proto '=https' --tlsv1.2 -o "$TARBALL.part" "$URL" ||
                die "download failed: $URL (check the network, or set ARIES_FFMPEG_URL)"
            mv -f "$TARBALL.part" "$TARBALL"
        fi
    fi
    if [ "$DRY_RUN" = 1 ]; then
        note "[dry-run] would verify the archive and unpack it into $SRC_ROOT"
        return 0
    fi
    local sum
    sum=$(sha256sum "$TARBALL" | cut -d' ' -f1)
    if [ -n "${ARIES_FFMPEG_SHA256:-}" ]; then
        if [ "$sum" != "$ARIES_FFMPEG_SHA256" ]; then
            rm -f "$TARBALL"
            die "checksum mismatch for $TARBALL (got $sum). The file was removed; run again."
        fi
        note "checksum ok"
    else
        note "sha256 of the archive: $sum (set ARIES_FFMPEG_SHA256 to enforce a value)"
    fi
    tar -C "$SRC_ROOT" -xf "$TARBALL" || die "could not unpack $TARBALL (remove it and run again)"
    [ -d "$SRC_DIR" ] || die "unpacked archive has no ffmpeg-$VERSION folder"
}

build_from_source() {
    step "FFmpeg $VERSION from source (LGPL, static) into $PREFIX"
    preflight
    build_configure_args

    local want_stamp stamp_file=$PREFIX/.aries-ffmpeg-stamp
    want_stamp=$(fingerprint)
    if [ "$FORCE_FFMPEG" != 1 ] && [ "$DRY_RUN" != 1 ] && [ -f "$stamp_file" ] &&
        [ "$(cat "$stamp_file")" = "$want_stamp" ] &&
        PKG_CONFIG_PATH=$PREFIX/lib/pkgconfig pkg-config --exists libavcodec 2>/dev/null; then
        note "FFmpeg $VERSION in $PREFIX is already current; skipping the build (--force-ffmpeg rebuilds)"
        write_env_file static "$PREFIX"
        return 0
    fi

    download_source

    # The build folder is ours and is recreated each time; guard the delete.
    case "$BUILD_DIR" in
        "$SRC_ROOT"/build-*) run rm -rf "$BUILD_DIR" ;;
        *) die "refusing to delete unexpected build folder: $BUILD_DIR" ;;
    esac
    run mkdir -p "$BUILD_DIR" "$PREFIX"

    step "Configuring FFmpeg"
    if [ "$DRY_RUN" = 1 ]; then
        note "[dry-run] cd $BUILD_DIR && $SRC_DIR/configure ${CONF[*]}"
    else
        (cd "$BUILD_DIR" && "$SRC_DIR/configure" "${CONF[@]}") ||
            die "FFmpeg configure failed. See $BUILD_DIR/ffbuild/config.log for the reason."
        # LGPL guard: refuse to continue if a GPL or nonfree option slipped in.
        if grep -Eq '^(CONFIG_GPL|CONFIG_NONFREE|CONFIG_VERSION3)=yes' "$BUILD_DIR/ffbuild/config.mak" 2>/dev/null; then
            die "the configured FFmpeg is not LGPL-only; stopping"
        fi
    fi

    step "Compiling FFmpeg with $JOBS job(s)"
    if [ "$DRY_RUN" = 1 ]; then
        note "[dry-run] make -j$JOBS && make install"
    else
        (cd "$BUILD_DIR" && make -j"$JOBS" && make install) || die "FFmpeg build failed"
    fi

    verify_install
    if [ "$DRY_RUN" != 1 ]; then
        printf '%s\n' "$want_stamp" >"$stamp_file"
        {
            printf 'FFmpeg %s\nLicence: LGPL (no GPL, no nonfree)\nConfigure options:\n' "$VERSION"
            printf '  %s\n' "${CONF[@]}"
        } >"$PREFIX/aries-ffmpeg-build.txt"
        # Build output is large; keep the source archive, drop the build folder.
        rm -rf "$BUILD_DIR"
    fi
    write_env_file static "$PREFIX"
    if [ "$DRY_RUN" != 1 ]; then note "FFmpeg $VERSION installed in $PREFIX"; fi
}

verify_install() {
    [ "$DRY_RUN" != 1 ] || return 0
    local mod
    for mod in libavcodec libavformat libavutil libswscale libswresample libavdevice libavfilter; do
        PKG_CONFIG_PATH=$PREFIX/lib/pkgconfig pkg-config --exists "$mod" ||
            die "the install is incomplete: $mod.pc is missing in $PREFIX/lib/pkgconfig"
    done
    local lib=$PREFIX/lib/libavcodec.a name
    [ -f "$lib" ] || die "missing $lib"
    for name in libvpx libaom-av1 libopus libdav1d; do
        grep -aq "$name" "$lib" || warn "the built libavcodec does not mention $name"
    done
}

# --------------------------------------------------------------------- main

if [ "$BUILD_FFMPEG" = 0 ]; then
    use_system_ffmpeg
else
    build_from_source
fi

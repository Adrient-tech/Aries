# Building Aries on Linux

Purpose: build the `aries` browser and the `aries-engine` tool from source, the built-in pages, the media library, and run the tests.

## Contents

0. [Quick start: one command from a GitHub clone](#quick-start-one-command-from-a-github-clone)
1. [Status of this guide](#1-status-of-this-guide)
2. [Requirements](#2-requirements)
3. [Rust toolchain](#3-rust-toolchain)
4. [Build the browser and the engine](#4-build-the-browser-and-the-engine)
5. [Cargo features](#5-cargo-features)
6. [Build profiles and the release profile](#6-build-profiles-and-the-release-profile)
7. [Memory and CPU advice](#7-memory-and-cpu-advice)
8. [FFmpeg for audio and video](#8-ffmpeg-for-audio-and-video)
9. [V8 notes](#9-v8-notes)
10. [Built-in pages (`tools/pages/build_pages.sh`)](#10-built-in-pages)
11. [Fallback fonts](#11-fallback-fonts)
12. [Install](#12-install)
13. [Run the tests](#13-run-the-tests)
14. [Troubleshooting](#14-troubleshooting)
15. [Things this guide could not verify](#15-things-this-guide-could-not-verify)
16. [Signing releases and the revocation lists](#16-signing-releases-and-the-revocation-lists)

## Quick start: one command from a GitHub clone

```bash
git clone <repository-url> Aries
cd Aries
./install.sh
```

`install.sh` runs five steps. Each step is also a script you can run alone.

| Step | Script | What it does |
|---|---|---|
| 1 | `scripts/install_deps.sh` | Detects apt, dnf, pacman or zypper and installs the system packages (compilers, `lld`, `cmake`, `nasm`, font, window, GPU, audio, VA-API and codec libraries). Installs `rustup` and the toolchain in `rust-toolchain`. |
| 2 | `scripts/build_ffmpeg.sh` | Builds FFmpeg from source into a per-user folder (default `~/.local/share/aries/ffmpeg`) with the decoders and encoders Aries uses, LGPL only. Writes `.aries-env`. |
| 3 | `scripts/doctor.sh` | Checks every dependency and prints what is missing, before the long build starts. |
| 4 | `scripts/build.sh` | Loads `.aries-env`, runs `cargo build --release --locked -p aries` and prints the path of the binary (`target/release/aries`). |
| 5 | `scripts/install_desktop.sh` | Only with `--desktop`: menu entry, icons and optionally the default-browser setting. Reuses `scripts/install.sh`. |

The first run downloads the FFmpeg source and a prebuilt V8, and compiles a large workspace. Expect a long build and many gigabytes of disk space. Run `./install.sh --dry-run` first to read every step and command without anything being changed.

### Flags

Every script accepts the same flags and ignores the ones it does not use, so `install.sh` passes its arguments to each step.

| Flag | Meaning |
|---|---|
| `-n`, `--dry-run` | Print every step and command and run nothing. No package is installed, nothing is downloaded, no file is written. |
| `-y`, `--yes` | Answer yes to every question (installing packages, installing rustup). Needed when there is no terminal. |
| `-j N`, `--jobs N` | Parallel jobs for `make` and `cargo`. Default: half the CPU cores, at least 1, to avoid running out of memory. `ARIES_JOBS` sets the default. |
| `--prefix DIR` | Where FFmpeg is installed. Default `~/.local/share/aries/ffmpeg`. The path must not contain spaces. |
| `--no-ffmpeg-build` | Do not build FFmpeg; use the system FFmpeg 8.1 or newer through `pkg-config` (linked dynamically). Fails with a clear message when it is missing or too old. The system copy may lack encoders (libvpx, libaom, libopus) that recording and WebRTC sending need; `scripts/doctor.sh` tells you what it can see. |
| `--force-ffmpeg` | Rebuild FFmpeg even when the installed copy matches the script. |
| `--no-deps` | Skip the system packages (you installed them yourself). |
| `--no-rust` | Skip `rustup` and the toolchain (you manage Rust yourself). |
| `--with-openh264` | Also build the H.264 encoder (OpenH264). Needs `libopenh264-dev` or the equivalent; it is not installed otherwise. |
| `--with-svtav1` | Also build the SVT-AV1 encoder. |
| `--with-node` | Also install Node.js and npm, only needed to rebuild the built-in pages (section 10). |
| `--with-fonts` | Run `scripts/install-fallback-fonts.sh` after the build (downloads fonts). |
| `--engine` | Also build `aries-engine`. |
| `--desktop`, `--set-default` | After the build, add the menu entry; with `--set-default`, also make Aries the default browser. |
| `--install-prefix DIR` | Where `--desktop` installs (default `~/.local`). |
| `--uninstall-desktop` | Remove what `--desktop` installed. Your profile and settings stay. |
| `--strict` | `doctor.sh` only: also fail when optional items are missing. |

Examples:

```bash
./install.sh --dry-run                      # read the plan, change nothing
./install.sh --yes --jobs 2 --desktop       # unattended, low memory, add menu entry
./install.sh --no-ffmpeg-build              # use the FFmpeg your distribution ships
./install.sh --no-deps --no-rust            # packages and Rust already set up
scripts/doctor.sh                           # what is missing?
scripts/build.sh --jobs 2 --engine          # rebuild only
```

### Administrator rights

Only `scripts/install_deps.sh` uses `sudo`, once, and only when a package is missing. It prints the package list, says why root is needed and asks before it continues (`--yes` answers for you). Without `sudo` it prints the exact install command and stops; run it as root and then run again with `--no-deps`. rustup, FFmpeg and the build run as your normal user.

### What is written where

| Path | Content |
|---|---|
| `.aries-env` (project root, git-ignored) | `FFMPEG_PKG_CONFIG_PATH`, `FFMPEG_LINK_MODE` and `PATH` for cargo. Generated for this machine only. Never edit `.cargo/config.toml` for FFmpeg. |
| `~/.local/share/aries/ffmpeg` | The FFmpeg install (static libraries, headers, `pkg-config` files, `aries-ffmpeg-build.txt` with the configure options). |
| `~/.cache/aries-ffmpeg-src` | The FFmpeg source archive and unpacked source (the build folder is deleted after a successful build). |
| `~/.cargo`, `~/.rustup` | rustup and the toolchain. No shell start-up file is changed. |

Build by hand after a first install: `. ./.aries-env && cargo build --release -p aries`. Without `.aries-env`, export `FFMPEG_PKG_CONFIG_PATH=<prefix>/lib/pkgconfig` and `FFMPEG_LINK_MODE=static` yourself (no spaces in the path).

## 1. Status of this guide

Written by reading `Cargo.toml`, `.cargo/config.toml`, `rust-toolchain`, the `build.rs` files and the scripts in `scripts/` and `tools/pages/`; the Quick start was added with the one-command installer. No build was run while writing it. Where the code gives no answer, section 15 says so.

## 2. Requirements

`scripts/install_deps.sh` installs everything below. The package table lives in `scripts/lib/packages.sh`; `scripts/doctor.sh` checks the same table. Package names differ per distribution; the table has the names for apt, dnf, pacman and zypper. Required items fail the build without them; optional items lose a feature or a speed-up.

| Group | Debian and Ubuntu packages | Needed for |
|---|---|---|
| Compilers and tools (required) | `build-essential pkg-config cmake nasm perl clang lld libclang-dev git curl python3 tar xz-utils` | AWS-LC (TLS), bundled SQLite and libcurl, the V8 bridge sources, bindgen for the FFmpeg binding, the `lld` link flags in `.cargo/config.toml`, FFmpeg assembly, downloads |
| TLS and fonts (required) | `libssl-dev libfontconfig1-dev libfreetype6-dev` | Some crates look for system TLS headers; font lookup and rendering |
| Window system (required) | `libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-dev` | Wayland and X11 windows, keyboard |
| Sound (required) | `libasound2-dev` | Default `linux-audio` feature (without it, build with `--no-default-features`) |
| Video (required) | `libva-dev libdrm-dev libdav1d-dev libvpx-dev libaom-dev libopus-dev libwebp-dev` | FFmpeg hardware decoding and codecs |
| Optional | `libcurl4-openssl-dev zlib1g-dev libsqlite3-dev libpulse-dev libpipewire-0.3-dev libspa-0.2-dev libdbus-1-dev libudev-dev libv4l-dev libvulkan-dev mesa-vulkan-drivers libegl-dev libgbm-dev libx11-xcb-dev libxcb-*-dev libxcursor-dev libxi-dev libxrandr-dev libvorbis-dev libmp3lame-dev desktop-file-utils xdg-utils` | PipeWire screen sharing, Vulkan, X11 extras, Vorbis and MP3 encoders, menu refresh and default-browser tools |
| Only with a flag | `libopenh264-dev` (`--with-openh264`), `libsvtav1enc-dev` (`--with-svtav1`), `nodejs npm` (`--with-node`) | H.264 and SVT-AV1 encoders, rebuilding the built-in pages |

`uv` is needed only for the WPT wdspec runner (`scripts/aries-wpt-run.sh`). Clang 21 or newer with `LIBCLANG_PATH` is needed only when the V8 bindings are generated locally (the build script warns when `LIBCLANG_PATH` is unset). `pnpm` (through `corepack enable`) is needed only to rebuild the built-in pages.

Other requirements:

| Item | Needed for | Source |
|---|---|---|
| Linux, x86_64 | The only target the build files are tuned for. `.cargo/config.toml` has x86_64 link flags. | `.cargo/config.toml` |
| `git` and network access | Several dependencies are fetched from git (the window toolkit, patched TLS, URL, font, PDF, vector-rendering and layout crates, and an FFmpeg binding). | `Cargo.toml`, `browser/aries/Cargo.toml`, `engine/paint/aries-paint/Cargo.toml` |
| Network access at first build | The V8 build script downloads a prebuilt V8 static library (section 9). | `vendor/v8-152.2.0/build.rs` |
| Nothing extra for zstd and HTTP/3 | The network library, the zstd decoder and the QUIC and HTTP/3 libraries are compiled from `vendor/curl-rust`, `vendor/zstd`, `vendor/ngtcp2` and `vendor/nghttp3`. No system package is needed. | `vendor/curl-rust/curl-sys/build.rs` |

Install by hand instead of `install_deps.sh` (Debian-based; the required groups):

```bash
sudo apt install --no-install-recommends build-essential pkg-config cmake nasm perl clang lld libclang-dev \
  git curl python3 tar xz-utils libssl-dev libfontconfig1-dev libfreetype6-dev libwayland-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-dev libasound2-dev \
  libva-dev libdrm-dev libdav1d-dev libvpx-dev libaom-dev libopus-dev libwebp-dev
```

At run time on Linux, PulseAudio or PipeWire is loaded dynamically (`libpulse-simple`), ALSA is the fallback, and VA-API is used for hardware video decoding when present.

## 3. Rust toolchain

`rust-toolchain` in the repository root holds one line:

```text
1.100.0
```

With `rustup` installed, running any `cargo` command inside the repository installs and selects that version. The workspace uses `edition = "2024"` and `resolver = "3"`.

```bash
rustup show          # prints the active toolchain for this folder
```

## 4. Build the browser and the engine

All commands run from the repository root.

| Goal | Command | Output |
|---|---|---|
| Browser, optimized | `cargo build --release -p aries` | `target/release/aries` |
| Browser, no sound | `cargo build --release -p aries --no-default-features` | `target/release/aries` |
| Engine tool, optimized | `cargo build --release -p aries-engine` | `target/release/aries-engine` |
| Browser, fast development build | `cargo build --profile dev-fast -p aries` | `target/dev-fast/aries` |
| Browser, fast build with caps | `scripts/dev.sh [URL]` | builds, then runs |
| Browser, plain debug | `cargo build -p aries` | `target/debug/aries` |
| Run from source | `cargo run --locked -p aries -- https://adrient.com` | |

Browser command line (from `browser/aries/src/main.rs`):

```text
aries [--profile-dir DIRECTORY] [--max-fps HZ] [URL]
```

`--max-fps 0` means unlimited. Without it, the frame rate follows the window display clock.

Engine tool commands (from `engine/aries-engine/src/cli.rs`):

| Command | What it does |
|---|---|
| `aries-engine fetch [options] URL` | Loads a URL and writes content, a screenshot, a PDF or the result of a script to stdout. |
| `aries-engine serve [options]` | Starts the automation server for CDP, WebDriver Classic and WebDriver BiDi. Default `--host 127.0.0.1 --port 9222`, `--timeout 10`. |
| `aries-engine import [options]` | Beta. Copies cookies, storage or IndexedDB from another browser profile or a cookie-jar file into an Aries profile (`--profile-dir`, `--includes`, `--cookie-jar`, and so on). |

```bash
./target/release/aries-engine fetch --dump markdown https://adrient.com
./target/release/aries-engine serve --layout
```

Useful `fetch` and `serve` flags from `cli.rs`: `--dump <format>` (including `screenshot`, `screenshot_full`, `pdf`), `--eval EXPRESSION`, `--lazy` and `--realtime` (real layout; also set by `ARIES_LAYOUT` and `ARIES_REALTIME`), `--scrollbars`, `--profile-dir` (`-P`), `--resource`, `--cookie-jar FILE`, `--fail`, `--fail-with-body`, `--disable-web-security`, `--remote-allow-origins`, `--screencast-interval-ms`. Run `aries-engine fetch --help` and `aries-engine serve --help` for the full list; the list in `cli.rs` is long and this guide does not repeat every flag.

The two screenshots-and-PDF dumps need `--lazy` or `--realtime`.

## 5. Cargo features

| Crate | Feature | Default | Meaning |
|---|---|---|---|
| `aries` | `linux-audio` | yes | Sound on Linux through ALSA (PipeWire and PulseAudio provide ALSA devices). Turns on `aries-core/linux-audio`. |
| `aries-engine` | `jemalloc` | yes | Uses jemalloc only on platforms where V8 has no pointer-compression allocator. On Linux x86_64 with glibc the dependency is not compiled. |
| `aries-engine` | `ace-protocol` | no | Native page tasks for embedders. Public browser builds leave it off. |
| `aries-engine` | `media-ext` | yes | Audio and video through FFmpeg. Needs section 8. The headless engine reports real codec support so video sites play; `--no-default-features` drops it. |
| `aries-engine` | `linux-audio` | no | Sound output through ALSA, for a headless engine that should play sound. Turns on `aries-core/linux-audio`. |
| `aries-core` | `devtools` | yes | Developer tools hooks in the renderer. |
| `aries-core` | `aries` | set by `aries` | Browser desktop paths (viewport streaming, native editing). |
| `aries-core` | `media-ext`, `linux-audio` | set by `aries` | FFmpeg media and sound output. |
| `aries-core` | `test-support` | no | Test-only renderer projections. Never in production builds. |
| `aries-core` | `wpt-extensions` | no | Adds test harness globals for the WPT runner. Never in production builds. |
| `aries-renderer-v8` | `webaudio-ffmpeg-decode` | no | `decodeAudioData` through FFmpeg. Marked as waiting for an `aries_video::decode_audio_file` function. |
| `aries-paint` | `pdf` | yes | PDF output. |
| `v8` (vendored) | `use_custom_libcxx` | yes | Matches the prebuilt V8 archive. |
| `v8` (vendored) | `v8_enable_pointer_compression`, `v8_enable_sandbox`, `v8_enable_v8_checks` | no | See section 9. |

Examples:

```bash
cargo build --release -p aries-engine --features linux-audio  # headless engine with sound output
cargo build --release -p aries-engine --no-default-features   # no jemalloc crate and no media
```

## 6. Build profiles and the release profile

From the root `Cargo.toml`:

| Profile | Settings |
|---|---|
| `dev` | `panic = "unwind"` |
| `release` | `panic = "unwind"`, `strip = false`, `codegen-units = 1` (smaller, tighter code, slower to compile; one codegen unit means the final link step is single-threaded for each crate) |
| `test` | `debug = 1` |
| `dev-fast` | inherits `dev`, `opt-level = 1`, line-table debug info, incremental; all third-party crates built with `opt-level = 3` and no debug info |

`.cargo/config.toml` also sets, for x86_64 Linux with glibc: `-Wl,--no-pie` (smaller relocation table, no ASLR for the main executable) and `-Wl,--icf=safe` (merge identical functions; this flag is understood by `lld`). For x86_64 and aarch64 glibc Linux it adds `-C force-unwind-tables=no`. It also clears proxy variables for the build and tests, sets `AWS_LC_SYS_NO_JITTER_ENTROPY=1`, `AWS_LC_SYS_USE_SYSTEM=0`, `AWS_LC_SYS_STATIC=1`, and trims the bundled SQLite extensions through `LIBSQLITE3_FLAGS`.

## 7. Memory and CPU advice

This is a very large workspace (V8 bindings, a layout engine, AWS-LC, SQLite, FFmpeg bindings). A build can use many gigabytes of memory and can freeze a small machine. No measured numbers are in the repository, so treat the advice below as precautions.

- Close other programs first (`README.md` says the same).
- Limit parallel jobs: `cargo build --release -p aries -j 2`, or `export CARGO_BUILD_JOBS=2`. Raise it only when memory stays free.
- Prefer `dev-fast` for daily work. `scripts/dev.sh` runs it under `systemd-run --user --scope -p CPUQuota=400% -p MemoryMax=12G --nice=10` with `ARIES_JOBS` jobs (default 4) and `CARGO_TARGET_DIR` set to `~/.cache/aries-target`. Edit the two limits in the script for your machine.
- Build one crate at a time (`-p`) and never the whole workspace on a low-memory machine.
- Do not run `cargo test --workspace`. Test one crate (section 13).
- Put build output on a disk with free space and delete it when done: `rm -rf target/release` or `cargo clean -p <crate>`. Old build output grows to many gigabytes.
- `install.sh`, `scripts/build_ffmpeg.sh` and `scripts/build.sh` use half the CPU cores by default. Lower it with `--jobs 2` (or `ARIES_JOBS=2`).

## 8. FFmpeg for audio and video

Aries links a small static FFmpeg 8.1 through a Rust binding. The default `aries` build needs it, because `aries` enables `aries-core/media-ext`. `./install.sh` builds it; to build or rebuild FFmpeg alone:

```bash
scripts/build_ffmpeg.sh --jobs 2             # build into ~/.local/share/aries/ffmpeg
scripts/build_ffmpeg.sh --force-ffmpeg       # rebuild
scripts/build_ffmpeg.sh --no-ffmpeg-build    # use the system FFmpeg instead
```

The build installs its own `-dev` packages through `scripts/install_deps.sh`, so it works on apt, dnf, pacman and zypper and needs no special sysroot. It is skipped when the installed copy already matches the script (a fingerprint of the version and configure options is stored in the prefix).

Options (flags first, environment variables for the rest):

| Setting | Default | Meaning |
|---|---|---|
| `--jobs N` | half the CPU cores | `make -j` jobs |
| `--prefix DIR` (or `ARIES_FFMPEG_PREFIX`) | `~/.local/share/aries/ffmpeg` | Install prefix; no spaces |
| `ARIES_FFMPEG_SRC` | `~/.cache/aries-ffmpeg-src` | Where the source archive is unpacked and built |
| `ARIES_FFMPEG_VERSION` | `8.1.3` | FFmpeg version to download |
| `ARIES_FFMPEG_SHA256` | unset | When set, the downloaded archive must match it. Without it, the script prints the checksum it computed. |
| `ARIES_FFMPEG_URL` | `https://ffmpeg.org/releases/ffmpeg-<version>.tar.xz` | Alternative download address |
| `--with-openh264`, `--with-svtav1` | off | Also build the OpenH264 and SVT-AV1 encoders |

What the script builds (static, PIC, no programs, no network, no autodetect, **LGPL only**: no `--enable-gpl`, `--enable-nonfree` or `--enable-version3`, and the script stops if the configured result says otherwise): libavcodec, libavformat, libswscale, libswresample (libavdevice and libavfilter are built empty because the binding expects all seven libraries).

| Kind | What is included |
|---|---|
| Decoders | H.264, H.265, VP8, VP9, AV1 (libdav1d), Theora, AAC, MP3, Opus, Vorbis, FLAC, ALAC, WebP, PCM variants |
| Encoders | VP8 and VP9 (libvpx), AV1 (libaom; SVT-AV1 with `--with-svtav1`), H.264 (OpenH264 with `--with-openh264`), Opus (libopus), Vorbis (libvorbis, when installed), MP3 (libmp3lame, when its header is installed), AAC, FLAC, WebP (libwebp) |
| Demuxers | MP4/MOV, Matroska/WebM, Ogg, MP3, FLAC, WAV, AAC |
| Muxers | WebM, MP4, Ogg, Matroska (used by `MediaRecorder`) |
| Hardware | VA-API decoding for H.264, H.265, VP8, VP9 and AV1 |
| Protocol | `file` only |

The codec libraries are linked from your distribution, so the matching shared libraries (libvpx, libaom, libopus and so on) must be present at run time. The result is written to `~/.local/share/aries/ffmpeg/aries-ffmpeg-build.txt` together with the exact configure options.

How Cargo finds FFmpeg: `scripts/build_ffmpeg.sh` writes `.aries-env` in the project root (git-ignored). It sets `FFMPEG_PKG_CONFIG_PATH=<prefix>/lib/pkgconfig` and `FFMPEG_LINK_MODE=static` (or `dynamic` and no path for the system FFmpeg). `scripts/build.sh` sources it. `.cargo/config.toml` holds no FFmpeg path. For plain `cargo`, either `. ./.aries-env` first or export the two variables yourself; the path must not contain spaces because `pkg-config` cannot pass library paths with spaces.

`scripts/build-ffmpeg.sh` (with a hyphen) is the old name; it now forwards to `scripts/build_ffmpeg.sh`.

## 9. V8 notes

- Aries uses V8 152.2.0 through a vendored copy in `vendor/v8-152.2.0` (patched in `Cargo.toml` with `[patch]`). The vendored tree is "slim and prebuilt-only": it holds the Rust binding and the local `*_ext.cc` bridge sources, not the V8 source.
- At the first build the V8 build script downloads a matching prebuilt static library and, unless a binding file is supplied, builds the binding. The related environment variables it watches: `RUSTY_V8_ARCHIVE` (path or URL of a static library), `RUSTY_V8_ARCHIVE_SHA256` (64 hex digits, pins the archive), `RUSTY_V8_SRC_BINDING_PATH` (a prebuilt binding), `RUSTY_V8_MIRROR`, `RUSTY_V8_MIRROR_TAG`, `RUSTY_V8_MIRROR_FALLBACK=1`, `RUSTY_V8_SKIP_DOWNLOAD`, `LIBCLANG_PATH`, `V8_FROM_SOURCE`.
- `V8_FROM_SOURCE=1` does **not** work in this checkout. The build script stops with a message that the full source-build layout is missing and tells you to restore it or supply a matching `RUSTY_V8_ARCHIVE`.
- Offline builds: download the archive on another machine, copy it, and set `RUSTY_V8_ARCHIVE=/path/to/archive` and `RUSTY_V8_ARCHIVE_SHA256`.
- Pointer compression: iOS and OHOS builds enable it by feature. On Linux x86_64 the code comments say the prebuilt archive used is a pointer-compressed one (the jemalloc fallback in `aries-engine` is skipped for that reason). The exact archive name is not visible in the repository.
- V8 caches at run time: a compiled-script cache and a startup snapshot, both under `~/.cache/aries/` (see `docs/v8-code-cache.md` and `docs/SETTINGS.md`). They are not part of the build.
- iOS and OHOS builds use `ARIES_IOS_V8_*`, `ARIES_OHOS_V8_*` variables and `scripts/build-ohos-*.sh`. They are outside this Linux guide.

## 10. Built-in pages

The pages `aries://settings`, `aries://notes`, `aries://tasks`, `aries://assist` and `aries://onboarding` are static files in `browser/aries/resources/pages/`. They are produced by `tools/pages/build_pages.sh` from an upstream UI source tree that is **not** in this repository.

```bash
corepack enable
UI_SOURCE=/path/to/upstream/frame tools/pages/build_pages.sh
```

| Variable | Required | Default | Meaning |
|---|---|---|---|
| `UI_SOURCE` | yes | none | Directory with the upstream UI `package.json`. The script stops if it is missing. |
| `WORK_DIR` | no | `${TMPDIR:-/tmp}/aries-pages-build` | Scratch copy of the sources. It is deleted at the start and (by default) at the end. |
| `KEEP_WORK=1` | no | off | Keep the scratch directory after the build. It is large. |

Steps the script runs: copy the sources (no `node_modules`, no tests); overlay `tools/pages/overlay` (Aries entry, shims, theme, `settings.html` and friends); run `tools/pages/rebrand.py` with the logos in `browser/aries/resources/brand`; `pnpm install --no-frozen-lockfile --ignore-workspace`; compile messages with `paraglide-js`; `vite build --config vite.aries.config.ts`; replace the contents of `browser/aries/resources/pages/` (it keeps `aries-bridge.js`); copy the hand-written pages from `tools/pages/static/` (version, flags, crashes, gpu, net-internals, pdf); add the PDF viewer library from npm into `pdfjs/`; and check that these pages exist and load `aries-bridge.js`: `settings notes tasks assist onboarding history bookmarks version flags crashes gpu net-internals pdf`.

Current state in the checkout: `browser/aries/resources/pages/` contains only `settings.html`, `notes.html`, `tasks.html`, `assist.html`, `onboarding.html` plus assets. The script's final check expects 13 pages, so a full run needs the overlay to provide `history.html` and `bookmarks.html` (it does: `tools/pages/overlay/history.html` and `bookmarks.html` exist) and the static pages. Even when the files are built, the browser serves only the five names in `internal_pages::PAGES` (see `docs/BROWSER_GUIDE.md`).

The pages build needs network access for `pnpm`. Modified upstream files stay under their own licence; see `browser/aries/resources/pages/NOTICE-MPL.md` and `THIRD_PARTY_NOTICES.md`.

At run time, the browser looks for `resources/` beside the executable, then in `ARIES_RESOURCES`, then in the source tree (`browser/aries/src/wallpaper.rs`).

## 11. Fallback fonts

Optional. Installs Noto fonts for scripts that many systems lack (Indic, Southeast Asian, Arabic, Hebrew, Ethiopic, Georgian, Armenian, Tibetan, CJK, colour emoji) into `~/.local/share/aries/fonts`. Each download is checked against a pinned SHA-256; a mismatch deletes the file and stops.

```bash
scripts/install-fallback-fonts.sh [--no-cjk] [--no-emoji] [--dir DIR] [--list]
```

`ARIES_FONT_DIR` (colon-separated folders) adds more font folders at run time. Restart Aries after installing.

## 12. Install

Browser (`scripts/install.sh`):

```bash
cargo build --release -p aries
scripts/install.sh                      # to ~/.local
scripts/install.sh --system             # to /usr/local (needs write access)
scripts/install.sh --prefix /opt/aries --set-default
scripts/install.sh --uninstall          # keeps your profile and settings
```

Options: `--binary PATH`, `--resources DIR`, `--prefix DIR`, `--system`, `--set-default`, `--uninstall`. It installs `PREFIX/bin/aries`, `PREFIX/share/aries/resources/`, icons in `PREFIX/share/icons/hicolor/*/apps/org.adrient.aries.png`, the desktop entry `org.adrient.aries.desktop` (from `packaging/linux/org.adrient.aries.desktop.in`) and the metainfo file. `--set-default` runs `xdg-settings` and `xdg-mime` for `http`, `https`, `text/html` and `application/xhtml+xml`.

Smaller options:

- `scripts/install_desktop.sh` runs `scripts/install.sh` for the built binary (`--set-default`, `--install-prefix DIR`, `--uninstall-desktop`); `./install.sh --desktop` calls it after the build.
- `scripts/install-linux-desktop.sh [path-to-aries]` adds only icons and a desktop entry for the current user.
- `scripts/install-engine.sh` downloads a published `aries-engine` archive (`ARIES_RELEASE_BASE_URL`, `ARIES_INSTALL_DIR`, default `~/.local/bin`). It does not build anything.
- `scripts/release.py` builds a release archive for `aries-engine`. It reads the version from `engine/aries-engine/Cargo.toml` and passes `.cargo/release.toml` to `cargo --config`. It refuses to run when the tree is dirty or when the binary was not built with the release profile.

## 13. Run the tests

Never run tests for the whole workspace on a small machine. Pick the crate.

```bash
cargo test -p aries-url                    # one small crate
cargo test -p aries                        # browser tests (uses a test window context)
cargo test -p aries-engine --test cli      # one integration test file
cargo test -p aries-engine fetch_cli       # filter by test name
cargo nextest run --profile ci -p aries-selector   # if cargo-nextest is installed
```

`.config/nextest.toml` defines the `ci` profile: no fail-fast, 2 retries, retried and flaky tests are reported, success output hidden.

Integration test files of `aries-engine`: `tests/browser_close.rs`, `cli.rs`, `cookie_file_serve.rs`, `fetch_cli.rs`, `process_signal.rs`, `profile_fresh_cli.rs`, `profile_lock_cli.rs`, plus folders `cli/` and `fetch_cli/`.

Smoke and compatibility tools (they need a built `aries-engine` and extra tools; not run for this guide):

| Tool | Where |
|---|---|
| CDP smoke | `tools/aries-cdp-smoke` (Python project and `package.json`) |
| WebDriver smoke | `tools/aries-webdriver-smoke` |
| Frontend smoke | `tools/aries-frontend-smoke` |
| Benchmarks | `tools/aries-benchmark` |
| Web-platform tests | `python3 tools/wpt/aries_wpt.py --wpt-root ../wpt --aries-bin target/release/aries-engine --area canvas --out target/wpt/run1`; `--list-areas` prints the areas |
| WPT wdspec runner | `scripts/aries-wpt-run.sh [--wpt-root PATH] [--venv PATH] [--aries-bin PATH]` (uses `uv`; default binary `target/debug/aries-engine`) |
| Fingerprint probe | `tools/wpt/fingerprint_probe.js` |

Tests that start local HTTP servers need the proxy variables empty. `.cargo/config.toml` sets them empty for you.

## 14. Troubleshooting

| Symptom | Likely cause and fix |
|---|---|
| `error: failed to run custom build command for 'alsa-sys'` or `The system library alsa was not found` | Install `libasound2-dev`, or build with `--no-default-features`. |
| `Could not find openssl` / `pkg-config not found` | Install `pkg-config` and `libssl-dev`. The main TLS build is AWS-LC, but some crates still look for system headers. |
| `fontconfig` or `wayland-client` or `xkbcommon` not found | Install the packages in section 2. |
| `ffmpeg` or `libavcodec` not found, `pkg-config` errors | Run `scripts/build_ffmpeg.sh`, then `. ./.aries-env` (or use `scripts/build.sh`). Plain `cargo` does not read `.aries-env` by itself. `scripts/doctor.sh` shows which part is missing. |
| `FFMPEG_PKG_CONFIG_PATH contains a space` | Move the FFmpeg prefix: `scripts/build_ffmpeg.sh --prefix $HOME/aries-ffmpeg --force-ffmpeg`. |
| `FFmpeg configure failed` | Read `~/.cache/aries-ffmpeg-src/build-<version>/ffbuild/config.log` (kept on failure). Usually a `-dev` package is missing: run `scripts/doctor.sh`. |
| `checksum mismatch` | The archive was removed. Run again, or set `ARIES_FFMPEG_URL` to a mirror and `ARIES_FFMPEG_SHA256` to its checksum. |
| `system FFmpeg is too old` | `--no-ffmpeg-build` needs FFmpeg 8.1 or newer (libavcodec 62+). Drop the flag to build FFmpeg here. |
| Recording or WebRTC sending says no encoder | The FFmpeg lacks libvpx, libaom or libopus. Run `scripts/build_ffmpeg.sh --force-ffmpeg` (not `--no-ffmpeg-build`). |
| `required packages not offered by your repositories` | Enable the missing repository (universe on Ubuntu, CRB and EPEL on RHEL-like systems), or install the libraries another way and run `./install.sh --no-deps`. |
| `sudo` asks for a password and nothing happens without a terminal | Use `--yes` in a terminal, or install the packages by hand and run `./install.sh --no-deps`. |
| `error: unknown linker option --icf=safe` or similar link error | The linker is not `lld`. Install `lld` and make Rust use it, for example `RUSTFLAGS="-C link-arg=-fuse-ld=lld"` (note: setting `RUSTFLAGS` replaces the flags in `.cargo/config.toml`, so use `CARGO_ENCODED_RUSTFLAGS` or edit the config instead). Not verified on this machine. |
| V8 download fails or hangs | Check network or a proxy. Use `RUSTY_V8_ARCHIVE` with a local file. |
| `V8_FROM_SOURCE=1 requires a full upstream ... source-build layout` | Expected. The vendored V8 is prebuilt-only. Unset `V8_FROM_SOURCE`. |
| `LIBCLANG_PATH not set. Bindgen requires Clang 21.1+` | Only matters when bindings are generated. Set `LIBCLANG_PATH=/usr/lib/llvm-21/lib` or supply `RUSTY_V8_SRC_BINDING_PATH`. |
| Build gets killed, `signal: 9`, or the PC hangs | Out of memory. Use `--jobs 1` or `--jobs 2`, section 7, close other programs. |
| `no space left on device` | `target/` is very large. Remove old profiles or run `cargo clean -p <crate>`. |
| Git fetch errors for dependencies | The build needs access to the git hosts in `Cargo.toml`. Retry with a stable connection. `cargo build --locked` keeps versions from `Cargo.lock`. |
| `UI_SOURCE: set UI_SOURCE to the upstream frame dir` | Set `UI_SOURCE` to a directory that has a `package.json`. |
| `pnpm is required (corepack enable)` | Run `corepack enable` or install `pnpm`. |
| `<page>.html does not load aries-bridge.js` | The overlay or the upstream tree changed. Check `tools/pages/overlay`. |
| Browser starts but pages show an error for `aries://settings` | The built pages are missing in `browser/aries/resources/pages/` or the browser cannot find `resources/`. Set `ARIES_RESOURCES`. |
| No sound | Built without `linux-audio`, or no ALSA, PulseAudio or PipeWire device. |
| Sandbox message on stderr | The kernel has no Landlock or seccomp. The browser keeps running. `ARIES_SANDBOX=0` turns the sandbox off. |
| Text shows empty boxes for a script | Install fallback fonts (section 11). |

## 15. Things this guide could not verify

- No build or test was run. Package names come from the code and comments, not from a clean-machine test. The install scripts were checked with `bash -n` and `--dry-run` only; the package names for dnf, pacman and zypper and the FFmpeg configure options were not tried on those systems.
- The exact minimum glibc, kernel and `lld` versions are not documented in the repository.
- Whether the default linker on Rust 1.100.0 is `lld` on your system.
- Peak memory use of a release build.
- Whether `tools/pages/build_pages.sh` passes its final page check, because the upstream UI source is not in the repository.

[Back to README.md](../README.md)

<sub>Support Aries: https://razorpay.me/@adrient · info@adrient.com</sub>

## 16. Signing releases and the revocation lists

Updates, the certificate revocation list and the Certificate Transparency log list are all signed with one ed25519 release key. The public half is compiled into the browser. The private half stays on the release machine, outside the repository.

**The public key slot ships empty.** Until you run the key script and rebuild, a build reports updates as unavailable, refuses to install any update, and does not accept a downloaded revocation list or log list (the log list that ships with the build still works).

### One-time setup

```bash
scripts/release/gen-update-key.sh              # key pair in ~/.config/aries-release/
scripts/release/gen-update-key.sh --dir DIR    # another folder (never inside the repo)
scripts/release/gen-update-key.sh --force      # replace an existing key
```

It writes `update-private.pem` (mode 600) and `update-public.b64` to the folder, and copies the public key into `engine/platform/aries-update/update_public_key.b64`. Commit that one file. Rebuild afterwards. Back up the private key: if it is lost, installed browsers cannot be moved to a new key by an update. The names `update-private.pem` and `aries-release/` are in `.gitignore`. Never commit a private key.

`ARIES_UPDATE_PUBLIC_KEY=<base64>` at build time overrides the slot file.

### Signing a release

```bash
scripts/release/sign-release.sh release --version 0.2.0 --out dist/update \
  --base-url https://adrient.com/aries/update/0.2.0 --expires-days 90 \
  --note "What changed" \
  --asset x86_64-unknown-linux-gnu=dist/aries-0.2.0-x86_64.tar.gz
```

This writes `manifest.json` and `manifest.json.sig` and puts a separate signature for each archive inside the manifest. Upload the archives to the base URL and the two manifest files to one of the addresses in `MANIFEST_BASES` (`engine/platform/aries-update/src/lib.rs`). Needs `openssl` 3 and `jq`.

The browser refuses an update when: the manifest signature or an archive signature does not match; the manifest is past its `expires` time; the manifest version is lower than the running version or lower than any manifest it has accepted before (rollback protection, kept in `updates/state.json`); the archive SHA-256 differs; or the unpacked binary changed before the swap. The install writes the new binary beside the old one and swaps it in with one rename, keeping the old binary as `.aries.prev` and the old resources as `.resources.prev` (the page command `update_rollback` restores them). Publish a new manifest before the old one expires.

### Revocation list and log list

```bash
scripts/release/sign-release.sh crlset crlset.json       # writes crlset.json.sig
scripts/release/gen-security-data.py                     # refreshes the shipped CT log list and HSTS preload list
scripts/release/sign-release.sh ctlogs ct_log_list.json  # signs a log list for download
```

Upload each file with its `.sig` beside it at the addresses in the settings `crlset_url` and `ct_log_list_url` (see `docs/SETTINGS.md`). The format of `crlset.json` is described at the top of `engine/net/aries-fetch/src/revocation/crlset.rs`. Run `gen-security-data.py` before each release: the browser stops enforcing Certificate Transparency when its log list is older than 70 days.

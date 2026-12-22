# Building Aries

This guide explains how to build the `aries` browser and the `aries-engine` tool from source on Linux, how the installer works, and how releases are signed.

Supported platform: Linux x86_64. Windows and macOS are planned.

## Contents

1. [One command](#1-one-command)
2. [What the installer does](#2-what-the-installer-does)
3. [Installer flags](#3-installer-flags)
4. [Check your machine with doctor.sh](#4-check-your-machine-with-doctorsh)
5. [Dry run](#5-dry-run)
6. [Manual build](#6-manual-build)
7. [Cargo features and profiles](#7-cargo-features-and-profiles)
8. [Vendored libraries](#8-vendored-libraries)
9. [FFmpeg for audio and video](#9-ffmpeg-for-audio-and-video)
10. [V8](#10-v8)
11. [Built-in pages](#11-built-in-pages)
12. [Fallback fonts](#12-fallback-fonts)
13. [Install to the desktop](#13-install-to-the-desktop)
14. [Memory and disk use](#14-memory-and-disk-use)
15. [Common build messages](#15-common-build-messages)
16. [Signing releases](#16-signing-releases)

## 1. One command

```bash
git clone <repository-url> Aries
cd Aries
./install.sh
```

When it finishes, the browser is at `target/release/aries`:

```bash
./target/release/aries
```

The first run downloads the FFmpeg source and a prebuilt V8 library, then compiles the whole workspace. It needs a good amount of disk space and time. Close other programs first.

## 2. What the installer does

`install.sh` runs five steps. Each step is also a script that you can run alone.

| Step | Script | What it does |
|---|---|---|
| 1 | `scripts/install_deps.sh` | Detects `apt`, `dnf`, `pacman` or `zypper` and installs the system packages: compilers, `lld`, `cmake`, `nasm`, font, window, GPU, audio, VA-API and codec libraries. Installs `rustup` and the toolchain pinned in `rust-toolchain` (1.100.0). |
| 2 | `scripts/build_ffmpeg.sh` | Builds FFmpeg from source into a per-user folder (default `~/.local/share/aries/ffmpeg`) with the decoders and encoders Aries uses. LGPL only. Writes `.aries-env`. |
| 3 | `scripts/doctor.sh` | Checks every dependency and prints what is missing, before the long build starts. |
| 4 | `scripts/build.sh` | Loads `.aries-env`, runs `cargo build --release --locked -p aries` and prints the path of the binary. |
| 5 | `scripts/install_desktop.sh` | Only with `--desktop`: menu entry, icons and, with `--set-default`, the default-browser setting. |

Administrator rights: only `scripts/install_deps.sh` uses `sudo`, once, and only when a package is missing. It prints the package list, says why root is needed and asks before it continues. Without `sudo` it prints the exact install command and stops; run that command as root, then run the installer again with `--no-deps`. rustup, FFmpeg and the build run as your normal user. No shell start-up file is changed.

What is written where:

| Path | Content |
|---|---|
| `.aries-env` (project root, ignored by git) | `FFMPEG_PKG_CONFIG_PATH`, `FFMPEG_LINK_MODE` and `PATH` for cargo. Generated for this machine. |
| `~/.local/share/aries/ffmpeg` | The FFmpeg install: static libraries, headers, `pkg-config` files and `aries-ffmpeg-build.txt` with the configure options. |
| `~/.cache/aries-ffmpeg-src` | The FFmpeg source archive and unpacked source. |
| `~/.cargo`, `~/.rustup` | rustup and the toolchain. |

## 3. Installer flags

Every script accepts the same flags and ignores the ones it does not use, so `install.sh` passes its arguments to each step.

| Flag | Meaning |
|---|---|
| `-n`, `--dry-run` | Print every step and command and run nothing. |
| `-y`, `--yes` | Answer yes to every question. Needed when there is no terminal. |
| `-j N`, `--jobs N` | Parallel jobs for `make` and `cargo`. Default: half the CPU cores, at least 1. `ARIES_JOBS` sets the default. |
| `--prefix DIR` | Where FFmpeg is installed. Default `~/.local/share/aries/ffmpeg`. The path must not contain spaces. |
| `--no-ffmpeg-build` | Do not build FFmpeg. Use the system FFmpeg 8.1 or newer through `pkg-config`, linked dynamically. |
| `--force-ffmpeg` | Rebuild FFmpeg even when the installed copy matches the script. |
| `--no-deps` | Skip the system packages. |
| `--no-rust` | Skip `rustup` and the toolchain. |
| `--with-openh264` | Also build the H.264 encoder (OpenH264). Needs `libopenh264-dev` or the equivalent. |
| `--with-svtav1` | Also build the SVT-AV1 encoder. |
| `--with-node` | Also install Node.js and npm, used only by the built-in pages build tool. |
| `--with-fonts` | Run `scripts/install-fallback-fonts.sh` after the build. |
| `--engine` | Also build `aries-engine`. |
| `--desktop` | After the build, add the menu entry and icons. |
| `--set-default` | Also make Aries the default web browser (implies `--desktop`). |
| `--install-prefix DIR` | Where `--desktop` installs. Default `~/.local`. |
| `--uninstall-desktop` | Remove what `--desktop` installed. Your profile and settings stay. |
| `--strict` | `doctor.sh` only: also fail when optional items are missing. |
| `-h`, `--help` | Show the help text. |

Examples:

```bash
./install.sh --dry-run                      # read the plan, change nothing
./install.sh --yes --jobs 2 --desktop       # unattended, two jobs, add the menu entry
./install.sh --no-ffmpeg-build              # use the FFmpeg your distribution ships
./install.sh --no-deps --no-rust            # packages and Rust already set up
scripts/build.sh --jobs 2 --engine          # rebuild only
```

## 4. Check your machine with doctor.sh

```bash
scripts/doctor.sh            # exit 0 when nothing required is missing
scripts/doctor.sh --strict   # also fail on missing optional items
```

`doctor.sh` changes nothing. It checks commands, libraries, the Rust toolchain, FFmpeg, memory and disk space, and prints the package to install on your distribution for each missing item. The package table is in `scripts/lib/packages.sh`, shared with the installer.

Package groups (Debian and Ubuntu names; the table has names for `dnf`, `pacman` and `zypper` too):

| Group | Packages | Needed for |
|---|---|---|
| Compilers and tools | `build-essential pkg-config cmake nasm perl clang lld libclang-dev git curl python3 tar xz-utils` | TLS library, SQLite, libcurl, V8 bridge, bindgen, the `lld` link flags, FFmpeg assembly, downloads |
| TLS and fonts | `libssl-dev libfontconfig1-dev libfreetype6-dev` | Font lookup and rendering, system TLS headers |
| Window system | `libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-dev` | Wayland and X11 windows, keyboard |
| Sound | `libasound2-dev` | The default `linux-audio` feature |
| Video | `libva-dev libdrm-dev libdav1d-dev libvpx-dev libaom-dev libopus-dev libwebp-dev` | Hardware decoding and codecs |
| Optional | `libcurl4-openssl-dev zlib1g-dev libsqlite3-dev libpulse-dev libpipewire-0.3-dev libspa-0.2-dev libdbus-1-dev libudev-dev libv4l-dev libvulkan-dev mesa-vulkan-drivers libegl-dev libgbm-dev libvorbis-dev libmp3lame-dev desktop-file-utils xdg-utils` | Screen sharing, Vulkan, X11 extras, Vorbis and MP3 encoders, menu refresh, default-browser tools |
| Only with a flag | `libopenh264-dev`, `libsvtav1enc-dev`, `nodejs npm` | `--with-openh264`, `--with-svtav1`, `--with-node` |

Install the required groups by hand on a Debian-based system:

```bash
sudo apt install --no-install-recommends build-essential pkg-config cmake nasm perl clang lld libclang-dev \
  git curl python3 tar xz-utils libssl-dev libfontconfig1-dev libfreetype6-dev libwayland-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libx11-dev libasound2-dev \
  libva-dev libdrm-dev libdav1d-dev libvpx-dev libaom-dev libopus-dev libwebp-dev
```

At run time, PulseAudio or PipeWire is loaded dynamically, ALSA is the fallback, and VA-API is used for hardware video decoding when present.

## 5. Dry run

```bash
./install.sh --dry-run
```

Prints every step and every command with a `[dry-run]` prefix. No package is installed, nothing is downloaded and no file is written. Every script in `scripts/` accepts `--dry-run`.

## 6. Manual build

Use the pinned toolchain from `rust-toolchain`. With `rustup`, any `cargo` command inside the repository selects it. The workspace uses edition 2024 and resolver 3.

After a first install, build by hand:

```bash
. ./.aries-env
cargo build --release --locked -p aries
```

Without `.aries-env`, export `FFMPEG_PKG_CONFIG_PATH=<prefix>/lib/pkgconfig` and `FFMPEG_LINK_MODE=static` yourself. The path must not contain spaces.

| Goal | Command | Output |
|---|---|---|
| Browser, optimized | `cargo build --release -p aries` | `target/release/aries` |
| Browser, no sound | `cargo build --release -p aries --no-default-features` | `target/release/aries` |
| Engine tool, optimized | `cargo build --release -p aries-engine` | `target/release/aries-engine` |
| Browser, fast development build | `cargo build --profile dev-fast -p aries` | `target/dev-fast/aries` |
| Development run with resource caps | `scripts/dev.sh [URL]` | builds, then runs |
| Browser, debug | `cargo build -p aries` | `target/debug/aries` |
| Run from source | `cargo run --locked -p aries -- https://adrient.com` | |

The command-line options are in [CLI.md](CLI.md).

## 7. Cargo features and profiles

| Crate | Feature | Default | Meaning |
|---|---|---|---|
| `aries` | `linux-audio` | yes | Sound on Linux through ALSA. PipeWire and PulseAudio provide ALSA devices. |
| `aries-engine` | `jemalloc` | yes | Uses jemalloc only on platforms where V8 has no pointer-compression allocator. Not compiled on Linux x86_64 with glibc. |
| `aries-engine` | `media-ext` | yes | Audio and video through FFmpeg. |
| `aries-engine` | `linux-audio` | no | Sound output through ALSA for the headless engine. |
| `aries-core` | `devtools` | yes | Developer tools hooks in the renderer. |
| `aries-paint` | `pdf` | yes | PDF output. |
| `aries-core` | `test-support`, `wpt-extensions` | no | Test-only hooks. Never in production builds. |

Profiles from the root `Cargo.toml`:

| Profile | Settings |
|---|---|
| `dev` | `panic = "unwind"` |
| `release` | `panic = "unwind"`, `strip = false`, `codegen-units = 1` |
| `test` | `debug = 1` |
| `dev-fast` | Inherits `dev`, `opt-level = 1`, line-table debug info, incremental; third-party crates are built with `opt-level = 3` and no debug info |

Panics unwind in every profile so the guards at the V8 callback boundary and the engine worker threads can turn a fault reached by page content into a thrown script error or a skipped task instead of ending the browser.

`.cargo/config.toml` sets, for x86_64 Linux with glibc, `-Wl,--no-pie` and `-Wl,--icf=safe` (identical function folding, handled by `lld`). It clears proxy variables for builds and tests, and sets the TLS library build variables `AWS_LC_SYS_NO_JITTER_ENTROPY=1`, `AWS_LC_SYS_USE_SYSTEM=0` and `AWS_LC_SYS_STATIC=1`.

## 8. Vendored libraries

The `vendor/` folder holds libraries that Aries builds from local source, so a build does not depend on a moving upstream. Each entry is wired in the root `Cargo.toml` with `[patch]` or a path dependency.

| Folder | Why it is vendored |
|---|---|
| `vendor/v8-152.2.0`, `vendor/deno_v8-0.3.0` | The V8 Rust binding and the local bridge sources. The V8 engine itself is a prebuilt static library (section 10). |
| `vendor/aries-style` | The CSS style engine and selector matching used by the renderer. |
| `vendor/parley` | Text layout, patched so `white-space: nowrap` works around inline blocks. |
| `vendor/anyrender_vello_cpu` | The CPU scene backend. Images are converted to premultiplied pixmaps once and kept in a bounded cache. |
| `vendor/curl-rust` | The network library. Adds zstd and HTTP/3 and is built from `vendor/zstd`, `vendor/ngtcp2` and `vendor/nghttp3` by its build script. No system package is needed for them. |
| `vendor/wtransport` | The WebTransport client. Reports GOAWAY and `DRAIN_WEBTRANSPORT_SESSION` as a draining connection and exposes the CONNECT response headers. |
| `vendor/gpui-ce` | The window toolkit platform layer: Wayland and X11 touch input, Wayland colour-management HDR output, 10-bit and FP16 surface formats. |
| `vendor/wasm_dep_analyzer` | WebAssembly module dependency analysis for the script runtime. |

Credits and licence texts for all included code are in [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md).

## 9. FFmpeg for audio and video

Aries links a small static FFmpeg 8.1 through a Rust binding. The default `aries` build uses it because it enables `aries-core/media-ext`. `./install.sh` builds it; to build or rebuild FFmpeg alone:

```bash
scripts/build_ffmpeg.sh --jobs 2             # build into ~/.local/share/aries/ffmpeg
scripts/build_ffmpeg.sh --force-ffmpeg       # rebuild
scripts/build_ffmpeg.sh --no-ffmpeg-build    # use the system FFmpeg instead
```

The script is skipped when the installed copy already matches (a fingerprint of the version and the configure options is stored in the prefix).

| Setting | Default | Meaning |
|---|---|---|
| `--jobs N` | half the CPU cores | `make -j` jobs |
| `--prefix DIR` or `ARIES_FFMPEG_PREFIX` | `~/.local/share/aries/ffmpeg` | Install prefix, no spaces |
| `ARIES_FFMPEG_SRC` | `~/.cache/aries-ffmpeg-src` | Where the source archive is unpacked and built |
| `ARIES_FFMPEG_VERSION` | `8.1.3` | FFmpeg version to download |
| `ARIES_FFMPEG_SHA256` | unset | When set, the downloaded archive must match it. Otherwise the script prints the checksum it computed. |
| `ARIES_FFMPEG_URL` | `https://ffmpeg.org/releases/ffmpeg-<version>.tar.xz` | Alternative download address |
| `--with-openh264`, `--with-svtav1` | off | Also build the OpenH264 and SVT-AV1 encoders |

LGPL options. The build is static, position independent, with no programs, no network access and no autodetection. It never passes `--enable-gpl`, `--enable-nonfree` or `--enable-version3`, and the script stops if the configured result says otherwise. It builds libavcodec, libavformat, libswscale and libswresample. libavdevice and libavfilter are built empty because the binding expects all seven libraries.

| Kind | Included |
|---|---|
| Decoders | H.264, H.265, VP8, VP9, AV1 (libdav1d), Theora, AAC, MP3, Opus, Vorbis, FLAC, ALAC, WebP, PCM variants |
| Encoders | VP8 and VP9 (libvpx), AV1 (libaom, and SVT-AV1 with `--with-svtav1`), H.264 (OpenH264 with `--with-openh264`), Opus, Vorbis, MP3 (when `libmp3lame` is installed), AAC, FLAC, WebP |
| Demuxers | MP4/MOV, Matroska/WebM, Ogg, MP3, FLAC, WAV, AAC |
| Muxers | WebM, MP4, Ogg, Matroska (used by `MediaRecorder`) |
| Hardware | VA-API decoding for H.264, H.265, VP8, VP9 and AV1 |
| Protocol | `file` only |

The codec libraries come from your distribution, so the matching shared libraries (libvpx, libaom, libopus and so on) must be present at run time. The exact configure options are written to `~/.local/share/aries/ffmpeg/aries-ffmpeg-build.txt`.

`scripts/build_ffmpeg.sh` writes `.aries-env`, and `scripts/build.sh` reads it. `.cargo/config.toml` holds no FFmpeg path. `scripts/build-ffmpeg.sh` (with a hyphen) forwards to `scripts/build_ffmpeg.sh`.

With `--no-ffmpeg-build` the system FFmpeg must be 8.1 or newer (libavcodec 62 or newer) and have libvpx, libaom and libopus if you use recording or WebRTC sending.

## 10. V8

Aries uses V8 152.2.0 through the vendored binding in `vendor/v8-152.2.0`. The tree holds the Rust binding and the local `*_ext.cc` bridge sources. At the first build, the build script downloads a matching prebuilt static library and generates or loads the binding.

| Variable | Meaning |
|---|---|
| `RUSTY_V8_ARCHIVE` | Path or URL of a static library to use instead of downloading. |
| `RUSTY_V8_ARCHIVE_SHA256` | 64 hex digits. Pins the archive. |
| `RUSTY_V8_MIRROR` | Base address of a mirror to download from, for networks that cannot reach the default host. |
| `RUSTY_V8_MIRROR_TAG` | Release tag on the mirror. |
| `RUSTY_V8_MIRROR_FALLBACK=1` | Try the mirror when the default download fails. |
| `RUSTY_V8_SRC_BINDING_PATH` | A prebuilt binding file. |
| `RUSTY_V8_SKIP_DOWNLOAD` | Do not download. Use with `RUSTY_V8_ARCHIVE`. |
| `LIBCLANG_PATH` | Clang library folder, needed only when the binding is generated locally (Clang 21 or newer). |

Offline build: download the archive on another machine, copy it over, and set `RUSTY_V8_ARCHIVE=/path/to/archive` and `RUSTY_V8_ARCHIVE_SHA256`.

At run time V8 keeps a compiled-script cache and a startup snapshot under `~/.cache/aries/`. They are not part of the build.

## 11. Built-in pages

The pages `aries://settings`, `aries://notes`, `aries://tasks`, `aries://assist` and `aries://onboarding` are static files in `browser/aries/resources/pages/`, shipped with the source. At run time the browser looks for `resources/` beside the executable, then in the folder named by `ARIES_RESOURCES`, then in the source tree.

`tools/pages/build_pages.sh` regenerates them from a UI source tree. It needs Node.js, `pnpm` (through `corepack enable`) and network access:

```bash
corepack enable
UI_SOURCE=/path/to/ui-source tools/pages/build_pages.sh
```

| Variable | Required | Default | Meaning |
|---|---|---|---|
| `UI_SOURCE` | yes | none | Directory with the UI `package.json`. |
| `WORK_DIR` | no | `${TMPDIR:-/tmp}/aries-pages-build` | Scratch copy of the sources. |
| `KEEP_WORK=1` | no | off | Keep the scratch directory after the build. |

## 12. Fallback fonts

Optional. Installs Noto fonts for scripts that many systems lack (Indic, Southeast Asian, Arabic, Hebrew, Ethiopic, Georgian, Armenian, Tibetan, CJK, colour emoji) into `~/.local/share/aries/fonts`. Each download is checked against a pinned SHA-256; a mismatch deletes the file and stops.

```bash
scripts/install-fallback-fonts.sh [--no-cjk] [--no-emoji] [--dir DIR] [--list]
```

`ARIES_FONT_DIR` (colon-separated folders) adds more font folders at run time. Restart Aries after installing.

## 13. Install to the desktop

```bash
scripts/install.sh                      # to ~/.local
scripts/install.sh --system             # to /usr/local (needs write access)
scripts/install.sh --prefix /opt/aries --set-default
scripts/install.sh --uninstall          # keeps your profile and settings
```

Options: `--binary PATH`, `--resources DIR`, `--prefix DIR`, `--system`, `--set-default`, `--uninstall`. It installs `PREFIX/bin/aries`, `PREFIX/share/aries/resources/`, icons in `PREFIX/share/icons/hicolor/*/apps/org.adrient.aries.png`, the desktop entry `org.adrient.aries.desktop` and the metainfo file. `--set-default` runs `xdg-settings` and `xdg-mime` for `http`, `https`, `text/html` and `application/xhtml+xml`.

Other scripts:

- `scripts/install_desktop.sh` runs `scripts/install.sh` for the built binary. `./install.sh --desktop` calls it after the build.
- `scripts/install-linux-desktop.sh [path-to-aries]` adds only icons and a desktop entry for the current user.
- `scripts/install-engine.sh` downloads a published `aries-engine` archive (`ARIES_RELEASE_BASE_URL`, `ARIES_INSTALL_DIR`, default `~/.local/bin`).
- `scripts/release.py` builds a release archive for `aries-engine`. It reads the version from `engine/aries-engine/Cargo.toml` and refuses to run when the tree has uncommitted changes or the binary was not built with the release profile.

## 14. Memory and disk use

The workspace is large (V8 bindings, layout engine, TLS library, SQLite, FFmpeg bindings). A build uses many gigabytes of memory and disk.

- Close other programs first.
- Limit parallel jobs: `cargo build --release -p aries -j 2`, or `export CARGO_BUILD_JOBS=2`. `install.sh`, `build_ffmpeg.sh` and `build.sh` use half the CPU cores by default; `--jobs 2` lowers it.
- Use `dev-fast` for daily work. `scripts/dev.sh` runs it under `systemd-run --user --scope -p CPUQuota=400% -p MemoryMax=12G --nice=10`, with `ARIES_JOBS` jobs (default 4) and `CARGO_TARGET_DIR` set to `~/.cache/aries-target`. Edit the two limits in the script for your machine.
- Build one crate at a time with `-p` on a small machine.
- Remove build output when you are done: `rm -rf target/release` or `cargo clean -p <crate>`.

## 15. Common build messages

| Message | Cause and fix |
|---|---|
| `The system library alsa was not found` | Install `libasound2-dev`, or build with `--no-default-features`. |
| `Could not find openssl` or `pkg-config not found` | Install `pkg-config` and `libssl-dev`. |
| `fontconfig`, `wayland-client` or `xkbcommon` not found | Install the packages in section 4. |
| `ffmpeg` or `libavcodec` not found | Run `scripts/build_ffmpeg.sh`, then `. ./.aries-env`, or use `scripts/build.sh`. Plain `cargo` does not read `.aries-env` by itself. |
| `FFMPEG_PKG_CONFIG_PATH contains a space` | Move the prefix: `scripts/build_ffmpeg.sh --prefix $HOME/aries-ffmpeg --force-ffmpeg`. |
| `FFmpeg configure failed` | Read `~/.cache/aries-ffmpeg-src/build-<version>/ffbuild/config.log`. Usually a `-dev` package is missing: run `scripts/doctor.sh`. |
| `checksum mismatch` | Run again, or set `ARIES_FFMPEG_URL` to a mirror and `ARIES_FFMPEG_SHA256` to its checksum. |
| `system FFmpeg is too old` | `--no-ffmpeg-build` needs FFmpeg 8.1 or newer. Drop the flag to build FFmpeg here. |
| `required packages not offered by your repositories` | Enable the missing repository (universe on Ubuntu, CRB and EPEL on RHEL-like systems), or install the libraries another way and run `./install.sh --no-deps`. |
| Link error about `--icf=safe` | The linker is not `lld`. Install `lld`. |
| V8 download fails | Check the network or proxy, or use `RUSTY_V8_ARCHIVE` with a local file. |
| `LIBCLANG_PATH not set` | Set `LIBCLANG_PATH=/usr/lib/llvm-21/lib`, or supply `RUSTY_V8_SRC_BINDING_PATH`. |
| Build killed with `signal: 9` | Out of memory. Use `--jobs 1` or `--jobs 2`. |
| `no space left on device` | `target/` is large. Remove old profiles or run `cargo clean -p <crate>`. |
| `aries://settings` shows an error | The browser cannot find `resources/`. Set `ARIES_RESOURCES`. |
| No sound | Built without `linux-audio`, or no ALSA, PulseAudio or PipeWire device. |
| Sandbox message on stderr | The kernel offers no Landlock or seccomp. The browser keeps running. `ARIES_SANDBOX=0` turns the sandbox off. |
| Empty boxes in text | Install the fallback fonts (section 12). |

## 16. Signing releases

Updates, the certificate revocation list and the Certificate Transparency log list are signed with one ed25519 release key. The public half is compiled into the browser. The private half stays on the release machine, outside the repository.

A build without a public key reports updates as unavailable, installs no update, and does not accept a downloaded revocation list or log list. The log list that ships with the build still applies.

### Create the key

```bash
scripts/release/gen-update-key.sh              # key pair in ~/.config/aries-release/
scripts/release/gen-update-key.sh --dir DIR    # another folder, never inside the repository
scripts/release/gen-update-key.sh --force      # replace an existing key
```

The script needs `openssl`. It writes `update-private.pem` (mode 600) and `update-public.b64` to the folder and copies the public key to `engine/platform/aries-update/update_public_key.b64`. It refuses to put the private key inside the repository. Commit the public key file and rebuild. Back up the private key: installed browsers can only trust the key they were built with. The names `update-private.pem` and `aries-release/` are listed in `.gitignore`. Never commit a private key.

`ARIES_UPDATE_PUBLIC_KEY=<base64>` at build time overrides the slot file.

### Sign a release

```bash
scripts/release/sign-release.sh release --version 0.2.0 --out dist/update \
  --base-url https://adrient.com/aries/update/0.2.0 --expires-days 90 \
  --note "What changed" \
  --asset x86_64-unknown-linux-gnu=dist/aries-0.2.0-x86_64.tar.gz
```

This writes `manifest.json` and `manifest.json.sig` and puts a separate signature for each archive inside the manifest. Upload the archives to the base URL and the two manifest files to one of the addresses in `MANIFEST_BASES` (`engine/platform/aries-update/src/lib.rs`). It needs `openssl` 3 and `jq`.

The browser accepts an update only when:

- the manifest signature and each archive signature match the compiled-in key;
- the manifest is not past its `expires` time;
- the manifest version is not lower than the running version or any manifest accepted before (rollback protection, kept in `updates/state.json`);
- the archive SHA-256 matches, and the unpacked binary is unchanged before the swap.

The install writes the new binary beside the old one and swaps it in with one rename. The old binary is kept as `.aries.prev` and the old resources as `.resources.prev`, and the page command `update_rollback` restores them. Publish a new manifest before the old one expires.

### Revocation list and log list

```bash
scripts/release/sign-release.sh crlset crlset.json       # writes crlset.json.sig
scripts/release/gen-security-data.py                     # refreshes the shipped CT log list and HSTS preload list
scripts/release/sign-release.sh ctlogs ct_log_list.json  # signs a log list for download
```

Upload each file with its `.sig` beside it at the addresses in the settings `crlset_url` and `ct_log_list_url` (see [SETTINGS.md](SETTINGS.md)). The format of `crlset.json` is described at the top of `engine/net/aries-fetch/src/revocation/crlset.rs`. Run `gen-security-data.py` before each release: the browser stops enforcing Certificate Transparency when its log list is older than 70 days.

[Back to README](../README.md)

Support: info@adrient.com

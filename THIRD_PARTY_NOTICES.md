# Third-party notices

Aries is built on third-party open-source code. This file lists it, with each project's license.

## Git dependencies

These dependencies are fetched by Cargo from their own repositories. They keep their own names and licenses.

| Crate | Source |
|---|---|
| anyrender, anyrender_vello_cpu | github.com/ldm0/anyrender |
| glifo, vello_common | github.com/ldm0/vello |
| openssl-sys | github.com/lexmount/rust-openssl |
| subsetter | github.com/lexmount/subsetter |
| url, idna | github.com/lexmount/rust-url |
| xml5ever | github.com/lexmount/html5ever |
| v_htmlescape | github.com/lexmount/v_escape |
| cookie | github.com/ldm0/cookie-rs |
| svgtypes | github.com/lexmount/svgtypes |
| taffy | github.com/ldm0/taffy |
| gpui-ce, gpui_ce_platform | github.com/lexmount/gpui-ce |
| rsmpeg, rusty_ffmpeg (FFmpeg bindings, MIT) | github.com/lexmount/rsmpeg, github.com/lexmount/rusty_ffmpeg |

## Vendored crates

| Crate | Path | License |
|---|---|---|
| v8 (rusty_v8) 152.2.0 | `vendor/v8-152.2.0` | MIT |
| deno_v8 0.3.0 | `vendor/deno_v8-0.3.0` | MIT |
| stylo 0.22.0 (Servo style engine) and its crates, renamed `aries_style*` | `vendor/aries-style` | MPL-2.0 (two crates MIT OR Apache-2.0) |
| wasm_dep_analyzer 0.4.0 (Deno authors) | `vendor/wasm_dep_analyzer` | MIT |
| parley, fontique (Linebender text layout) | `vendor/parley` | MIT OR Apache-2.0 |
| wtransport, wtransport-proto 0.7.2 (Biagio Festa) | `vendor/wtransport` | MIT OR Apache-2.0 |
| curl, curl-sys 0.4.91 with libcurl 8.23.0 | `vendor/curl-rust` | MIT (bindings), curl license (libcurl) |
| gpui_ce_linux, gpui_ce_wgpu 0.4.0 (gpui-ce rev 1d433dd, Zed Industries and contributors); the rest of gpui-ce stays a git dependency | `vendor/gpui-ce` | Apache-2.0 |
| zstd 1.6.0 (Meta Platforms) | `vendor/zstd` | BSD-3-Clause OR GPL-2.0 (used under BSD) |
| ngtcp2 1.26.0 | `vendor/ngtcp2` | MIT |
| nghttp3 1.19.0 | `vendor/nghttp3` | MIT |

`vendor/aries-style` comes from the github.com/lexmount/stylo fork at rev 5f19d69.

`vendor/parley` comes from the github.com/lexmount/parley fork at rev b456e27. Aries changed `parley/src/layout/line_break.rs` and `parley/src/layout/data.rs` (marked "Aries") so inline-blocks follow `white-space: nowrap`.

`vendor/wtransport` comes from github.com/BiagioFesta/wtransport at rev 5c35113. Aries added GOAWAY frame and DRAIN_WEBTRANSPORT_SESSION capsule handling (`Connection::draining`, marked "Aries patch") in `wtransport-proto/src/frame.rs`, `wtransport-proto/src/stream.rs`, `wtransport/src/driver/mod.rs`, `wtransport/src/driver/streams/settings.rs`, `wtransport/src/driver/streams/connect.rs` and `wtransport/src/connection.rs`. Examples and tests were left out.

`vendor/wasm_dep_analyzer` comes from the github.com/ldm0/wasm_dep_analyzer fork.

`vendor/curl-rust` comes from the github.com/lexmount/curl-rust fork at rev 0392e12 (git history left out). Aries added the `zstd` and `http3` features in `curl-sys/build.rs`, `curl-sys/Cargo.toml` and `Cargo.toml` (marked "Aries"): the build script compiles the zstd decoder, ngtcp2 with its BoringSSL-compatible crypto helper (used with AWS-LC) and nghttp3 from `vendor/`. `vendor/zstd`, `vendor/ngtcp2` and `vendor/nghttp3` are the unchanged release tarballs (SHA-256 `2ba599ae...`, `85174d67...`, `0dc9a55d...`).

Aries modified libcurl in `vendor/curl-rust/curl-sys/curl` (each change is marked "Aries change"): a new easy option `CURLOPT_ARIES_PRECONNECT` (`include/curl/curl.h`, defined outside the option enum; `lib/urldata.h`, `lib/setopt.c`, `lib/multi.c`, `lib/http2.c`). A transfer with this option stops after the connection is ready (TCP, TLS, ALPN, HTTP/2 preface), like `CURLOPT_CONNECT_ONLY`, but the connection is not marked connect-only, so it returns to the connection pool and the next request to the same origin reuses it. The constant is also added to `curl-sys/lib.rs`. These modified files remain under the curl license.

## Media (audio and video)

| Library | Use in Aries | License | How it is linked |
|---|---|---|---|
| FFmpeg 8.1.3 (libavcodec, libavformat, libavutil, libswscale, libswresample) | Decodes H.264, H.265, VP8, VP9, AV1, Theora, AAC, Opus, Vorbis, MP3, FLAC, ALAC and PCM; reads MP4, WebM, Ogg, MP3, FLAC, WAV | LGPL-2.1-or-later (built without GPL parts) | Static, built by `scripts/build_ffmpeg.sh` |
| dav1d (VideoLAN) | AV1 software decoding through FFmpeg | BSD-2-Clause | Shared system library |
| libva (Intel) | VA-API hardware video decoding | MIT | Shared system library |
| libdrm | GPU device access for VA-API | MIT | Static |
| cpal | Speaker output on Linux (ALSA, PipeWire, PulseAudio) | Apache-2.0 | crates.io |

FFmpeg is linked statically under the LGPL. FFmpeg's source is at
https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz, and `scripts/build_ffmpeg.sh`
holds the exact configuration, so anyone can rebuild FFmpeg and relink Aries
with their own copy.

## Ad and tracker blocking

| Part | Use in Aries | License |
|---|---|---|
| adblock (adblock-rust, Brave Software) | Filter engine for network blocking and element hiding | MPL-2.0 |
| EasyList, EasyPrivacy (easylist.to) | Filter lists, downloaded at run time and not shipped with Aries | GPL-3.0-or-later or CC BY-SA 3.0 |


## Icons and wallpapers

| Part | Use in Aries | License |
|---|---|---|
| Hugeicons core free icons (`@hugeicons/core-free-icons` 4.4.0) | Window icons, converted by `tools/brand/gen_icons.py` into `browser/aries/src/icons/data.rs` | MIT |
| Wikimedia Commons photos | Bundled wallpapers in `browser/aries/resources/wallpapers` (authors in the wallpaper table below) | CC0 1.0 |

## WebGL and WebGPU

| Part | Use in Aries | License |
|---|---|---|
| Deno `deno_webgpu` (ext/webgpu), the Deno authors | Design reference for `engine/script/aries-webgpu` (resource table, descriptor reading, error scopes, buffer mapping). No source copied. | MIT |
| wgpu-hal `gles/egl.rs` | Pattern for EGL context creation in `engine/script/aries-webgl`. No source copied. | MIT OR Apache-2.0 |
| wgpu, naga, khronos-egl | Dependencies | MIT OR Apache-2.0 |

All other crates.io dependencies are listed in `Cargo.lock`. Each one keeps its own license.

## Built-in pages: source availability (MPL-2.0 section 3.2)

The files in `browser/aries/resources/pages/` (`*.html`, `assets/*`) are compiled
from the upstream Svelte UI named in the section above, modified by Aries:

* Tauri's JavaScript API (`@tauri-apps/api`) is replaced by small shims that call
  Aries (`tools/pages/overlay/src/aries/shim/*`, `aries-bridge.js`).
* A page entry and host component were added
  (`tools/pages/overlay/src/entries/aries-page.ts`,
  `tools/pages/overlay/src/app/aries/AriesPage.svelte`, `vite.aries.config.ts`)
  together with the page html files.
* Visible names, links, logos, ids and the default theme were rebranded to
  Aries / Adrient, and the Aries palettes were added as theme presets
  (`tools/pages/rebrand.py`, applied to a copy at build time).

The Source Code Form of the modified files is the upstream repository plus the
overlay and `rebrand.py` in `tools/pages/`; `tools/pages/build_pages.sh`
reproduces `browser/aries/resources/pages/` from them. Modified files remain
under the MPL-2.0. `aries-bridge.js` is original Aries code covered by Aries'
own license. The upstream icon and wordmark are replaced by Aries' own; the
upstream name belongs to its respective owners.

## Wallpapers

These photos ship with Aries as new tab wallpapers. Each file is published on
Wikimedia Commons under the CC0 1.0 public domain dedication (the
Unsplash-sourced photos were released there as CC0 by their authors).
Attribution is not required; it is given out of respect for the photographers.
Files were resized to at most 3840x2160 and recompressed; `thumbs/` holds
480x300 previews for the Customize panel.

| File | Title | Author | License | Source |
|---|---|---|---|---|
| unspoilt-wilderness.jpg | Unspoilt wilderness | David Marcu | CC0 | <https://commons.wikimedia.org/wiki/File:Alone_in_the_unspoilt_wilderness_(Unsplash).jpg> |
| matterhorn-sunset.jpg | Matterhorn at sunset | Sam Ferrara | CC0 | <https://commons.wikimedia.org/wiki/File:Matterhorn_sunset_2016_(Unsplash).jpg> |
| lofoten-norway.jpg | Lofoten, Norway | Johannes Groll | CC0 | <https://commons.wikimedia.org/wiki/File:Lofoten,_Norway_(Unsplash).jpg> |
| landmannalaugar-slope.jpg | Landmannalaugar slope | Syony | CC0 | <https://commons.wikimedia.org/wiki/File:Colorful_mountain_slope_in_Landmannalaugar.jpg> |
| polar-lights-over-dark-trees.jpg | Polar lights | Vincent Guth | CC0 | <https://commons.wikimedia.org/wiki/File:Polar_lights_over_dark_trees_(Unsplash).jpg> |
| alaskan-glacier.jpg | Alaskan glacier | Bherzhaft | CC0 | <https://commons.wikimedia.org/wiki/File:Alaskan_Glacier_2026.jpg> |
| mount-fuji-sunset.jpg | Mount Fuji at sunset | Romain Guy | CC0 | <https://commons.wikimedia.org/wiki/File:Mount_Fuji_at_sunset,_March_2025.jpg> |
| waterfall-on-a-green-cliff.jpg | Waterfall on a green cliff | Veeterzy | CC0 | <https://commons.wikimedia.org/wiki/File:Waterfall_on_a_green_cliff_(Unsplash).jpg> |
| forest-clearing.jpg | Forest clearing | Anton Gudkov | CC0 | <https://commons.wikimedia.org/wiki/File:Forest_clearing_from_above_1_(Unsplash).jpg> |
| perito-moreno-glacier.jpg | Perito Moreno glacier | Stch2022 | CC0 | <https://commons.wikimedia.org/wiki/File:Looking_out_from_the_observation_deck_of_the_Perito_Moreno_Glacier_in_Los_Glaciers_National_Park_in_Southern_Argentine_Patagonia.jpg> |
| sunset-rolling-waves.jpg | Sunset waves | Mingiki | CC0 | <https://commons.wikimedia.org/wiki/File:Sunset_rolling_waves.jpg> |
| atacama-bus.jpg | Atacama bus | Pablo Garcia Saldaña | CC0 | <https://commons.wikimedia.org/wiki/File:Abandoned_bus_in_San_Pedro_de_Atacama_(Unsplash).jpg> |

## web-platform-tests

The test files in `tools/aries-wpt-compat/fixtures/wpt/` come from the
web-platform-tests project under the 3-Clause BSD License:

Copyright © web-platform-tests contributors

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## Credits for the feature waves (merge M1)

Design references (no code copied unless a row says so):

| Project | Use in Aries | License |
|---|---|---|
| Blitz (paint scene and raster code in `engine/paint/aries-paint` and parts of `engine/layout/aries-layout`, adapted at commit d788124ab881f9bb537cb452ec1d837604a374a8) | Narrowly adapted scene, border, brush, effects and image painting; the raster screenshot path. | MIT OR Apache-2.0 |
| Ladybird (LibWebView stores, RequestServer, ImageDecoder, WebContent, LibIPC, browser identity approach) | Layout of the browser data stores and of the process model (`aries-ipc`, `aries-process`, `aries-sandbox`), and the user agent identity policy. Names and behavior only. | BSD-2-Clause |
| Zephium (`zephium-import` and the page command shapes) | Browser import readers ported to `engine/storage/aries-stores/src/import/` (`chromium.rs`, `firefox.rs`, `icons.rs`, `mozlz4.rs`, `snapshot.rs`, `zen.rs`); page and command shapes for the library, passwords, extensions, site, system, work and AI pages are re-implemented. Modified files stay under the MPL-2.0. | MPL-2.0 |
| NSS on-disk key format (key4.db, logins.json) | `import/firefox_nss.rs` is a new implementation written against the public format description. | n/a |
| Chrome DevTools frontend | Served from `browser/aries/resources/devtools` (fetched by `tools/devtools/fetch_devtools.py`). | BSD-3-Clause |
| pdf.js | The built-in PDF viewer (`aries://pdf/`), copied from npm by `tools/pages/build_pages.sh`. | Apache-2.0 |
| European Central Bank reference rates | Currency answers in the address bar. | ECB terms of use |
| Have I Been Pwned (range API) | Password breach check by k-anonymity. | Terms of the service |

Libraries added to the build:

| Crate or library | Use | License |
|---|---|---|
| web-audio-api (and symphonia, rubato, realfft, hrtf, fft-convolver, creek) | Web Audio graph (`aries-webaudio`) | MIT, MPL-2.0 (symphonia), Apache-2.0 |
| webrtc (webrtc-rs), rcgen | WebRTC (`aries-webrtc`) | MIT OR Apache-2.0 |
| openh264 (Cisco OpenH264 source) | H.264 in WebRTC. Built from source, so it does not carry Cisco's patent licence; decide before shipping. | BSD-2-Clause |
| opus (libopus) | Opus in WebRTC | BSD-3-Clause |
| nokhwa | Camera capture through V4L2 | Apache-2.0 |
| pipewire (optional), ashpd, zbus | Screen share, portals, D-Bus | MIT |
| quinn, rustls through wtransport | WebTransport | MIT OR Apache-2.0 |
| rusb with libusb (vendored), hidapi, serialport, midir, evdev, openxr | WebUSB, WebHID, Web Serial, Web MIDI, Gamepad, WebXR (`aries-devices`). libusb is LGPL-2.1-or-later and is linked statically: decide whether to link it dynamically. | MIT, Apache-2.0, MPL-2.0 (serialport), LGPL-2.1+ (libusb) |
| spellbook | Hunspell dictionaries (`aries-spell`) | MIT |
| zip, flate2 | Extension packages (`aries-webext`) | MIT |
| ctap-hid-fido2 (optional feature) | USB security keys | MIT |
| chacha20poly1305, p256, sha1, sha2, hex, zeroize | Password vault and web push | MIT OR Apache-2.0 |
| jxl-oxide (and its jxl-* crates, moxcms) | JPEG XL decoding (`aries-image`): stills, animation, progressive, HDR, ICC | MIT OR Apache-2.0, BSD-3-Clause OR Apache-2.0 (moxcms) |
| tiny-skia, libwebp (through `webp`), image-webp | Canvas 2D raster and WebP | BSD-3-Clause, MIT OR Apache-2.0 |
| axum, tokio-tungstenite | MCP server and DevTools bridge | MIT |
| Noto fonts (Indic scripts, CJK, color emoji), installed on request by `scripts/install-fallback-fonts.sh` | Fallback fonts | SIL OFL 1.1 |
| Chromium HSTS preload list (`transport_security_state_static.json`), copied into `engine/net/aries-fetch/data/hsts_preload.txt` by `scripts/release/gen-security-data.py` | Hosts reached over https only | BSD-3-Clause |
| Google Certificate Transparency log list (`log_list.json`), reduced into `engine/net/aries-fetch/data/ct_log_list.json` by the same script | Known logs for SCT checks | Google publishes the list for public use; no licence file ships with it, check before redistributing |

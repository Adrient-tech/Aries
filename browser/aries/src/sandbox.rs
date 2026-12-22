//! Process hardening and helper processes for the Aries browser.
//!
//! - `init` installs the Landlock and seccomp sandbox (see `aries-sandbox`).
//! - Helper processes (see .agents/design/process-model.md), all started as
//!   `aries --aries-helper=<kind>` and all ON by default (`ARIES_NO_PROCESSES=1`
//!   turns them off, each has a `=0` switch):
//!   - `image-decode`: a general decode service (decode and probe raster images)
//!     under the strictest policy. `ARIES_DECODE_PROCESS`.
//!   - `network` and `fetch`: socket broker, HTTP, cookies, cache and CORS in
//!     their own sandbox. `ARIES_NET_PROCESS` (`1` broker only, `2` or unset all).
//!   - `media`: audio and video decode. `ARIES_MEDIA_PROCESS`.
//!   - `renderer`: one engine per tab and site, started from host.rs.
//!     `ARIES_PROCESS_PER_SITE`.
//!   `ARIES_NO_PROCESSES=1` turns every helper off (kill switch).
//!
//! Messages use the framed codec of `aries-ipc`; the generic spawn, restart
//! and give-up logic lives in `aries-process`.

use std::{
    io::Cursor,
    path::Path,
    sync::atomic::AtomicBool,
    time::Duration,
};

use aries_ipc::{Bytes, Channel, DecodeError, Decoder, Encoder, IpcError, Wire};
use aries_process::{
    HELPER_FD, RpcHelper,
    flags,
    net::{NetClient, NetOutcome, NetRequest, NetResponse},
};
use image::{ImageReader, Limits};

/// A decode request bigger than this is refused by the helper.
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
/// How long the browser waits for the helper to answer one request.
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
/// After this many failures in a row the browser stops trying the helper.
const MAX_HELPER_FAILURES: u32 = 3;

/// Install the sandbox. Call after the profile and cache folders are known
/// and before any other thread starts. Failures are logged, never fatal;
/// `ARIES_SANDBOX=0` turns it off.
pub fn init(profile: Option<&Path>) {
    // The thread that starts helpers must exist before the sandbox, so helpers
    // do not inherit the browser's rules (see `aries_process::start_spawner`).
    if !flags::killed() {
        aries_process::start_spawner();
    }
    // The network broker must start before the sandbox (the helper must not
    // inherit a TCP-connect ban) and before threads (it sets proxy variables).
    let broker = flags::net_process()
        .then(|| aries_process::broker::start(&broker_dir()))
        .flatten();
    if !aries_sandbox::enabled() {
        install_helper_backed_decoding();
        return;
    }
    let (config_dir, cache_dir, downloads_dir) = prepare_dirs(profile, true);
    let mut policy = aries_sandbox::browser_policy(&aries_sandbox::BrowserPaths {
        profile_dir: profile.map(Path::to_path_buf),
        cache_dir: Some(cache_dir.clone()),
        config_dir: Some(config_dir),
        downloads_dir,
    });
    // Built-in pages, wallpapers and brand files. In development builds they
    // sit in the source tree, outside the folders allowed above.
    if let Some(resources) = crate::wallpaper::resource_dir() {
        policy.allow_read(resources);
    }
    // With the broker running, this process needs no TCP connections of its
    // own: every libcurl user goes through the broker's socket.
    policy.deny_tcp_connect = broker.is_some();
    let report = aries_sandbox::apply(&policy);
    eprintln!("aries: sandbox {}", report.summary());
    // After the sandbox: the media dispatcher thread must inherit the rules.
    install_helper_backed_decoding();
    // The network helper, if used, may write only to the cache folder.
    NET.set_cache_dir(&cache_dir);
}

/// Private folder for the broker's socket: `$XDG_RUNTIME_DIR/aries`, or the
/// cache folder when there is no runtime folder.
fn broker_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(|dir| std::path::PathBuf::from(dir).join("aries"))
        .unwrap_or_else(|| crate::settings::cache_dir().join("run"))
}

/// Sandbox for a renderer process: the browser policy without the downloads
/// folder. Must run before the renderer starts any thread.
pub fn init_renderer(profile: Option<&Path>) {
    if !aries_sandbox::enabled() {
        install_helper_backed_decoding();
        return;
    }
    let (config_dir, cache_dir, _) = prepare_dirs(profile, false);
    let mut policy = aries_sandbox::renderer_policy(&aries_sandbox::BrowserPaths {
        profile_dir: profile.map(Path::to_path_buf),
        cache_dir: Some(cache_dir),
        config_dir: Some(config_dir),
        downloads_dir: None,
    });
    if let Some(resources) = crate::wallpaper::resource_dir() {
        policy.allow_read(resources);
    }
    // The process for local files (`file://` pages) may read the user's files:
    // that is what such a page is for. It is a separate process, and a page
    // that moves to a web site leaves it (the site rules start a new process).
    if aries_process::net::helper_arg("--site=").as_deref() == Some("file://") {
        for dir in local_file_roots() {
            policy.allow_read(dir);
        }
    }
    // The parent's broker (inherited proxy variables) carries all traffic.
    policy.deny_tcp_connect = aries_process::broker::proxy_url().is_some();
    let report = aries_sandbox::apply(&policy);
    eprintln!("aries: renderer sandbox {}", report.summary());
    install_helper_backed_decoding();
}

/// Folders a `file://` page may read: the home folder and the usual places
/// for other disks and shared data.
fn local_file_roots() -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = ["/mnt", "/media", "/run/media", "/srv", "/var/www", "/home"]
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        roots.push(std::path::PathBuf::from(home));
    }
    roots
}

/// Routes image decoding (`aries-image`) and audio/video decoding
/// (`aries-video`) through the sandboxed helpers when `ARIES_DECODE_PROCESS=1`.
/// Starts a thread, so call it after the sandbox is applied.
fn install_helper_backed_decoding() {
    install_engine_decoders();
    // `ARIES_NET_PROCESS=2`: every FetchClient sends its requests to a network
    // helper (HTTP, TLS, cookies, HTTP cache, CORS run there).
    if flags::fetch_service() {
        aries_fetch::remote::install_connector(connect_fetch_service);
    }
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    aries_video::install_remote_media_if_enabled();
}

/// Creates the folders the rules attach to and returns them.
fn prepare_dirs(
    profile: Option<&Path>,
    with_downloads: bool,
) -> (std::path::PathBuf, std::path::PathBuf, Option<std::path::PathBuf>) {
    let config_dir = crate::settings::config_dir();
    let cache_dir = crate::settings::cache_dir();
    // The rules attach to existing folders, so create them first.
    for dir in [&config_dir, &cache_dir] {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Some(profile) = profile {
        let _ = std::fs::create_dir_all(profile);
    }
    let downloads_dir = if with_downloads { dirs::download_dir() } else { None };
    if let Some(dir) = &downloads_dir {
        let _ = std::fs::create_dir_all(dir);
    }
    (config_dir, cache_dir, downloads_dir)
}

/// `aries --aries-helper=v8-snapshot <kind> <output>`: build one V8 startup
/// snapshot file. Started by the browser in the background; a failure only
/// means isolates keep starting without a snapshot.
fn v8_snapshot_helper() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(2);
    let kind = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing snapshot kind"))?;
    let out = args
        .next()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("missing snapshot output path"))?;
    // Only the cache folder may receive the file.
    let snapshot_dir = crate::settings::cache_dir().join("v8-snapshot");
    anyhow::ensure!(
        out.parent() == Some(snapshot_dir.as_path()),
        "snapshot output must be inside {}",
        snapshot_dir.display()
    );
    aries_core::run_v8_snapshot_helper(&kind, &out)
}

/// Entry point for `aries --aries-helper=<kind>`. Runs instead of the browser.
pub fn run_helper(kind: &str) -> anyhow::Result<()> {
    match kind {
        "image-decode" => image_decode_helper(),
        "network" => Ok(aries_process::net::run_network_helper()?),
        "fetch" => fetch_service_helper(),
        "renderer" => crate::host::run_renderer_child(),
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        "media" => media_helper(),
        "v8-snapshot" => v8_snapshot_helper(),
        // Start-up check of zero-copy WebGL/video; see `aries_gpu_layer::probe`.
        // Not sandboxed: it needs the GPU. A driver abort only ends this child.
        "gpu-probe" => aries_webgl::probe::run().map_err(|error| anyhow::anyhow!(error)),
        other => anyhow::bail!("unknown helper {other}"),
    }
}

// ---- Decode service: protocol --------------------------------------------------

/// Browser to decoder.
enum DecodeRequest {
    /// Decode a raster image, shrink it to fit `max_dim` and return RGBA pixels.
    Image { max_dim: u32, max_alloc: u64, bytes: Bytes },
    /// Read only the size and format. Cheap: no pixels are allocated.
    Probe { bytes: Bytes },
    /// Rasterize an SVG so its longer side is `target` pixels. The page
    /// address resolves relative references (which the helper cannot load).
    Svg { bytes: Bytes, url: String, target: u32 },
    /// The page engine's still-image decode (`aries_image::decode_raster_image`):
    /// full size, the engine's own codecs and limits.
    EngineRaster { bytes: Bytes },
    /// The page engine's animation decode (`decode_animated_image_with_limit`).
    EngineAnimation { bytes: Bytes, max_decoded: u64 },
}

impl Wire for DecodeRequest {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Image { max_dim, max_alloc, bytes } => {
                out.u8(0).u32(*max_dim).u64(*max_alloc);
                bytes.encode(out);
            }
            Self::Probe { bytes } => {
                out.u8(1);
                bytes.encode(out);
            }
            Self::Svg { bytes, url, target } => {
                out.u8(2);
                bytes.encode(out);
                out.str(url).u32(*target);
            }
            Self::EngineRaster { bytes } => {
                out.u8(3);
                bytes.encode(out);
            }
            Self::EngineAnimation { bytes, max_decoded } => {
                out.u8(4);
                bytes.encode(out);
                out.u64(*max_decoded);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        match input.u8()? {
            0 => Ok(Self::Image { max_dim: input.u32()?, max_alloc: input.u64()?, bytes: input.get()? }),
            1 => Ok(Self::Probe { bytes: input.get()? }),
            2 => Ok(Self::Svg { bytes: input.get()?, url: input.string()?, target: input.u32()? }),
            3 => Ok(Self::EngineRaster { bytes: input.get()? }),
            4 => Ok(Self::EngineAnimation { bytes: input.get()?, max_decoded: input.u64()? }),
            other => Err(DecodeError::BadTag(other)),
        }
    }
}

/// Decoder to browser.
enum DecodeResponse {
    Image { width: u32, height: u32, rgba: Bytes },
    Probed { width: u32, height: u32, format: String },
    /// The data is not a decodable image (or a limit was hit).
    Invalid,
    /// Every frame of an animation (or a still image as one frame).
    Animation(AnimationWire),
}

/// `aries_image::AnimatedImage` on the wire.
struct AnimationWire {
    /// 0 png, 1 jpeg, 2 gif, 3 webp, 4 bmp, 5 avif, 6 jxl.
    format: u8,
    width: u32,
    height: u32,
    /// `None` loops forever.
    plays: Option<u32>,
    frames: Vec<(Bytes, u32)>,
    truncated: bool,
}

impl Wire for AnimationWire {
    fn encode(&self, out: &mut Encoder) {
        out.u8(self.format).u32(self.width).u32(self.height);
        self.plays.encode(out);
        self.frames.encode(out);
        out.bool(self.truncated);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            format: input.u8()?,
            width: input.u32()?,
            height: input.u32()?,
            plays: input.get()?,
            frames: input.get()?,
            truncated: input.bool()?,
        })
    }
}

impl AnimationWire {
    fn from_image(image: aries_image::AnimatedImage) -> Self {
        use aries_image::{AnimationLoops, RasterImageFormat as Format};
        Self {
            format: match image.format {
                Format::Png => 0,
                Format::Jpeg => 1,
                Format::Gif => 2,
                Format::WebP => 3,
                Format::Bmp => 4,
                Format::Avif => 5,
                Format::Jxl => 6,
            },
            width: image.width,
            height: image.height,
            plays: match image.loops {
                AnimationLoops::Infinite => None,
                AnimationLoops::Finite(plays) => Some(plays),
            },
            frames: image
                .frames
                .into_iter()
                .map(|frame| (Bytes(frame.image.rgba), frame.duration_ms))
                .collect(),
            truncated: image.truncated,
        }
    }

    /// Back to the engine type. Sizes are checked again by aries-image.
    fn into_image(self) -> Option<aries_image::AnimatedImage> {
        use aries_image::{AnimationFrame, AnimationLoops, RasterImageFormat as Format, RgbaImage};
        let format = match self.format {
            0 => Format::Png,
            1 => Format::Jpeg,
            2 => Format::Gif,
            3 => Format::WebP,
            4 => Format::Bmp,
            5 => Format::Avif,
            6 => Format::Jxl,
            _ => return None,
        };
        let mut frames = Vec::with_capacity(self.frames.len());
        for (rgba, duration_ms) in self.frames {
            let image = RgbaImage::try_new(self.width, self.height, rgba.0).ok()?;
            frames.push(AnimationFrame { image, duration_ms });
        }
        Some(aries_image::AnimatedImage {
            format,
            width: self.width,
            height: self.height,
            loops: self.plays.map_or(AnimationLoops::Infinite, AnimationLoops::Finite),
            frames,
            truncated: self.truncated,
        })
    }
}

impl Wire for DecodeResponse {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Image { width, height, rgba } => {
                out.u8(0).u32(*width).u32(*height);
                rgba.encode(out);
            }
            Self::Probed { width, height, format } => {
                out.u8(1).u32(*width).u32(*height).str(format);
            }
            Self::Invalid => {
                out.u8(2);
            }
            Self::Animation(animation) => {
                out.u8(3);
                animation.encode(out);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        match input.u8()? {
            0 => Ok(Self::Image { width: input.u32()?, height: input.u32()?, rgba: input.get()? }),
            1 => Ok(Self::Probed { width: input.u32()?, height: input.u32()?, format: input.string()? }),
            2 => Ok(Self::Invalid),
            3 => Ok(Self::Animation(input.get()?)),
            other => Err(DecodeError::BadTag(other)),
        }
    }
}

// ---- Decode service: browser side ---------------------------------------------

/// Pixels from a decoded image: 4 bytes per pixel, RGBA order.
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Image decode helpers. A page decodes many images at once, so there are
/// several helper processes; a request goes to an idle one, and each helper
/// restarts and gives up on its own (the work then runs in process).
const DECODER_POOL: usize = 4;
static DECODERS: [RpcHelper; DECODER_POOL] = [
    RpcHelper::new("image-decode", HELPER_TIMEOUT, MAX_HELPER_FAILURES),
    RpcHelper::new("image-decode", HELPER_TIMEOUT, MAX_HELPER_FAILURES),
    RpcHelper::new("image-decode", HELPER_TIMEOUT, MAX_HELPER_FAILURES),
    RpcHelper::new("image-decode", HELPER_TIMEOUT, MAX_HELPER_FAILURES),
];
static NEXT_DECODER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct DecoderPool;

impl DecoderPool {
    fn call<Req: Wire, Resp: Wire>(&self, request: &Req, max_response: usize) -> Result<Resp, aries_process::Unavailable> {
        let start = NEXT_DECODER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let in_order = || (0..DECODER_POOL).map(|offset| &DECODERS[(start + offset) % DECODER_POOL]);
        let pick = in_order()
            .find(|helper| helper.is_idle() && !helper.given_up())
            .or_else(|| in_order().find(|helper| !helper.given_up()));
        match pick {
            Some(helper) => helper.call(request, max_response),
            None => Err(aries_process::Unavailable),
        }
    }
}

static DECODER: DecoderPool = DecoderPool;

/// Decode a raster image (PNG, JPEG, GIF, WebP, ICO, BMP) and shrink it to fit
/// `max_dim` x `max_dim`. With `ARIES_DECODE_PROCESS=1` the work happens in a
/// sandboxed helper process; if the helper cannot start or breaks, it falls
/// back to decoding in this process. Returns `None` for data that is not a
/// supported raster image (SVG is not handled here).
///
/// Used by favicon.rs. The engine's own image loader (`aries-image`) still decodes in process.
pub fn decode_image(bytes: &[u8], max_dim: u32, max_alloc: u64) -> Option<DecodedImage> {
    if flags::decode_process() && bytes.len() + 64 <= MAX_REQUEST_BYTES {
        let request = DecodeRequest::Image { max_dim, max_alloc, bytes: Bytes(bytes.to_vec()) };
        let limit = usize::try_from(max_alloc).unwrap_or(usize::MAX).saturating_add(4096);
        match DECODER.call::<_, DecodeResponse>(&request, limit) {
            Ok(DecodeResponse::Image { width, height, rgba }) => {
                // Never trust the helper's size: it must match the bytes and the caller's limit.
                let expected = u64::from(width) * u64::from(height) * 4;
                if width == 0 || height == 0 || expected > max_alloc || expected != rgba.0.len() as u64 {
                    eprintln!("aries: image-decode helper sent an impossible image");
                    return decode_local(bytes, max_dim, max_alloc);
                }
                return Some(DecodedImage { width, height, rgba: rgba.0 });
            }
            Ok(DecodeResponse::Invalid) => return None,
            Ok(DecodeResponse::Probed { .. } | DecodeResponse::Animation(_)) | Err(_) => {}
        }
    }
    decode_local(bytes, max_dim, max_alloc)
}

/// Width, height and format name (for example `Png`) of a raster image
/// without decoding its pixels. Uses the helper like `decode_image`.
#[allow(dead_code)]
pub fn probe_image(bytes: &[u8]) -> Option<(u32, u32, String)> {
    if flags::decode_process() && bytes.len() + 64 <= MAX_REQUEST_BYTES {
        let request = DecodeRequest::Probe { bytes: Bytes(bytes.to_vec()) };
        match DECODER.call::<_, DecodeResponse>(&request, 4096) {
            Ok(DecodeResponse::Probed { width, height, format }) if format.len() <= 64 => {
                return Some((width, height, format));
            }
            Ok(DecodeResponse::Invalid) => return None,
            _ => {}
        }
    }
    probe_local(bytes)
}

/// Rasterize an SVG (longer side `target` pixels, at most 512). With
/// `ARIES_DECODE_PROCESS=1` the SVG parser and renderer run in the sandboxed
/// helper, which has no file or network access (so external references stay
/// unresolved); otherwise, or if the helper breaks, it runs in this process.
pub fn rasterize_svg(bytes: &[u8], url: &url::Url, target: u32) -> Option<DecodedImage> {
    let target = target.clamp(1, 512);
    if flags::decode_process() && bytes.len() + 64 <= MAX_REQUEST_BYTES {
        let request = DecodeRequest::Svg { bytes: Bytes(bytes.to_vec()), url: url.to_string(), target };
        let limit = (target as usize) * (target as usize) * 4 + 4096;
        match DECODER.call::<_, DecodeResponse>(&request, limit) {
            Ok(DecodeResponse::Image { width, height, rgba }) => {
                let expected = u64::from(width) * u64::from(height) * 4;
                if width == 0 || height == 0 || width > 512 || height > 512 || expected != rgba.0.len() as u64 {
                    eprintln!("aries: image-decode helper sent an impossible SVG raster");
                    return rasterize_svg_local(bytes, url, target);
                }
                return Some(DecodedImage { width, height, rgba: rgba.0 });
            }
            Ok(DecodeResponse::Invalid) => return None,
            Ok(DecodeResponse::Probed { .. } | DecodeResponse::Animation(_)) | Err(_) => {}
        }
    }
    rasterize_svg_local(bytes, url, target)
}

fn rasterize_svg_local(bytes: &[u8], url: &url::Url, target: u32) -> Option<DecodedImage> {
    let image = aries_svg_dom::SvgImageDocument::parse(bytes, url.clone()).ok()?;
    let natural = image.metadata();
    let (width, height) = (natural.concrete_width, natural.concrete_height);
    if [width, height].iter().any(|&axis| !axis.is_finite() || axis <= 0.0) {
        return None;
    }
    let scale = target as f32 / width.max(height);
    let width = (width * scale).round().max(1.0) as u32;
    let height = (height * scale).round().max(1.0) as u32;
    let scene = image.layout(aries_layout::LayoutSize::new(width as f32, height as f32))?;
    let raster = aries_paint::raster_svg_scene(&scene, width, height).ok()?;
    Some(DecodedImage { width, height, rgba: raster.rgba })
}

/// Routes the page engine's image decoding (`aries-image`) through the decode
/// helper. Called by `init` and `init_renderer` when `ARIES_DECODE_PROCESS=1`;
/// never in the helper itself, which decodes with the plain codecs.
fn install_engine_decoders() {
    if !flags::decode_process() {
        return;
    }
    aries_image::set_remote_raster_decoder(engine_raster_in_helper);
    aries_image::set_remote_animation_decoder(engine_animation_in_helper);
}

fn engine_raster_in_helper(bytes: &[u8], metadata: &aries_image::RasterImageMetadata) -> Option<Vec<u8>> {
    if bytes.len() + 64 > MAX_REQUEST_BYTES {
        return None;
    }
    let expected = metadata.decoded_byte_len();
    let request = DecodeRequest::EngineRaster { bytes: Bytes(bytes.to_vec()) };
    match DECODER.call::<_, DecodeResponse>(&request, expected + 4096) {
        Ok(DecodeResponse::Image { width, height, rgba })
            if width == metadata.width && height == metadata.height && rgba.0.len() == expected =>
        {
            Some(rgba.0)
        }
        // Invalid data, a mismatch or no helper: aries-image decodes locally,
        // which reports the real error for invalid data.
        _ => None,
    }
}

fn engine_animation_in_helper(bytes: &[u8], max_decoded: usize) -> Option<aries_image::AnimatedImage> {
    if bytes.len() + 64 > MAX_REQUEST_BYTES {
        return None;
    }
    let request = DecodeRequest::EngineAnimation { bytes: Bytes(bytes.to_vec()), max_decoded: max_decoded as u64 };
    // Room for every frame plus the per-frame headers.
    let limit = max_decoded.saturating_add(1 << 20);
    match DECODER.call::<_, DecodeResponse>(&request, limit) {
        Ok(DecodeResponse::Animation(animation)) => animation.into_image(),
        _ => None,
    }
}

/// The decoder itself. Runs in the helper, or in the browser as the fallback.
fn decode_local(bytes: &[u8], max_dim: u32, max_alloc: u64) -> Option<DecodedImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    let rgba = reader
        .decode()
        .ok()?
        .thumbnail(max_dim, max_dim)
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(DecodedImage {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

fn probe_local(bytes: &[u8]) -> Option<(u32, u32, String)> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let format = reader.format()?;
    let (width, height) = reader.into_dimensions().ok()?;
    Some((width, height, format!("{format:?}")))
}

// ---- Network: browser side ---------------------------------------------------------

static NET: NetClient = NetClient::new();

/// Fetches a URL over http or https and returns the whole response. With
/// `ARIES_NET_PROCESS=1` the request goes through the sandboxed network
/// helper; if the helper is off, busy or broken, libcurl runs in this process.
///
/// Used by wallpaper.rs `get`. The AI transport and sync client use their own curl code.
pub fn net_fetch(request: &NetRequest, cancel: Option<&AtomicBool>) -> Result<NetResponse, String> {
    // With the broker running, plain libcurl here already goes through the
    // helper (proxy variables), and the request helper could not connect anyway.
    if flags::net_process() && aries_process::broker::proxy_url().is_none() {
        match NET.fetch(request, cancel) {
            Ok(response) => return Ok(response),
            Err(NetOutcome::Failed(message)) => return Err(message),
            Err(NetOutcome::Unavailable | NetOutcome::Done { .. }) => {}
        }
    }
    net_fetch_local(request)
}

/// The in-process fallback: plain libcurl, same limits as the helper.
fn net_fetch_local(request: &NetRequest) -> Result<NetResponse, String> {
    let url = url::Url::parse(&request.url).map_err(|error| format!("bad URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("scheme {} is not allowed", url.scheme()));
    }
    let method = request.method.to_ascii_uppercase();
    let mut easy = curl::easy::Easy::new();
    let text = |error: curl::Error| error.to_string();
    easy.url(url.as_str()).map_err(text)?;
    easy.follow_location(request.follow_redirects).map_err(text)?;
    easy.max_redirections(10).map_err(text)?;
    easy.connect_timeout(Duration::from_secs(15)).map_err(text)?;
    easy.timeout(Duration::from_millis(u64::from(request.timeout_ms.clamp(1000, 600_000)))).map_err(text)?;
    match method.as_str() {
        "GET" => {}
        "HEAD" => easy.nobody(true).map_err(text)?,
        "POST" | "PUT" | "DELETE" | "PATCH" | "OPTIONS" => easy.custom_request(&method).map_err(text)?,
        other => return Err(format!("method {other} is not allowed")),
    }
    if !request.body.is_empty() {
        easy.post(true).map_err(text)?;
        easy.post_fields_copy(&request.body).map_err(text)?;
    }
    let mut list = curl::easy::List::new();
    for (name, value) in &request.headers {
        if name.is_empty() || name.contains([':', '\r', '\n']) || value.contains(['\r', '\n']) {
            return Err("bad request headers".into());
        }
        list.append(&format!("{name}: {value}")).map_err(text)?;
    }
    easy.http_headers(list).map_err(text)?;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut status = 0u32;
    let mut body = Vec::new();
    let limit = request.max_body as usize;
    let too_large = std::cell::Cell::new(false);
    {
        let mut transfer = easy.transfer();
        transfer
            .header_function(|line| {
                let line = String::from_utf8_lossy(line);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.starts_with("HTTP/") {
                    status = line.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
                    headers.clear();
                } else if let Some((name, value)) = line.split_once(':') {
                    headers.push((name.trim().to_owned(), value.trim().to_owned()));
                }
                true
            })
            .map_err(text)?;
        transfer
            .write_function(|chunk| {
                if body.len() + chunk.len() > limit {
                    too_large.set(true);
                    return Ok(0);
                }
                body.extend_from_slice(chunk);
                Ok(chunk.len())
            })
            .map_err(text)?;
        let result = transfer.perform();
        if too_large.get() {
            return Err("response body is too large".into());
        }
        result.map_err(text)?;
    }
    let final_url = easy
        .effective_url()
        .ok()
        .flatten()
        .map_or_else(|| url.to_string(), str::to_owned);
    Ok(NetResponse { status, final_url, headers, body })
}

// ---- Fetch service (ARIES_NET_PROCESS=2) ------------------------------------------------

/// Helpers started for `FetchClient`s. Kept so their processes live as long
/// as this one (they die with it through `PR_SET_PDEATHSIG`).
static FETCH_HELPERS: std::sync::Mutex<Vec<aries_process::HelperProcess>> = std::sync::Mutex::new(Vec::new());

/// Starts a network helper running the fetch service and returns the socket.
fn connect_fetch_service(cache_dir: Option<&str>) -> std::io::Result<std::os::unix::net::UnixStream> {
    let mut arguments = Vec::new();
    if let Some(dir) = cache_dir {
        arguments.push(format!("--cache-dir={dir}"));
    }
    let helper = aries_process::spawn_helper("fetch", &arguments, None)?;
    let stream = helper.channel.stream().try_clone()?;
    if let Ok(mut helpers) = FETCH_HELPERS.lock() {
        helpers.push(helper);
    }
    Ok(stream)
}

/// `aries --aries-helper=fetch [--cache-dir=<dir>]`: the fetch service.
/// Network sandbox: sockets, TLS roots, resolver files, the HTTP cache folder.
fn fetch_service_helper() -> anyhow::Result<()> {
    let stream = aries_sandbox::helper_socket(HELPER_FD)?;
    let cache = aries_process::net::helper_arg("--cache-dir=");
    let policy = aries_sandbox::network_helper_policy(cache.as_deref().map(Path::new));
    let report = aries_sandbox::apply(&policy);
    eprintln!("aries: fetch service sandbox {}", report.summary());
    aries_fetch::remote::serve_helper(stream)?;
    Ok(())
}

// ---- Media helper side ---------------------------------------------------------------

/// `aries --aries-helper=media`: FFmpeg demuxing and decoding for `<video>`,
/// `<audio>` and Media Source, under the strictest policy (no files, no
/// sockets, no exec, no audio or GPU devices). See `aries_video::remote_media`.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn media_helper() -> anyhow::Result<()> {
    let stream = aries_sandbox::helper_socket(HELPER_FD)?;
    let report = aries_sandbox::apply(&aries_sandbox::helper_policy("media"));
    eprintln!("aries: media helper sandbox {}", report.summary());
    aries_video::run_media_helper(Channel::new(stream))
}

// ---- Decode helper side -------------------------------------------------------------

fn image_decode_helper() -> anyhow::Result<()> {
    let stream = aries_sandbox::helper_socket(HELPER_FD)?;
    // No files, no new sockets, no exec: this process only reads and writes `stream`.
    let report = aries_sandbox::apply(&aries_sandbox::helper_policy("image-decode"));
    eprintln!("aries: image-decode helper sandbox {}", report.summary());
    let mut channel = Channel::new(stream);
    channel.set_max_frame(MAX_REQUEST_BYTES);
    loop {
        let request = match channel.recv::<DecodeRequest>() {
            Ok(request) => request,
            // The browser closed the socket: time to exit.
            Err(IpcError::Closed) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let response = match request {
            DecodeRequest::Image { max_dim, max_alloc, bytes } => {
                match decode_local(&bytes.0, max_dim, max_alloc) {
                    Some(image) => DecodeResponse::Image {
                        width: image.width,
                        height: image.height,
                        rgba: Bytes(image.rgba),
                    },
                    None => DecodeResponse::Invalid,
                }
            }
            DecodeRequest::Probe { bytes } => match probe_local(&bytes.0) {
                Some((width, height, format)) => DecodeResponse::Probed { width, height, format },
                None => DecodeResponse::Invalid,
            },
            DecodeRequest::Svg { bytes, url, target } => {
                let raster = url::Url::parse(&url)
                    .ok()
                    .and_then(|url| rasterize_svg_local(&bytes.0, &url, target.clamp(1, 512)));
                match raster {
                    Some(image) => DecodeResponse::Image {
                        width: image.width,
                        height: image.height,
                        rgba: Bytes(image.rgba),
                    },
                    None => DecodeResponse::Invalid,
                }
            }
            // The engine's own codecs; no remote hook is installed in this process.
            DecodeRequest::EngineRaster { bytes } => match aries_image::decode_raster_image(&bytes.0) {
                Ok(decoded) => DecodeResponse::Image {
                    width: decoded.image.width,
                    height: decoded.image.height,
                    rgba: Bytes(decoded.image.rgba),
                },
                Err(_) => DecodeResponse::Invalid,
            },
            DecodeRequest::EngineAnimation { bytes, max_decoded } => {
                let limit = usize::try_from(max_decoded).unwrap_or(usize::MAX);
                match aries_image::decode_animated_image_with_limit(&bytes.0, limit) {
                    Ok(animation) => DecodeResponse::Animation(AnimationWire::from_image(animation)),
                    Err(_) => DecodeResponse::Invalid,
                }
            }
        };
        channel.send(&response)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_messages_round_trip() {
        let request = DecodeRequest::Image { max_dim: 64, max_alloc: 1 << 20, bytes: Bytes(vec![1, 2, 3]) };
        let decoded = DecodeRequest::from_bytes(&request.to_bytes()).unwrap();
        assert!(matches!(decoded, DecodeRequest::Image { max_dim: 64, .. }));
        let response = DecodeResponse::Probed { width: 3, height: 4, format: "Png".into() };
        assert!(matches!(
            DecodeResponse::from_bytes(&response.to_bytes()).unwrap(),
            DecodeResponse::Probed { width: 3, height: 4, .. }
        ));
        assert!(DecodeResponse::from_bytes(&[9]).is_err());
    }

    #[test]
    fn local_fetch_refuses_other_schemes() {
        let request = NetRequest { method: "GET".into(), url: "file:///etc/passwd".into(), ..NetRequest::default() };
        assert!(net_fetch_local(&request).is_err());
    }
}

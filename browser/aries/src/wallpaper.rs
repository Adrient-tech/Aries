//! Wallpapers for the new tab page: custom images and automatic photos.
//!
//! Images are shrunk once to fit 1920x1080 and saved as JPEG, so the new tab
//! page stays small. Automatic photos are fetched on a background thread at
//! the interval set in the appearance settings.

use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, bail};

use crate::settings::{self, AutoSource, Wallpaper};

const MAX_WIDTH: u32 = 1920;
const MAX_HEIGHT: u32 = 1080;
const MAX_DOWNLOAD: usize = 20 * 1024 * 1024;

/// Shrinks an image and saves it as the JPEG at `dest`.
pub fn prepare(bytes: &[u8], dest: &Path) -> Result<()> {
    let image = image::load_from_memory(bytes).context("decode wallpaper image")?;
    let image = if image.width() > MAX_WIDTH || image.height() > MAX_HEIGHT {
        image.resize(MAX_WIDTH, MAX_HEIGHT, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82)
        .encode_image(&image.to_rgb8())
        .context("encode wallpaper")?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = dest.with_extension("jpg.tmp");
    fs::write(&temp, out.into_inner())?;
    fs::rename(temp, dest)?;
    Ok(())
}

/// A photo shipped with Aries: file name without extension, title, author.
/// All are CC0 (see the wallpaper table in THIRD_PARTY_NOTICES.md). The order is stored in
/// settings as an index, so only append to this list.
pub const BUNDLED: [(&str, &str, &str); 12] = [
    ("unspoilt-wilderness", "Unspoilt wilderness", "David Marcu"),
    ("matterhorn-sunset", "Matterhorn at sunset", "Sam Ferrara"),
    ("lofoten-norway", "Lofoten, Norway", "Johannes Groll"),
    ("landmannalaugar-slope", "Landmannalaugar", "Syony"),
    ("polar-lights-over-dark-trees", "Polar lights", "Vincent Guth"),
    ("alaskan-glacier", "Alaskan glacier", "Bherzhaft"),
    ("mount-fuji-sunset", "Mount Fuji at sunset", "Romain Guy"),
    ("waterfall-on-a-green-cliff", "Waterfall", "Veeterzy"),
    ("forest-clearing", "Forest clearing", "Anton Gudkov"),
    ("perito-moreno-glacier", "Perito Moreno glacier", "Stch2022"),
    ("sunset-rolling-waves", "Sunset waves", "Mingiki"),
    ("atacama-bus", "Atacama", "Pablo Garcia Salda\u{f1}a"),
];

/// The `resources` folder that holds the wallpapers. Looked up next to the
/// executable (installed builds), then in `ARIES_RESOURCES`, then in the
/// source tree this binary was built from (development builds).
pub fn resource_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let mut candidates = Vec::new();
        if let Some(dir) = std::env::var_os("ARIES_RESOURCES") {
            candidates.push(PathBuf::from(dir));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join("resources"));
            candidates.push(dir.join("../share/aries/resources"));
        }
        candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources"));
        candidates
            .into_iter()
            .find(|dir| dir.join("wallpapers").is_dir() || dir.join("brand").is_dir())
    })
    .clone()
}

/// A file under `resources`, such as `brand/aries-128.png`, when it exists.
pub fn brand_file(relative: &str) -> Option<PathBuf> {
    let path = resource_dir()?.join(relative);
    path.is_file().then_some(path)
}

/// Full-size source photo of a bundled wallpaper.
pub fn bundled_source(index: u8) -> Option<PathBuf> {
    let (slug, _, _) = BUNDLED.get(usize::from(index))?;
    Some(resource_dir()?.join("wallpapers").join(format!("{slug}.jpg")))
}

/// Small preview for the Customize panel.
pub fn bundled_thumb(index: usize) -> Option<PathBuf> {
    let (slug, _, _) = BUNDLED.get(index)?;
    Some(
        resource_dir()?
            .join("wallpapers/thumbs")
            .join(format!("{slug}.jpg")),
    )
}

/// The shrunk copy of a bundled photo that the new tab page embeds. It is
/// made once and kept in the cache folder, so the page stays small.
pub fn bundled_ready(index: u8) -> Option<PathBuf> {
    let (slug, _, _) = BUNDLED.get(usize::from(index))?;
    let ready = settings::cache_dir().join("wallpapers").join(format!("{slug}.jpg"));
    if !ready.is_file() {
        let bytes = fs::read(bundled_source(index)?).ok()?;
        prepare(&bytes, &ready).ok()?;
    }
    Some(ready)
}

/// Copies a user-chosen image in as the custom wallpaper.
pub fn set_custom(path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    prepare(&bytes, &settings::custom_wallpaper_path())?;
    settings::update(|s| s.wallpaper = Wallpaper::Custom);
    Ok(())
}

/// Fetches a new automatic wallpaper now.
pub fn refresh_auto(source: AutoSource) -> Result<()> {
    let url = match source {
        AutoSource::Bing => bing_image_url()?,
        AutoSource::Picsum => format!("https://picsum.photos/{MAX_WIDTH}/{MAX_HEIGHT}"),
    };
    let bytes = get(&url)?;
    prepare(&bytes, &settings::auto_wallpaper_path())?;
    settings::bump();
    Ok(())
}

/// Starts the background thread that keeps the automatic wallpaper fresh.
pub fn start_auto_updates() {
    let _ = thread::Builder::new()
        .name("aries-wallpaper".into())
        .spawn(|| {
            loop {
                let current = settings::get();
                if let Wallpaper::Auto(source) = current.wallpaper {
                    let interval = Duration::from_secs(u64::from(current.auto_wallpaper_minutes.max(5)) * 60);
                    let age = fs::metadata(settings::auto_wallpaper_path())
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|time| SystemTime::now().duration_since(time).ok());
                    if age.is_none_or(|age| age >= interval)
                        && let Err(error) = refresh_auto(source)
                    {
                        eprintln!("Aries could not update the wallpaper: {error:#}");
                    }
                }
                thread::sleep(Duration::from_secs(60));
            }
        });
}

fn bing_image_url() -> Result<String> {
    let body = get("https://www.bing.com/HPImageArchive.aspx?format=js&idx=0&n=8&mkt=en-US")?;
    let json: serde_json::Value = serde_json::from_slice(&body).context("parse Bing archive")?;
    let images = json["images"].as_array().context("Bing archive has no images")?;
    if images.is_empty() {
        bail!("Bing archive is empty");
    }
    let hour = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() / 3600);
    let pick = &images[(hour % images.len() as u64) as usize];
    let path = pick["urlbase"]
        .as_str()
        .map(|base| format!("{base}_1920x1080.jpg"))
        .or_else(|| pick["url"].as_str().map(str::to_owned))
        .context("Bing image has no URL")?;
    Ok(format!("https://www.bing.com{path}"))
}

/// Downloads a small file (at most 20 MB) over HTTPS.
pub(crate) fn download(url: &str) -> Result<Vec<u8>> {
    get(url)
}

fn get(url: &str) -> Result<Vec<u8>> {
    // With ARIES_NET_PROCESS=1 the download runs in the sandboxed network helper.
    if aries_process::flags::net_process() {
        let request = aries_process::net::NetRequest {
            method: "GET".into(),
            url: url.to_owned(),
            headers: vec![(
                "User-Agent".into(),
                concat!("Aries/", env!("CARGO_PKG_VERSION"), " (wallpaper)").into(),
            )],
            follow_redirects: true,
            timeout_ms: 60_000,
            max_body: MAX_DOWNLOAD as u64,
            ..Default::default()
        };
        let response = crate::sandbox::net_fetch(&request, None)
            .map_err(|message| anyhow::anyhow!("download {url}: {message}"))?;
        if !(200..300).contains(&response.status) {
            bail!("download {url}: HTTP {}", response.status);
        }
        return Ok(response.body);
    }
    let mut data = Vec::new();
    let mut easy = curl::easy::Easy::new();
    easy.url(url)?;
    easy.follow_location(true)?;
    easy.max_redirections(5)?;
    easy.connect_timeout(Duration::from_secs(15))?;
    easy.timeout(Duration::from_secs(60))?;
    easy.useragent(concat!("Aries/", env!("CARGO_PKG_VERSION"), " (wallpaper)"))?;
    {
        let mut transfer = easy.transfer();
        transfer.write_function(|chunk| {
            if data.len() + chunk.len() > MAX_DOWNLOAD {
                return Ok(0);
            }
            data.extend_from_slice(chunk);
            Ok(chunk.len())
        })?;
        transfer.perform().with_context(|| format!("download {url}"))?;
    }
    let code = easy.response_code()?;
    if !(200..300).contains(&code) {
        bail!("download {url}: HTTP {code}");
    }
    Ok(data)
}

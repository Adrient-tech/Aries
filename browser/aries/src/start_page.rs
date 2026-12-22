//! Home page and the built-in Aries new tab page.
//!
//! The new tab page is served as a `data:` URL, so it needs no local file
//! access. It is rebuilt when the appearance settings change.

use std::{fmt::Write as _, fs, sync::Mutex};

use base64::Engine as _;

use crate::{
    palette::Palette,
    settings::{self, Wallpaper},
    wallpaper,
};

/// Page opened when Aries starts without a URL.
pub const HOME_URL: &str = "https://duckduckgo.com/";

const START_HTML: &str = include_str!("../resources/start.html");
const MARKER: &str = "<!--aries-start-page-->";
const THEME_SLOT: &str = "/*ARIES-THEME*/";
/// The page's built-in tiles sit between these two marks; most-visited sites
/// replace them once the history has any.
const TILES_START: &str = "<!--aries-tiles-->";
const TILES_END: &str = "<!--/aries-tiles-->";
/// How many most-visited tiles the page shows.
const TILE_COUNT: usize = 8;
const PREFIX: &str = "data:text/html;charset=utf-8,";

/// URL of the new tab page for the current settings. A user page at
/// `~/.config/aries/start.html` replaces the built-in one.
pub fn start_page_url() -> Option<String> {
    static CACHE: Mutex<Option<(u64, String, String)>> = Mutex::new(None);
    let revision = settings::revision();
    // Tiles come from the most-visited sites; a changed list rebuilds the page.
    // The history query is repeated at most every 5 s, so opening tabs in a
    // row does not wait on the database each time.
    static TILES: Mutex<Option<(std::time::Instant, String)>> = Mutex::new(None);
    let tiles = {
        let mut last = TILES.lock().ok()?;
        match last.as_ref() {
            Some((at, tiles)) if at.elapsed() < std::time::Duration::from_secs(5) => tiles.clone(),
            _ => {
                let tiles = top_site_tiles();
                *last = Some((std::time::Instant::now(), tiles.clone()));
                tiles
            }
        }
    };
    let mut cache = CACHE.lock().ok()?;
    if let Some((cached, cached_tiles, url)) = cache.as_ref()
        && *cached == revision
        && *cached_tiles == tiles
    {
        return Some(url.clone());
    }
    let custom = fs::read_to_string(settings::config_dir().join("start.html")).ok();
    let html = match custom {
        Some(page) => format!("{MARKER}{page}"),
        None => {
            let engine = settings::get().search_engine;
            let page = START_HTML
                .replacen(THEME_SLOT, &theme_css(), 1)
                .replacen("https://www.google.com/search", engine.search_url(), 1)
                .replacen("Search Google or type a URL", &format!("Search {} or type a URL", engine.label()), 1);
            with_tiles(page, &tiles)
        }
    };
    let url = data_url(&html);
    *cache = Some((revision, tiles, url.clone()));
    Some(url)
}

/// Tile markup for the most-visited sites, empty while there are none.
fn top_site_tiles() -> String {
    let mut out = String::new();
    for site in crate::page_commands::library::store::top_sites(TILE_COUNT) {
        let lower = site.url.to_ascii_lowercase();
        if !(lower.starts_with("https://") || lower.starts_with("http://")) {
            continue;
        }
        let host = url::Url::parse(&site.url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(|h| h.strip_prefix("www.").unwrap_or(h).to_owned()))
            .unwrap_or_default();
        let label = if site.title.trim().is_empty() { host.clone() } else { site.title.clone() };
        let label: String = label.chars().take(24).collect();
        let mark = host.chars().next().map_or('A', |c| c.to_ascii_uppercase());
        let _ = write!(
            out,
            "<a class=\"tile\" href=\"{}\" title=\"{}\"><span class=\"plate\"><span class=\"mark\">{}</span></span>{}</a>",
            escape(&site.url),
            escape(&host),
            escape(&mark.to_string()),
            escape(&label),
        );
    }
    out
}

/// Puts `tiles` between the page's tile marks; the built-in tiles stay when
/// there are none.
fn with_tiles(page: String, tiles: &str) -> String {
    if tiles.is_empty() {
        return page;
    }
    match (page.find(TILES_START), page.find(TILES_END)) {
        (Some(start), Some(end)) if start < end => {
            let mut out = String::with_capacity(page.len() + tiles.len());
            out.push_str(&page[..start + TILES_START.len()]);
            out.push_str(tiles);
            out.push_str(&page[end..]);
            out
        }
        _ => page,
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// True for any version of the new tab page, old or current.
pub fn is_start_page(url: &str) -> bool {
    static ENCODED_MARKER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let marker = ENCODED_MARKER.get_or_init(|| data_url(MARKER)[PREFIX.len()..].to_owned());
    url.strip_prefix(PREFIX).is_some_and(|rest| {
        // Char-safe: the address may hold any text.
        let end = (0..=rest.len().min(160)).rev().find(|&at| rest.is_char_boundary(at)).unwrap_or(0);
        let head = &rest[..end];
        head.contains(marker.as_str()) || head.contains(MARKER)
    })
}

/// Light text and glass plates for pages that sit on a photo, plus a dim
/// layer so the text stays readable on any picture (the upstream UI's
/// `--newtab-image-dim`).
const PHOTO_TOKENS: &str = ".home{--text:#f4f4f6;--muted:rgba(244,244,246,.82);--faint:rgba(244,244,246,.62);\
--tile:rgba(255,255,255,.14);--tile-hover:rgba(255,255,255,.22);--field:rgba(24,24,28,.72);--border-strong:rgba(255,255,255,.25)}\
.home::before{content:\"\";position:fixed;left:0;top:0;right:0;bottom:0;background:rgba(0,0,0,.35);z-index:-1}\
.home{color:var(--text)}.home .wordmark{font-weight:600;text-shadow:0 1px 3px rgba(0,0,0,.6),0 2px 24px rgba(0,0,0,.5)}\
.home .when,.home footer,.home .tile{text-shadow:0 1px 2px rgba(0,0,0,.65),0 1px 12px rgba(0,0,0,.45)}";

/// CSS that puts the window palette and the chosen wallpaper into the page.
fn theme_css() -> String {
    let settings = settings::get();
    let mut css = Palette::css(settings.palette, settings.theme);
    match settings.wallpaper {
        // The mountain picture is the page's own default background.
        Wallpaper::Mountain => css.push_str(PHOTO_TOKENS),
        Wallpaper::Plain => css.push_str("body{background:var(--page)}"),
        Wallpaper::Custom | Wallpaper::Auto(_) | Wallpaper::Bundled(_) => {
            let path = match settings.wallpaper {
                Wallpaper::Custom => Some(settings::custom_wallpaper_path()),
                Wallpaper::Bundled(index) => wallpaper::bundled_ready(index),
                _ => Some(settings::auto_wallpaper_path()),
            };
            match path.and_then(|path| fs::read(path).ok()) {
                Some(bytes) => {
                    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                    let _ = write!(
                        css,
                        "body{{background:var(--page) url('data:image/jpeg;base64,{data}') center/cover fixed no-repeat}}{PHOTO_TOKENS}"
                    );
                }
                // The picture is missing: show the plain page, not a broken one.
                None => css.push_str("body{background:var(--page)}"),
            }
        }
    }
    css
}

/// Script that applies the current theme and palette to an open new tab page
/// without reloading it: a later style element overrides the colour tokens.
pub fn live_theme_script() -> String {
    let settings = settings::get();
    let css = Palette::css(settings.palette, settings.theme);
    let css = serde_json::to_string(&css).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        "(function(){{var id='aries-live-theme',s=document.getElementById(id);\
         if(!s){{s=document.createElement('style');s.id=id;(document.head||document.documentElement).appendChild(s);}}\
         s.textContent={css};return true;}})()"
    )
}

fn data_url(html: &str) -> String {
    let mut url = String::with_capacity(html.len() * 2);
    url.push_str(PREFIX);
    for byte in html.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~!*'();:@&=+$,/".contains(&byte) {
            url.push(byte as char);
        } else {
            let _ = write!(url, "%{byte:02X}");
        }
    }
    url
}

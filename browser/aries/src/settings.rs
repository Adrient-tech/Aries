//! Aries appearance settings: theme mode, color palette and wallpaper.
//!
//! Stored as JSON at `~/.config/aries/settings.json`. Every change bumps a
//! revision number so the new tab page and window colors can refresh.

use std::{
    fs,
    path::PathBuf,
    sync::{
        RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Color palettes. `Graphite` is the upstream UI's own default; `Aries` is the same
/// ground with the Aries accent. The ids are stored in settings.json, so keep
/// them stable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaletteId {
    #[default]
    Aries,
    Graphite,
    Adrient,
    Ocean,
    Sunset,
    Paper,
    Midnight,
    Sand,
    Nord,
    Catppuccin,
    Dracula,
    Gruvbox,
    RosePine,
    Solarized,
    TokyoNight,
    Everforest,
    GitHub,
}

impl PaletteId {
    pub const ALL: [PaletteId; 17] = [
        PaletteId::Aries,
        PaletteId::Graphite,
        PaletteId::Adrient,
        PaletteId::Ocean,
        PaletteId::Sunset,
        PaletteId::Paper,
        PaletteId::Midnight,
        PaletteId::Sand,
        PaletteId::Nord,
        PaletteId::Catppuccin,
        PaletteId::Dracula,
        PaletteId::Gruvbox,
        PaletteId::RosePine,
        PaletteId::Solarized,
        PaletteId::TokyoNight,
        PaletteId::Everforest,
        PaletteId::GitHub,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PaletteId::Aries => "Aries",
            PaletteId::Graphite => "Graphite",
            PaletteId::Adrient => "Adrient",
            PaletteId::Ocean => "Ocean",
            PaletteId::Sunset => "Sunset",
            PaletteId::Paper => "Paper",
            PaletteId::Midnight => "Midnight",
            PaletteId::Sand => "Sand",
            PaletteId::Nord => "Nord",
            PaletteId::Catppuccin => "Catppuccin",
            PaletteId::Dracula => "Dracula",
            PaletteId::Gruvbox => "Gruvbox",
            PaletteId::RosePine => "Rosé Pine",
            PaletteId::Solarized => "Solarized",
            PaletteId::TokyoNight => "Tokyo Night",
            PaletteId::Everforest => "Everforest",
            PaletteId::GitHub => "GitHub",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoSource {
    /// Bing image of the day archive (last 8 days).
    #[default]
    Bing,
    /// Random photos from picsum.photos.
    Picsum,
}

impl AutoSource {
    pub fn label(self) -> &'static str {
        match self {
            AutoSource::Bing => "Bing photos",
            AutoSource::Picsum => "Picsum photos",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind", content = "source")]
pub enum Wallpaper {
    #[default]
    Mountain,
    Plain,
    Custom,
    Auto(AutoSource),
    /// One of the photos shipped in `resources/wallpapers`, by its index in
    /// `wallpaper::BUNDLED`.
    Bundled(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchEngine {
    Google,
    /// Default: Google shows Aries a robot check it cannot pass yet.
    #[default]
    Bing,
    DuckDuckGo,
}

impl SearchEngine {
    pub const ALL: [SearchEngine; 3] = [SearchEngine::Bing, SearchEngine::DuckDuckGo, SearchEngine::Google];

    pub fn label(self) -> &'static str {
        match self {
            SearchEngine::Google => "Google",
            SearchEngine::Bing => "Bing",
            SearchEngine::DuckDuckGo => "DuckDuckGo",
        }
    }

    /// Search URL with the `q` query parameter left for the caller.
    pub fn search_url(self) -> &'static str {
        match self {
            SearchEngine::Google => "https://www.google.com/search",
            SearchEngine::Bing => "https://www.bing.com/search",
            SearchEngine::DuckDuckGo => "https://duckduckgo.com/",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Startup {
    /// Open the home page.
    Home,
    /// Open the new tab page (the default: Aries' own start page with the
    /// default search engine).
    #[default]
    NewTab,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeMode,
    pub palette: PaletteId,
    pub wallpaper: Wallpaper,
    /// Minutes between automatic wallpaper changes.
    pub auto_wallpaper_minutes: u32,
    pub search_engine: SearchEngine,
    pub startup: Startup,
    pub home_url: String,
    /// Block ads and trackers with EasyList and EasyPrivacy.
    pub block_ads: bool,
    /// The AI panel on the right side of the window is open.
    pub ai_panel_open: bool,
    /// Width of the AI panel in logical pixels.
    pub ai_panel_width: u32,
    /// Let the AI agent click, type and open sites without asking each time.
    pub ai_auto_approve: bool,
    /// Run each tab's page in its own sandboxed renderer process, one per
    /// site (more isolation, more memory). On by default; read once when the
    /// browser starts, so changing it applies after a restart.
    /// `ARIES_PROCESS_PER_SITE=1` turns it on too; `ARIES_NO_PROCESSES=1` forces it off.
    /// Settings files written before the process model became the default are
    /// migrated by `host.rs` (it turns this on once).
    pub process_per_site: bool,
    /// Let any MCP client drive the tabs of this window over local HTTP
    /// (`aries-mcp`). Off by default; read once when the browser starts.
    /// `aries --mcp-server` turns it on for one run.
    pub mcp_server: bool,
    /// Port of the MCP endpoint on 127.0.0.1; 0 picks a free port each start.
    pub mcp_port: u16,
    /// https address of the signed certificate revocation list
    /// (`crlset.json`, with `crlset.json.sig` beside it). Downloaded in the
    /// background and checked on every TLS handshake. Empty turns it off.
    pub crlset_url: String,
    /// https address of a signed Certificate Transparency log list that
    /// replaces the one shipped with the build. Empty keeps the shipped list.
    pub ct_log_list_url: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            palette: PaletteId::Aries,
            wallpaper: Wallpaper::Mountain,
            auto_wallpaper_minutes: 60,
            search_engine: SearchEngine::Bing,
            startup: Startup::NewTab,
            home_url: crate::start_page::HOME_URL.to_owned(),
            block_ads: true,
            ai_panel_open: false,
            ai_panel_width: 360,
            ai_auto_approve: false,
            process_per_site: true,
            mcp_server: false,
            mcp_port: 0,
            crlset_url: "https://adrient.com/aries/revocation/crlset.json".to_owned(),
            ct_log_list_url: "https://adrient.com/aries/revocation/ct_log_list.json".to_owned(),
        }
    }
}

static SETTINGS: RwLock<Option<Settings>> = RwLock::new(None);
static REVISION: AtomicU64 = AtomicU64::new(1);

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("aries")
}

pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("aries")
}

/// Prepared image for `Wallpaper::Custom`.
pub fn custom_wallpaper_path() -> PathBuf {
    config_dir().join("wallpaper.jpg")
}

/// Prepared image for `Wallpaper::Auto`.
pub fn auto_wallpaper_path() -> PathBuf {
    cache_dir().join("auto-wallpaper.jpg")
}

fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn get() -> Settings {
    if let Some(settings) = SETTINGS.read().ok().and_then(|guard| guard.clone()) {
        return settings;
    }
    let loaded = fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    if let Ok(mut guard) = SETTINGS.write() {
        guard.get_or_insert(loaded).clone()
    } else {
        loaded
    }
}

pub fn update(change: impl FnOnce(&mut Settings)) {
    let mut settings = get();
    change(&mut settings);
    if let Ok(mut guard) = SETTINGS.write() {
        *guard = Some(settings.clone());
    }
    bump();
    // The disk write never blocks the window thread. Writers queue on a lock
    // and each saves the newest settings, so the last change always wins.
    std::thread::spawn(|| {
        static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = WRITE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let latest = get();
        let _ = fs::create_dir_all(config_dir());
        if let Ok(text) = serde_json::to_string_pretty(&latest) {
            let path = settings_path();
            let temp = path.with_extension("json.tmp");
            if fs::write(&temp, text).is_ok() {
                let _ = fs::rename(temp, path);
            }
        }
    });
}

/// Marks appearance as changed, for example after a new wallpaper arrives.
pub fn bump() {
    REVISION.fetch_add(1, Ordering::SeqCst);
}

pub fn revision() -> u64 {
    REVISION.load(Ordering::SeqCst)
}

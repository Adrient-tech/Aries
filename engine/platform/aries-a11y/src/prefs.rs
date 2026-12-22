//! Accessibility preferences: high contrast, reduced motion, caret browsing.
//!
//! High contrast and reduced motion follow the desktop (GNOME/GTK settings
//! read through `gsettings`) unless the person overrides them in Aries.
//! Caret browsing is an Aries-only switch. Overrides live in
//! `accessibility.json` in the Aries config folder.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// What the person chose. `None` means "follow the system".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overrides {
    pub high_contrast: Option<bool>,
    pub reduced_motion: Option<bool>,
    pub caret_browsing: bool,
}

/// The values the window and pages should use now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Effective {
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub caret_browsing: bool,
}

/// Reads a boolean key with `gsettings`; `None` when gsettings is missing or the key unknown.
fn gsettings_bool(schema: &str, key: &str) -> Option<bool> {
    let output = Command::new("gsettings").args(["get", schema, key]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn gsettings_string(schema: &str, key: &str) -> Option<String> {
    let output = Command::new("gsettings").args(["get", schema, key]).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().trim_matches('\'').to_owned())
}

/// The desktop's own settings (no Aries overrides applied).
pub fn system_high_contrast() -> bool {
    gsettings_bool("org.gnome.desktop.a11y.interface", "high-contrast").unwrap_or_else(|| {
        gsettings_string("org.gnome.desktop.interface", "gtk-theme")
            .is_some_and(|theme| theme.to_ascii_lowercase().contains("highcontrast"))
    })
}

pub fn system_reduced_motion() -> bool {
    // GNOME's "Animations" switch: off means the person wants less motion.
    gsettings_bool("org.gnome.desktop.interface", "enable-animations") == Some(false)
}

/// Overrides stored in one JSON file.
pub struct Preferences {
    path: PathBuf,
}

impl Preferences {
    /// `config_dir` is Aries's config folder (see `settings::config_dir()`).
    pub fn new(config_dir: &Path) -> Self {
        Self { path: config_dir.join("accessibility.json") }
    }

    pub fn overrides(&self) -> Overrides {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, overrides: &Overrides) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(overrides).map_err(std::io::Error::other)?;
        std::fs::write(&self.path, text)
    }

    /// Overrides first, then the desktop. Runs `gsettings`, so call it when the
    /// window starts or the person opens settings, not every frame.
    pub fn effective(&self) -> Effective {
        let o = self.overrides();
        Effective {
            high_contrast: o.high_contrast.unwrap_or_else(system_high_contrast),
            reduced_motion: o.reduced_motion.unwrap_or_else(system_reduced_motion),
            caret_browsing: o.caret_browsing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_round_trip() {
        let dir = std::env::temp_dir().join(format!("aries-a11y-test-{}", std::process::id()));
        let prefs = Preferences::new(&dir);
        assert_eq!(prefs.overrides(), Overrides::default());
        let set = Overrides { high_contrast: Some(true), reduced_motion: None, caret_browsing: true };
        prefs.save(&set).unwrap();
        assert_eq!(prefs.overrides(), set);
        assert!(prefs.effective().high_contrast);
        let _ = std::fs::remove_dir_all(dir);
    }
}

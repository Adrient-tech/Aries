//! Window colors, ported from the upstream UI's design tokens (styles/tokens.css and
//! styles/axes/palette.css, MPL-2.0).
//!
//! the upstream UI builds its whole ladder from a few seeds per mode: a ground
//! (`bg`), an ink (`fg`) and an accent. Surfaces step from the ground toward
//! the ink, and hover/active states are translucent washes of the ink, so a
//! theme only has to name three colors. The same recipe is used here, and the
//! new tab page gets the same values as CSS variables (`Palette::css`).

use std::fmt::Write as _;

use gpui::{Rgba, WindowAppearance, rgba};

use crate::settings::{self, PaletteId, ThemeMode};

/// Radii, from the upstream UI's `--radius-*` scale (logical pixels).
pub mod radius {
    pub const INSET: f32 = 8.;
    pub const ROW: f32 = 12.;
    pub const CONTROL_COMPACT: f32 = 10.;
    pub const CONTROL: f32 = 14.;
    pub const CONTROL_LARGE: f32 = 18.;
    pub const CARD: f32 = 18.;
    pub const PANEL: f32 = 22.;
    /// Radius of the page area under the toolbar (the upstream UI `--content-radius`).
    pub const CONTENT: f32 = 12.;
}

/// Text sizes, from the upstream UI's `--text-*` tokens.
pub mod text {
    pub const CAPTION: f32 = 11.;
    pub const LABEL: f32 = 12.;
    pub const BODY: f32 = 13.;
    pub const TITLE: f32 = 22.;
}

type Col = [f32; 4];

fn hex(value: u32) -> Col {
    let [_, r, g, b] = value.to_be_bytes();
    [r as f32 / 255., g as f32 / 255., b as f32 / 255., 1.]
}

/// `a` moved toward `b` by `t` (0..1) in sRGB, keeping `a`'s alpha.
fn mix(a: Col, b: Col, t: f32) -> Col {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3],
    ]
}

/// The color with its own alpha replaced: a translucent wash.
fn wash(c: Col, alpha: f32) -> Col {
    [c[0], c[1], c[2], alpha]
}

fn luminance(c: Col) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn to_rgba(c: Col) -> Rgba {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    rgba((byte(c[0]) << 24) | (byte(c[1]) << 16) | (byte(c[2]) << 8) | byte(c[3]))
}

fn css(c: Col) -> String {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    if c[3] >= 0.999 {
        format!("#{:02x}{:02x}{:02x}", byte(c[0]), byte(c[1]), byte(c[2]))
    } else {
        format!("rgba({},{},{},{:.3})", byte(c[0]), byte(c[1]), byte(c[2]), c[3])
    }
}

/// Declares the token set once: `Raw` holds float colors (so the new tab page
/// can print them as CSS) and `Palette` holds the GPUI colors the UI draws with.
macro_rules! tokens {
    ($($name:ident),* $(,)?) => {
        struct Raw { $($name: Col,)* }

        #[derive(Clone, Copy)]
        pub struct Palette {
            $(pub $name: Rgba,)*
            /// True for the dark ladder.
            pub dark: bool,
        }

        impl Raw {
            fn palette(&self, dark: bool) -> Palette {
                Palette { $($name: to_rgba(self.$name),)* dark }
            }

            fn css(&self) -> String {
                let mut out = String::new();
                $(let _ = write!(out, "--{}:{};", stringify!($name).replace('_', "-"), css(self.$name));)*
                out
            }
        }
    };
}

tokens!(
    // The window ground behind the tab strip (the upstream UI --color-chrome).
    frame,
    // Toolbar and active tab, one tone (--color-surface).
    toolbar,
    // The page area behind web content (--color-page).
    page,
    // Menus, panels and cards (--color-float / --color-raised).
    float,
    // The address field's plate (--color-address, composed on the toolbar).
    field,
    border,
    border_strong,
    // Primary text, secondary label, muted and faint text.
    text,
    label,
    muted,
    faint,
    accent,
    on_accent,
    // Washes of the ink for hover, pressed and selected states.
    hover,
    pressed,
    row_hover,
    row_active,
    // Text selection background.
    selection,
    // A plate on glass: new tab tiles (--color-tile).
    tile,
    tile_hover,
    // Soft fill for an icon button's resting plate (--color-fill).
    fill,
    danger,
    success,
    // Dim layer behind modal sheets.
    scrim,
    // The ink with no opacity: the resting state of a hover wash, so a
    // transition fades the wash in instead of passing through black.
    off,
);

/// Seeds for one mode: ground, ink, accent and the chrome ground.
struct Mode {
    bg: u32,
    fg: u32,
    accent: u32,
    chrome: u32,
}

/// Dark seeds and light seeds of a palette (the upstream UI's theme-presets.json).
struct Seeds {
    dark: Mode,
    light: Mode,
}

const fn mode(bg: u32, fg: u32, accent: u32, chrome: u32) -> Mode {
    Mode { bg, fg, accent, chrome }
}

fn seeds(id: PaletteId) -> Seeds {
    match id {
        // the upstream UI's own default: graphite with a neutral, lit accent.
        PaletteId::Graphite => Seeds {
            dark: mode(0x1a1a1d, 0xf4f4f6, 0xededf0, 0x1f1f22),
            light: mode(0xf1f1f3, 0x1c1c1f, 0x222226, 0xe6e6e9),
        },
        // Aries: graphite ground with the Aries indigo accent.
        PaletteId::Aries => Seeds {
            dark: mode(0x1a1a1d, 0xf4f4f6, 0x8b8cf5, 0x1f1f22),
            light: mode(0xf1f1f3, 0x1c1c1f, 0x5558e6, 0xe6e6e9),
        },
        PaletteId::Adrient => Seeds {
            dark: mode(0x15221e, 0xe5eee9, 0x68d6b1, 0x182420),
            light: mode(0xf2f7f4, 0x182a24, 0x126c5a, 0xe2ece7),
        },
        PaletteId::Ocean => Seeds {
            dark: mode(0x0b1d2a, 0xe0f2fe, 0x38bdf8, 0x10263a),
            light: mode(0xeef7ff, 0x0c2a43, 0x0284c7, 0xdcefff),
        },
        PaletteId::Sunset => Seeds {
            dark: mode(0x24141c, 0xfdeef4, 0xfb7185, 0x2a1822),
            light: mode(0xfff4ef, 0x3b1d27, 0xe11d48, 0xfde8e4),
        },
        PaletteId::Paper => Seeds {
            dark: mode(0x1c1b19, 0xeeebe4, 0x8fa8f2, 0x21201e),
            light: mode(0xf6f4ef, 0x23211d, 0x3a62d9, 0xebe9e4),
        },
        PaletteId::Midnight => Seeds {
            dark: mode(0x0f1322, 0xe5e9f4, 0x7ea3ff, 0x141827),
            light: mode(0xeef1f7, 0x141a2c, 0x3460de, 0xe3e6ed),
        },
        PaletteId::Sand => Seeds {
            dark: mode(0x221e1a, 0xece3d5, 0xdf9862, 0x27231e),
            light: mode(0xefe9de, 0x2d2720, 0xa95b2a, 0xe5dfd4),
        },
        PaletteId::Nord => Seeds {
            dark: mode(0x2e3440, 0xeceff4, 0x88c0d0, 0x333945),
            light: mode(0xeceff4, 0x2e3440, 0x5e81ac, 0xe2e6eb),
        },
        PaletteId::Catppuccin => Seeds {
            dark: mode(0x1e1e2e, 0xcdd6f4, 0xcba6f7, 0x222233),
            light: mode(0xeff1f5, 0x4c4f69, 0x8839ef, 0xe7e9ee),
        },
        PaletteId::Dracula => Seeds {
            dark: mode(0x282a36, 0xf8f8f2, 0xbd93f9, 0x2d2f3b),
            light: mode(0xfffbeb, 0x1f1f1f, 0x644ac9, 0xf4f0e1),
        },
        PaletteId::Gruvbox => Seeds {
            dark: mode(0x282828, 0xebdbb2, 0xfe8019, 0x2d2c2c),
            light: mode(0xfbf1c7, 0x3c3836, 0xaf3a03, 0xf1e8c0),
        },
        PaletteId::RosePine => Seeds {
            dark: mode(0x191724, 0xe0def4, 0xebbcba, 0x1e1c29),
            light: mode(0xfaf4ed, 0x575279, 0xd7827e, 0xf2ece8),
        },
        PaletteId::Solarized => Seeds {
            dark: mode(0x002b36, 0x93a1a1, 0x268bd2, 0x042e39),
            light: mode(0xfdf6e3, 0x586e75, 0x268bd2, 0xf5f0de),
        },
        PaletteId::TokyoNight => Seeds {
            dark: mode(0x1a1b26, 0xc0caf5, 0x7aa2f7, 0x1e1f2b),
            light: mode(0xe1e2e7, 0x343b58, 0x2e7de9, 0xd8dae0),
        },
        PaletteId::Everforest => Seeds {
            dark: mode(0x2d353b, 0xd3c6aa, 0xa7c080, 0x31393e),
            light: mode(0xfdf6e3, 0x5c6a72, 0x8da101, 0xf5efde),
        },
        PaletteId::GitHub => Seeds {
            dark: mode(0x0d1117, 0xe6edf3, 0x4493f8, 0x12161c),
            light: mode(0xf6f8fa, 0x1f2328, 0x0969da, 0xebedef),
        },
    }
}

/// Builds the whole ladder for one mode, following the upstream UI's palette.css:
/// each step is a fixed share of the way from the ground to the ink in dark,
/// and elevation goes toward white in light.
fn build(m: &Mode, dark: bool) -> Raw {
    let bg = hex(m.bg);
    let fg = hex(m.fg);
    let white = [1., 1., 1., 1.];
    let black = [0., 0., 0., 1.];
    let accent = hex(m.accent);
    let chrome = hex(m.chrome);
    let (surface, float) = if dark {
        (mix(bg, fg, 0.068), mix(bg, fg, 0.192))
    } else {
        (mix(bg, white, 0.8), mix(bg, white, 0.9))
    };
    // the upstream UI's address plate: a faint ink wash on the toolbar.
    let field = mix(surface, fg, if dark { 0.065 } else { 0.055 });
    let on_accent = if luminance(accent) > 0.55 {
        mix(bg, black, 0.85)
    } else {
        white
    };
    Raw {
        frame: chrome,
        toolbar: surface,
        page: bg,
        float,
        field,
        border: wash(fg, 0.07),
        border_strong: wash(fg, 0.13),
        text: fg,
        label: mix(fg, bg, 0.113),
        muted: wash(fg, 0.68),
        faint: wash(fg, 0.44),
        accent,
        on_accent,
        hover: wash(fg, 0.08),
        pressed: wash(fg, if dark { 0.14 } else { 0.11 }),
        row_hover: wash(fg, 0.04),
        row_active: wash(fg, 0.075),
        selection: wash(accent, 0.32),
        tile: wash(fg, if dark { 0.06 } else { 0.045 }),
        tile_hover: wash(fg, if dark { 0.10 } else { 0.07 }),
        fill: wash(fg, 0.05),
        danger: hex(if dark { 0xef8a8e } else { 0xc0474f }),
        success: hex(if dark { 0x7fcaa1 } else { 0x2f7f5a }),
        scrim: [0., 0., 0., if dark { 0.45 } else { 0.28 }],
        off: wash(fg, 0.0),
    }
}

fn raw(id: PaletteId, dark: bool) -> Raw {
    let seeds = seeds(id);
    build(if dark { &seeds.dark } else { &seeds.light }, dark)
}

/// True when the current setting (and the window, for System) wants dark.
pub fn is_dark(appearance: WindowAppearance) -> bool {
    match settings::get().theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    }
}

impl Palette {
    pub fn for_window(appearance: WindowAppearance) -> Self {
        let dark = is_dark(appearance);
        raw(settings::get().palette, dark).palette(dark)
    }

    /// The accent color of a palette, for the swatches in the Customize panel.
    pub fn swatch(id: PaletteId, dark: bool) -> Rgba {
        to_rgba(hex(if dark { seeds(id).dark.accent } else { seeds(id).light.accent }))
    }

    /// CSS custom properties for the new tab page: the dark ladder, plus the
    /// light one under `prefers-color-scheme` when the theme follows the
    /// system. The page gets the same tokens as the window.
    pub fn css(id: PaletteId, theme: ThemeMode) -> String {
        let dark = raw(id, true).css();
        let light = raw(id, false).css();
        match theme {
            ThemeMode::Dark => format!(":root{{{dark}color-scheme:dark}}"),
            ThemeMode::Light => format!(":root{{{light}color-scheme:light}}"),
            ThemeMode::System => format!(
                ":root{{{dark}color-scheme:dark}}@media (prefers-color-scheme:light){{:root{{{light}color-scheme:light}}}}"
            ),
        }
    }
}

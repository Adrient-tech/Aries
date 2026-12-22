// SPDX-License-Identifier: MIT OR Apache-2.0

//! Glyph fallback that does not depend on one particular system package.
//!
//! Fontique's fontconfig backend already picks a fallback font per script
//! (`FcFontMatch` with the script's charset). That fails in three cases:
//! the system has no font for the script at all, the fonts live in a
//! directory fontconfig does not scan (Flatpak, Nix, a portable install), or
//! fontconfig is missing. This module closes those gaps in a safe way:
//!
//! 1. It adds Aries' own font directories to the collection (see
//!    [`extra_font_directories`]): `ARIES_FONT_DIR` (colon separated),
//!    `$XDG_DATA_HOME/aries/fonts`, `<exe dir>/fonts`,
//!    `<exe dir>/../share/aries/fonts`, and the Flatpak, Nix and X11 font
//!    directories that fontconfig setups often omit. Directories fontconfig
//!    scans by default are skipped so no font is parsed twice.
//!    `scripts/install-fallback-fonts.sh` fills the Aries directory with
//!    checksum-verified Noto fonts (SIL OFL 1.1).
//! 2. For each script below it checks, with the font's own `cmap`, that the
//!    system fallback really covers a sample character. Only when it does not,
//!    it looks for a covering font among well-known family names and then
//!    among the families that came from the extra directories, and puts that
//!    family first in the script's fallback list. A script that nothing
//!    covers is reported by [`uncovered_scripts`] so the caller can log it.
//!
//! The probe runs once per process; later collections reuse the family names
//! it chose. Nothing here reads outside font directories or touches the
//! network.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use fontique::{
    Attributes, Collection, FamilyId, GenericFamily, QueryFamily, QueryStatus, Script,
    SourceCache,
};

/// One script (and optional locale) that needs a covering fallback font.
struct ScriptNeed {
    /// ISO 15924 tag fontique uses for the fallback key.
    tag: [u8; 4],
    /// BCP 47 locale for the key, or "" for the script's default.
    locale: &'static str,
    /// A character every usable font for this script must map.
    sample: char,
    /// Family names to try, best first.
    families: &'static [&'static str],
}

const NEEDS: &[ScriptNeed] = &[
    ScriptNeed { tag: *b"Deva", locale: "", sample: '\u{0939}', families: &["Noto Sans Devanagari", "Noto Serif Devanagari", "Lohit Devanagari", "Mukta", "Hind", "Sarai", "FreeSans"] },
    ScriptNeed { tag: *b"Beng", locale: "", sample: '\u{09AC}', families: &["Noto Sans Bengali", "Noto Serif Bengali", "Lohit Bengali", "Mukti Narrow"] },
    ScriptNeed { tag: *b"Guru", locale: "", sample: '\u{0A15}', families: &["Noto Sans Gurmukhi", "Lohit Gurmukhi", "Raavi"] },
    ScriptNeed { tag: *b"Gujr", locale: "", sample: '\u{0A95}', families: &["Noto Sans Gujarati", "Lohit Gujarati", "Shruti"] },
    ScriptNeed { tag: *b"Orya", locale: "", sample: '\u{0B15}', families: &["Noto Sans Oriya", "Lohit Odia", "Lohit Oriya"] },
    ScriptNeed { tag: *b"Taml", locale: "", sample: '\u{0BA4}', families: &["Noto Sans Tamil", "Lohit Tamil", "Latha"] },
    ScriptNeed { tag: *b"Telu", locale: "", sample: '\u{0C24}', families: &["Noto Sans Telugu", "Lohit Telugu", "Gautami"] },
    ScriptNeed { tag: *b"Knda", locale: "", sample: '\u{0C95}', families: &["Noto Sans Kannada", "Lohit Kannada", "Tunga"] },
    ScriptNeed { tag: *b"Mlym", locale: "", sample: '\u{0D15}', families: &["Noto Sans Malayalam", "Lohit Malayalam", "Meera"] },
    ScriptNeed { tag: *b"Sinh", locale: "", sample: '\u{0DC3}', families: &["Noto Sans Sinhala", "Noto Serif Sinhala"] },
    ScriptNeed { tag: *b"Thai", locale: "", sample: '\u{0E01}', families: &["Noto Sans Thai", "Noto Serif Thai", "Loma", "Garuda", "Waree", "Tlwg Typist"] },
    ScriptNeed { tag: *b"Laoo", locale: "", sample: '\u{0E81}', families: &["Noto Sans Lao", "Noto Serif Lao"] },
    ScriptNeed { tag: *b"Khmr", locale: "", sample: '\u{1780}', families: &["Noto Sans Khmer", "Noto Serif Khmer", "Khmer OS"] },
    ScriptNeed { tag: *b"Mymr", locale: "", sample: '\u{1000}', families: &["Noto Sans Myanmar", "Noto Serif Myanmar", "Padauk"] },
    ScriptNeed { tag: *b"Tibt", locale: "", sample: '\u{0F40}', families: &["Noto Serif Tibetan", "Noto Sans Tibetan", "Jomolhari"] },
    ScriptNeed { tag: *b"Arab", locale: "", sample: '\u{0628}', families: &["Noto Sans Arabic", "Noto Naskh Arabic", "Noto Kufi Arabic", "Amiri", "DejaVu Sans"] },
    ScriptNeed { tag: *b"Hebr", locale: "", sample: '\u{05D0}', families: &["Noto Sans Hebrew", "DejaVu Sans", "Liberation Sans"] },
    ScriptNeed { tag: *b"Ethi", locale: "", sample: '\u{1200}', families: &["Noto Sans Ethiopic", "Abyssinica SIL"] },
    ScriptNeed { tag: *b"Geor", locale: "", sample: '\u{10D0}', families: &["Noto Sans Georgian", "DejaVu Sans"] },
    ScriptNeed { tag: *b"Armn", locale: "", sample: '\u{0531}', families: &["Noto Sans Armenian", "DejaVu Sans"] },
    // CJK. One family per locale: the same Han code point has different forms.
    ScriptNeed { tag: *b"Hani", locale: "", sample: '\u{6F22}', families: &CJK_SC },
    ScriptNeed { tag: *b"Hani", locale: "zh-Hans", sample: '\u{6F22}', families: &CJK_SC },
    ScriptNeed { tag: *b"Hani", locale: "zh-CN", sample: '\u{6F22}', families: &CJK_SC },
    ScriptNeed { tag: *b"Hani", locale: "zh-Hant", sample: '\u{6F22}', families: &CJK_TC },
    ScriptNeed { tag: *b"Hani", locale: "zh-TW", sample: '\u{6F22}', families: &CJK_TC },
    ScriptNeed { tag: *b"Hani", locale: "zh-HK", sample: '\u{6F22}', families: &CJK_TC },
    ScriptNeed { tag: *b"Hani", locale: "ja", sample: '\u{6F22}', families: &CJK_JP },
    ScriptNeed { tag: *b"Hani", locale: "ko", sample: '\u{6F22}', families: &CJK_KR },
    ScriptNeed { tag: *b"Hira", locale: "", sample: '\u{3042}', families: &CJK_JP },
    ScriptNeed { tag: *b"Kana", locale: "", sample: '\u{30A2}', families: &CJK_JP },
    ScriptNeed { tag: *b"Hang", locale: "", sample: '\u{D55C}', families: &CJK_KR },
];

const CJK_SC: [&str; 8] = [
    "Noto Sans CJK SC", "Noto Serif CJK SC", "Source Han Sans SC", "Source Han Sans CN",
    "WenQuanYi Micro Hei", "WenQuanYi Zen Hei", "Droid Sans Fallback", "Unifont",
];
const CJK_TC: [&str; 7] = [
    "Noto Sans CJK TC", "Noto Serif CJK TC", "Source Han Sans TC", "Source Han Sans TW",
    "WenQuanYi Zen Hei", "Droid Sans Fallback", "Unifont",
];
const CJK_JP: [&str; 8] = [
    "Noto Sans CJK JP", "Noto Serif CJK JP", "Source Han Sans JP", "IPAexGothic", "IPAGothic",
    "TakaoPGothic", "VL Gothic", "Unifont",
];
const CJK_KR: [&str; 6] = [
    "Noto Sans CJK KR", "Noto Serif CJK KR", "Source Han Sans KR", "NanumGothic",
    "UnDotum", "Unifont",
];

/// Emoji: tried when the generic `emoji` family does not cover U+1F600.
const EMOJI_SAMPLE: char = '\u{1F600}';
const EMOJI_FAMILIES: &[&str] = &[
    "Noto Color Emoji",
    "Twemoji Mozilla",
    "Twitter Color Emoji",
    "JoyPixels",
    "EmojiOne Color",
    "Noto Emoji",
    "Symbola",
];

/// What the probe decided. Names, not ids: ids belong to one collection.
struct Plan {
    /// (script tag, locale, family) to put first in the fallback list.
    script_fallbacks: Vec<([u8; 4], &'static str, String)>,
    /// Family to put first for emoji, when the system one does not cover them.
    emoji: Option<String>,
    /// Scripts (tag, plus locale when set) no installed font covers.
    uncovered: Vec<String>,
}

static PLAN: OnceLock<Plan> = OnceLock::new();

/// Directories scanned by default by fontconfig. Fonts there are already in
/// the collection, so they are not loaded a second time.
fn is_default_fontconfig_directory(path: &Path) -> bool {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    path == Path::new("/usr/share/fonts")
        || path == Path::new("/usr/local/share/fonts")
        || home.as_ref().is_some_and(|home| {
            path == home.join(".fonts") || path == home.join(".local/share/fonts")
        })
}

/// Font directories Aries adds on top of fontconfig's. Only existing,
/// readable directories are returned.
pub fn extra_font_directories() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(value) = std::env::var_os("ARIES_FONT_DIR") {
        candidates.extend(std::env::split_paths(&value));
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
        });
    if let Some(data_home) = &data_home {
        candidates.push(data_home.join("aries/fonts"));
        candidates.push(data_home.join("flatpak/exports/share/fonts"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("fonts"));
        candidates.push(dir.join("../share/aries/fonts"));
    }
    candidates.push(PathBuf::from("/var/lib/flatpak/exports/share/fonts"));
    candidates.push(PathBuf::from("/usr/share/X11/fonts"));
    candidates.push(PathBuf::from("/run/current-system/sw/share/X11/fonts"));
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".nix-profile/share/fonts"));
    }
    let mut seen = BTreeSet::new();
    candidates
        .into_iter()
        .filter(|path| !is_default_fontconfig_directory(path))
        .filter(|path| path.is_dir())
        .filter(|path| std::fs::read_dir(path).is_ok())
        .filter(|path| seen.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.clone())))
        .collect()
}

/// Scripts the probe found no covering font for. Empty until a collection has
/// been created with system fonts. The caller can log this once.
pub fn uncovered_scripts() -> Vec<String> {
    PLAN.get().map(|plan| plan.uncovered.clone()).unwrap_or_default()
}

/// Whether `family` has a font in `collection` that maps `sample`.
fn covers(
    collection: &mut Collection,
    cache: &mut SourceCache,
    family: FamilyId,
    sample: char,
) -> bool {
    let mut query = collection.query(cache);
    query.set_families([QueryFamily::Id(family)]);
    query.set_attributes(Attributes::default());
    let mut covered = false;
    query.matches_with(|font| {
        if font
            .charmap()
            .is_some_and(|charmap| charmap.map(sample as u32).is_some())
        {
            covered = true;
            QueryStatus::Stop
        } else {
            QueryStatus::Continue
        }
    });
    covered
}

fn family_names(collection: &mut Collection) -> BTreeSet<String> {
    collection.family_names().map(str::to_owned).collect()
}

/// Adds the extra directories and the preferred fallback families to a
/// collection that already has the system fonts.
pub(super) fn install(collection: &mut Collection) {
    let directories = extra_font_directories();
    let before = (!directories.is_empty() && PLAN.get().is_none()).then(|| family_names(collection));
    if !directories.is_empty() {
        collection.load_fonts_from_paths(&directories);
    }
    let plan = PLAN.get_or_init(|| {
        let from_extra = before
            .map(|before| {
                family_names(collection)
                    .difference(&before)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        probe(collection, &from_extra)
    });
    apply(collection, plan);
}

fn probe(collection: &mut Collection, from_extra: &[String]) -> Plan {
    let mut cache = SourceCache::default();
    let mut plan = Plan {
        script_fallbacks: Vec::new(),
        emoji: None,
        uncovered: Vec::new(),
    };
    // Looking up a family by name asks fontconfig; remember misses per name.
    let covering = |collection: &mut Collection,
                        cache: &mut SourceCache,
                        names: &[&str],
                        sample: char|
     -> Option<String> {
        for name in names {
            if let Some(id) = collection.family_id(name)
                && covers(collection, cache, id, sample)
            {
                return Some((*name).to_owned());
            }
        }
        for name in from_extra {
            if let Some(id) = collection.family_id(name)
                && covers(collection, cache, id, sample)
            {
                return Some(name.clone());
            }
        }
        None
    };
    // One probe per script; locale variants only differ in the family list.
    let mut uncovered_tags = BTreeSet::new();
    for need in NEEDS {
        let key = (Script::from_bytes(need.tag), need.locale);
        let system_first = collection.fallback_families(key).next();
        if let Some(id) = system_first
            && covers(collection, &mut cache, id, need.sample)
        {
            continue;
        }
        match covering(collection, &mut cache, need.families, need.sample) {
            Some(name) => plan.script_fallbacks.push((need.tag, need.locale, name)),
            None => {
                let label = String::from_utf8_lossy(&need.tag).into_owned();
                if need.locale.is_empty() || uncovered_tags.insert(label.clone()) {
                    plan.uncovered.push(if need.locale.is_empty() {
                        label
                    } else {
                        format!("{label} ({})", need.locale)
                    });
                }
            }
        }
    }
    plan.uncovered.sort();
    plan.uncovered.dedup();
    // Emoji use the generic `emoji` family in Parley, not a script key.
    let generic_covers = collection
        .generic_families(GenericFamily::Emoji)
        .collect::<Vec<_>>()
        .into_iter()
        .any(|id| covers(collection, &mut cache, id, EMOJI_SAMPLE));
    if !generic_covers {
        match covering(collection, &mut cache, EMOJI_FAMILIES, EMOJI_SAMPLE) {
            Some(name) => plan.emoji = Some(name),
            None => plan.uncovered.push("emoji".to_owned()),
        }
    }
    plan
}

fn apply(collection: &mut Collection, plan: &Plan) {
    for (tag, locale, name) in &plan.script_fallbacks {
        let Some(family) = collection.family_id(name) else {
            continue;
        };
        let key = (Script::from_bytes(*tag), *locale);
        let system = collection
            .fallback_families(key)
            .filter(|id| *id != family)
            .collect::<Vec<_>>();
        collection.set_fallbacks(key, std::iter::once(family).chain(system));
    }
    if let Some(name) = &plan.emoji
        && let Some(family) = collection.family_id(name)
    {
        let system = collection
            .generic_families(GenericFamily::Emoji)
            .filter(|id| *id != family)
            .collect::<Vec<_>>();
        collection.set_generic_families(
            GenericFamily::Emoji,
            std::iter::once(family).chain(system),
        );
    }
}

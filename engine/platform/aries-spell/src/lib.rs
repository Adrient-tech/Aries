//! Spellcheck for text fields and optional offline translation.
//!
//! Dictionaries are the ordinary Hunspell `<lang>.aff` / `<lang>.dic` pairs
//! that Linux distributions ship in `/usr/share/hunspell`. Aries does not
//! bundle any; with no dictionary installed, [`SpellChecker::load`] returns
//! an error and nothing is underlined.
//!
//! The window asks [`SpellChecker::misspellings`] for the byte ranges to
//! underline in a text field, and [`SpellChecker::suggest`] for the entries
//! of the context menu.

pub mod translate;

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

/// Folders searched for dictionaries, most specific first.
pub fn dictionary_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data) = data_home() {
        dirs.push(data.join("aries").join("dictionaries"));
    }
    for fixed in [
        "/usr/local/share/hunspell",
        "/usr/share/hunspell",
        "/usr/share/myspell",
        "/usr/share/myspell/dicts",
    ] {
        dirs.push(PathBuf::from(fixed));
    }
    dirs
}

fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

/// Language codes with a dictionary on this machine, such as `en_US`.
pub fn available_languages() -> Vec<String> {
    let mut found = BTreeSet::new();
    for dir in dictionary_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("dic")
                && path.with_extension("aff").is_file()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                found.insert(stem.to_owned());
            }
        }
    }
    found.into_iter().collect()
}

/// Picks a dictionary for a locale such as `de_AT.UTF-8` or `en-GB`: the exact
/// match, else any dictionary of the same language, else `None`.
pub fn pick_language(locale: &str, available: &[String]) -> Option<String> {
    let base = locale.split(['.', '@']).next().unwrap_or(locale).replace('-', "_");
    if let Some(exact) = available.iter().find(|l| **l == base) {
        return Some(exact.clone());
    }
    let language = base.split('_').next().unwrap_or(&base);
    available
        .iter()
        .find(|l| l.split('_').next() == Some(language))
        .cloned()
}

/// The locale from the environment (`LC_ALL`, `LC_MESSAGES`, `LANG`), if set.
pub fn environment_locale() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
}

#[derive(Debug)]
pub enum SpellError {
    NoDictionary(String),
    Read(PathBuf, String),
    Parse(String),
}

impl std::fmt::Display for SpellError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDictionary(lang) => write!(f, "no Hunspell dictionary installed for {lang}"),
            Self::Read(path, error) => write!(f, "cannot read {}: {error}", path.display()),
            Self::Parse(error) => write!(f, "invalid dictionary: {error}"),
        }
    }
}

impl std::error::Error for SpellError {}

/// One loaded language plus the person's own added words.
pub struct SpellChecker {
    language: String,
    dictionary: spellbook::Dictionary,
    personal_file: Option<PathBuf>,
    personal: Mutex<BTreeSet<String>>,
}

impl SpellChecker {
    /// Loads `language` (for example `en_US`) from the dictionary folders.
    /// `personal_file` holds added words, one per line; it is created on the
    /// first [`add_word`](Self::add_word).
    pub fn load(language: &str, personal_file: Option<PathBuf>) -> Result<Self, SpellError> {
        // Reject names that could step out of the dictionary folders.
        if language.is_empty() || language.contains(['/', '\\']) || language.contains("..") {
            return Err(SpellError::NoDictionary(language.to_owned()));
        }
        let (aff_path, dic_path) = dictionary_dirs()
            .into_iter()
            .map(|dir| (dir.join(format!("{language}.aff")), dir.join(format!("{language}.dic"))))
            .find(|(aff, dic)| aff.is_file() && dic.is_file())
            .ok_or_else(|| SpellError::NoDictionary(language.to_owned()))?;
        let aff = read(&aff_path)?;
        let dic = read(&dic_path)?;
        let dictionary = spellbook::Dictionary::new(&aff, &dic)
            .map_err(|error| SpellError::Parse(error.to_string()))?;
        let personal = personal_file
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|text| {
                text.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            language: language.to_owned(),
            dictionary,
            personal_file,
            personal: Mutex::new(personal),
        })
    }

    pub fn language(&self) -> &str {
        &self.language
    }

    /// True when the word is spelled correctly (or the person added it).
    pub fn check(&self, word: &str) -> bool {
        self.dictionary.check(word) || self.personal.lock().contains(word)
    }

    /// Up to `limit` replacement suggestions for a misspelled word.
    pub fn suggest(&self, word: &str, limit: usize) -> Vec<String> {
        let mut out = Vec::new();
        self.dictionary.suggest(word, &mut out);
        out.truncate(limit);
        out
    }

    /// Byte ranges of misspelled words in `text`, for the red underline.
    pub fn misspellings(&self, text: &str) -> Vec<Range<usize>> {
        words(text)
            .filter(|range| !skip_word(&text[range.clone()]) && !self.check(&text[range.clone()]))
            .collect()
    }

    /// Remembers a word as correct and saves it to the personal file.
    pub fn add_word(&self, word: &str) -> std::io::Result<()> {
        let word = word.trim();
        if word.is_empty() || word.contains(['\n', '\r']) {
            return Ok(());
        }
        let snapshot = {
            let mut personal = self.personal.lock();
            personal.insert(word.to_owned());
            personal.iter().cloned().collect::<Vec<_>>().join("\n") + "\n"
        };
        match &self.personal_file {
            Some(path) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, snapshot)
            }
            None => Ok(()),
        }
    }
}

fn read(path: &Path) -> Result<String, SpellError> {
    std::fs::read_to_string(path).map_err(|e| SpellError::Read(path.to_owned(), e.to_string()))
}

/// Words are runs of letters, with an inner apostrophe or hyphen allowed
/// ("don't", "well-known"). Digits stay inside a word so "abc123" is one unit.
pub fn words(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        while let Some(&(start, c)) = chars.peek() {
            if c.is_alphanumeric() {
                let mut end = start;
                let mut last_joiner = false;
                while let Some(&(i, c)) = chars.peek() {
                    if c.is_alphanumeric() {
                        end = i + c.len_utf8();
                        last_joiner = false;
                        chars.next();
                    } else if matches!(c, '\'' | '’' | '-') && !last_joiner && end > start {
                        // A joiner counts only when a letter follows it.
                        last_joiner = true;
                        chars.next();
                    } else {
                        break;
                    }
                }
                return Some(start..end);
            }
            chars.next();
        }
        None
    })
}

/// Words nobody expects in a dictionary: anything with a digit, or a lone letter.
fn skip_word(word: &str) -> bool {
    word.chars().any(|c| c.is_ascii_digit()) || word.chars().count() < 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_words() {
        let text = "Don't re-check 42 apples.";
        let got: Vec<&str> = words(text).map(|r| &text[r]).collect();
        assert_eq!(got, ["Don't", "re-check", "42", "apples"]);
    }

    #[test]
    fn picks_language() {
        let have = vec!["en_GB".to_owned(), "en_US".to_owned(), "de_DE".to_owned()];
        assert_eq!(pick_language("en_US.UTF-8", &have).as_deref(), Some("en_US"));
        assert_eq!(pick_language("de-AT", &have).as_deref(), Some("de_DE"));
        assert_eq!(pick_language("fr_FR", &have), None);
    }

    #[test]
    fn rejects_path_names() {
        assert!(SpellChecker::load("../etc/passwd", None).is_err());
    }
}

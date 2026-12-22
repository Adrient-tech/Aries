// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Markdown notes stored as plain files.
//!
//! Role matches `notes` (the upstream UI, MPL-2.0): notes are `.md` files the
//! user owns. the upstream UI's crate adds a SQLite index, a file watcher, folders
//! and a document model; this one keeps only a flat folder, safe names,
//! atomic writes, a trash folder and substring search. Deleted notes move to
//! `.trash`, never removed outright.

pub mod page;

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Largest note we read or write (bytes).
pub const MAX_NOTE_BYTES: usize = 1024 * 1024;
const MAX_STEM_CHARS: usize = 80;
const EXTENSION: &str = "md";
const TRASH: &str = ".trash";

/// Note failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteError {
    /// Name is empty or would leave the notes folder.
    InvalidName,
    /// Body is larger than [`MAX_NOTE_BYTES`].
    TooLarge,
    /// No such note.
    NotFound,
    /// Disk error (kind only).
    Io(String),
}

impl fmt::Display for NoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => f.write_str("invalid note name"),
            Self::TooLarge => f.write_str("note is too large"),
            Self::NotFound => f.write_str("note not found"),
            Self::Io(kind) => write!(f, "note storage error: {kind}"),
        }
    }
}

impl std::error::Error for NoteError {}

fn io(error: std::io::Error) -> NoteError {
    if error.kind() == std::io::ErrorKind::NotFound {
        NoteError::NotFound
    } else {
        NoteError::Io(error.kind().to_string())
    }
}

/// A note in a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteSummary {
    /// File stem; the id used by every other call.
    pub name: String,
    /// First heading or first line.
    pub title: String,
    /// Last change, seconds since the Unix epoch.
    pub modified_secs: u64,
    /// Size in bytes.
    pub bytes: u64,
}

/// A folder of notes.
#[derive(Debug, Clone)]
pub struct NoteStore {
    dir: PathBuf,
}

/// Turns a title into a file stem: lower-case letters, digits and `-`.
pub fn slugify(title: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in title.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
        if out.chars().count() >= MAX_STEM_CHARS {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() { "note".to_owned() } else { trimmed.to_owned() }
}

fn valid_stem(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_STEM_CHARS
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

/// First non-empty line without leading `#` marks.
pub fn title_of(body: &str) -> String {
    body.lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .unwrap_or("Untitled")
        .chars()
        .take(120)
        .collect()
}

impl NoteStore {
    /// Notes live in `dir`; it is created on first write.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The notes folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, name: &str) -> Result<PathBuf, NoteError> {
        if !valid_stem(name) {
            return Err(NoteError::InvalidName);
        }
        Ok(self.dir.join(format!("{name}.{EXTENSION}")))
    }

    /// All notes, newest first.
    pub fn list(&self) -> Result<Vec<NoteSummary>, NoteError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(error)),
        };
        let mut notes = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some(EXTENSION) {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            if !valid_stem(name) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || meta.len() > MAX_NOTE_BYTES as u64 {
                continue;
            }
            let body = fs::read_to_string(&path).unwrap_or_default();
            let modified_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            notes.push(NoteSummary {
                name: name.to_owned(),
                title: title_of(&body),
                modified_secs,
                bytes: meta.len(),
            });
        }
        notes.sort_by(|a, b| b.modified_secs.cmp(&a.modified_secs).then(a.name.cmp(&b.name)));
        Ok(notes)
    }

    /// Reads a note's Markdown.
    pub fn read(&self, name: &str) -> Result<String, NoteError> {
        fs::read_to_string(self.path(name)?).map_err(io)
    }

    /// Replaces a note (creating it if needed). The write is atomic.
    pub fn write(&self, name: &str, body: &str) -> Result<(), NoteError> {
        if body.len() > MAX_NOTE_BYTES {
            return Err(NoteError::TooLarge);
        }
        let path = self.path(name)?;
        fs::create_dir_all(&self.dir).map_err(io)?;
        let temp = self.dir.join(format!(".{name}.tmp"));
        let mut file = fs::File::create(&temp).map_err(io)?;
        file.write_all(body.as_bytes()).map_err(io)?;
        file.sync_all().map_err(io)?;
        drop(file);
        fs::rename(&temp, &path).map_err(io)
    }

    /// Creates a note named after `title` (a numeric suffix avoids clashes);
    /// returns its name. The body starts with a `# title` heading.
    pub fn create(&self, title: &str, body: &str) -> Result<String, NoteError> {
        let base = slugify(title);
        let mut name = base.clone();
        let mut n = 2;
        while self.path(&name)?.exists() {
            name = format!("{base}-{n}");
            n += 1;
        }
        let text = if body.trim_start().starts_with('#') {
            body.to_owned()
        } else {
            format!("# {}\n\n{}", title.trim(), body)
        };
        self.write(&name, &text)?;
        Ok(name)
    }

    /// Moves a note to `.trash` (kept, not erased). The file keeps its name
    /// unless that name is taken there, so it can be restored by name.
    pub fn trash(&self, name: &str) -> Result<(), NoteError> {
        let path = self.path(name)?;
        let trash = self.dir.join(TRASH);
        fs::create_dir_all(&trash).map_err(io)?;
        let mut target = trash.join(format!("{name}.{EXTENSION}"));
        if target.exists() {
            let stamp = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            target = trash.join(format!("{name}-{stamp}.{EXTENSION}"));
        }
        fs::rename(path, target).map_err(io)
    }

    /// Case-insensitive substring search over names, titles and bodies.
    pub fn search(&self, query: &str) -> Result<Vec<NoteSummary>, NoteError> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return self.list();
        }
        let mut hits = Vec::new();
        for note in self.list()? {
            let body = self.read(&note.name).unwrap_or_default().to_lowercase();
            if note.name.contains(&needle) || body.contains(&needle) {
                hits.push(note);
            }
        }
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_and_title() {
        assert_eq!(slugify("  Hello, World!  "), "hello-world");
        assert_eq!(slugify("***"), "note");
        assert_eq!(title_of("\n## Plan\nbody"), "Plan");
    }

    #[test]
    fn names_cannot_escape() {
        let store = NoteStore::new(std::env::temp_dir());
        assert_eq!(store.read("../etc/passwd"), Err(NoteError::InvalidName));
        assert_eq!(store.read(".hidden"), Err(NoteError::InvalidName));
    }

    #[test]
    fn create_list_search_trash() {
        let dir = std::env::temp_dir().join(format!("aries-ai-notes-{}", std::process::id()));
        let store = NoteStore::new(&dir);
        let a = store.create("Shopping list", "milk").unwrap();
        let b = store.create("Shopping list", "eggs").unwrap();
        assert_ne!(a, b);
        assert_eq!(store.search("eggs").unwrap().len(), 1);
        store.trash(&a).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }
}

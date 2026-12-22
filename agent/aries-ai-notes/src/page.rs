// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The notes folder as the Notes page reads it.
//!
//! Shapes and rules follow `notes` (the upstream UI, MPL-2.0): a note's id is
//! stable, its revision is a content hash that a writer must present to
//! replace it, pins survive restarts, the trash is recoverable, and `[[links]]`
//! resolve by file name first and then by title. the upstream UI keeps a SQLite index
//! for this; Aries rebuilds the listing from the files on each call (notes are
//! few and small) and keeps only the pins in a `.pins` file next to them.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{EXTENSION, MAX_NOTE_BYTES, NoteError, NoteStore, TRASH, io, slugify, title_of, valid_stem};

const PINS: &str = ".pins";
const MAX_PREVIEW_CHARS: usize = 160;
const MAX_BACKLINKS: usize = 100;
/// Longest page a listing returns.
pub const MAX_PAGE: usize = 200;

/// One note as the page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageNote {
    /// File stem.
    pub id: String,
    /// Hash of the bytes on disk; a writer proves what it edited with it.
    pub revision: String,
    pub title: String,
    /// Text after the title, on one line.
    pub preview: String,
    pub pinned: bool,
    pub trashed: bool,
    /// False when the file is too large or not UTF-8.
    pub editable: bool,
    pub created_ms: u64,
    pub modified_ms: u64,
    /// Folder-relative path, for display.
    pub path: String,
}

/// Result of a guarded write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageWrite {
    Applied(PageNote),
    /// The file changed since `base_revision`; nothing was written.
    Conflict(PageNote, String),
}

/// 64-bit FNV-1a, so a revision is the same after a restart.
fn revision_of(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn millis(time: std::io::Result<SystemTime>) -> Option<u64> {
    time.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn preview_of(body: &str) -> String {
    let mut skipped_title = false;
    let mut text = String::new();
    for line in body.lines() {
        let line = line.trim().trim_start_matches('#').trim();
        if line.is_empty() {
            continue;
        }
        if !skipped_title {
            skipped_title = true;
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(line);
        if text.chars().count() >= MAX_PREVIEW_CHARS {
            break;
        }
    }
    text.chars().take(MAX_PREVIEW_CHARS).collect()
}

/// The targets of every `[[target]]` in `body`, without alias or heading.
fn links_of(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else { break };
        let inner = &after[..end];
        if !inner.contains('\n') {
            let target = inner.split(['|', '#']).next().unwrap_or("").trim();
            if !target.is_empty() {
                out.push(target.to_lowercase());
            }
        }
        rest = &after[end + 2..];
    }
    out
}

impl NoteStore {
    fn pins_path(&self) -> PathBuf {
        self.dir.join(PINS)
    }

    fn pins(&self) -> BTreeSet<String> {
        fs::read_to_string(self.pins_path())
            .map(|text| text.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default()
    }

    fn save_pins(&self, pins: &BTreeSet<String>) -> Result<(), NoteError> {
        fs::create_dir_all(&self.dir).map_err(io)?;
        let temp = self.dir.join(".pins.tmp");
        let text: String = pins.iter().map(|p| format!("{p}\n")).collect();
        fs::write(&temp, text).map_err(io)?;
        fs::rename(temp, self.pins_path()).map_err(io)
    }

    fn file_in(&self, id: &str, trashed: bool) -> Result<PathBuf, NoteError> {
        if !valid_stem(id) {
            return Err(NoteError::InvalidName);
        }
        let dir = if trashed { self.dir.join(TRASH) } else { self.dir.clone() };
        Ok(dir.join(format!("{id}.{EXTENSION}")))
    }

    /// Reads one note and its Markdown (empty when it is not editable).
    fn load(&self, id: &str, trashed: bool, pins: &BTreeSet<String>) -> Result<(PageNote, String), NoteError> {
        let path = self.file_in(id, trashed)?;
        let meta = fs::metadata(&path).map_err(io)?;
        if !meta.is_file() {
            return Err(NoteError::NotFound);
        }
        let modified_ms = millis(meta.modified()).unwrap_or(0);
        let created_ms = millis(meta.created()).unwrap_or(modified_ms).min(modified_ms);
        let too_large = meta.len() > MAX_NOTE_BYTES as u64;
        let bytes = if too_large {
            // Only the start is needed for a title; never rewritten.
            let mut head = vec![0u8; 4096];
            let read = std::io::Read::read(&mut fs::File::open(&path).map_err(io)?, &mut head).map_err(io)?;
            head.truncate(read);
            head
        } else {
            fs::read(&path).map_err(io)?
        };
        let (text, utf8) = match String::from_utf8(bytes.clone()) {
            Ok(text) => (text, true),
            Err(_) => (String::from_utf8_lossy(&bytes).into_owned(), false),
        };
        let editable = utf8 && !too_large;
        let title = if text.trim().is_empty() { id.to_owned() } else { title_of(&text) };
        let note = PageNote {
            id: id.to_owned(),
            revision: revision_of(&bytes),
            title,
            preview: preview_of(&text),
            pinned: !trashed && pins.contains(id),
            trashed,
            editable,
            created_ms,
            modified_ms,
            path: if trashed { format!("{TRASH}/{id}.{EXTENSION}") } else { format!("{id}.{EXTENSION}") },
        };
        Ok((note, if editable { text } else { String::new() }))
    }

    fn stems(&self, trashed: bool) -> Vec<String> {
        let dir = if trashed { self.dir.join(TRASH) } else { self.dir.clone() };
        let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some(EXTENSION) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            if valid_stem(stem) && entry.metadata().is_ok_and(|m| m.is_file()) {
                out.push(stem.to_owned());
            }
        }
        out
    }

    /// A page of notes: pinned first, then newest. `after` is the opaque
    /// cursor of the previous page. A search matches when every word is in
    /// the title, file name or text.
    pub fn page_list(
        &self,
        search: &str,
        trashed: bool,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<PageNote>, Option<String>), NoteError> {
        let offset = match after {
            None => 0,
            Some(cursor) => cursor.parse::<usize>().map_err(|_| NoteError::InvalidName)?,
        };
        let limit = limit.clamp(1, MAX_PAGE);
        let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
        let pins = self.pins();
        let mut notes = Vec::new();
        for stem in self.stems(trashed) {
            let Ok((note, text)) = self.load(&stem, trashed, &pins) else { continue };
            if !words.is_empty() {
                let hay = format!("{}\n{}\n{}", note.id, note.title, text).to_lowercase();
                if !words.iter().all(|w| hay.contains(w)) {
                    continue;
                }
            }
            notes.push(note);
        }
        notes.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then(b.modified_ms.cmp(&a.modified_ms))
                .then(a.id.cmp(&b.id))
        });
        let total = notes.len();
        let items: Vec<PageNote> = notes.into_iter().skip(offset).take(limit).collect();
        let next = (offset + items.len() < total).then(|| (offset + items.len()).to_string());
        Ok((items, next))
    }

    /// One note with its Markdown, live or trashed.
    pub fn page_get(&self, id: &str) -> Result<(PageNote, String), NoteError> {
        let pins = self.pins();
        match self.load(id, false, &pins) {
            Err(NoteError::NotFound) => self.load(id, true, &pins),
            other => other,
        }
    }

    fn free_stem(&self, base: &str, except: Option<&str>) -> Result<String, NoteError> {
        let mut name = base.to_owned();
        let mut n = 2;
        loop {
            let taken = self.file_in(&name, false)?.exists() && except != Some(name.as_str());
            if !taken {
                return Ok(name);
            }
            name = format!("{base}-{n}");
            n += 1;
        }
    }

    /// Creates a note from Markdown, named after its title.
    pub fn page_create(&self, markdown: &str) -> Result<PageNote, NoteError> {
        if markdown.len() > MAX_NOTE_BYTES {
            return Err(NoteError::TooLarge);
        }
        let stem = self.free_stem(&slugify(&title_of(markdown)), None)?;
        self.write(&stem, markdown)?;
        Ok(self.load(&stem, false, &self.pins())?.0)
    }

    /// Replaces a note only if it still holds `base_revision`. Writing the
    /// text it already holds succeeds without a change, so a replay after a
    /// lost reply is harmless. With `settle`, a note named after its old
    /// title takes the new title as its file name.
    pub fn page_write(
        &self,
        id: &str,
        base_revision: &str,
        markdown: &str,
        settle: bool,
    ) -> Result<PageWrite, NoteError> {
        if markdown.len() > MAX_NOTE_BYTES {
            return Err(NoteError::TooLarge);
        }
        let pins = self.pins();
        let (current, text) = self.load(id, false, &pins)?;
        if !current.editable {
            return Err(NoteError::TooLarge);
        }
        if text == markdown {
            return Ok(PageWrite::Applied(current));
        }
        if current.revision != base_revision {
            return Ok(PageWrite::Conflict(current, text));
        }
        self.write(id, markdown)?;
        let mut id_now = id.to_owned();
        let new_title = title_of(markdown);
        if settle && id == slugify(&current.title) && slugify(&new_title) != id {
            let target = self.free_stem(&slugify(&new_title), Some(id))?;
            if target != id {
                fs::rename(self.file_in(id, false)?, self.file_in(&target, false)?).map_err(io)?;
                let mut pins = pins;
                if pins.remove(id) {
                    pins.insert(target.clone());
                    self.save_pins(&pins)?;
                }
                id_now = target;
            }
        }
        Ok(PageWrite::Applied(self.load(&id_now, false, &self.pins())?.0))
    }

    pub fn page_set_pinned(&self, id: &str, pinned: bool) -> Result<PageNote, NoteError> {
        let mut pins = self.pins();
        let (_, _) = self.load(id, false, &pins)?;
        if pinned {
            pins.insert(id.to_owned());
        } else {
            pins.remove(id);
        }
        self.save_pins(&pins)?;
        Ok(self.load(id, false, &pins)?.0)
    }

    pub fn page_trash(&self, id: &str) -> Result<(), NoteError> {
        let mut pins = self.pins();
        self.trash(id)?;
        if pins.remove(id) {
            self.save_pins(&pins)?;
        }
        Ok(())
    }

    /// Puts a trashed note back; a taken name gets a numeric suffix.
    pub fn page_restore(&self, id: &str) -> Result<PageNote, NoteError> {
        let from = self.file_in(id, true)?;
        if !from.exists() {
            return Err(NoteError::NotFound);
        }
        let target = self.free_stem(id, None)?;
        fs::create_dir_all(&self.dir).map_err(io)?;
        fs::rename(from, self.file_in(&target, false)?).map_err(io)?;
        Ok(self.load(&target, false, &self.pins())?.0)
    }

    /// Permanent. Only a note already in the trash can be deleted.
    pub fn page_delete(&self, id: &str) -> Result<(), NoteError> {
        let path = self.file_in(id, true)?;
        if !path.exists() {
            return Err(NoteError::NotFound);
        }
        fs::remove_file(path).map_err(io)
    }

    /// What each `[[target]]` currently points at: a file name first, then a
    /// title (both case-insensitive).
    pub fn page_resolve(&self, targets: &[String]) -> Vec<(String, Option<PageNote>)> {
        let pins = self.pins();
        let live: Vec<PageNote> = self
            .stems(false)
            .iter()
            .filter_map(|s| self.load(s, false, &pins).ok().map(|(n, _)| n))
            .collect();
        targets
            .iter()
            .map(|target| {
                let key = target.trim().to_lowercase();
                let hit = live
                    .iter()
                    .find(|n| n.id.to_lowercase() == key)
                    .or_else(|| live.iter().find(|n| n.title.to_lowercase() == key));
                (target.clone(), hit.cloned())
            })
            .collect()
    }

    /// Live notes that link to `id`, by its file name or its title.
    pub fn page_backlinks(&self, id: &str) -> Result<Vec<PageNote>, NoteError> {
        let pins = self.pins();
        let (me, _) = self.load(id, false, &pins)?;
        let stem = me.id.to_lowercase();
        let title = me.title.to_lowercase();
        let by_name_first = |key: &str| {
            // A link counts only if opening it lands on this note.
            key == stem || (key == title && key != stem)
        };
        let mut out = Vec::new();
        for other in self.stems(false) {
            if other == id {
                continue;
            }
            let Ok((note, text)) = self.load(&other, false, &pins) else { continue };
            if links_of(&text).iter().any(|l| by_name_first(l)) {
                out.push(note);
                if out.len() >= MAX_BACKLINKS {
                    break;
                }
            }
        }
        out.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms).then(a.id.cmp(&b.id)));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(tag: &str) -> NoteStore {
        let dir = std::env::temp_dir().join(format!("aries-notes-page-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        NoteStore::new(dir)
    }

    #[test]
    fn write_needs_current_revision() {
        let store = store("rev");
        let note = store.page_create("# Plans\n\nfirst").unwrap();
        let PageWrite::Applied(next) = store.page_write(&note.id, &note.revision, "# Plans\n\nsecond", false).unwrap() else {
            panic!("applied");
        };
        assert_ne!(next.revision, note.revision);
        assert!(matches!(
            store.page_write(&note.id, &note.revision, "# Plans\n\nthird", false).unwrap(),
            PageWrite::Conflict(..)
        ));
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn trash_restore_and_links() {
        let store = store("trash");
        let a = store.page_create("# Alpha\n\nbody").unwrap();
        let b = store.page_create("# Beta\n\nsee [[alpha]]").unwrap();
        assert_eq!(store.page_backlinks(&a.id).unwrap()[0].id, b.id);
        store.page_set_pinned(&a.id, true).unwrap();
        store.page_trash(&a.id).unwrap();
        assert_eq!(store.page_list("", true, None, 10).unwrap().0.len(), 1);
        let back = store.page_restore(&a.id).unwrap();
        assert!(!back.trashed);
        store.page_trash(&a.id).unwrap();
        store.page_delete(&a.id).unwrap();
        assert!(store.page_get(&a.id).is_err());
        let _ = fs::remove_dir_all(store.dir());
    }
}

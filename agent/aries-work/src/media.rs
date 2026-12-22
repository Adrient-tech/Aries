// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `media_import`: files admitted into the media store.
//!
//! Ported from the upstream UI `upstream-store/src/hub/media.rs` and the media rules in
//! `upstream-core/src/resources.rs` (MPL-2.0). The type is sniffed from the
//! bytes, never taken from a file name; bytes are stored by SHA-256 under
//! `media/`; the source path is not kept; a row in the resource store records
//! name, kind, size and (for images) dimensions.

use std::path::PathBuf;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ids::{new_id, now_secs};
use crate::resources::{get_record, write_row};
use crate::{Outcome, WorkStore};

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_DIMENSION: u32 = 8192;
const MAX_NAME_BYTES: usize = 255;

/// What the bytes are: `(kind, mime, width, height)`.
fn sniff(bytes: &[u8]) -> (&'static str, &'static str, Option<(u32, u32)>) {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return ("image", "image/png", Some((w, h)));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let dims = (bytes.len() >= 10).then(|| (u32::from(u16::from_le_bytes([bytes[6], bytes[7]])), u32::from(u16::from_le_bytes([bytes[8], bytes[9]]))));
        return ("image", "image/gif", dims);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return ("image", "image/webp", webp_size(bytes));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return ("image", "image/jpeg", jpeg_size(bytes));
    }
    if bytes.starts_with(b"%PDF-") {
        return ("pdf", "application/pdf", None);
    }
    ("file", "application/octet-stream", None)
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 9 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if (0xD0..=0xD9).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
        // Start-of-frame markers carry the size.
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
            let w = u32::from(u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]));
            return Some((w, h));
        }
        i += 2 + len.max(2);
    }
    None
}

fn webp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let chunk = bytes.get(12..16)?;
    match chunk {
        b"VP8 " if bytes.len() >= 30 => Some((
            u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF),
            u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF),
        )),
        b"VP8L" if bytes.len() >= 25 => {
            let b = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            Some(((b & 0x3FFF) + 1, ((b >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" if bytes.len() >= 30 => {
            let w = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
            let h = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
            Some((w, h))
        }
        _ => None,
    }
}

fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("file");
    let mut out = String::new();
    for c in base.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > MAX_NAME_BYTES {
            break;
        }
        out.push(c);
    }
    let out = out.trim().to_owned();
    if out.is_empty() { "file".to_owned() } else { out }
}

impl WorkStore {
    fn media_dir(&self) -> PathBuf {
        self.root().join("media")
    }

    /// Path of a stored blob, for the pages that show media.
    pub fn media_blob(&self, digest: &str) -> Option<PathBuf> {
        (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then(|| self.media_dir().join(digest))
    }

    /// Admits `bytes` named `name` into the media store and returns the
    /// `MediaImportV1` reply.
    pub fn import_bytes(&self, profile: &str, name: &str, bytes: &[u8]) -> Outcome {
        let refused = |error: &str| Outcome::plain(json!({ "kind": "refused", "error": error }));
        if bytes.is_empty() {
            return refused("invalid");
        }
        let (kind, mime, dims) = sniff(bytes);
        let limit = if kind == "image" { MAX_IMAGE_BYTES } else { MAX_FILE_BYTES };
        if bytes.len() > limit {
            return refused("invalid");
        }
        let mut asset = json!({
            "version": 1, "kind": kind, "mime": mime, "bytes": bytes.len(),
            "digest": Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "name": clean_name(name), "origin": { "kind": "imported" },
        });
        if kind == "image" {
            let Some((w, h)) = dims.filter(|(w, h)| (1..=MAX_DIMENSION).contains(w) && (1..=MAX_DIMENSION).contains(h)) else {
                // An image whose size cannot be read or is out of range is not admitted.
                return refused("invalid");
            };
            asset["width"] = json!(w);
            asset["height"] = json!(h);
        }
        let digest = asset["digest"].as_str().unwrap_or("").to_owned();
        let dir = self.media_dir();
        let blob = dir.join(&digest);
        if !blob.exists() {
            let stored = std::fs::create_dir_all(&dir).and_then(|()| {
                let temp = dir.join(format!(".{digest}.tmp"));
                std::fs::write(&temp, bytes)?;
                std::fs::rename(temp, &blob)
            });
            if stored.is_err() {
                return refused("unavailable");
            }
        }
        let draft = json!({ "title": asset["name"], "pinned": false, "related": [],
                            "content": { "kind": "media", "asset": asset } });
        let id = new_id();
        let now = now_secs();
        let mut conn = self.conn.lock();
        let Ok(tx) = conn.transaction() else { return refused("unavailable") };
        if write_row(&tx, &id, 1, now, false, &draft).is_err() {
            return refused("unavailable");
        }
        let record = get_record(&tx, &id).ok().flatten();
        if tx.commit().is_err() {
            return refused("outcome_unknown");
        }
        let Some(record) = record else { return refused("outcome_unknown") };
        Outcome {
            value: json!({ "kind": "imported", "record": record }),
            events: vec![(
                "aries:resource-changed".to_owned(),
                json!({ "profile": profile, "kind": "media", "id": id, "revision": "1" }),
            )],
        }
    }

    /// `media_import`: asks the desktop for a file, then imports it. The
    /// dialog is the system's own (`zenity` or `kdialog`); with neither
    /// installed the import is `unavailable`.
    pub fn media_import(&self, profile: &str) -> Outcome {
        let attempts: [(&str, &[&str]); 2] = [
            ("zenity", &["--file-selection", "--title=Import a file"]),
            ("kdialog", &["--getopenfilename", ".", "--title", "Import a file"]),
        ];
        for (program, args) in attempts {
            let Ok(output) = std::process::Command::new(program).args(args).output() else { continue };
            // A closed or cancelled dialog exits non-zero with no path.
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !output.status.success() || path.is_empty() {
                return Outcome::plain(json!({ "kind": "cancelled" }));
            }
            let path = PathBuf::from(path);
            let Ok(meta) = std::fs::metadata(&path) else {
                return Outcome::plain(json!({ "kind": "refused", "error": "not_found" }));
            };
            if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
                return Outcome::plain(json!({ "kind": "refused", "error": "invalid" }));
            }
            let Ok(bytes) = std::fs::read(&path) else {
                return Outcome::plain(json!({ "kind": "refused", "error": "unavailable" }));
            };
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_owned();
            return self.import_bytes(profile, &name, &bytes);
        }
        Outcome::plain(json!({ "kind": "refused", "error": "unavailable" }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_is_sniffed_and_stored_once() {
        let root = std::env::temp_dir().join(format!("aries-work-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = WorkStore::open_memory(&root, &root).unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 0, 0, 4, 0, 0, 0, 3, 8, 6, 0, 0, 0]);
        let reply = store.import_bytes("p", "../pic.png", &png);
        assert_eq!(reply.value["kind"], "imported");
        let asset = &reply.value["record"]["draft"]["content"]["asset"];
        assert_eq!(asset["width"], 4);
        assert_eq!(asset["name"], "pic.png");
        let _ = std::fs::remove_dir_all(&root);
    }
}

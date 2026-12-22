//! Site icons by origin, like the reference engine's `FaviconStore`.

use std::sync::Arc;

use rusqlite::{OptionalExtension, params};

use crate::db::{Db, Result, StoreError, now};

/// Larger images are refused: an icon is a few kilobytes.
pub const MAX_ICON_BYTES: usize = 256 * 1024;
/// Icons kept; the oldest go first.
pub const MAX_ICONS: i64 = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Favicon {
    pub origin: String,
    pub mime: String,
    pub data: Vec<u8>,
    pub updated_at: i64,
}

/// Names the image type from its first bytes; the server's header is not
/// trusted and other browsers' stores do not keep one.
pub fn sniff_mime(data: &[u8]) -> &'static str {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.starts_with(&[0, 0, 1, 0]) {
        "image/x-icon"
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else if data.starts_with(b"<svg") || data.starts_with(b"<?xml") {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    }
}

#[derive(Clone)]
pub struct FaviconStore {
    db: Arc<Db>,
}

impl FaviconStore {
    pub fn new(db: Arc<Db>) -> FaviconStore {
        FaviconStore { db }
    }

    /// Stores or replaces the icon for `origin` (`https://host[:port]`).
    pub fn put(&self, origin: &str, data: &[u8]) -> Result<()> {
        if origin.is_empty() || data.is_empty() || data.len() > MAX_ICON_BYTES {
            return Err(StoreError::Invalid("icon is empty or too large"));
        }
        let mime = sniff_mime(data);
        self.db.transaction(|tx| {
            tx.execute(
                "INSERT INTO favicons (origin, mime, data, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (origin) DO UPDATE SET mime = ?2, data = ?3, updated_at = ?4",
                params![origin, mime, data, now()],
            )?;
            tx.execute(
                "DELETE FROM favicons WHERE origin IN (
                   SELECT origin FROM favicons ORDER BY updated_at DESC LIMIT -1 OFFSET ?1)",
                [MAX_ICONS],
            )?;
            Ok(())
        })
    }

    /// Adds the icon only when the origin has none (imported icons must not
    /// replace icons Aries fetched itself). Returns whether it was added.
    pub fn put_if_missing(&self, origin: &str, data: &[u8]) -> Result<bool> {
        if self.get(origin)?.is_some() {
            return Ok(false);
        }
        self.put(origin, data).map(|_| true)
    }

    pub fn get(&self, origin: &str) -> Result<Option<Favicon>> {
        self.db.with(|conn| {
            conn.query_row(
                "SELECT origin, mime, data, updated_at FROM favicons WHERE origin = ?1",
                [origin],
                |row| {
                    Ok(Favicon {
                        origin: row.get(0)?,
                        mime: row.get(1)?,
                        data: row.get(2)?,
                        updated_at: row.get(3)?,
                    })
                },
            )
            .optional()
        })
    }

    pub fn remove(&self, origin: &str) -> Result<()> {
        self.db
            .with(|conn| conn.execute("DELETE FROM favicons WHERE origin = ?1", [origin]).map(|_| ()))
    }

    pub fn clear(&self) -> Result<()> {
        self.db.with(|conn| conn.execute("DELETE FROM favicons", []).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_if_missing_keeps_the_first_icon() {
        let store = FaviconStore::new(Db::open_in_memory().unwrap());
        let png = [0x89, b'P', b'N', b'G', 1, 2, 3];
        assert!(store.put_if_missing("https://a.example", &png).unwrap());
        assert!(!store.put_if_missing("https://a.example", &[0, 0, 1, 0, 9]).unwrap());
        assert_eq!(store.get("https://a.example").unwrap().unwrap().mime, "image/png");
        assert!(store.put("https://b.example", &[]).is_err());
    }
}

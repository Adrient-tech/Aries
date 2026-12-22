//! Omnibox engagement: which suggestion the person chose for what they typed.
//! Used to rank suggestions the way they were actually used.

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::db::{Db, Result};

const MAX_INPUT_CHARS: usize = 200;
const MAX_ROWS: i64 = 5000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Engagement {
    pub input: String,
    pub url: String,
    pub count: i64,
    pub last_used: i64,
}

#[derive(Clone)]
pub struct OmniboxStore {
    db: Arc<Db>,
}

fn clean(input: &str) -> String {
    input.trim().to_lowercase().chars().take(MAX_INPUT_CHARS).collect()
}

impl OmniboxStore {
    pub fn new(db: Arc<Db>) -> OmniboxStore {
        OmniboxStore { db }
    }

    /// The person typed `input` and went to `url`.
    pub fn record(&self, input: &str, url: &str, at: i64) -> Result<()> {
        let input = clean(input);
        if input.is_empty() || url.is_empty() {
            return Ok(());
        }
        self.db.transaction(|tx| {
            tx.execute(
                "INSERT INTO omnibox_engagements (input, url, count, last_used) VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT (input, url) DO UPDATE SET count = count + 1, last_used = ?3",
                params![input, url, at],
            )?;
            // Keep the table small: drop the least recently used past the cap.
            tx.execute(
                "DELETE FROM omnibox_engagements WHERE rowid IN (
                   SELECT rowid FROM omnibox_engagements ORDER BY last_used DESC LIMIT -1 OFFSET ?1)",
                [MAX_ROWS],
            )?;
            Ok(())
        })
    }

    /// Addresses chosen for input that starts with `typed`, exact matches
    /// first, then the most used. One row per address.
    pub fn suggestions(&self, typed: &str, limit: usize) -> Result<Vec<Engagement>> {
        let typed = clean(typed);
        if typed.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<Engagement> = self.db.with(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT input, url, count, last_used FROM omnibox_engagements
                 WHERE substr(input, 1, length(?1)) = ?1
                 ORDER BY (input = ?1) DESC, count DESC, last_used DESC LIMIT ?2",
            )?;
            let rows = statement.query_map(params![typed, (limit * 4) as i64], |row| {
                Ok(Engagement {
                    input: row.get(0)?,
                    url: row.get(1)?,
                    count: row.get(2)?,
                    last_used: row.get(3)?,
                })
            })?;
            rows.collect()
        })?;
        let mut seen = HashSet::new();
        Ok(rows
            .into_iter()
            .filter(|row| seen.insert(row.url.clone()))
            .take(limit)
            .collect())
    }

    /// Forgets everything recorded for an address (used when history is deleted).
    pub fn forget_url(&self, url: &str) -> Result<()> {
        self.db.with(|conn| {
            conn.execute("DELETE FROM omnibox_engagements WHERE url = ?1", [url])
                .map(|_| ())
        })
    }

    pub fn clear(&self) -> Result<()> {
        self.db
            .with(|conn| conn.execute("DELETE FROM omnibox_engagements", []).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_input_and_use_count_rank_first() {
        let store = OmniboxStore::new(Db::open_in_memory().unwrap());
        store.record("gi", "https://github.com/", 1).unwrap();
        store.record("gi", "https://github.com/", 2).unwrap();
        store.record("gim", "https://gimp.org/", 3).unwrap();
        let got = store.suggestions("gi", 5).unwrap();
        assert_eq!(got[0].url, "https://github.com/");
        assert_eq!(got.len(), 2);
        assert!(store.suggestions("zz", 5).unwrap().is_empty());
    }
}

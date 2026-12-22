//! The downloads list, like the reference engine's `DownloadStore`: one row per download
//! with its progress and final state, kept across restarts.

use std::sync::Arc;

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::db::{Db, Result, now};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    InProgress,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadState {
    fn as_str(self) -> &'static str {
        match self {
            DownloadState::InProgress => "in_progress",
            DownloadState::Paused => "paused",
            DownloadState::Completed => "completed",
            DownloadState::Failed => "failed",
            DownloadState::Cancelled => "cancelled",
        }
    }

    fn parse(text: &str) -> DownloadState {
        match text {
            "paused" => DownloadState::Paused,
            "completed" => DownloadState::Completed,
            "failed" => DownloadState::Failed,
            "cancelled" => DownloadState::Cancelled,
            _ => DownloadState::InProgress,
        }
    }

    pub fn is_finished(self) -> bool {
        matches!(self, DownloadState::Completed | DownloadState::Failed | DownloadState::Cancelled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: i64,
    pub url: String,
    pub path: String,
    pub file_name: String,
    pub mime: String,
    pub total_bytes: Option<i64>,
    pub received_bytes: i64,
    pub state: DownloadState,
    pub error: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

const COLUMNS: &str =
    "id, url, path, file_name, mime, total_bytes, received_bytes, state, error, started_at, ended_at";

fn record(row: &Row<'_>) -> rusqlite::Result<DownloadRecord> {
    Ok(DownloadRecord {
        id: row.get(0)?,
        url: row.get(1)?,
        path: row.get(2)?,
        file_name: row.get(3)?,
        mime: row.get(4)?,
        total_bytes: row.get(5)?,
        received_bytes: row.get(6)?,
        state: DownloadState::parse(&row.get::<_, String>(7)?),
        error: row.get(8)?,
        started_at: row.get(9)?,
        ended_at: row.get(10)?,
    })
}

#[derive(Clone)]
pub struct DownloadStore {
    db: Arc<Db>,
}

impl DownloadStore {
    pub fn new(db: Arc<Db>) -> DownloadStore {
        DownloadStore { db }
    }

    /// A download began. Returns its id.
    pub fn start(&self, url: &str, path: &str, file_name: &str, mime: &str, total_bytes: Option<i64>) -> Result<i64> {
        self.db.with(|conn| {
            conn.execute(
                "INSERT INTO downloads (url, path, file_name, mime, total_bytes, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![url, path, file_name, mime, total_bytes, now()],
            )?;
            Ok(conn.last_insert_rowid())
        })
    }

    pub fn progress(&self, id: i64, received: i64, total: Option<i64>) -> Result<()> {
        self.db.with(|conn| {
            conn.execute(
                "UPDATE downloads SET received_bytes = ?1, total_bytes = coalesce(?2, total_bytes) WHERE id = ?3",
                params![received, total, id],
            )
            .map(|_| ())
        })
    }

    /// Sets the state; a finished state also stamps the end time.
    pub fn set_state(&self, id: i64, state: DownloadState, error: Option<&str>) -> Result<()> {
        let ended = state.is_finished().then(now);
        self.db.with(|conn| {
            conn.execute(
                "UPDATE downloads SET state = ?1, error = ?2, ended_at = ?3 WHERE id = ?4",
                params![state.as_str(), error, ended, id],
            )
            .map(|_| ())
        })
    }

    pub fn get(&self, id: i64) -> Result<Option<DownloadRecord>> {
        self.db.with(|conn| {
            conn.query_row(&format!("SELECT {COLUMNS} FROM downloads WHERE id = ?1"), [id], record)
                .optional()
        })
    }

    /// Newest first.
    pub fn list(&self, limit: usize) -> Result<Vec<DownloadRecord>> {
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM downloads ORDER BY started_at DESC, id DESC LIMIT ?1"
            ))?;
            let rows = statement.query_map([limit as i64], record)?;
            rows.collect()
        })
    }

    /// Marks downloads left `in_progress` by a previous run as failed. Call
    /// once at start-up: nothing is still running then.
    pub fn fail_interrupted(&self) -> Result<usize> {
        self.db.with(|conn| {
            conn.execute(
                "UPDATE downloads SET state = 'failed', error = 'interrupted', ended_at = ?1
                 WHERE state IN ('in_progress', 'paused')",
                [now()],
            )
        })
    }

    /// Removes the row (not the file).
    pub fn remove(&self, id: i64) -> Result<()> {
        self.db
            .with(|conn| conn.execute("DELETE FROM downloads WHERE id = ?1", [id]).map(|_| ()))
    }

    /// Removes finished downloads from the list.
    pub fn clear_finished(&self) -> Result<()> {
        self.db.with(|conn| {
            conn.execute("DELETE FROM downloads WHERE state IN ('completed', 'failed', 'cancelled')", [])
                .map(|_| ())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_and_restart_recovery() {
        let store = DownloadStore::new(Db::open_in_memory().unwrap());
        let a = store.start("https://x.example/a.zip", "/tmp/a.zip", "a.zip", "application/zip", Some(10)).unwrap();
        let b = store.start("https://x.example/b.zip", "/tmp/b.zip", "b.zip", "application/zip", None).unwrap();
        store.progress(a, 10, None).unwrap();
        store.set_state(a, DownloadState::Completed, None).unwrap();
        assert_eq!(store.fail_interrupted().unwrap(), 1);
        let done = store.get(a).unwrap().unwrap();
        assert_eq!((done.state, done.received_bytes), (DownloadState::Completed, 10));
        assert!(done.ended_at.is_some());
        assert_eq!(store.get(b).unwrap().unwrap().state, DownloadState::Failed);
        store.clear_finished().unwrap();
        assert!(store.list(10).unwrap().is_empty());
    }
}

//! Session restore and pinned tabs.
//!
//! Sessions: the window saves the open tabs (on a timer and at quit); the next
//! start asks for [`SessionStore::latest`] and reopens them. Pinned tabs and
//! essentials are a separate list that survives every session.

use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::db::{Db, Result, StoreError, now};

/// Sessions kept; older ones are deleted when a new one is saved.
const KEEP_SESSIONS: i64 = 5;
const MAX_TABS: usize = 2000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTab {
    /// Window number within the session (0 for the first window).
    pub window: i64,
    pub url: String,
    pub title: String,
    pub active: bool,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSession {
    pub id: i64,
    pub saved_at: i64,
    pub tabs: Vec<SessionTab>,
}

#[derive(Clone)]
pub struct SessionStore {
    db: Arc<Db>,
}

impl SessionStore {
    pub fn new(db: Arc<Db>) -> SessionStore {
        SessionStore { db }
    }

    /// Saves the open tabs as a new session. `tabs` must be in tab order per
    /// window. Only http(s) and `aries://` tabs are kept (not `file:` or
    /// `data:`). An empty list saves nothing, so closing the last tab does not
    /// erase the previous session.
    pub fn save(&self, tabs: &[SessionTab]) -> Result<Option<i64>> {
        let kept: Vec<&SessionTab> = tabs
            .iter()
            .filter(|tab| {
                tab.url.starts_with("https://")
                    || tab.url.starts_with("http://")
                    || tab.url.starts_with("aries://")
            })
            .take(MAX_TABS)
            .collect();
        if kept.is_empty() {
            return Ok(None);
        }
        self.db
            .transaction(|tx| {
                tx.execute("INSERT INTO sessions (saved_at) VALUES (?1)", [now()])?;
                let id = tx.last_insert_rowid();
                let mut next_index = std::collections::HashMap::<i64, i64>::new();
                for tab in kept {
                    let index = next_index.entry(tab.window).or_insert(0);
                    tx.execute(
                        "INSERT INTO session_tabs (session_id, window, idx, url, title, active, pinned)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![id, tab.window, *index, tab.url, tab.title, tab.active, tab.pinned],
                    )?;
                    *index += 1;
                }
                tx.execute(
                    "DELETE FROM sessions WHERE id <= ?1 - ?2",
                    params![id, KEEP_SESSIONS],
                )?;
                Ok(Some(id))
            })
    }

    /// The newest saved session, if any.
    pub fn latest(&self) -> Result<Option<SavedSession>> {
        self.db.with(|conn| {
            let Some((id, saved_at)) = conn
                .query_row("SELECT id, saved_at FROM sessions ORDER BY id DESC LIMIT 1", [], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })
                .optional()?
            else {
                return Ok(None);
            };
            let mut statement = conn.prepare_cached(
                "SELECT window, url, title, active, pinned FROM session_tabs
                 WHERE session_id = ?1 ORDER BY window, idx",
            )?;
            let tabs = statement
                .query_map([id], |row| {
                    Ok(SessionTab {
                        window: row.get(0)?,
                        url: row.get(1)?,
                        title: row.get(2)?,
                        active: row.get::<_, i64>(3)? != 0,
                        pinned: row.get::<_, i64>(4)? != 0,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(Some(SavedSession { id, saved_at, tabs }))
        })
    }

    pub fn clear(&self) -> Result<()> {
        self.db.with(|conn| conn.execute("DELETE FROM sessions", []).map(|_| ()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedTab {
    pub id: i64,
    pub url: String,
    pub title: String,
    /// Essentials are the compact row at the top of the sidebar; ordinary pins
    /// sit below it.
    pub essential: bool,
    pub position: i64,
}

#[derive(Clone)]
pub struct PinnedStore {
    db: Arc<Db>,
}

impl PinnedStore {
    pub fn new(db: Arc<Db>) -> PinnedStore {
        PinnedStore { db }
    }

    /// Pins an address at the end of its list. Pinning the same address twice
    /// in one list returns the existing pin.
    pub fn add(&self, url: &str, title: &str, essential: bool) -> Result<i64> {
        if url.is_empty() {
            return Err(StoreError::Invalid("empty address"));
        }
        self.db.transaction(|tx| {
            if let Some(id) = tx
                .query_row(
                    "SELECT id FROM pinned_tabs WHERE url = ?1 AND essential = ?2",
                    params![url, essential],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
            {
                return Ok(id);
            }
            let position: i64 = tx.query_row(
                "SELECT coalesce(max(position) + 1, 0) FROM pinned_tabs WHERE essential = ?1",
                [essential],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO pinned_tabs (url, title, essential, position) VALUES (?1, ?2, ?3, ?4)",
                params![url, title.trim(), essential, position],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    pub fn list(&self, essential: bool) -> Result<Vec<PinnedTab>> {
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT id, url, title, essential, position FROM pinned_tabs
                 WHERE essential = ?1 ORDER BY position, id",
            )?;
            let rows = statement.query_map([essential], |row| {
                Ok(PinnedTab {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    essential: row.get::<_, i64>(3)? != 0,
                    position: row.get(4)?,
                })
            })?;
            rows.collect()
        })
    }

    pub fn set_title(&self, id: i64, title: &str) -> Result<()> {
        self.db.with(|conn| {
            conn.execute("UPDATE pinned_tabs SET title = ?1 WHERE id = ?2", params![title.trim(), id])
                .map(|_| ())
        })
    }

    /// Puts the pins in the order of `ids` (those not listed keep their
    /// relative order after them).
    pub fn reorder(&self, essential: bool, ids: &[i64]) -> Result<()> {
        let current: Vec<i64> = self.list(essential)?.into_iter().map(|pin| pin.id).collect();
        let mut order: Vec<i64> = ids.iter().copied().filter(|id| current.contains(id)).collect();
        for id in current {
            if !order.contains(&id) {
                order.push(id);
            }
        }
        self.db.transaction(|tx| {
            for (position, id) in order.into_iter().enumerate() {
                tx.execute(
                    "UPDATE pinned_tabs SET position = ?1 WHERE id = ?2",
                    params![position as i64, id],
                )?;
            }
            Ok(())
        })
    }

    pub fn remove(&self, id: i64) -> Result<()> {
        self.db
            .with(|conn| conn.execute("DELETE FROM pinned_tabs WHERE id = ?1", [id]).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(url: &str, active: bool) -> SessionTab {
        SessionTab { window: 0, url: url.into(), title: String::new(), active, pinned: false }
    }

    #[test]
    fn latest_session_round_trips_and_empty_saves_keep_the_old_one() {
        let db = Db::open_in_memory().unwrap();
        let sessions = SessionStore::new(db);
        assert!(sessions.latest().unwrap().is_none());
        sessions
            .save(&[tab("https://a.example/", false), tab("file:///x", false), tab("https://b.example/", true)])
            .unwrap();
        assert_eq!(sessions.save(&[]).unwrap(), None);
        let latest = sessions.latest().unwrap().unwrap();
        assert_eq!(latest.tabs.len(), 2);
        assert!(latest.tabs[1].active);
    }

    #[test]
    fn pins_keep_order_and_do_not_duplicate() {
        let pins = PinnedStore::new(Db::open_in_memory().unwrap());
        let a = pins.add("https://a.example/", "A", false).unwrap();
        let b = pins.add("https://b.example/", "B", false).unwrap();
        assert_eq!(pins.add("https://a.example/", "A", false).unwrap(), a);
        pins.reorder(false, &[b]).unwrap();
        let urls: Vec<_> = pins.list(false).unwrap().into_iter().map(|pin| pin.url).collect();
        assert_eq!(urls, ["https://b.example/", "https://a.example/"]);
        assert!(pins.list(true).unwrap().is_empty());
    }
}

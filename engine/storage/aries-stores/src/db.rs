//! One SQLite file shared by every store, opened once.
//!
//! the reference engine keeps one `SQL::Database` and gives each store its own tables
//! (`HistoryStore`, `FaviconStore`, ...). Aries does the same: [`Db`] owns the
//! connection behind a lock and each store borrows it through an `Arc`.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::Connection;

/// Result type used by every store.
pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// The caller passed something the store refuses (an empty URL, a cycle).
    Invalid(&'static str),
    NotFound,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite(error) => write!(f, "database error: {error}"),
            StoreError::Io(error) => write!(f, "file error: {error}"),
            StoreError::Invalid(what) => write!(f, "invalid input: {what}"),
            StoreError::NotFound => f.write_str("not found"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        StoreError::Sqlite(error)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        StoreError::Io(error)
    }
}

/// Unix seconds now.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Schema version written to `PRAGMA user_version`. Add a step to
/// [`migrate`] and bump this when a table changes.
const SCHEMA_VERSION: i64 = 1;

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    /// Opens (creating if needed) the database file and brings it up to date.
    pub fn open(path: &Path) -> Result<Arc<Db>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Db::from_connection(Connection::open(path)?)
    }

    /// A throwaway database, for tests.
    pub fn open_in_memory() -> Result<Arc<Db>> {
        Db::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(conn: Connection) -> Result<Arc<Db>> {
        // WAL keeps readers (history page) from blocking the writer (a visit
        // being recorded); NORMAL sync is safe with WAL and much faster.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&conn)?;
        Ok(Arc::new(Db {
            conn: Mutex::new(conn),
        }))
    }

    /// Runs `f` with the connection locked.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let conn = self.conn.lock();
        Ok(f(&conn)?)
    }

    /// Like [`Db::with`] for closures that already return this crate's `Result`.
    pub(crate) fn with_result<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock();
        f(&conn)
    }

    /// Like [`Db::transaction`] for closures that return this crate's `Result`.
    pub(crate) fn transaction_result<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// Runs `f` inside one transaction; it commits when `f` returns `Ok`.
    pub(crate) fn transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 1 {
        conn.execute_batch(SCHEMA_V1)?;
    }
    if version < SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    Ok(())
}

const SCHEMA_V1: &str = "
BEGIN;
-- History: one row per address, one row per visit (like Chromium and Firefox).
CREATE TABLE history_urls (
    id INTEGER PRIMARY KEY,
    url TEXT NOT NULL UNIQUE,
    -- url without scheme and leading www., lower case: what typing matches.
    norm TEXT NOT NULL,
    host TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    visit_count INTEGER NOT NULL DEFAULT 0,
    typed_count INTEGER NOT NULL DEFAULT 0,
    last_visit INTEGER NOT NULL DEFAULT 0,
    frecency INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX history_urls_last ON history_urls (last_visit DESC);
CREATE INDEX history_urls_frecency ON history_urls (frecency DESC);
CREATE INDEX history_urls_host ON history_urls (host);
CREATE TABLE history_visits (
    id INTEGER PRIMARY KEY,
    url_id INTEGER NOT NULL REFERENCES history_urls (id) ON DELETE CASCADE,
    visited_at INTEGER NOT NULL,
    transition INTEGER NOT NULL DEFAULT 0,
    from_visit INTEGER
);
CREATE INDEX history_visits_url ON history_visits (url_id, visited_at DESC);
CREATE INDEX history_visits_time ON history_visits (visited_at DESC);

-- What the person typed in the address bar and which suggestion they took.
CREATE TABLE omnibox_engagements (
    input TEXT NOT NULL,
    url TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 1,
    last_used INTEGER NOT NULL,
    PRIMARY KEY (input, url)
);

-- Bookmarks: a tree. Row 1 is the invisible root folder.
CREATE TABLE bookmarks (
    id INTEGER PRIMARY KEY,
    parent_id INTEGER REFERENCES bookmarks (id) ON DELETE CASCADE,
    is_folder INTEGER NOT NULL DEFAULT 0,
    title TEXT NOT NULL DEFAULT '',
    url TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    added_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX bookmarks_parent ON bookmarks (parent_id, position);
CREATE INDEX bookmarks_url ON bookmarks (url);
INSERT INTO bookmarks (id, parent_id, is_folder, title, position, added_at)
    VALUES (1, NULL, 1, '', 0, 0);

-- Site icons, keyed by origin (https://host[:port]).
CREATE TABLE favicons (
    origin TEXT PRIMARY KEY,
    mime TEXT NOT NULL,
    data BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE downloads (
    id INTEGER PRIMARY KEY,
    url TEXT NOT NULL,
    path TEXT NOT NULL DEFAULT '',
    file_name TEXT NOT NULL DEFAULT '',
    mime TEXT NOT NULL DEFAULT '',
    total_bytes INTEGER,
    received_bytes INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'in_progress',
    error TEXT,
    started_at INTEGER NOT NULL,
    ended_at INTEGER
);
CREATE INDEX downloads_started ON downloads (started_at DESC);

-- HTTP Strict Transport Security entries seen in responses.
CREATE TABLE hsts (
    host TEXT PRIMARY KEY,
    include_subdomains INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER NOT NULL
);

-- Saved sessions (tabs open at quit), newest id wins.
CREATE TABLE sessions (
    id INTEGER PRIMARY KEY,
    saved_at INTEGER NOT NULL
);
CREATE TABLE session_tabs (
    session_id INTEGER NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    window INTEGER NOT NULL DEFAULT 0,
    idx INTEGER NOT NULL,
    url TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    active INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (session_id, window, idx)
);

-- Pinned tabs and essentials (the row of kept sites at the top of the sidebar).
CREATE TABLE pinned_tabs (
    id INTEGER PRIMARY KEY,
    url TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    essential INTEGER NOT NULL DEFAULT 0,
    position INTEGER NOT NULL DEFAULT 0
);

-- Page embeddings for semantic page search.
CREATE TABLE page_vectors (
    url TEXT PRIMARY KEY,
    title TEXT NOT NULL DEFAULT '',
    snippet TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL,
    dim INTEGER NOT NULL,
    vector BLOB NOT NULL,
    indexed_at INTEGER NOT NULL
);
COMMIT;
";

//! Browser data stores for Aries: one SQLite file, one small typed API.
//!
//! Modeled on the reference engine's `LibWebView` stores (`HistoryStore`, `FaviconStore`,
//! `DownloadStore`, `HSTSStore`), extended with bookmarks in folders, omnibox
//! engagement, session restore, pinned tabs, top sites, importers for other
//! browsers and a semantic page index.
//!
//! # Opening
//!
//! ```ignore
//! let stores = aries_stores::Stores::open(&config_dir)?; // creates aries-stores.sqlite3
//! ```
//!
//! [`Stores`] is cheap to clone and `Send + Sync`; every store inside shares
//! one connection behind a lock, so any thread may call any method. Calls
//! block briefly on disk: do not call them from the paint thread in a loop.
//! Times are unix seconds (`i64`). Every method returns
//! [`Result<T, StoreError>`](db::StoreError).
//!
//! # The API other tasks use
//!
//! | Need | Call |
//! |---|---|
//! | Record a visit when a navigation commits (W11/host) | `stores.history.record_visit(url, title, Transition::Link, now(), None)` |
//! | Title arrives later | `stores.history.set_title(url, title)` |
//! | History page (W11) | `history.recent_visits(limit, before)`, `history.search(q, n, SearchOrder::Recent)`, `delete_url`, `delete_range`, `clear` |
//! | Omnibox suggestions (W13) | `history.autocomplete(typed, n)`, `history.search(q, n, SearchOrder::Frecency)`, `omnibox.suggestions(typed, n)` |
//! | Omnibox choice taken | `omnibox.record(typed, chosen_url, now())` |
//! | Start page tiles | `history.top_sites(n)` |
//! | Bookmarks (W11) | `bookmarks.add_link/add_folder/children/tree/move_to/rename/remove/search/is_bookmarked/find_by_url` (root folder is `bookmarks::ROOT_ID`) |
//! | Tab favicons | `favicons.get(origin)` / `favicons.put(origin, bytes)` |
//! | Downloads (W15) | `downloads.start/progress/set_state/list/remove/clear_finished`, `fail_interrupted()` at start-up |
//! | HSTS (net layer) | `hsts.note_header(host, value, now)` on HTTPS responses, `hsts.is_secure(host, now)` before a plain-HTTP request |
//! | Session restore (W13) | `sessions.save(&tabs)` on a timer and at quit, `sessions.latest()` at start |
//! | Pinned tabs and essentials | `pinned.add/list(essential)/reorder/remove` |
//! | Semantic page search (W17/AI) | `PageIndex::new(db, provider)` then `index_page`, `search`; the AI crate implements [`semantic::EmbeddingProvider`] |
//! | Import from other browsers | [`import`] (readers) and [`import::job::ImportManager`] (a progress-reporting job) |
//! | Passwords from other browsers, Chromium and Firefox (W12) | implement [`import::passwords::PasswordSink`]; Firefox decryption is in `import::firefox_nss` |
//! | Cookies into Aries' own profile | `import::job::Targets.cookie_profile`: an already-open `Arc<aries_browser_profile::BrowserProfile>`, never a path -- see `.agents/design/w10-storage.md` for why |
//! | Export | [`export::bookmarks_html`], [`export::history_csv`] |
//!
//! Start-up housekeeping, in this order: `downloads.fail_interrupted()`,
//! `hsts.purge_expired(now)`, `history.refresh_frecency()`.
//!
//! Private windows must not call any recording method (history, omnibox,
//! favicons for private browsing, session save).
//!
//! # Credit
//!
//! The importers are ported from the upstream UI's `import` (MPL-2.0). See
//! `THIRD_PARTY_NOTICES.md`.

#![forbid(unsafe_code)]

pub mod bookmarks;
pub mod db;
pub mod downloads;
pub mod export;
pub mod favicons;
pub mod history;
pub mod hsts;
pub mod import;
pub mod omnibox;
pub mod semantic;
pub mod sessions;

use std::path::Path;
use std::sync::Arc;

pub use bookmarks::{Bookmark, BookmarkNode, BookmarkStore, ROOT_ID};
pub use db::{Db, Result, StoreError, now};
pub use downloads::{DownloadRecord, DownloadState, DownloadStore};
pub use favicons::{Favicon, FaviconStore};
pub use history::{HistoryEntry, HistoryStore, SearchOrder, TopSite, Transition, VisitRow};
pub use hsts::HstsStore;
pub use omnibox::{Engagement, OmniboxStore};
pub use semantic::{EmbeddingProvider, PageHit, PageIndex};
pub use sessions::{PinnedStore, PinnedTab, SavedSession, SessionStore, SessionTab};

/// File name of the database inside the profile directory.
pub const DATABASE_FILE: &str = "aries-stores.sqlite3";

/// Every store, sharing one database.
#[derive(Clone)]
pub struct Stores {
    pub db: Arc<Db>,
    pub history: HistoryStore,
    pub omnibox: OmniboxStore,
    pub bookmarks: BookmarkStore,
    pub favicons: FaviconStore,
    pub downloads: DownloadStore,
    pub hsts: HstsStore,
    pub sessions: SessionStore,
    pub pinned: PinnedStore,
}

impl Stores {
    /// Opens `<dir>/aries-stores.sqlite3`, creating the directory and file.
    pub fn open(dir: &Path) -> Result<Stores> {
        Ok(Stores::from_db(Db::open(&dir.join(DATABASE_FILE))?))
    }

    /// A database that lives only in memory, for tests.
    pub fn open_in_memory() -> Result<Stores> {
        Ok(Stores::from_db(Db::open_in_memory()?))
    }

    fn from_db(db: Arc<Db>) -> Stores {
        Stores {
            history: HistoryStore::new(db.clone()),
            omnibox: OmniboxStore::new(db.clone()),
            bookmarks: BookmarkStore::new(db.clone()),
            favicons: FaviconStore::new(db.clone()),
            downloads: DownloadStore::new(db.clone()),
            hsts: HstsStore::new(db.clone()),
            sessions: SessionStore::new(db.clone()),
            pinned: PinnedStore::new(db.clone()),
            db,
        }
    }

    /// A semantic index over this database using `provider`.
    pub fn page_index(&self, provider: Arc<dyn EmbeddingProvider>) -> PageIndex {
        PageIndex::new(self.db.clone(), provider)
    }

    /// Forgets browsing data: history, omnibox choices, favicons, session
    /// and page vectors. Bookmarks, downloads, pinned tabs and HSTS stay.
    pub fn clear_browsing_data(&self) -> Result<()> {
        self.history.clear()?;
        self.omnibox.clear()?;
        self.favicons.clear()?;
        self.sessions.clear()?;
        self.db
            .with(|conn| conn.execute("DELETE FROM page_vectors", []).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopening_a_file_keeps_data_and_the_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        {
            let stores = Stores::open(dir.path()).unwrap();
            stores.bookmarks.add_link(ROOT_ID, "A", "https://a.example/").unwrap();
        }
        let stores = Stores::open(dir.path()).unwrap();
        assert_eq!(stores.bookmarks.link_count().unwrap(), 1);
    }

    #[test]
    fn clearing_browsing_data_keeps_bookmarks() {
        let stores = Stores::open_in_memory().unwrap();
        stores.bookmarks.add_link(ROOT_ID, "A", "https://a.example/").unwrap();
        stores
            .history
            .record_visit("https://a.example/", None, Transition::Link, now(), None)
            .unwrap();
        stores.clear_browsing_data().unwrap();
        assert_eq!(stores.history.count().unwrap(), 0);
        assert_eq!(stores.bookmarks.link_count().unwrap(), 1);
    }
}

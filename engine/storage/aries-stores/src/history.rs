//! Browsing history: addresses, visits, search and top sites by frecency.
//!
//! Shape follows the reference engine's `HistoryStore` (an entry per address with a visit
//! count and last-visit time, plus autocomplete) with Chromium's separate
//! visit rows so the history page can list every visit and a re-import can be
//! de-duplicated.

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::db::{Db, Result, StoreError, now};
use crate::import::ImportedVisit;

const MAX_URL_BYTES: usize = 8192;
const MAX_TITLE_CHARS: usize = 512;
/// Visits sampled when scoring an address (as Firefox does).
const FRECENCY_SAMPLE: i64 = 10;

/// How the person arrived at a page. Typed and bookmark visits count for more
/// in frecency; reloads and redirects count for nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transition {
    Link,
    Typed,
    Reload,
    Bookmark,
    Search,
    Redirect,
}

impl Transition {
    fn code(self) -> i64 {
        match self {
            Transition::Link => 0,
            Transition::Typed => 1,
            Transition::Reload => 2,
            Transition::Bookmark => 3,
            Transition::Search => 4,
            Transition::Redirect => 5,
        }
    }

    fn from_code(code: i64) -> Transition {
        match code {
            1 => Transition::Typed,
            2 => Transition::Reload,
            3 => Transition::Bookmark,
            4 => Transition::Search,
            5 => Transition::Redirect,
            _ => Transition::Link,
        }
    }

    fn bonus(self) -> i64 {
        match self {
            Transition::Link | Transition::Search => 100,
            Transition::Typed => 200,
            Transition::Bookmark => 140,
            Transition::Reload | Transition::Redirect => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    pub typed_count: i64,
    /// Unix seconds.
    pub last_visit: i64,
    pub frecency: i64,
}

/// One visit, joined with its address, for the history page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitRow {
    pub visit_id: i64,
    pub url: String,
    pub title: String,
    pub visited_at: i64,
    pub transition: Transition,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopSite {
    pub url: String,
    pub title: String,
    pub host: String,
    pub frecency: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchOrder {
    /// Newest visit first: the history page.
    Recent,
    /// Best frecency first: omnibox suggestions.
    Frecency,
}

#[derive(Clone)]
pub struct HistoryStore {
    db: Arc<Db>,
}

const ENTRY_COLUMNS: &str = "id, url, title, visit_count, typed_count, last_visit, frecency";

fn entry(row: &Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        url: row.get(1)?,
        title: row.get(2)?,
        visit_count: row.get(3)?,
        typed_count: row.get(4)?,
        last_visit: row.get(5)?,
        frecency: row.get(6)?,
    })
}

/// Only plain web pages are remembered: no `aries://`, `file:`, `data:` or
/// `about:` pages, and no addresses carrying a password.
pub fn is_recordable(url: &str) -> bool {
    if url.len() > MAX_URL_BYTES {
        return false;
    }
    match url::Url::parse(url) {
        Ok(parsed) => {
            matches!(parsed.scheme(), "http" | "https")
                && parsed.host_str().is_some()
                && parsed.password().is_none()
        }
        Err(_) => false,
    }
}

/// `(norm, host)` for an address: the form typing is matched against (no
/// scheme, no leading `www.`, lower case, bare `/` dropped) and its host.
pub fn normalize(url: &str) -> (String, String) {
    let Ok(parsed) = url::Url::parse(url) else {
        return (url.to_lowercase(), String::new());
    };
    let host = parsed
        .host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_lowercase();
    let mut norm = host.clone();
    if let Some(port) = parsed.port() {
        norm.push_str(&format!(":{port}"));
    }
    let path = parsed.path();
    if path != "/" || parsed.query().is_some() {
        norm.push_str(path);
    }
    if let Some(query) = parsed.query() {
        norm.push('?');
        norm.push_str(query);
    }
    (norm.to_lowercase(), host)
}

/// Normalises what a person typed so it can be matched against `norm`.
fn typed_prefix(input: &str) -> String {
    let lowered = input.trim().to_lowercase();
    let rest = lowered
        .strip_prefix("https://")
        .or_else(|| lowered.strip_prefix("http://"))
        .unwrap_or(&lowered);
    rest.trim_start_matches("www.").to_owned()
}

fn clip_title(title: &str) -> String {
    title.trim().chars().take(MAX_TITLE_CHARS).collect()
}

fn age_weight(age_seconds: i64) -> i64 {
    const DAY: i64 = 86_400;
    match age_seconds / DAY {
        i64::MIN..=4 => 100,
        5..=14 => 70,
        15..=31 => 50,
        32..=90 => 30,
        _ => 10,
    }
}

/// Rescoring of one address from its newest visits.
fn recompute(conn: &Connection, url_id: i64, at: i64) -> rusqlite::Result<()> {
    let count: i64 = conn.query_row(
        "SELECT visit_count FROM history_urls WHERE id = ?1",
        [url_id],
        |row| row.get(0),
    )?;
    let mut statement = conn.prepare_cached(
        "SELECT visited_at, transition FROM history_visits WHERE url_id = ?1
         ORDER BY visited_at DESC LIMIT ?2",
    )?;
    let sampled: Vec<(i64, i64)> = statement
        .query_map(params![url_id, FRECENCY_SAMPLE], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let points: i64 = sampled
        .iter()
        .map(|(visited, transition)| {
            Transition::from_code(*transition).bonus() * age_weight((at - visited).max(0)) / 100
        })
        .sum();
    let frecency = if sampled.is_empty() {
        0
    } else {
        (count as f64 * points as f64 / sampled.len() as f64).ceil() as i64
    };
    conn.execute(
        "UPDATE history_urls SET frecency = ?1 WHERE id = ?2",
        params![frecency, url_id],
    )?;
    Ok(())
}

/// Finds or creates the row for `url` and returns its id. Does not count a visit.
fn ensure_url(conn: &Connection, url: &str, title: &str) -> rusqlite::Result<i64> {
    if let Some(id) = conn
        .query_row("SELECT id FROM history_urls WHERE url = ?1", [url], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?
    {
        if !title.is_empty() {
            conn.execute(
                "UPDATE history_urls SET title = ?1 WHERE id = ?2",
                params![title, id],
            )?;
        }
        return Ok(id);
    }
    let (norm, host) = normalize(url);
    conn.execute(
        "INSERT INTO history_urls (url, norm, host, title) VALUES (?1, ?2, ?3, ?4)",
        params![url, norm, host, title],
    )?;
    Ok(conn.last_insert_rowid())
}

impl HistoryStore {
    pub fn new(db: Arc<Db>) -> HistoryStore {
        HistoryStore { db }
    }

    /// Records a visit and returns its id. Addresses that are not plain web
    /// pages (see [`is_recordable`]) are refused with `Invalid`.
    ///
    /// Call this when a navigation commits; call [`HistoryStore::set_title`]
    /// when the page title arrives. `from_visit` is the previous visit id for
    /// redirect chains.
    pub fn record_visit(
        &self,
        url: &str,
        title: Option<&str>,
        transition: Transition,
        at: i64,
        from_visit: Option<i64>,
    ) -> Result<i64> {
        if !is_recordable(url) {
            return Err(StoreError::Invalid("address is not a web page"));
        }
        let title = clip_title(title.unwrap_or(""));
        self.db.transaction(|tx| {
            let url_id = ensure_url(tx, url, &title)?;
            tx.execute(
                "INSERT INTO history_visits (url_id, visited_at, transition, from_visit)
                 VALUES (?1, ?2, ?3, ?4)",
                params![url_id, at, transition.code(), from_visit],
            )?;
            let visit_id = tx.last_insert_rowid();
            let typed = i64::from(transition == Transition::Typed);
            tx.execute(
                "UPDATE history_urls SET visit_count = visit_count + 1,
                    typed_count = typed_count + ?1, last_visit = max(last_visit, ?2)
                 WHERE id = ?3",
                params![typed, at, url_id],
            )?;
            recompute(tx, url_id, now())?;
            Ok(visit_id)
        })
    }

    /// Sets the title of an address already in history (no visit is added).
    pub fn set_title(&self, url: &str, title: &str) -> Result<()> {
        let title = clip_title(title);
        self.db.with(|conn| {
            conn.execute(
                "UPDATE history_urls SET title = ?1 WHERE url = ?2",
                params![title, url],
            )
            .map(|_| ())
        })
    }

    pub fn get(&self, url: &str) -> Result<Option<HistoryEntry>> {
        self.db.with(|conn| {
            conn.query_row(
                &format!("SELECT {ENTRY_COLUMNS} FROM history_urls WHERE url = ?1"),
                [url],
                entry,
            )
            .optional()
        })
    }

    pub fn count(&self) -> Result<i64> {
        self.db.with(|conn| {
            conn.query_row("SELECT count(*) FROM history_urls", [], |row| row.get(0))
        })
    }

    /// Addresses by newest visit; pass the last `last_visit` of the previous
    /// page as `before` to page.
    pub fn recent(&self, limit: usize, before: Option<i64>) -> Result<Vec<HistoryEntry>> {
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {ENTRY_COLUMNS} FROM history_urls WHERE last_visit < ?1
                 ORDER BY last_visit DESC LIMIT ?2"
            ))?;
            let rows = statement.query_map(params![before.unwrap_or(i64::MAX), limit as i64], entry)?;
            rows.collect()
        })
    }

    /// Every visit, newest first, optionally only those before `before`.
    pub fn recent_visits(&self, limit: usize, before: Option<i64>) -> Result<Vec<VisitRow>> {
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT v.id, u.url, u.title, v.visited_at, v.transition
                 FROM history_visits v JOIN history_urls u ON u.id = v.url_id
                 WHERE v.visited_at < ?1 ORDER BY v.visited_at DESC, v.id DESC LIMIT ?2",
            )?;
            let rows = statement.query_map(params![before.unwrap_or(i64::MAX), limit as i64], |row| {
                Ok(VisitRow {
                    visit_id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    visited_at: row.get(3)?,
                    transition: Transition::from_code(row.get(4)?),
                })
            })?;
            rows.collect()
        })
    }

    /// Words in `query` must all appear in the address or the title.
    pub fn search(&self, query: &str, limit: usize, order: SearchOrder) -> Result<Vec<HistoryEntry>> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .take(6)
            .map(str::to_lowercase)
            .collect();
        if tokens.is_empty() {
            return self.recent(limit, None);
        }
        let conditions = tokens
            .iter()
            .map(|_| "(instr(norm, ?) > 0 OR instr(lower(title), ?) > 0)")
            .collect::<Vec<_>>()
            .join(" AND ");
        let order_by = match order {
            SearchOrder::Recent => "last_visit DESC",
            SearchOrder::Frecency => "frecency DESC, last_visit DESC",
        };
        let sql = format!(
            "SELECT {ENTRY_COLUMNS} FROM history_urls WHERE {conditions} ORDER BY {order_by} LIMIT ?"
        );
        let mut values: Vec<Value> = Vec::new();
        for token in &tokens {
            values.push(Value::Text(token.clone()));
            values.push(Value::Text(token.clone()));
        }
        values.push(Value::Integer(limit as i64));
        self.db.with(|conn| {
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(params_from_iter(values), entry)?;
            rows.collect()
        })
    }

    /// Addresses that start with what was typed (scheme and `www.` ignored),
    /// best frecency first. This is the inline-completion source.
    pub fn autocomplete(&self, input: &str, limit: usize) -> Result<Vec<HistoryEntry>> {
        let prefix = typed_prefix(input);
        if prefix.is_empty() {
            return Ok(Vec::new());
        }
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {ENTRY_COLUMNS} FROM history_urls
                 WHERE instr(norm, ?1) = 1 OR instr(host, ?1) = 1
                 ORDER BY frecency DESC, last_visit DESC LIMIT ?2"
            ))?;
            let rows = statement.query_map(params![prefix, limit as i64], entry)?;
            rows.collect()
        })
    }

    /// Most visited sites for the start page, one per host.
    pub fn top_sites(&self, limit: usize) -> Result<Vec<TopSite>> {
        let candidates: Vec<TopSite> = self.db.with(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT url, title, host, frecency FROM history_urls
                 WHERE frecency > 0 AND host <> '' ORDER BY frecency DESC LIMIT ?1",
            )?;
            let rows = statement.query_map([(limit * 8 + 16) as i64], |row| {
                Ok(TopSite {
                    url: row.get(0)?,
                    title: row.get(1)?,
                    host: row.get(2)?,
                    frecency: row.get(3)?,
                })
            })?;
            rows.collect()
        })?;
        let mut seen = HashSet::new();
        Ok(candidates
            .into_iter()
            .filter(|site| seen.insert(site.host.clone()))
            .take(limit)
            .collect())
    }

    /// Scores age, so call once at start-up: a site last used three months
    /// ago should rank below one used yesterday even though nothing was
    /// recorded in between. Touches the 20 000 most recent addresses.
    pub fn refresh_frecency(&self) -> Result<()> {
        let at = now();
        self.db.transaction(|tx| {
            let ids: Vec<i64> = {
                let mut statement = tx.prepare(
                    "SELECT id FROM history_urls ORDER BY last_visit DESC LIMIT 20000",
                )?;
                statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            for id in ids {
                recompute(tx, id, at)?;
            }
            Ok(())
        })
    }

    /// Adds visits read from another browser. Visits already present (same
    /// address and time) are skipped, so importing twice adds nothing.
    /// Returns how many were added.
    pub fn import_visits(&self, visits: &[ImportedVisit]) -> Result<usize> {
        let at = now();
        self.db.transaction(|tx| {
            let mut touched = HashSet::new();
            let mut added = 0usize;
            for visit in visits {
                if !is_recordable(&visit.url) {
                    continue;
                }
                let url_id = ensure_url(tx, &visit.url, &clip_title(&visit.title))?;
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM history_visits WHERE url_id = ?1 AND visited_at = ?2)",
                    params![url_id, visit.visited_at],
                    |row| row.get(0),
                )?;
                if exists {
                    continue;
                }
                tx.execute(
                    "INSERT INTO history_visits (url_id, visited_at, transition) VALUES (?1, ?2, 0)",
                    params![url_id, visit.visited_at],
                )?;
                tx.execute(
                    "UPDATE history_urls SET visit_count = visit_count + 1,
                        last_visit = max(last_visit, ?1) WHERE id = ?2",
                    params![visit.visited_at, url_id],
                )?;
                touched.insert(url_id);
                added += 1;
            }
            for id in touched {
                recompute(tx, id, at)?;
            }
            Ok(added)
        })
    }

    /// Forgets an address and all its visits.
    pub fn delete_url(&self, url: &str) -> Result<()> {
        self.db.with(|conn| {
            conn.execute("DELETE FROM history_urls WHERE url = ?1", [url])
                .map(|_| ())
        })
    }

    /// Forgets visits in `[from, to]` (unix seconds); addresses left with no
    /// visit are removed and the rest are recounted.
    pub fn delete_range(&self, from: i64, to: i64) -> Result<()> {
        let at = now();
        self.db.transaction(|tx| {
            tx.execute(
                "DELETE FROM history_visits WHERE visited_at BETWEEN ?1 AND ?2",
                params![from, to],
            )?;
            tx.execute(
                "UPDATE history_urls SET
                   visit_count = (SELECT count(*) FROM history_visits WHERE url_id = history_urls.id),
                   last_visit = coalesce((SELECT max(visited_at) FROM history_visits
                                          WHERE url_id = history_urls.id), 0)",
                [],
            )?;
            tx.execute("DELETE FROM history_urls WHERE visit_count = 0", [])?;
            let ids: Vec<i64> = {
                let mut statement = tx.prepare("SELECT id FROM history_urls")?;
                statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            for id in ids {
                recompute(tx, id, at)?;
            }
            Ok(())
        })
    }

    pub fn clear(&self) -> Result<()> {
        self.db
            .with(|conn| conn.execute("DELETE FROM history_urls", []).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> HistoryStore {
        HistoryStore::new(Db::open_in_memory().unwrap())
    }

    #[test]
    fn visits_count_and_typed_visits_rank_higher() {
        let history = store();
        let at = now();
        history.record_visit("https://a.example/", Some("A"), Transition::Link, at, None).unwrap();
        history.record_visit("https://b.example/", Some("B"), Transition::Typed, at, None).unwrap();
        history.record_visit("https://b.example/", None, Transition::Typed, at + 1, None).unwrap();
        let b = history.get("https://b.example/").unwrap().unwrap();
        assert_eq!((b.visit_count, b.typed_count, b.title.as_str()), (2, 2, "B"));
        let top = history.top_sites(5).unwrap();
        assert_eq!(top[0].host, "b.example");
        assert_eq!(top.len(), 2);
    }

    #[test]
    fn internal_and_credentialed_addresses_are_not_recorded() {
        let history = store();
        for url in ["aries://settings/", "file:///etc/passwd", "https://u:p@x.example/", "about:blank"] {
            assert!(history.record_visit(url, None, Transition::Link, 1, None).is_err(), "{url}");
        }
        assert_eq!(history.count().unwrap(), 0);
    }

    #[test]
    fn autocomplete_ignores_scheme_and_www() {
        let history = store();
        history.record_visit("https://www.example.com/docs", Some("Docs"), Transition::Typed, now(), None).unwrap();
        assert_eq!(history.autocomplete("https://example.c", 5).unwrap().len(), 1);
        assert_eq!(history.autocomplete("www.example.com/do", 5).unwrap().len(), 1);
        assert!(history.autocomplete("other", 5).unwrap().is_empty());
    }

    #[test]
    fn search_needs_every_word() {
        let history = store();
        history.record_visit("https://rust-lang.org/", Some("Rust language"), Transition::Link, now(), None).unwrap();
        assert_eq!(history.search("rust lang", 5, SearchOrder::Recent).unwrap().len(), 1);
        assert!(history.search("rust python", 5, SearchOrder::Recent).unwrap().is_empty());
    }

    #[test]
    fn import_twice_adds_nothing_and_delete_range_recounts() {
        let history = store();
        let visits = vec![
            ImportedVisit { url: "https://x.example/".into(), title: "X".into(), visited_at: 100 },
            ImportedVisit { url: "https://x.example/".into(), title: "X".into(), visited_at: 200 },
        ];
        assert_eq!(history.import_visits(&visits).unwrap(), 2);
        assert_eq!(history.import_visits(&visits).unwrap(), 0);
        history.delete_range(0, 150).unwrap();
        let entry = history.get("https://x.example/").unwrap().unwrap();
        assert_eq!((entry.visit_count, entry.last_visit), (1, 200));
        history.delete_range(0, 1000).unwrap();
        assert_eq!(history.count().unwrap(), 0);
    }
}

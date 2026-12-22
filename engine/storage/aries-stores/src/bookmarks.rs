//! Bookmarks in folders.
//!
//! A tree in one table. Row [`ROOT_ID`] is an invisible root folder; the
//! bookmarks bar, "Other bookmarks" and imported collections are folders under
//! it. Deleting a folder deletes what is inside it.

use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::db::{Db, Result, StoreError, now};

pub const ROOT_ID: i64 = 1;
const MAX_DEPTH: usize = 48;
const MAX_TITLE_CHARS: usize = 512;
const MAX_URL_BYTES: usize = 8192;

/// A bookmark as another browser kept it (also the shape of an import).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportNode {
    Folder { title: String, children: Vec<ImportNode> },
    Link { title: String, url: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub is_folder: bool,
    pub title: String,
    /// `None` for folders.
    pub url: Option<String>,
    pub position: i64,
    pub added_at: i64,
}

/// A folder with everything below it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkNode {
    #[serde(flatten)]
    pub bookmark: Bookmark,
    pub children: Vec<BookmarkNode>,
}

const COLUMNS: &str = "id, parent_id, is_folder, title, url, position, added_at";

fn bookmark(row: &Row<'_>) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark {
        id: row.get(0)?,
        parent_id: row.get(1)?,
        is_folder: row.get::<_, i64>(2)? != 0,
        title: row.get(3)?,
        url: row.get(4)?,
        position: row.get(5)?,
        added_at: row.get(6)?,
    })
}

fn clip(title: &str) -> String {
    title.trim().chars().take(MAX_TITLE_CHARS).collect()
}

fn is_folder(conn: &Connection, id: i64) -> rusqlite::Result<Option<bool>> {
    conn.query_row("SELECT is_folder FROM bookmarks WHERE id = ?1", [id], |row| {
        Ok(row.get::<_, i64>(0)? != 0)
    })
    .optional()
}

fn next_position(conn: &Connection, parent: i64) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT coalesce(max(position) + 1, 0) FROM bookmarks WHERE parent_id = ?1",
        [parent],
        |row| row.get(0),
    )
}

fn insert(
    conn: &Connection,
    parent: i64,
    folder: bool,
    title: &str,
    url: Option<&str>,
    at: i64,
) -> Result<i64> {
    match is_folder(conn, parent)? {
        Some(true) => {}
        Some(false) => return Err(StoreError::Invalid("parent is a bookmark, not a folder")),
        None => return Err(StoreError::NotFound),
    }
    let position = next_position(conn, parent)?;
    conn.execute(
        "INSERT INTO bookmarks (parent_id, is_folder, title, url, position, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![parent, folder, clip(title), url, position, at],
    )?;
    Ok(conn.last_insert_rowid())
}

fn insert_nodes(conn: &Connection, parent: i64, nodes: &[ImportNode], at: i64, depth: usize) -> Result<usize> {
    if depth > MAX_DEPTH {
        return Ok(0);
    }
    let mut links = 0;
    for node in nodes {
        match node {
            ImportNode::Link { title, url } => {
                if url.len() > MAX_URL_BYTES {
                    continue;
                }
                // Skip a link already in this folder, so importing twice is harmless.
                let duplicate: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bookmarks WHERE parent_id = ?1 AND url = ?2)",
                    params![parent, url],
                    |row| row.get(0),
                )?;
                if !duplicate {
                    insert(conn, parent, false, title, Some(url), at)?;
                    links += 1;
                }
            }
            ImportNode::Folder { title, children } => {
                let existing: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM bookmarks WHERE parent_id = ?1 AND is_folder = 1 AND title = ?2",
                        params![parent, clip(title)],
                        |row| row.get(0),
                    )
                    .optional()?;
                let folder = match existing {
                    Some(id) => id,
                    None => insert(conn, parent, true, title, None, at)?,
                };
                links += insert_nodes(conn, folder, children, at, depth + 1)?;
            }
        }
    }
    Ok(links)
}

#[derive(Clone)]
pub struct BookmarkStore {
    db: Arc<Db>,
}

impl BookmarkStore {
    pub fn new(db: Arc<Db>) -> BookmarkStore {
        BookmarkStore { db }
    }

    /// Adds a bookmark at the end of `parent`. Returns its id.
    pub fn add_link(&self, parent: i64, title: &str, url: &str) -> Result<i64> {
        if url.is_empty() || url.len() > MAX_URL_BYTES {
            return Err(StoreError::Invalid("bookmark address is empty or too long"));
        }
        self.db.with_result(|conn| insert(conn, parent, false, title, Some(url), now()))
    }

    pub fn add_folder(&self, parent: i64, title: &str) -> Result<i64> {
        self.db.with_result(|conn| insert(conn, parent, true, title, None, now()))
    }

    pub fn get(&self, id: i64) -> Result<Option<Bookmark>> {
        self.db.with(|conn| {
            conn.query_row(
                &format!("SELECT {COLUMNS} FROM bookmarks WHERE id = ?1"),
                [id],
                bookmark,
            )
            .optional()
        })
    }

    /// Direct children of a folder, in order.
    pub fn children(&self, parent: i64) -> Result<Vec<Bookmark>> {
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM bookmarks WHERE parent_id = ?1 ORDER BY position, id"
            ))?;
            let rows = statement.query_map([parent], bookmark)?;
            rows.collect()
        })
    }

    /// A folder and everything below it, down to 48 levels.
    pub fn tree(&self, root: i64) -> Result<Vec<BookmarkNode>> {
        fn build(store: &BookmarkStore, parent: i64, depth: usize) -> Result<Vec<BookmarkNode>> {
            if depth > MAX_DEPTH {
                return Ok(Vec::new());
            }
            store
                .children(parent)?
                .into_iter()
                .map(|bookmark| {
                    let children = if bookmark.is_folder {
                        build(store, bookmark.id, depth + 1)?
                    } else {
                        Vec::new()
                    };
                    Ok::<_, StoreError>(BookmarkNode { bookmark, children })
                })
                .collect()
        }
        build(self, root, 0)
    }

    /// Every bookmark for this address, in any folder.
    pub fn find_by_url(&self, url: &str) -> Result<Vec<Bookmark>> {
        self.db.with(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM bookmarks WHERE url = ?1 ORDER BY id"
            ))?;
            let rows = statement.query_map([url], bookmark)?;
            rows.collect()
        })
    }

    pub fn is_bookmarked(&self, url: &str) -> Result<bool> {
        self.db.with(|conn| {
            conn.query_row("SELECT EXISTS(SELECT 1 FROM bookmarks WHERE url = ?1)", [url], |row| row.get(0))
        })
    }

    /// Bookmarks whose title or address contains every word of `query`.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Bookmark>> {
        let tokens: Vec<String> = query.split_whitespace().take(6).map(str::to_lowercase).collect();
        let conditions = if tokens.is_empty() {
            "1".to_owned()
        } else {
            tokens
                .iter()
                .map(|_| "(instr(lower(title), ?) > 0 OR instr(lower(url), ?) > 0)")
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        let sql = format!(
            "SELECT {COLUMNS} FROM bookmarks WHERE is_folder = 0 AND {conditions} ORDER BY added_at DESC LIMIT ?"
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        for token in &tokens {
            values.push(token.clone().into());
            values.push(token.clone().into());
        }
        values.push((limit as i64).into());
        self.db.with(|conn| {
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(values), bookmark)?;
            rows.collect()
        })
    }

    pub fn rename(&self, id: i64, title: &str) -> Result<()> {
        if id == ROOT_ID {
            return Err(StoreError::Invalid("the root folder cannot be renamed"));
        }
        self.changed(self.db.with(|conn| {
            conn.execute("UPDATE bookmarks SET title = ?1 WHERE id = ?2", params![clip(title), id])
        })?)
    }

    pub fn set_url(&self, id: i64, url: &str) -> Result<()> {
        if url.is_empty() || url.len() > MAX_URL_BYTES {
            return Err(StoreError::Invalid("bookmark address is empty or too long"));
        }
        self.changed(self.db.with(|conn| {
            conn.execute(
                "UPDATE bookmarks SET url = ?1 WHERE id = ?2 AND is_folder = 0",
                params![url, id],
            )
        })?)
    }

    fn changed(&self, rows: usize) -> Result<()> {
        if rows == 0 { Err(StoreError::NotFound) } else { Ok(()) }
    }

    /// Moves a bookmark or folder into `new_parent` at `index` (clamped).
    /// Refuses to move a folder into itself or its own descendants.
    pub fn move_to(&self, id: i64, new_parent: i64, index: usize) -> Result<()> {
        if id == ROOT_ID {
            return Err(StoreError::Invalid("the root folder cannot be moved"));
        }
        self.db.transaction_result(|tx| {
            if is_folder(tx, id)?.is_none() {
                return Err(StoreError::NotFound);
            }
            if is_folder(tx, new_parent)? != Some(true) {
                return Err(StoreError::Invalid("destination is not a folder"));
            }
            // Walk up from the destination: meeting `id` means a cycle.
            let mut cursor = Some(new_parent);
            let mut steps = 0;
            while let Some(current) = cursor {
                if current == id || steps > 10_000 {
                    return Err(StoreError::Invalid("cannot move a folder into itself"));
                }
                cursor = tx
                    .query_row("SELECT parent_id FROM bookmarks WHERE id = ?1", [current], |row| {
                        row.get::<_, Option<i64>>(0)
                    })
                    .optional()?
                    .flatten();
                steps += 1;
            }
            tx.execute("UPDATE bookmarks SET parent_id = ?1 WHERE id = ?2", params![new_parent, id])?;
            let mut order: Vec<i64> = {
                let mut statement = tx.prepare(
                    "SELECT id FROM bookmarks WHERE parent_id = ?1 AND id <> ?2 ORDER BY position, id",
                )?;
                statement
                    .query_map(params![new_parent, id], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            order.insert(index.min(order.len()), id);
            for (position, child) in order.into_iter().enumerate() {
                tx.execute(
                    "UPDATE bookmarks SET position = ?1 WHERE id = ?2",
                    params![position as i64, child],
                )?;
            }
            Ok(())
        })
    }

    /// Deletes a bookmark, or a folder and everything in it.
    pub fn remove(&self, id: i64) -> Result<()> {
        if id == ROOT_ID {
            return Err(StoreError::Invalid("the root folder cannot be removed"));
        }
        self.changed(self.db.with(|conn| conn.execute("DELETE FROM bookmarks WHERE id = ?1", [id]))?)
    }

    /// Adds bookmarks read from another browser as a new folder named
    /// `folder_title` under the root. Returns the number of links added;
    /// importing the same tree again adds none.
    pub fn import_nodes(&self, folder_title: &str, nodes: &[ImportNode]) -> Result<usize> {
        let at = now();
        self.db.transaction_result(|tx| {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM bookmarks WHERE parent_id = ?1 AND is_folder = 1 AND title = ?2",
                    params![ROOT_ID, clip(folder_title)],
                    |row| row.get(0),
                )
                .optional()?;
            let folder = match existing {
                Some(id) => id,
                None => insert(tx, ROOT_ID, true, folder_title, None, at)?,
            };
            insert_nodes(tx, folder, nodes, at, 0)
        })
    }

    pub fn link_count(&self) -> Result<i64> {
        self.db.with(|conn| {
            conn.query_row("SELECT count(*) FROM bookmarks WHERE is_folder = 0", [], |row| row.get(0))
        })
    }

    /// Bookmarks in the Netscape HTML format every browser can import.
    pub fn export_html(&self) -> Result<String> {
        fn write(out: &mut String, nodes: &[BookmarkNode], depth: usize) {
            let pad = "    ".repeat(depth);
            for node in nodes {
                let title = escape(&node.bookmark.title);
                if node.bookmark.is_folder {
                    out.push_str(&format!(
                        "{pad}<DT><H3 ADD_DATE=\"{}\">{title}</H3>\n{pad}<DL><p>\n",
                        node.bookmark.added_at
                    ));
                    write(out, &node.children, depth + 1);
                    out.push_str(&format!("{pad}</DL><p>\n"));
                } else if let Some(url) = &node.bookmark.url {
                    out.push_str(&format!(
                        "{pad}<DT><A HREF=\"{}\" ADD_DATE=\"{}\">{title}</A>\n",
                        escape(url),
                        node.bookmark.added_at
                    ));
                }
            }
        }
        let tree = self.tree(ROOT_ID)?;
        let mut out = String::from(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
        );
        write(&mut out, &tree, 1);
        out.push_str("</DL><p>\n");
        Ok(out)
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> BookmarkStore {
        BookmarkStore::new(Db::open_in_memory().unwrap())
    }

    #[test]
    fn folders_nest_move_and_cascade() {
        let bookmarks = store();
        let folder = bookmarks.add_folder(ROOT_ID, "News").unwrap();
        let a = bookmarks.add_link(folder, "A", "https://a.example/").unwrap();
        let b = bookmarks.add_link(folder, "B", "https://b.example/").unwrap();
        bookmarks.move_to(b, folder, 0).unwrap();
        let titles: Vec<_> = bookmarks.children(folder).unwrap().into_iter().map(|x| x.title).collect();
        assert_eq!(titles, ["B", "A"]);
        let inner = bookmarks.add_folder(folder, "Inner").unwrap();
        assert!(bookmarks.move_to(folder, inner, 0).is_err());
        assert!(bookmarks.add_link(a, "x", "https://x.example/").is_err());
        bookmarks.remove(folder).unwrap();
        assert_eq!(bookmarks.link_count().unwrap(), 0);
        assert!(bookmarks.remove(ROOT_ID).is_err());
    }

    #[test]
    fn import_is_idempotent_and_export_round_trips_titles() {
        let bookmarks = store();
        let nodes = vec![
            ImportNode::Folder {
                title: "Dev".into(),
                children: vec![ImportNode::Link { title: "R&D".into(), url: "https://rust-lang.org/".into() }],
            },
            ImportNode::Link { title: "Top".into(), url: "https://top.example/".into() },
        ];
        assert_eq!(bookmarks.import_nodes("From Chrome", &nodes).unwrap(), 2);
        assert_eq!(bookmarks.import_nodes("From Chrome", &nodes).unwrap(), 0);
        assert!(bookmarks.is_bookmarked("https://top.example/").unwrap());
        let html = bookmarks.export_html().unwrap();
        assert!(html.contains("R&amp;D") && html.contains("From Chrome"));
        assert_eq!(bookmarks.search("rust", 5).unwrap().len(), 1);
    }
}

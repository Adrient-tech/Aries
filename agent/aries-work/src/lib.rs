// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Data layer behind the upstream UI Notes, Tasks, Time and Work pages.
//!
//! Ported in shape and rules from the upstream UI (MPL-2.0): `store`
//! (resources, task lists, task queries, media), `core` (time
//! tracking, resource commands), `notes` and `ipc` (the JSON
//! each page expects). Everything here works on `serde_json::Value`s in the
//! pages' wire shapes, so `page_commands/work.rs` stays a thin router.
//!
//! Storage: one SQLite file `work.db` in the folder given to
//! [`WorkStore::open`] (tasks, task lists, objects, media rows, time tallies,
//! Work boards), media bytes under `media/` by SHA-256, and the Markdown notes
//! folder through `aries-ai-notes`.
//!
//! * [`resources`]: `resource_call` (tasks, lists, objects, media rows).
//! * [`notes`]: `note_call` on the Markdown folder.
//! * [`time`]: `time_call`, plus `record_*` for the browser to feed.
//! * [`board`]: the `work_call` board (environments, objectives, questions).
//! * [`media`]: file import into the media store.
//! * [`voice`]: dictation with a local whisper.cpp when one is installed.
//! * [`public_fetch`]: anonymous, bounded reads of public HTTPS pages.

pub mod board;
pub mod ids;
pub mod media;
pub mod notes;
pub mod public_fetch;
pub mod resources;
pub mod time;
pub mod voice;

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::Value;

/// A reply for the page plus the events it must be told about.
pub struct Outcome {
    pub value: Value,
    /// `(event name, payload)`; names carry the `aries:` prefix.
    pub events: Vec<(String, Value)>,
}

impl Outcome {
    pub fn plain(value: Value) -> Self {
        Self { value, events: Vec::new() }
    }
}

/// The work database and the folders beside it.
pub struct WorkStore {
    pub(crate) conn: Mutex<Connection>,
    root: PathBuf,
    /// The Markdown notes folder shared with the AI panel.
    pub(crate) notes: aries_ai_notes::NoteStore,
    /// Recent note `create` request ids and the note each made, so a replay
    /// after a lost reply returns the same note instead of a second one.
    pub(crate) note_requests: Mutex<std::collections::VecDeque<(String, String)>>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS user_resources(
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, revision INTEGER NOT NULL, title TEXT NOT NULL,
  pinned INTEGER NOT NULL, trashed INTEGER NOT NULL, created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL, body TEXT NOT NULL, search_text TEXT NOT NULL,
  completed INTEGER, due_date TEXT, due_time TEXT, status TEXT, assignee TEXT, origin TEXT,
  context_url TEXT, context_title TEXT, sort_key TEXT, work TEXT,
  task_list TEXT, task_inbox INTEGER NOT NULL DEFAULT 0, task_priority TEXT NOT NULL DEFAULT 'none',
  task_steps INTEGER NOT NULL DEFAULT 0, task_steps_done INTEGER NOT NULL DEFAULT 0,
  task_completed_at TEXT, task_deadline TEXT, task_duration INTEGER);
CREATE INDEX IF NOT EXISTS resources_kind ON user_resources(kind, trashed);
CREATE TABLE IF NOT EXISTS user_resource_receipts(
  request_id TEXT PRIMARY KEY, digest TEXT NOT NULL, resource_id TEXT NOT NULL,
  revision INTEGER NOT NULL, retained INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS task_lists(
  id TEXT PRIMARY KEY, title TEXT NOT NULL, revision INTEGER NOT NULL, deleted INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS task_list_receipts(
  request_id TEXT PRIMARY KEY, digest TEXT NOT NULL, list_id TEXT NOT NULL, retained INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS time_hours(
  hour INTEGER NOT NULL, place TEXT NOT NULL, spent_ms INTEGER NOT NULL DEFAULT 0,
  opens INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(hour, place));
CREATE TABLE IF NOT EXISTS focus_sessions(
  id INTEGER PRIMARY KEY AUTOINCREMENT, day INTEGER NOT NULL, start_ms INTEGER NOT NULL,
  focused_ms INTEGER NOT NULL, completed INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS focus_day ON focus_sessions(day);
CREATE TABLE IF NOT EXISTS work_kv(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS work_environments(
  id TEXT PRIMARY KEY, space TEXT NOT NULL, revision INTEGER NOT NULL, touched_ms INTEGER NOT NULL,
  body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS work_objectives(
  id TEXT PRIMARY KEY, revision INTEGER NOT NULL, touched_ms INTEGER NOT NULL, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS work_receipts(
  command TEXT PRIMARY KEY, digest TEXT NOT NULL, work TEXT NOT NULL, revision INTEGER NOT NULL,
  deleted INTEGER NOT NULL);
";

impl WorkStore {
    /// Opens (creating) the store in `root`; notes live in `notes_dir`.
    pub fn open(root: &Path, notes_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(root).map_err(|e| format!("work store folder: {e}"))?;
        let conn = Connection::open(root.join("work.db")).map_err(|e| format!("work store: {e}"))?;
        Self::with_connection(conn, root.to_path_buf(), notes_dir)
    }

    /// An in-memory database, for tests.
    pub fn open_memory(root: &Path, notes_dir: &Path) -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::with_connection(conn, root.to_path_buf(), notes_dir)
    }

    fn with_connection(conn: Connection, root: PathBuf, notes_dir: &Path) -> Result<Self, String> {
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")
            .or_else(|_| conn.execute_batch("PRAGMA foreign_keys=ON;"))
            .map_err(|e| format!("work store setup: {e}"))?;
        conn.execute_batch(SCHEMA).map_err(|e| format!("work store schema: {e}"))?;
        Ok(Self {
            conn: Mutex::new(conn),
            root,
            notes: aries_ai_notes::NoteStore::new(notes_dir),
            note_requests: Mutex::new(std::collections::VecDeque::new()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Reads a string field.
pub(crate) fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A failure the pages name by a closed word (`"invalid"`, `"not_found"`).
pub(crate) fn error_kind(error: &str) -> Value {
    serde_json::json!({ "kind": "error", "error": error })
}

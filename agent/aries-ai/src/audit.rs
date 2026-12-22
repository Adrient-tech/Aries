// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Audit log: every tool call the agent makes (page actions, MCP tools,
//! notes) is appended to a JSON-lines file, so the person can see exactly
//! what was done, what was asked, and what was allowed or refused.

use std::io::Write;
use std::path::PathBuf;

use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::files::now_ms;

/// The log file is rotated (kept once as `.1`) past this size.
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Longest detail text kept per entry.
const MAX_DETAIL: usize = 400;

/// Append-only audit log.
pub struct AuditLog {
    path: PathBuf,
    write: Mutex<()>,
}

impl AuditLog {
    /// Log stored in `path` (created on first use).
    pub fn new(path: PathBuf) -> Self {
        Self { path, write: Mutex::new(()) }
    }

    /// Records one event. `kind` is `tool`, `approval` or `policy`; `outcome`
    /// is `ok`, `failed`, `allowed`, `denied` or `asked`. Never put secrets in `detail`.
    pub fn record(&self, kind: &str, tool: &str, detail: &str, outcome: &str) {
        let _guard = self.write.lock();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0) > MAX_BYTES {
            let _ = std::fs::rename(&self.path, self.path.with_extension("jsonl.1"));
        }
        let detail: String = detail.chars().take(MAX_DETAIL).collect();
        let line = json!({"at_ms": now_ms(), "kind": kind, "tool": tool, "detail": detail, "outcome": outcome});
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = writeln!(file, "{line}");
        }
    }

    /// The newest `limit` entries, newest first.
    pub fn recent(&self, limit: usize) -> Vec<Value> {
        let _guard = self.write.lock();
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        text.lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .take(limit)
            .collect()
    }

    /// Deletes the log.
    pub fn clear(&self) {
        let _guard = self.write.lock();
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("jsonl.1"));
    }
}

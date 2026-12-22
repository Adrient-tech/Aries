// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tool policy: per-tool Allow / Ask / Deny rules.
//!
//! A tool with no rule follows its default: tools that only read run, tools
//! that change a page, a file or a remote service ask first. A rule set here
//! (Settings > AI > Tools, or "Always allow" for one tool) wins over the
//! default. `Deny` is final; nothing overrides it, not even auto mode.

use std::collections::BTreeMap;
use std::path::PathBuf;

use parking_lot::RwLock;
use serde_json::{Value, json};

use crate::files::{read_json, write_json};

/// What to do with a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Run without asking.
    Allow,
    /// Ask the person first.
    Ask,
    /// Refuse.
    Deny,
}

impl Verdict {
    /// Word stored in the policy file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    /// Reads [`as_str`](Self::as_str) back.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// The rules, saved as JSON.
pub struct ToolPolicy {
    path: PathBuf,
    rules: RwLock<BTreeMap<String, Verdict>>,
}

impl ToolPolicy {
    /// Loads the rules from `path` (missing file means no rules).
    pub fn new(path: PathBuf) -> Self {
        let mut rules = BTreeMap::new();
        if let Some(Value::Object(map)) = read_json(&path).and_then(|v| v.get("rules").cloned()) {
            for (tool, word) in map {
                if let Some(verdict) = word.as_str().and_then(Verdict::parse) {
                    rules.insert(tool, verdict);
                }
            }
        }
        Self { path, rules: RwLock::new(rules) }
    }

    /// The verdict for `tool`; `mutating` picks the default when no rule exists.
    pub fn verdict(&self, tool: &str, mutating: bool) -> Verdict {
        if let Some(verdict) = self.rules.read().get(tool) {
            return *verdict;
        }
        if mutating { Verdict::Ask } else { Verdict::Allow }
    }

    /// Sets (or with `None` removes) the rule for a tool, and saves.
    pub fn set(&self, tool: &str, verdict: Option<Verdict>) {
        {
            let mut rules = self.rules.write();
            match verdict {
                Some(verdict) => {
                    rules.insert(tool.to_owned(), verdict);
                }
                None => {
                    rules.remove(tool);
                }
            }
        }
        self.save();
    }

    /// Every rule, by tool name.
    pub fn rules(&self) -> Vec<(String, Verdict)> {
        self.rules.read().iter().map(|(tool, verdict)| (tool.clone(), *verdict)).collect()
    }

    fn save(&self) {
        let map: serde_json::Map<String, Value> = self
            .rules
            .read()
            .iter()
            .map(|(tool, verdict)| (tool.clone(), json!(verdict.as_str())))
            .collect();
        let _ = write_json(&self.path, &json!({"rules": map}));
    }
}

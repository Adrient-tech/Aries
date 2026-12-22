// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The agent's own files: preferences (model choices, site access, MCP
//! server list), long-term memory, and skills.
//!
//! Role matches the upstream UI's Work settings (models, connections, skills,
//! memory). Everything is plain JSON or Markdown under one folder so the
//! person can read, back up or delete it.

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use crate::files::{now_ms, read_json, write_json};

/// Longest memory the agent or the person may store.
const MAX_MEMORY_CHARS: usize = 400;
/// Most memories kept.
const MAX_MEMORIES: usize = 500;
/// Largest SKILL.md.
const MAX_SKILL_BYTES: usize = 16 * 1024;
/// Most skills kept.
const MAX_SKILLS: usize = 64;

/// Why a memory was refused (the upstream UI's closed words).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryRefusal {
    /// Nothing to remember.
    Empty,
    /// Longer than 400 characters.
    TooLong,
    /// More than one line.
    Lines,
    /// Looks like a password, key or token.
    Secret,
}

impl MemoryRefusal {
    /// Word the Settings page expects.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::TooLong => "too_long",
            Self::Lines => "lines",
            Self::Secret => "secret",
        }
    }
}

/// Why a skill change was refused (the upstream UI's closed words).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillFault {
    /// The text has no `---` header.
    NoFrontmatter,
    /// The name is missing or not `a-z0-9-`.
    Name,
    /// The description is missing.
    Description,
    /// The role is not lead, page or light.
    Role,
    /// Larger than 16 KB.
    TooLarge,
    /// Empty text.
    Empty,
    /// No such skill.
    NotFound,
    /// Another skill has that name.
    Taken,
    /// Too many skills.
    Full,
}

impl SkillFault {
    /// Word the Settings page expects.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoFrontmatter => "no_frontmatter",
            Self::Name => "name",
            Self::Description => "description",
            Self::Role => "role",
            Self::TooLarge => "too_large",
            Self::Empty => "empty",
            Self::NotFound => "not_found",
            Self::Taken => "taken",
            Self::Full => "full",
        }
    }
}

/// One remembered fact.
#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    /// Unique id.
    pub id: String,
    /// The fact.
    pub text: String,
    /// preference, person, project or fact.
    pub kind: String,
    /// Creation time, ms since the epoch.
    pub created_ms: u64,
    /// Last time a chat used it.
    pub used_ms: Option<u64>,
    /// Where it came from: empty when the person wrote it.
    pub source: String,
}

/// A skill: a Markdown instruction file the agent reads when it is enabled.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// Folder name and `name:` header.
    pub name: String,
    /// One line, shown in Settings and to the model.
    pub description: String,
    /// lead, page or light, when the skill is for one role only.
    pub role: Option<String>,
    /// Tools the skill expects, as listed in its header.
    pub tools: Vec<String>,
    /// Instructions (the text after the header).
    pub body: String,
    /// Turned on.
    pub enabled: bool,
}

/// The agent's files.
pub struct Workspace {
    dir: PathBuf,
    prefs: Mutex<Map<String, Value>>,
    memories: Mutex<Vec<Memory>>,
}

fn looks_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if ["password", "passwd", "api key", "api_key", "secret", "bearer ", "private key"]
        .iter()
        .any(|word| lower.contains(word))
    {
        return true;
    }
    // A long run of letters and digits with no spaces is almost always a token.
    text.split_whitespace().any(|word| {
        word.len() >= 24 && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.=".contains(&b))
    }) || lower.contains("sk-")
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && !name.starts_with('-')
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Splits `---` header lines from the body: `(key, value)` pairs and the rest.
fn split_frontmatter(text: &str) -> Option<(Vec<(String, String)>, String)> {
    let rest = text.trim_start().strip_prefix("---")?;
    let (head, body) = rest.split_once("\n---")?;
    let pairs = head
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            Some((key.trim().to_ascii_lowercase(), value.trim().trim_matches('"').to_owned()))
        })
        .collect();
    let body = body.strip_prefix('\n').unwrap_or(body).trim().to_owned();
    Some((pairs, body))
}

impl Workspace {
    /// Opens (and creates on first write) the folder `dir`.
    pub fn new(dir: PathBuf) -> Self {
        let prefs = match read_json(&dir.join("work.json")) {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        let memories = read_json(&dir.join("memory.json"))
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|item| {
                Some(Memory {
                    id: item.get("id")?.as_str()?.to_owned(),
                    text: item.get("text")?.as_str()?.to_owned(),
                    kind: item.get("kind").and_then(Value::as_str).unwrap_or("fact").to_owned(),
                    created_ms: item.get("created_ms").and_then(Value::as_u64).unwrap_or(0),
                    used_ms: item.get("used_ms").and_then(Value::as_u64),
                    source: item.get("source").and_then(Value::as_str).unwrap_or("").to_owned(),
                })
            })
            .collect();
        Self { dir, prefs: Mutex::new(prefs), memories: Mutex::new(memories) }
    }

    /// The folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    // ------------------------------------------------------- preferences

    /// A stored preference, or `Null`.
    pub fn pref(&self, key: &str) -> Value {
        self.prefs.lock().get(key).cloned().unwrap_or(Value::Null)
    }

    /// Stores a preference (`Null` removes it) and saves.
    pub fn set_pref(&self, key: &str, value: Value) {
        {
            let mut prefs = self.prefs.lock();
            if value.is_null() {
                prefs.remove(key);
            } else {
                prefs.insert(key.to_owned(), value);
            }
        }
        let value = Value::Object(self.prefs.lock().clone());
        let _ = write_json(&self.dir.join("work.json"), &value);
    }

    // ------------------------------------------------------------ memory

    fn save_memories(&self) {
        let list: Vec<Value> = self
            .memories
            .lock()
            .iter()
            .map(|m| {
                json!({"id": m.id, "text": m.text, "kind": m.kind, "created_ms": m.created_ms,
                    "used_ms": m.used_ms, "source": m.source})
            })
            .collect();
        let _ = write_json(&self.dir.join("memory.json"), &Value::Array(list));
    }

    /// Checks a memory text; the cleaned text on success.
    pub fn check_memory(text: &str) -> Result<String, MemoryRefusal> {
        let text = text.trim();
        if text.is_empty() {
            return Err(MemoryRefusal::Empty);
        }
        if text.contains('\n') {
            return Err(MemoryRefusal::Lines);
        }
        if text.chars().count() > MAX_MEMORY_CHARS {
            return Err(MemoryRefusal::TooLong);
        }
        if looks_secret(text) {
            return Err(MemoryRefusal::Secret);
        }
        Ok(text.to_owned())
    }

    /// Memories, newest first, optionally filtered by words in `query`.
    pub fn memories(&self, query: Option<&str>) -> Vec<Memory> {
        let query = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
        let mut list: Vec<Memory> = self
            .memories
            .lock()
            .iter()
            .filter(|m| query.as_ref().is_none_or(|q| m.text.to_lowercase().contains(q.as_str())))
            .cloned()
            .collect();
        list.sort_by_key(|m| std::cmp::Reverse(m.created_ms));
        list
    }

    /// Adds a memory (from the person or from the agent's `remember` tool).
    pub fn add_memory(&self, text: &str, kind: &str, source: &str) -> Result<Memory, MemoryRefusal> {
        let text = Self::check_memory(text)?;
        let kind = if ["preference", "person", "project", "fact"].contains(&kind) { kind } else { "fact" };
        let memory = {
            let mut list = self.memories.lock();
            if list.len() >= MAX_MEMORIES {
                // Drop the oldest unused one to make room.
                if let Some(index) = list
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, m)| m.used_ms.unwrap_or(m.created_ms))
                    .map(|(i, _)| i)
                {
                    list.remove(index);
                }
            }
            let memory = Memory {
                id: format!("m{:x}{:03x}", now_ms(), list.len() % 4096),
                text,
                kind: kind.to_owned(),
                created_ms: now_ms(),
                used_ms: None,
                source: source.chars().take(120).collect(),
            };
            list.push(memory.clone());
            memory
        };
        self.save_memories();
        Ok(memory)
    }

    /// Replaces the text and kind of one memory.
    pub fn edit_memory(&self, id: &str, text: &str, kind: &str) -> Result<(), MemoryRefusal> {
        let text = Self::check_memory(text)?;
        {
            let mut list = self.memories.lock();
            if let Some(memory) = list.iter_mut().find(|m| m.id == id) {
                memory.text = text;
                if ["preference", "person", "project", "fact"].contains(&kind) {
                    memory.kind = kind.to_owned();
                }
            }
        }
        self.save_memories();
        Ok(())
    }

    /// Forgets one memory.
    pub fn forget_memory(&self, id: &str) {
        self.memories.lock().retain(|m| m.id != id);
        self.save_memories();
    }

    /// Forgets everything.
    pub fn forget_all_memories(&self) {
        self.memories.lock().clear();
        self.save_memories();
    }

    /// The memories to put in the system prompt (marks them as used).
    pub fn prompt_memories(&self, limit: usize) -> Vec<String> {
        let out: Vec<String> = {
            let mut list = self.memories.lock();
            list.sort_by_key(|m| std::cmp::Reverse(m.used_ms.unwrap_or(m.created_ms)));
            let now = now_ms();
            list.iter_mut()
                .take(limit)
                .map(|m| {
                    m.used_ms = Some(now);
                    m.text.clone()
                })
                .collect()
        };
        if !out.is_empty() {
            self.save_memories();
        }
        out
    }

    // ------------------------------------------------------------ skills

    fn skills_dir(&self) -> PathBuf {
        self.dir.join("skills")
    }

    fn disabled_skills(&self) -> Vec<String> {
        self.pref("disabled_skills")
            .as_array()
            .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    }

    /// Every skill, by name.
    pub fn skills(&self) -> Vec<Skill> {
        let disabled = self.disabled_skills();
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(self.skills_dir()) else {
            return out;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(text) = std::fs::read_to_string(entry.path().join("SKILL.md")) else { continue };
            if let Ok(mut skill) = Self::parse_skill(&text) {
                skill.enabled = !disabled.contains(&name);
                skill.name = name;
                out.push(skill);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// The SKILL.md text of one skill.
    pub fn skill_text(&self, name: &str) -> Result<String, SkillFault> {
        if !valid_skill_name(name) {
            return Err(SkillFault::Name);
        }
        std::fs::read_to_string(self.skills_dir().join(name).join("SKILL.md")).map_err(|_| SkillFault::NotFound)
    }

    fn parse_skill(text: &str) -> Result<Skill, SkillFault> {
        if text.trim().is_empty() {
            return Err(SkillFault::Empty);
        }
        if text.len() > MAX_SKILL_BYTES {
            return Err(SkillFault::TooLarge);
        }
        let (pairs, body) = split_frontmatter(text).ok_or(SkillFault::NoFrontmatter)?;
        let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let name = get("name").unwrap_or_default();
        if !valid_skill_name(&name) {
            return Err(SkillFault::Name);
        }
        let description = get("description").unwrap_or_default();
        if description.is_empty() {
            return Err(SkillFault::Description);
        }
        let role = get("role").filter(|r| !r.is_empty());
        if role.as_deref().is_some_and(|r| !["lead", "page", "light"].contains(&r)) {
            return Err(SkillFault::Role);
        }
        let tools = get("tools")
            .map(|t| t.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        Ok(Skill { name, description, role, tools, body, enabled: true })
    }

    /// Saves a skill from its SKILL.md text; `previous` is the name it had
    /// before a rename.
    pub fn save_skill(&self, previous: Option<&str>, text: &str) -> Result<(), SkillFault> {
        let skill = Self::parse_skill(text)?;
        let existing = self.skills();
        let renamed = previous.is_some_and(|p| p != skill.name);
        let creating = previous.is_none();
        if (renamed || creating) && existing.iter().any(|s| s.name == skill.name) {
            return Err(SkillFault::Taken);
        }
        if creating && existing.len() >= MAX_SKILLS {
            return Err(SkillFault::Full);
        }
        let folder = self.skills_dir().join(&skill.name);
        std::fs::create_dir_all(&folder).map_err(|_| SkillFault::Full)?;
        std::fs::write(folder.join("SKILL.md"), text).map_err(|_| SkillFault::Full)?;
        if let Some(old) = previous.filter(|p| *p != skill.name && valid_skill_name(p)) {
            let _ = std::fs::remove_dir_all(self.skills_dir().join(old));
        }
        Ok(())
    }

    /// Deletes a skill.
    pub fn delete_skill(&self, name: &str) -> Result<(), SkillFault> {
        if !valid_skill_name(name) {
            return Err(SkillFault::Name);
        }
        let folder = self.skills_dir().join(name);
        if !folder.join("SKILL.md").exists() {
            return Err(SkillFault::NotFound);
        }
        std::fs::remove_dir_all(folder).map_err(|_| SkillFault::NotFound)
    }

    /// Turns a skill on or off.
    pub fn set_skill_enabled(&self, name: &str, enabled: bool) -> Result<(), SkillFault> {
        if !self.skills().iter().any(|s| s.name == name) {
            return Err(SkillFault::NotFound);
        }
        let mut disabled = self.disabled_skills();
        disabled.retain(|n| n != name);
        if !enabled {
            disabled.push(name.to_owned());
        }
        self.set_pref("disabled_skills", json!(disabled));
        Ok(())
    }

    /// Text for the system prompt: enabled skills for `role`, bounded.
    pub fn prompt_skills(&self, role: &str) -> String {
        let mut out = String::new();
        for skill in self
            .skills()
            .into_iter()
            .filter(|s| s.enabled && s.role.as_deref().is_none_or(|r| r == role))
            .take(8)
        {
            out.push_str(&format!("\n### Skill: {} - {}\n", skill.name, skill.description));
            out.extend(skill.body.chars().take(3_000));
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_rules() {
        assert_eq!(Workspace::check_memory(""), Err(MemoryRefusal::Empty));
        assert_eq!(Workspace::check_memory("a\nb"), Err(MemoryRefusal::Lines));
        assert_eq!(Workspace::check_memory("my password is x"), Err(MemoryRefusal::Secret));
        assert!(Workspace::check_memory("Prefers aisle seats").is_ok());
    }

    #[test]
    fn skill_parse() {
        let text = "---\nname: tidy\ndescription: Keeps notes tidy\nrole: lead\n---\nDo it.";
        let skill = Workspace::parse_skill(text).unwrap();
        assert_eq!(skill.name, "tidy");
        assert_eq!(skill.body, "Do it.");
        assert!(matches!(Workspace::parse_skill("no header"), Err(SkillFault::NoFrontmatter)));
    }
}

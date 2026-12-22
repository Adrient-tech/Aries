//! Profile files of the MCP server: bearer token, policy, audit log, and
//! read-only access to bookmarks, history and downloads.

use std::io::Write;
use std::path::{Path, PathBuf};

use aries_stores::{SearchOrder, Stores};
use rand::Rng;
use serde_json::{Value, json};

/// The folder that holds the server's files:
/// `$ARIES_MCP_DIR`, else `<config dir>/aries`.
pub fn default_profile_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ARIES_MCP_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("aries");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(home).join(".config").join("aries");
    }
    if let Some(dir) = std::env::var_os("APPDATA").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("aries");
    }
    PathBuf::from(".aries")
}

/// File locations under a profile directory.
#[derive(Debug, Clone)]
pub struct McpPaths {
    /// The profile directory (holds the bookmark and history database).
    pub profile: PathBuf,
    /// `<profile>/mcp/token`
    pub token: PathBuf,
    /// `<profile>/mcp/policy.json`
    pub policy: PathBuf,
    /// `<profile>/mcp/audit.jsonl`
    pub audit: PathBuf,
}

impl McpPaths {
    pub fn new(profile: &Path) -> Self {
        let dir = profile.join("mcp");
        Self {
            profile: profile.to_path_buf(),
            token: dir.join("token"),
            policy: dir.join("policy.json"),
            audit: dir.join("audit.jsonl"),
        }
    }
}

/// 256 random bits as 64 hex digits.
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes[..]);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes the token file so only the owner can read it (mode 0600 in a
/// 0700 folder on Unix; on Windows the file keeps the profile folder's
/// per-user permissions).
pub fn write_token(path: &Path, token: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // An older file may have looser permissions.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")
}

/// Compares two secrets without stopping at the first difference.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Read-only view of the profile's bookmarks, history and downloads.
pub struct ProfileData {
    dir: PathBuf,
}

impl ProfileData {
    pub fn new(profile: &Path) -> Self {
        Self { dir: profile.to_path_buf() }
    }

    /// Opens the database only if it exists, so a search never creates files.
    fn stores(&self) -> Result<Stores, String> {
        if !self.dir.join(aries_stores::DATABASE_FILE).is_file() {
            return Err(format!(
                "no bookmark or history database in {} (start Aries once with this profile, or pass --profile-dir)",
                self.dir.display()
            ));
        }
        Stores::open(&self.dir).map_err(|e| e.to_string())
    }

    pub fn bookmarks_search(&self, query: &str, limit: usize) -> Result<Value, String> {
        let stores = self.stores()?;
        let found = stores.bookmarks.search(query, limit).map_err(|e| e.to_string())?;
        let rows: Vec<Value> = found
            .into_iter()
            .filter(|b| !b.is_folder)
            .map(|b| json!({"title": b.title, "url": b.url, "added_at": b.added_at}))
            .collect();
        Ok(json!({"bookmarks": rows}))
    }

    pub fn history_search(&self, query: &str, limit: usize) -> Result<Value, String> {
        let stores = self.stores()?;
        let found = if query.trim().is_empty() {
            stores.history.recent(limit, None)
        } else {
            stores.history.search(query, limit, SearchOrder::Recent)
        }
        .map_err(|e| e.to_string())?;
        let rows: Vec<Value> = found
            .into_iter()
            .map(|e| {
                json!({"title": e.title, "url": e.url, "visits": e.visit_count, "last_visit": e.last_visit})
            })
            .collect();
        Ok(json!({"history": rows}))
    }

    pub fn downloads_list(&self, limit: usize) -> Result<Value, String> {
        let stores = self.stores()?;
        let found = stores.downloads.list(limit).map_err(|e| e.to_string())?;
        let rows: Vec<Value> = found
            .into_iter()
            .map(|d| {
                json!({
                    "file_name": d.file_name, "url": d.url, "path": d.path, "mime": d.mime,
                    "state": format!("{:?}", d.state),
                    "received_bytes": d.received_bytes, "total_bytes": d.total_bytes,
                    "error": d.error, "started_at": d.started_at, "ended_at": d.ended_at,
                })
            })
            .collect();
        Ok(json!({"downloads": rows}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_64_hex_digits_and_differ() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn constant_time_compare_matches_normal_compare() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
    }

    #[test]
    fn paths_sit_under_the_mcp_folder() {
        let paths = McpPaths::new(Path::new("/p"));
        assert_eq!(paths.token, Path::new("/p/mcp/token"));
        assert_eq!(paths.audit, Path::new("/p/mcp/audit.jsonl"));
    }

    #[cfg(unix)]
    #[test]
    fn token_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("aries-mcp-token-{}", std::process::id()));
        let path = dir.join("mcp").join("token");
        write_token(&path, "secret").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn searching_without_a_database_explains_itself() {
        let data = ProfileData::new(Path::new("/definitely/not/here"));
        assert!(data.bookmarks_search("x", 5).unwrap_err().contains("no bookmark or history database"));
    }
}

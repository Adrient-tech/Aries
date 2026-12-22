//! Where the sync code is kept on this computer.
//!
//! First choice is the desktop keyring (Secret Service, through the
//! `secret-tool` program from libsecret). The code goes in on stdin, never on
//! the command line, so it does not show in the process list. Without a
//! keyring the code goes into a private file (mode 0600) in the sync folder;
//! [`Vault::kind`] says which one is in use so the UI can warn.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use zeroize::Zeroizing;

const ATTRS: [&str; 4] = ["application", "aries", "kind", "sync-code"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultKind {
    Keyring,
    File,
}

pub struct Vault {
    file: PathBuf,
}

impl Vault {
    pub fn new(dir: &Path) -> Self {
        Self { file: dir.join("sync-code.private") }
    }

    /// Stores the 24 words. Returns where they went.
    pub fn save(&self, words: &str) -> Result<VaultKind, String> {
        if keyring_store(words) {
            // Do not keep an older plain copy around.
            let _ = std::fs::remove_file(&self.file);
            return Ok(VaultKind::Keyring);
        }
        write_private(&self.file, words.as_bytes()).map_err(|e| format!("could not store the sync code: {e}"))?;
        Ok(VaultKind::File)
    }

    pub fn load(&self) -> Option<Zeroizing<String>> {
        if let Some(words) = keyring_lookup() {
            return Some(words);
        }
        std::fs::read_to_string(&self.file).ok().map(|s| Zeroizing::new(s.trim().to_owned())).filter(|s| !s.is_empty())
    }

    pub fn kind(&self) -> Option<VaultKind> {
        if keyring_lookup().is_some() {
            Some(VaultKind::Keyring)
        } else if self.file.exists() {
            Some(VaultKind::File)
        } else {
            None
        }
    }

    pub fn clear(&self) {
        let _ = Command::new("secret-tool")
            .arg("clear")
            .args(ATTRS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = std::fs::remove_file(&self.file);
    }
}

fn keyring_store(words: &str) -> bool {
    let Ok(mut child) = Command::new("secret-tool")
        .args(["store", "--label=Aries sync code"])
        .args(ATTRS)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(words.as_bytes()).is_err() {
            let _ = child.wait();
            return false;
        }
        // Dropping stdin closes it, which ends the secret.
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

fn keyring_lookup() -> Option<Zeroizing<String>> {
    let out = Command::new("secret-tool")
        .arg("lookup")
        .args(ATTRS)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = Zeroizing::new(String::from_utf8(out.stdout).ok()?);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| Zeroizing::new(trimmed.to_owned()))
}

/// Writes a file readable only by this user (created with mode 0600).
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

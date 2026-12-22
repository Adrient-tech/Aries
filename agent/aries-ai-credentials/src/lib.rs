// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! API key storage for the Aries AI panel.
//!
//! Design follows `credentials` (MPL-2.0, the upstream UI project): keys are
//! held in a zeroizing wrapper, never printed, and name-checked before they
//! reach the OS. the upstream UI only had Windows and macOS vaults, so Linux
//! backends are new here:
//!
//! * [`SecretToolStore`]: the desktop keyring through `secret-tool`
//!   (libsecret). The key is passed on stdin, never on the command line.
//! * [`FileSecretStore`]: one file per key, mode 0600 in a 0700 directory.
//!   This is only as safe as the user's account and disk; it is the
//!   fallback when no keyring tool exists.
//! * [`EnvSecretStore`]: read-only, `ARIES_AI_KEY_<NAME>` environment vars.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use zeroize::Zeroizing;

/// Longest key we accept (bytes).
pub const MAX_SECRET_BYTES: usize = 4096;

/// A secret string. Zeroed on drop; `Debug` prints nothing useful.
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Wraps a key after trimming whitespace and checking its size/shape.
    pub fn new(value: &str) -> Result<Self, CredentialError> {
        let trimmed = value.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_SECRET_BYTES
            || trimmed.chars().any(|c| c.is_control())
        {
            return Err(CredentialError::InvalidSecret);
        }
        Ok(Self(Zeroizing::new(trimmed.to_owned())))
    }

    /// The secret text. Only pass it to the network request that needs it.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Content-free failures (they never contain a key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// Key name is empty, too long or has characters outside `a-z0-9._-`.
    InvalidName,
    /// Key value is empty, too long or contains control characters.
    InvalidSecret,
    /// The backend is not available on this machine.
    Unavailable,
    /// The backend refused or failed the operation.
    Backend(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => f.write_str("invalid key name"),
            Self::InvalidSecret => f.write_str("invalid key value"),
            Self::Unavailable => f.write_str("key storage is not available"),
            Self::Backend(message) => write!(f, "key storage failed: {message}"),
        }
    }
}

impl std::error::Error for CredentialError {}

/// Checks a key name: 1..=64 chars of `a-z 0-9 . _ -`, not starting with `.`.
pub fn validate_name(name: &str) -> Result<(), CredentialError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
    if ok { Ok(()) } else { Err(CredentialError::InvalidName) }
}

/// Where API keys live.
pub trait SecretStore: Send + Sync {
    /// Returns the key, or `None` when none is saved.
    fn get(&self, name: &str) -> Result<Option<Secret>, CredentialError>;
    /// Saves or replaces a key.
    fn set(&self, name: &str, secret: &Secret) -> Result<(), CredentialError>;
    /// Removes a key; removing a missing key is not an error.
    fn delete(&self, name: &str) -> Result<(), CredentialError>;
}

/// Read-only store over environment variables `ARIES_AI_KEY_<NAME>`
/// (name upper-cased, `.` and `-` turned into `_`).
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvSecretStore;

impl EnvSecretStore {
    fn var_name(name: &str) -> String {
        let mut out = String::from("ARIES_AI_KEY_");
        for c in name.chars() {
            out.push(match c {
                '.' | '-' => '_',
                other => other.to_ascii_uppercase(),
            });
        }
        out
    }
}

impl SecretStore for EnvSecretStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, CredentialError> {
        validate_name(name)?;
        match std::env::var(Self::var_name(name)) {
            Ok(value) => Ok(Secret::new(&value).ok()),
            Err(_) => Ok(None),
        }
    }
    fn set(&self, _: &str, _: &Secret) -> Result<(), CredentialError> {
        Err(CredentialError::Unavailable)
    }
    fn delete(&self, _: &str) -> Result<(), CredentialError> {
        Err(CredentialError::Unavailable)
    }
}

/// One file per key, private to the user (0600 file, 0700 directory).
#[derive(Debug, Clone)]
pub struct FileSecretStore {
    dir: PathBuf,
}

impl FileSecretStore {
    /// Uses `dir`; it is created on first write.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, name: &str) -> Result<PathBuf, CredentialError> {
        validate_name(name)?;
        Ok(self.dir.join(format!("{name}.key")))
    }
}

fn io_err(error: std::io::Error) -> CredentialError {
    CredentialError::Backend(error.kind().to_string())
}

#[cfg(unix)]
fn private_dir(dir: &Path) -> Result<(), CredentialError> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(io_err)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io_err)
}

#[cfg(not(unix))]
fn private_dir(dir: &Path) -> Result<(), CredentialError> {
    fs::create_dir_all(dir).map_err(io_err)
}

fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

impl SecretStore for FileSecretStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, CredentialError> {
        let path = self.path(name)?;
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(Secret::new(&text)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_err(error)),
        }
    }

    fn set(&self, name: &str, secret: &Secret) -> Result<(), CredentialError> {
        let path = self.path(name)?;
        private_dir(&self.dir)?;
        // Write a private temp file, then rename: no half-written key and no
        // moment where the key is world-readable.
        let temp = self.dir.join(format!(".{name}.tmp"));
        let _ = fs::remove_file(&temp);
        let mut file = create_private_file(&temp).map_err(io_err)?;
        file.write_all(secret.expose().as_bytes()).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
        drop(file);
        fs::rename(&temp, &path).map_err(io_err)
    }

    fn delete(&self, name: &str) -> Result<(), CredentialError> {
        let path = self.path(name)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_err(error)),
        }
    }
}

/// Desktop keyring through the `secret-tool` program (libsecret).
#[derive(Debug, Clone, Default)]
pub struct SecretToolStore;

const SERVICE: &str = "aries-ai";

impl SecretToolStore {
    /// True when a `secret-tool` executable is on `PATH`.
    pub fn available() -> bool {
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| dir.join("secret-tool").is_file())
        })
    }
}

impl SecretStore for SecretToolStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, CredentialError> {
        validate_name(name)?;
        let output = Command::new("secret-tool")
            .args(["lookup", "service", SERVICE, "account", name])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| CredentialError::Unavailable)?;
        if !output.status.success() || output.stdout.is_empty() {
            // `secret-tool lookup` exits 1 with no output when nothing matches.
            return Ok(None);
        }
        let text = String::from_utf8(output.stdout)
            .map_err(|_| CredentialError::Backend("invalid stored value".into()))?;
        Ok(Secret::new(&text).ok())
    }

    fn set(&self, name: &str, secret: &Secret) -> Result<(), CredentialError> {
        validate_name(name)?;
        let label = format!("Aries AI key ({name})");
        let mut child = Command::new("secret-tool")
            .args(["store", "--label", &label, "service", SERVICE, "account", name])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| CredentialError::Unavailable)?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(secret.expose().as_bytes())
                .map_err(io_err)?;
        }
        let status = child.wait().map_err(io_err)?;
        if status.success() {
            Ok(())
        } else {
            Err(CredentialError::Backend("keyring refused the key".into()))
        }
    }

    fn delete(&self, name: &str) -> Result<(), CredentialError> {
        validate_name(name)?;
        // `clear` exits non-zero when nothing matched; that is fine.
        Command::new("secret-tool")
            .args(["clear", "service", SERVICE, "account", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| CredentialError::Unavailable)?;
        Ok(())
    }
}

/// Environment first (read-only), then the primary store.
pub struct LayeredStore {
    primary: Box<dyn SecretStore>,
}

impl LayeredStore {
    /// Wraps `primary`; reads also consult the environment.
    pub fn new(primary: Box<dyn SecretStore>) -> Self {
        Self { primary }
    }

    /// Keyring when `secret-tool` exists, otherwise a private file in `dir`.
    pub fn default_in(dir: impl Into<PathBuf>) -> Self {
        if SecretToolStore::available() {
            Self::new(Box::new(SecretToolStore))
        } else {
            Self::new(Box::new(FileSecretStore::new(dir)))
        }
    }
}

impl SecretStore for LayeredStore {
    fn get(&self, name: &str) -> Result<Option<Secret>, CredentialError> {
        if let Some(secret) = EnvSecretStore.get(name)? {
            return Ok(Some(secret));
        }
        self.primary.get(name)
    }
    fn set(&self, name: &str, secret: &Secret) -> Result<(), CredentialError> {
        self.primary.set(name, secret)
    }
    fn delete(&self, name: &str) -> Result<(), CredentialError> {
        self.primary.delete(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked() {
        assert!(validate_name("openai").is_ok());
        assert!(validate_name("../x").is_err());
        assert!(validate_name(".hidden").is_err());
        assert!(validate_name("").is_err());
    }

    #[test]
    fn secret_debug_is_redacted() {
        let secret = Secret::new("sk-test").unwrap();
        assert!(!format!("{secret:?}").contains("sk-test"));
    }

    #[test]
    fn file_store_round_trip() {
        let dir = std::env::temp_dir().join(format!("aries-ai-cred-{}", std::process::id()));
        let store = FileSecretStore::new(&dir);
        assert!(store.get("k").unwrap().is_none());
        store.set("k", &Secret::new("abc").unwrap()).unwrap();
        assert_eq!(store.get("k").unwrap().unwrap().expose(), "abc");
        store.delete("k").unwrap();
        assert!(store.get("k").unwrap().is_none());
        let _ = fs::remove_dir_all(dir);
    }
}

//! Where the vault key lives.
//!
//! The vault file is always encrypted. Its 32-byte key is kept in the desktop
//! keyring through `secret-tool` (libsecret), the same route
//! `agent/aries-ai-credentials` uses for API keys; the key goes over stdin,
//! never on a command line. Only when no keyring is usable, the key is kept
//! in a private file (mode 0600 in a 0700 folder) next to the vault. That
//! fallback is only as safe as the user's account, and `KeySource::File`
//! lets the UI say so.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use rand::RngCore;
use zeroize::Zeroizing;

use crate::PasswordError;

const SERVICE: &str = "aries-passwords";
const ACCOUNT: &str = "vault-key";
const KEY_FILE: &str = "vault.key";

/// Where the key was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// The desktop keyring.
    Keyring,
    /// A private file; used only when no keyring is available.
    File,
}

pub type VaultKey = Zeroizing<[u8; 32]>;

fn parse_key(text: &str) -> Option<VaultKey> {
    let bytes = hex::decode(text.trim()).ok()?;
    let array: [u8; 32] = bytes.try_into().ok()?;
    Some(Zeroizing::new(array))
}

fn keyring_get() -> Option<VaultKey> {
    let output = Command::new("secret-tool")
        .args(["lookup", "service", SERVICE, "account", ACCOUNT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let text = Zeroizing::new(String::from_utf8(output.stdout).ok()?);
    parse_key(&text)
}

fn keyring_set(key: &VaultKey) -> bool {
    let encoded = Zeroizing::new(hex::encode(key.as_slice()));
    let child = Command::new("secret-tool")
        .args([
            "store",
            "--label",
            "Aries password vault key",
            "service",
            SERVICE,
            "account",
            ACCOUNT,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(encoded.as_bytes()).is_err()
    {
        let _ = child.wait();
        return false;
    }
    child.wait().is_ok_and(|status| status.success())
}

fn file_get(dir: &Path) -> Option<VaultKey> {
    let text = Zeroizing::new(fs::read_to_string(dir.join(KEY_FILE)).ok()?);
    parse_key(&text)
}

#[cfg(unix)]
pub(crate) fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub(crate) fn private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
}

/// Creates `path` for writing, private to the user, failing if it exists.
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn file_set(dir: &Path, key: &VaultKey) -> Result<(), PasswordError> {
    private_dir(dir).map_err(PasswordError::io)?;
    let encoded = Zeroizing::new(hex::encode(key.as_slice()));
    let temp = dir.join(".vault.key.tmp");
    let _ = fs::remove_file(&temp);
    let mut file = create_private_file(&temp).map_err(PasswordError::io)?;
    file.write_all(encoded.as_bytes()).map_err(PasswordError::io)?;
    file.sync_all().map_err(PasswordError::io)?;
    drop(file);
    fs::rename(&temp, dir.join(KEY_FILE)).map_err(PasswordError::io)
}

/// Finds the vault key. When `create` is false a missing key is an error,
/// because inventing a new key for an existing vault would lose its data.
pub fn load_key(dir: &Path, create: bool) -> Result<(VaultKey, KeySource), PasswordError> {
    if let Some(key) = keyring_get() {
        return Ok((key, KeySource::Keyring));
    }
    if let Some(key) = file_get(dir) {
        return Ok((key, KeySource::File));
    }
    if !create {
        return Err(PasswordError::KeyMissing);
    }
    let mut key: VaultKey = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut *key);
    // Prefer the keyring; check it by reading back before trusting it.
    if keyring_set(&key) && keyring_get().is_some_and(|stored| stored.as_slice() == key.as_slice()) {
        return Ok((key, KeySource::Keyring));
    }
    file_set(dir, &key)?;
    Ok((key, KeySource::File))
}

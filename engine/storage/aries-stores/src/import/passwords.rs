//! Saved logins from Chromium-family browsers on Linux.
//!
//! Chromium encrypts each password with AES-128-CBC. The key comes from a
//! secret: `v10` values use the fixed password `peanuts`; `v11` values use a
//! random secret the browser stored in the desktop keyring (libsecret, under
//! "<Browser> Safe Storage"). We ask the keyring through the `secret-tool`
//! program when it is installed, and never write the key to disk.
//!
//! Not supported, and reported as such: Firefox-family logins (they need
//! Mozilla's NSS library and the master password), and keyrings that only
//! KWallet serves.
//!
//! Decrypted passwords go to the password manager through [`PasswordSink`]; this
//! crate never stores them.

use std::num::NonZeroU32;
use std::path::Path;
use std::process::Command;

use aries_crypto::{aes_128_cbc_pkcs7_decrypt, derive_pbkdf2_hmac_sha1};

use super::{Browser, ImportError, Locations, profile_dir, snapshot};

/// Microseconds between 1601-01-01 (Chromium's epoch) and 1970-01-01, in seconds.
const EPOCH_OFFSET_SECONDS: i64 = 11_644_473_600;
const MAX_LOGINS: usize = 20_000;

/// One saved login read from another browser.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportedPassword {
    /// The page the login was saved for.
    pub origin_url: String,
    /// Where the form posted, when the browser recorded it.
    pub action_url: Option<String>,
    pub username: String,
    pub password: String,
    /// `signon_realm`: scheme, host and port the login belongs to.
    pub realm: String,
    /// Unix seconds, 0 when unknown.
    pub created_at: i64,
}

// Keep passwords out of logs and panic messages.
impl std::fmt::Debug for ImportedPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportedPassword")
            .field("origin_url", &self.origin_url)
            .field("username", &self.username)
            .field("password", &"<hidden>")
            .finish()
    }
}

/// The password manager (W12) implements this to receive imported logins.
pub trait PasswordSink: Send + Sync {
    /// Stores the logins, skipping ones it already has. Returns how many it
    /// added.
    fn add_imported(&self, logins: Vec<ImportedPassword>) -> Result<usize, String>;
}

/// What a read produced.
#[derive(Debug, Default)]
pub struct PasswordRead {
    pub logins: Vec<ImportedPassword>,
    /// Entries that could not be decrypted (a `v11` value with no keyring
    /// secret, or a value from another scheme).
    pub undecryptable: usize,
}

fn derive_key(secret: &[u8]) -> [u8; 16] {
    let mut key = [0u8; 16];
    derive_pbkdf2_hmac_sha1(secret, b"saltysalt", NonZeroU32::new(1).expect("non-zero"), &mut key);
    key
}

/// The `application` attribute each browser stores its keyring secret under.
fn keyring_applications(browser: Browser) -> &'static [&'static str] {
    match browser {
        Browser::Chrome => &["chrome"],
        Browser::Chromium => &["chromium"],
        Browser::Brave => &["brave"],
        Browser::Edge => &["microsoft-edge", "edge"],
        Browser::Vivaldi => &["vivaldi"],
        Browser::Opera | Browser::OperaGx => &["opera"],
        _ => &[],
    }
}

/// Keys for one browser.
pub struct ChromiumKeys {
    /// Key for `v10` values (always available).
    pub v10: [u8; 16],
    /// Key for `v11` values, when the keyring gave the secret.
    pub v11: Option<[u8; 16]>,
}

impl ChromiumKeys {
    /// The key to hand to cookie import: the keyring's when we have it, else
    /// the fixed one.
    pub fn best(&self) -> [u8; 16] {
        self.v11.unwrap_or(self.v10)
    }
}

/// Looks up the browser's keyring secret with `secret-tool` (no shell, fixed
/// arguments). Returns the v10 key alone when the tool or the secret is missing.
pub fn chromium_keys(browser: Browser) -> ChromiumKeys {
    let v11 = keyring_applications(browser).iter().find_map(|application| {
        let output = Command::new("secret-tool")
            .args(["lookup", "application", application])
            .output()
            .ok()?;
        let secret = output.stdout;
        let secret = secret.strip_suffix(b"\n").unwrap_or(&secret);
        (output.status.success() && !secret.is_empty()).then(|| derive_key(secret))
    });
    ChromiumKeys {
        v10: derive_key(b"peanuts"),
        v11,
    }
}

fn decrypt(blob: &[u8], keys: &ChromiumKeys) -> Option<String> {
    let (key, payload) = if let Some(rest) = blob.strip_prefix(b"v10") {
        (keys.v10, rest)
    } else if let Some(rest) = blob.strip_prefix(b"v11") {
        (keys.v11?, rest)
    } else {
        return None;
    };
    let plain = aes_128_cbc_pkcs7_decrypt(&key, &[b' '; 16], payload).ok()?;
    String::from_utf8(plain).ok()
}

/// Reads and decrypts the logins of one profile, Chromium-family or
/// Firefox-family (`key4.db` + `logins.json`; see [`super::firefox_nss`]).
/// A Firefox-family profile locked by a primary (master) password is
/// reported as [`ImportError::Permission`]: there is no prompt here.
pub fn read(
    locations: &Locations,
    browser: Browser,
    profile: &str,
) -> Result<PasswordRead, ImportError> {
    let dir = profile_dir(locations, browser, profile)?;
    if browser.is_firefox_family() {
        super::firefox_nss::read(&dir)
    } else {
        read_dir(&dir, &chromium_keys(browser))
    }
}

fn read_dir(dir: &Path, keys: &ChromiumKeys) -> Result<PasswordRead, ImportError> {
    let snapshot = snapshot::open(&dir.join("Login Data"))?;
    let mut statement = snapshot.conn.prepare(
        "SELECT origin_url, action_url, username_value, password_value, signon_realm, date_created
         FROM logins WHERE blacklisted_by_user = 0 LIMIT ?1",
    )?;
    let rows = statement.query_map([MAX_LOGINS as i64], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Vec<u8>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;
    let mut read = PasswordRead::default();
    for row in rows {
        let (origin_url, action_url, username, blob, realm, created) = row?;
        if blob.is_empty() {
            continue;
        }
        match decrypt(&blob, keys) {
            Some(password) => read.logins.push(ImportedPassword {
                origin_url,
                action_url: (!action_url.is_empty()).then_some(action_url),
                username,
                password,
                realm,
                created_at: if created > 0 { created / 1_000_000 - EPOCH_OFFSET_SECONDS } else { 0 },
            }),
            None => read.undecryptable += 1,
        }
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_prefix_and_missing_v11_key_are_undecryptable() {
        let keys = ChromiumKeys { v10: derive_key(b"peanuts"), v11: None };
        assert_eq!(decrypt(b"v11abcdefghijklmnop", &keys), None);
        assert_eq!(decrypt(b"plain", &keys), None);
        assert_eq!(decrypt(b"v10short", &keys), None);
    }

    #[test]
    fn debug_never_shows_the_password() {
        let login = ImportedPassword {
            origin_url: "https://a.example/".into(),
            action_url: None,
            username: "me".into(),
            password: "hunter2".into(),
            realm: "https://a.example/".into(),
            created_at: 0,
        };
        assert!(!format!("{login:?}").contains("hunter2"));
    }
}

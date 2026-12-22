//! Receives logins imported from other browsers (`aries-stores` reads and
//! decrypts them, then hands them to a `PasswordSink`). Built with the
//! `import` feature.

use aries_stores::import::passwords::{ImportedPassword, PasswordSink};

use crate::PasswordStore;

/// A sink that adds imported logins to the vault. Logins already saved with
/// the same site, username and password are skipped.
pub struct VaultSink(pub &'static PasswordStore);

impl PasswordSink for VaultSink {
    fn add_imported(&self, logins: Vec<ImportedPassword>) -> Result<usize, String> {
        let rows: Vec<(String, String, String)> = logins
            .into_iter()
            .map(|login| {
                let url = if login.origin_url.is_empty() { login.realm } else { login.origin_url };
                (url, login.username, login.password)
            })
            .collect();
        self.0.import_logins(&rows).map_err(|error| error.to_string())
    }
}

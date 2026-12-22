//! Encrypted vault for Aries: site logins, passkeys, addresses and payment
//! cards, plus the password generator and the breach check.
//!
//! * `keyring`: the vault key (desktop keyring, private file as fallback).
//! * `vault`: the encrypted file format.
//! * `store`: the `PasswordStore` everything else talks to.
//! * `passkey`: Aries' own WebAuthn authenticator.
//! * `security_key`: USB security keys (feature `usb-keys`).
//! * `breach`: Have I Been Pwned k-anonymity range check.
//! * `sync` (feature `sync`): the vault as `aries-sync` sources.
//! * `import` (feature `import`): sink for logins imported by `aries-stores`.

use std::fmt;

pub mod breach;
mod csv;
pub mod generator;
#[cfg(feature = "import")]
pub mod import;
pub mod keyring;
pub mod origin;
pub mod passkey;
pub mod records;
pub mod security_key;
pub mod store;
#[cfg(feature = "sync")]
pub mod sync;
pub mod vault;

pub use keyring::KeySource;
pub use records::{
    Address, AutofillSettings, Card, CardSummary, Login, LoginSummary, Passkey, PasskeySummary,
    SyncRecord,
};
pub use store::{PasswordStore, SaveOutcome};

/// Failures. Messages never contain secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswordError {
    Io(String),
    /// Wrong key or damaged ciphertext.
    Crypto,
    /// The vault exists but its key is gone from the keyring and key file.
    KeyMissing,
    /// The vault file or a record is not in the expected shape.
    Corrupt,
    NotFound,
    Invalid(String),
    Network(String),
    /// A feature this build or machine does not have (for example USB keys).
    Unavailable(String),
}

impl PasswordError {
    pub(crate) fn io(error: std::io::Error) -> Self {
        Self::Io(error.kind().to_string())
    }
}

impl fmt::Display for PasswordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "storage error: {kind}"),
            Self::Crypto => f.write_str("the password vault could not be decrypted"),
            Self::KeyMissing => f.write_str("the password vault key is missing"),
            Self::Corrupt => f.write_str("the password vault is damaged"),
            Self::NotFound => f.write_str("not found"),
            Self::Invalid(message) => f.write_str(message),
            Self::Network(message) => write!(f, "network error: {message}"),
            Self::Unavailable(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for PasswordError {}

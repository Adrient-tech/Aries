//! Aries Sync: end-to-end encrypted sync between Aries browsers.
//!
//! - A chain is created from a [`SyncCode`] (24 words, or a QR code that
//!   expires after 10 minutes). Any device with the code can join.
//! - [`ChainKeys`] derives a P-256 signing key (authenticates requests), a
//!   record key (XChaCha20-Poly1305) and a name key (HMAC for record ids).
//! - The server (`adrient.com/aries-sync/v1`) stores ciphertext only and
//!   wraps it again with its own at-rest key. It never receives the code.
//! - [`SyncManager`] runs the sync rounds; stores implement [`SyncSource`].
//! - Losing the code means losing access; nobody can recover it.

mod client;
mod code;
mod engine;
mod keys;
mod source;
mod state;
mod vault;

pub use client::{
    Applied, Changes, DEFAULT_SERVER, Device, DeviceInfo, PutResult, RemoteRecord, Status,
    SyncClient, Upload, new_device_id,
};
pub use code::{QR_LIFETIME_SECS, SyncCode};
pub use engine::{CodeView, DeviceView, Report, SyncManager, SyncView, TypeView, init, manager, notify_changed};
pub use keys::ChainKeys;
pub use source::{DATA_TYPES, DataType, LocalRecord, RemoteChange, SyncSource, available_collections, register_source};
pub use vault::VaultKind;

#[derive(Debug)]
pub enum SyncError {
    BadCode(&'static str),
    Config(&'static str),
    Crypto,
    Server { status: u32, code: String },
    Net(curl::Error),
    Json(serde_json::Error),
    /// A local data store failed to read or apply records.
    Store(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadCode(m) | Self::Config(m) => f.write_str(m),
            Self::Store(m) => write!(f, "a local data store failed: {m}"),
            Self::Crypto => f.write_str("a synced record could not be decrypted"),
            Self::Server { status, code } => write!(f, "sync server refused the request ({status} {code})"),
            Self::Net(e) => write!(f, "network error: {e}"),
            Self::Json(e) => write!(f, "unexpected sync server reply: {e}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<curl::Error> for SyncError {
    fn from(e: curl::Error) -> Self {
        Self::Net(e)
    }
}

impl From<serde_json::Error> for SyncError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_round_trip() {
        let code = SyncCode::generate();
        let words = code.words();
        assert_eq!(words.split(' ').count(), 24);
        let back = SyncCode::from_words(&words.to_uppercase()).unwrap();
        assert_eq!(ChainKeys::derive(&back).chain_id(), ChainKeys::derive(&code).chain_id());
    }

    #[test]
    fn typo_is_rejected() {
        // 24 x "abandon" fails the checksum (the valid phrase ends in "art").
        assert!(SyncCode::from_words(&["abandon"; 24].join(" ")).is_err());
        assert!(SyncCode::from_words("abandon abandon").is_err());
        let valid = format!("{} art", ["abandon"; 23].join(" "));
        assert!(SyncCode::from_words(&valid).is_ok());
    }

    #[test]
    fn qr_expires() {
        let code = SyncCode::generate();
        let payload = code.qr_payload(1_000);
        assert!(SyncCode::from_qr_payload(&payload, 1_000 + QR_LIFETIME_SECS).is_ok());
        assert!(SyncCode::from_qr_payload(&payload, 1_001 + QR_LIFETIME_SECS).is_err());
        assert!(code.qr_svg(1_000).unwrap().starts_with("<?xml"));
    }

    #[test]
    fn seal_binds_slot() {
        let keys = ChainKeys::derive(&SyncCode::generate());
        let key = keys.record_key("bookmarks", "https://adrient.com/");
        let sealed = keys.seal("bookmarks", &key, b"hello").unwrap();
        assert_eq!(&*keys.open("bookmarks", &key, &sealed).unwrap(), b"hello");
        assert!(keys.open("history", &key, &sealed).is_err());
        let other = ChainKeys::derive(&SyncCode::generate());
        assert!(other.open("bookmarks", &key, &sealed).is_err());
    }
}

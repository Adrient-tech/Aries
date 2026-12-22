//! Record types held in the vault. Every record carries `modified_ms` and a
//! `deleted` flag: a deleted record keeps only its id (a tombstone) so sync
//! can tell other devices to remove it.

use serde::{Deserialize, Serialize};

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A saved site login.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Login {
    pub id: String,
    /// `scheme://host[:port]` the login belongs to.
    pub origin: String,
    pub username: String,
    pub password: String,
    pub note: String,
    pub created_ms: u64,
    pub modified_ms: u64,
    pub last_used_ms: u64,
    pub times_used: u32,
    #[serde(default)]
    pub deleted: bool,
}

/// A login without its password, safe to list in a page.
#[derive(Clone, Debug, Serialize)]
pub struct LoginSummary {
    pub id: String,
    pub origin: String,
    pub host: String,
    pub username: String,
    pub note: String,
    pub created_ms: u64,
    pub modified_ms: u64,
    pub last_used_ms: u64,
    pub times_used: u32,
}

/// A passkey made by Aries' own (platform) authenticator.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Passkey {
    /// Credential id, base64url without padding.
    pub id: String,
    pub rp_id: String,
    pub rp_name: String,
    /// User handle, base64url without padding.
    pub user_handle: String,
    pub user_name: String,
    pub display_name: String,
    /// P-256 private scalar, base64 (32 bytes). Only ever stored encrypted.
    pub private_key: String,
    pub created_ms: u64,
    pub modified_ms: u64,
    pub last_used_ms: u64,
    #[serde(default)]
    pub deleted: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PasskeySummary {
    pub id: String,
    pub rp_id: String,
    pub rp_name: String,
    pub user_name: String,
    pub display_name: String,
    pub created_ms: u64,
    pub last_used_ms: u64,
}

/// An address for form autofill.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Address {
    pub id: String,
    pub label: String,
    pub name: String,
    pub organization: String,
    pub street: String,
    pub city: String,
    pub state: String,
    pub postal_code: String,
    /// ISO 3166-1 alpha-2 when known (for example "IN").
    pub country: String,
    pub phone: String,
    pub email: String,
    pub modified_ms: u64,
    #[serde(default)]
    pub deleted: bool,
}

/// A payment card. The security code is never stored.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub nickname: String,
    pub name_on_card: String,
    pub number: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub modified_ms: u64,
    #[serde(default)]
    pub deleted: bool,
}

/// A card as pages see it: only the last four digits.
#[derive(Clone, Debug, Serialize)]
pub struct CardSummary {
    pub id: String,
    pub nickname: String,
    pub name_on_card: String,
    pub brand: String,
    pub last4: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub modified_ms: u64,
}

/// Settings that sync along with the records (collection `autofill`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AutofillSettings {
    /// Offer to save passwords after a login form is submitted.
    pub offer_save: bool,
    /// Offer to fill logins when a login field gets focus.
    pub offer_fill: bool,
    pub autofill_addresses: bool,
    pub autofill_cards: bool,
    /// Origins where the user chose "Never save".
    pub never_save: Vec<String>,
    pub modified_ms: u64,
}

impl Default for AutofillSettings {
    fn default() -> Self {
        Self {
            offer_save: true,
            offer_fill: true,
            autofill_addresses: true,
            autofill_cards: true,
            never_save: Vec::new(),
            modified_ms: 0,
        }
    }
}

/// Everything inside the encrypted vault file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VaultData {
    pub version: u32,
    #[serde(default)]
    pub logins: Vec<Login>,
    #[serde(default)]
    pub passkeys: Vec<Passkey>,
    #[serde(default)]
    pub addresses: Vec<Address>,
    #[serde(default)]
    pub cards: Vec<Card>,
    #[serde(default)]
    pub settings: AutofillSettings,
}

/// One record in the form the sync engine uploads. `json` is the record's
/// serialized form (the sync engine seals it with its chain keys); a
/// tombstone has `deleted` set and a `json` holding only the id.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncRecord {
    /// `passwords`, `passkeys`, `autofill`, `addresses` or `payments`.
    pub collection: String,
    /// Natural id of the record (for `autofill` the fixed key `settings`).
    pub key: String,
    pub deleted: bool,
    pub modified_ms: u64,
    pub json: String,
}

pub const COLLECTION_PASSWORDS: &str = "passwords";
pub const COLLECTION_PASSKEYS: &str = "passkeys";
pub const COLLECTION_AUTOFILL: &str = "autofill";
pub const COLLECTION_ADDRESSES: &str = "addresses";
pub const COLLECTION_PAYMENTS: &str = "payments";

/// A random 24 character hex string, for per-page names the page must not guess.
pub fn new_nonce() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// A random 22 character URL-safe id.
pub fn new_id() -> String {
    use base64::Engine as _;
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

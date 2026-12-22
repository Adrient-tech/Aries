//! The sync code: 32 random bytes, shown as 24 words or as a QR code.
//!
//! The words never expire. A QR payload carries an expiry (10 minutes) so a
//! photographed screen is only useful for a short time.

use rand::RngCore;
use zeroize::{Zeroize, Zeroizing};

use crate::SyncError;

/// How long a QR pairing payload stays valid, in seconds.
pub const QR_LIFETIME_SECS: u64 = 600;
const QR_PREFIX: &str = "aries-sync:1:";

/// The secret behind a sync chain. Every key is derived from it.
#[derive(Clone, Zeroize)]
#[zeroize(drop)]
pub struct SyncCode {
    seed: [u8; 32],
}

impl SyncCode {
    /// A new random code from the OS random source.
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        Self { seed }
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self { seed }
    }

    pub(crate) fn seed(&self) -> &[u8; 32] {
        &self.seed
    }

    /// The 24 words (BIP-39 English list), separated by single spaces.
    pub fn words(&self) -> Zeroizing<String> {
        let mnemonic = bip39::Mnemonic::from_entropy(&self.seed).expect("32 bytes is valid entropy");
        Zeroizing::new(mnemonic.to_string())
    }

    /// Parses 24 words. Case and extra whitespace are ignored; the checksum
    /// word catches typos.
    pub fn from_words(words: &str) -> Result<Self, SyncError> {
        let normal = Zeroizing::new(
            words
                .split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
                .join(" "),
        );
        let mnemonic = bip39::Mnemonic::parse_in(bip39::Language::English, normal.as_str())
            .map_err(|_| SyncError::BadCode("the sync code words are not valid"))?;
        let entropy = Zeroizing::new(mnemonic.to_entropy());
        let seed: [u8; 32] = entropy
            .as_slice()
            .try_into()
            .map_err(|_| SyncError::BadCode("a sync code has 24 words"))?;
        Ok(Self { seed })
    }

    /// Text for the pairing QR code: `aries-sync:1:<hex seed>:<expiry unix secs>`.
    pub fn qr_payload(&self, now_unix: u64) -> Zeroizing<String> {
        Zeroizing::new(format!(
            "{QR_PREFIX}{}:{}",
            hex::encode(self.seed),
            now_unix + QR_LIFETIME_SECS
        ))
    }

    /// Reads a scanned QR payload. Expired payloads are refused.
    pub fn from_qr_payload(payload: &str, now_unix: u64) -> Result<Self, SyncError> {
        let rest = payload
            .trim()
            .strip_prefix(QR_PREFIX)
            .ok_or(SyncError::BadCode("not an Aries sync QR code"))?;
        let (seed_hex, expiry) = rest
            .split_once(':')
            .ok_or(SyncError::BadCode("damaged sync QR code"))?;
        let expiry: u64 = expiry
            .parse()
            .map_err(|_| SyncError::BadCode("damaged sync QR code"))?;
        if now_unix > expiry {
            return Err(SyncError::BadCode("this sync QR code has expired; show a new one"));
        }
        let mut seed = [0u8; 32];
        hex::decode_to_slice(seed_hex, &mut seed)
            .map_err(|_| SyncError::BadCode("damaged sync QR code"))?;
        Ok(Self { seed })
    }

    /// The QR code for `qr_payload` as an SVG document.
    pub fn qr_svg(&self, now_unix: u64) -> Result<Zeroizing<String>, SyncError> {
        let payload = self.qr_payload(now_unix);
        let code = qrcode::QrCode::with_error_correction_level(payload.as_bytes(), qrcode::EcLevel::M)
            .map_err(|_| SyncError::BadCode("could not build the QR code"))?;
        Ok(Zeroizing::new(
            code.render::<qrcode::render::svg::Color<'_>>()
                .min_dimensions(240, 240)
                .quiet_zone(true)
                .build(),
        ))
    }
}

impl std::fmt::Debug for SyncCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SyncCode(..)")
    }
}

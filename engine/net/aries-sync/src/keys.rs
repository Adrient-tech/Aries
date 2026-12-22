//! Keys derived from the sync code with HKDF-SHA256. Each purpose has its own
//! info string, so one key can never be used for another job.

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{SyncCode, SyncError};

const RECORD_FORMAT: u8 = 1;

/// Everything a device needs for one chain.
pub struct ChainKeys {
    signing: SigningKey,
    public_point: [u8; 65],
    chain_id: String,
    record_key: Zeroizing<[u8; 32]>,
    name_key: Zeroizing<[u8; 32]>,
}

impl ChainKeys {
    pub fn derive(code: &SyncCode) -> Self {
        let hk = Hkdf::<Sha256>::new(Some(b"aries-sync salt v1"), code.seed());

        // Signing key (P-256). A derived value outside the curve order is
        // astronomically rare; a counter byte picks the next candidate.
        let mut counter = 0u8;
        let signing = loop {
            let mut bytes = Zeroizing::new([0u8; 32]);
            hk.expand(&[b"aries-sync auth v1".as_slice(), &[counter]].concat(), bytes.as_mut())
                .expect("32 bytes is a valid HKDF length");
            if let Ok(key) = SigningKey::from_bytes((&*bytes).into()) {
                break key;
            }
            counter = counter.wrapping_add(1);
        };

        let mut record_key = Zeroizing::new([0u8; 32]);
        hk.expand(b"aries-sync records v1", record_key.as_mut())
            .expect("valid length");
        let mut name_key = Zeroizing::new([0u8; 32]);
        hk.expand(b"aries-sync names v1", name_key.as_mut())
            .expect("valid length");

        let point = signing.verifying_key().to_encoded_point(false);
        let public_point: [u8; 65] = point.as_bytes().try_into().expect("uncompressed P-256 point");
        let chain_id = hex::encode(Sha256::digest(public_point));

        Self { signing, public_point, chain_id, record_key, name_key }
    }

    /// Public chain id (hex SHA-256 of the public key). Safe to show.
    pub fn chain_id(&self) -> &str {
        &self.chain_id
    }

    pub(crate) fn public_point(&self) -> &[u8; 65] {
        &self.public_point
    }

    /// DER ECDSA signature over `message`.
    pub(crate) fn sign(&self, message: &[u8]) -> Vec<u8> {
        let signature: Signature = self.signing.sign(message);
        signature.to_der().as_bytes().to_vec()
    }

    /// Opaque server-side key for a record. The server never learns the
    /// natural id (a URL, a site name, a bookmark GUID).
    pub fn record_key(&self, collection: &str, natural_id: &str) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.name_key.as_ref()).expect("any key length");
        mac.update(collection.as_bytes());
        mac.update(&[0]);
        mac.update(natural_id.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    fn aad(&self, collection: &str, key: &str) -> Vec<u8> {
        format!("aries-sync-v1\n{}\n{collection}\n{key}", self.chain_id).into_bytes()
    }

    /// Encrypts one record: `format byte | 24-byte nonce | XChaCha20-Poly1305 ciphertext`.
    /// The chain, collection and key are bound in, so a record cannot be
    /// moved to another slot by the server.
    pub fn seal(&self, collection: &str, key: &str, plaintext: &[u8]) -> Result<Vec<u8>, SyncError> {
        let cipher = XChaCha20Poly1305::new(self.record_key.as_ref().into());
        let mut nonce = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let aad = self.aad(collection, key);
        let body = cipher
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad: &aad })
            .map_err(|_| SyncError::Crypto)?;
        let mut out = Vec::with_capacity(1 + 24 + body.len());
        out.push(RECORD_FORMAT);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub fn open(&self, collection: &str, key: &str, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, SyncError> {
        if sealed.len() < 1 + 24 + 16 || sealed[0] != RECORD_FORMAT {
            return Err(SyncError::Crypto);
        }
        let cipher = XChaCha20Poly1305::new(self.record_key.as_ref().into());
        let aad = self.aad(collection, key);
        cipher
            .decrypt(XNonce::from_slice(&sealed[1..25]), Payload { msg: &sealed[25..], aad: &aad })
            .map(Zeroizing::new)
            .map_err(|_| SyncError::Crypto)
    }
}

//! The encrypted vault file: `"ARPV1" | 24-byte nonce | XChaCha20-Poly1305
//! ciphertext`. The magic is bound in as associated data. Nothing readable is
//! ever written to disk: the JSON is built in a zeroizing buffer, sealed, and
//! only the sealed bytes are saved (temp file + rename, mode 0600).

use std::fs;
use std::io::Write;
use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use zeroize::Zeroizing;

use crate::keyring::{VaultKey, create_private_file, private_dir};
use crate::records::VaultData;
use crate::PasswordError;

const MAGIC: &[u8; 5] = b"ARPV1";
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// Encrypts the vault contents.
pub fn seal(key: &VaultKey, data: &VaultData) -> Result<Vec<u8>, PasswordError> {
    let plain = Zeroizing::new(serde_json::to_vec(data).map_err(|_| PasswordError::Corrupt)?);
    let cipher = XChaCha20Poly1305::new(key.as_slice().into());
    let mut nonce = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let body = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload { msg: plain.as_slice(), aad: MAGIC },
        )
        .map_err(|_| PasswordError::Crypto)?;
    let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + body.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decrypts a vault file's bytes.
pub fn open(key: &VaultKey, bytes: &[u8]) -> Result<VaultData, PasswordError> {
    if bytes.len() < MAGIC.len() + NONCE_LEN + TAG_LEN || &bytes[..MAGIC.len()] != MAGIC {
        return Err(PasswordError::Corrupt);
    }
    let cipher = XChaCha20Poly1305::new(key.as_slice().into());
    let nonce = &bytes[MAGIC.len()..MAGIC.len() + NONCE_LEN];
    let plain = cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload { msg: &bytes[MAGIC.len() + NONCE_LEN..], aad: MAGIC },
        )
        .map(Zeroizing::new)
        .map_err(|_| PasswordError::Crypto)?;
    serde_json::from_slice(plain.as_slice()).map_err(|_| PasswordError::Corrupt)
}

/// Saves sealed bytes: write a private temp file, sync, rename over the old
/// vault. A crash leaves either the old or the new vault, never half of one.
pub fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), PasswordError> {
    private_dir(dir).map_err(PasswordError::io)?;
    let temp = dir.join(format!(".{name}.tmp"));
    let _ = fs::remove_file(&temp);
    let mut file = create_private_file(&temp).map_err(PasswordError::io)?;
    file.write_all(bytes).map_err(PasswordError::io)?;
    file.sync_all().map_err(PasswordError::io)?;
    drop(file);
    fs::rename(&temp, dir.join(name)).map_err(PasswordError::io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper() {
        let key: VaultKey = Zeroizing::new([7u8; 32]);
        let mut data = VaultData::default();
        data.version = 1;
        let sealed = seal(&key, &data).unwrap();
        assert!(!sealed.windows(7).any(|w| w == b"version"));
        assert_eq!(open(&key, &sealed).unwrap().version, 1);
        let mut bad = sealed.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(open(&key, &bad).is_err());
        let other: VaultKey = Zeroizing::new([8u8; 32]);
        assert!(open(&other, &sealed).is_err());
    }
}

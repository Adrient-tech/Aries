use std::num::NonZeroU32;

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    cipher::{
        AES_128, AES_256, DecryptionContext,
        PaddedBlockDecryptingKey, UnboundCipherKey,
    },
    hmac,
    iv::{FixedLength, IV_LEN_128_BIT},
    pbkdf2::{self, PBKDF2_HMAC_SHA1, PBKDF2_HMAC_SHA256},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyCryptoError;

impl std::fmt::Display for LegacyCryptoError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("legacy cryptographic operation failed")
    }
}

impl std::error::Error for LegacyCryptoError {}

/// Decrypts an AES-128-CBC value and removes PKCS#7 padding.
pub fn aes_128_cbc_pkcs7_decrypt(
    key: &[u8],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> Result<Vec<u8>, LegacyCryptoError> {
    let key = UnboundCipherKey::new(&AES_128, key).map_err(|_| LegacyCryptoError)?;
    let key = PaddedBlockDecryptingKey::cbc_pkcs7(key).map_err(|_| LegacyCryptoError)?;
    let context = DecryptionContext::Iv128(FixedLength::<IV_LEN_128_BIT>::from(iv));
    let mut output = ciphertext.to_vec();
    let plaintext = key
        .decrypt(&mut output, context)
        .map_err(|_| LegacyCryptoError)?;
    Ok(plaintext.to_vec())
}

/// Decrypts an AES-256-CBC value and removes PKCS#7 padding.
pub fn aes_256_cbc_pkcs7_decrypt(
    key: &[u8],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> Result<Vec<u8>, LegacyCryptoError> {
    let key = UnboundCipherKey::new(&AES_256, key).map_err(|_| LegacyCryptoError)?;
    let key = PaddedBlockDecryptingKey::cbc_pkcs7(key).map_err(|_| LegacyCryptoError)?;
    let context = DecryptionContext::Iv128(FixedLength::<IV_LEN_128_BIT>::from(iv));
    let mut output = ciphertext.to_vec();
    let plaintext = key
        .decrypt(&mut output, context)
        .map_err(|_| LegacyCryptoError)?;
    Ok(plaintext.to_vec())
}

/// Decrypts a 3DES-CBC (`DES-EDE3-CBC`) value and removes PKCS#7 padding.
/// Legacy: only still needed for old NSS key databases.
pub fn des_ede3_cbc_pkcs7_decrypt(
    key: &[u8],
    iv: &[u8; 8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, LegacyCryptoError> {
    // aws-lc-rs only offers 3DES for CMAC, so CBC decryption goes through
    // openssl (backed by the same AWS-LC build). PKCS#7 padding is checked
    // and removed by `decrypt`.
    openssl::symm::decrypt(
        openssl::symm::Cipher::des_ede3_cbc(),
        key,
        Some(iv),
        ciphertext,
    )
    .map_err(|_| LegacyCryptoError)
}

/// Derives bytes using PBKDF2-HMAC-SHA256 (NSS `key4.db`, PBES2).
pub fn derive_pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: NonZeroU32,
    output: &mut [u8],
) {
    pbkdf2::derive(PBKDF2_HMAC_SHA256, iterations, salt, password, output);
}

/// HMAC-SHA256, truncated to `output.len()` bytes (NSS Global Salt check).
pub fn hmac_sha256(key: &[u8], data: &[u8], output: &mut [u8]) {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&key, data);
    let take = output.len().min(tag.as_ref().len());
    output[..take].copy_from_slice(&tag.as_ref()[..take]);
}

/// Authenticates and decrypts an AES-256-GCM value with a 128-bit tag.
pub fn aes_256_gcm_decrypt(
    key: &[u8],
    nonce: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, LegacyCryptoError> {
    let key = UnboundKey::new(&AES_256_GCM, key).map_err(|_| LegacyCryptoError)?;
    let key = LessSafeKey::new(key);
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| LegacyCryptoError)?;
    let mut output = ciphertext_and_tag.to_vec();
    let plaintext = key
        .open_in_place(nonce, Aad::empty(), &mut output)
        .map_err(|_| LegacyCryptoError)?;
    Ok(plaintext.to_vec())
}

/// Derives bytes using the legacy PBKDF2-HMAC-SHA1 construction.
pub fn derive_pbkdf2_hmac_sha1(
    password: &[u8],
    salt: &[u8],
    iterations: NonZeroU32,
    output: &mut [u8],
) {
    pbkdf2::derive(PBKDF2_HMAC_SHA1, iterations, salt, password, output);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(input: &str) -> Vec<u8> {
        input
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn aes_cbc_pkcs7_matches_known_answer() {
        let key = hex("000102030405060708090a0b0c0d0e0f");
        let ciphertext = hex("29aee51004eb86ec78f2b81e2dd7e543");
        assert_eq!(
            aes_128_cbc_pkcs7_decrypt(&key, &[b' '; 16], &ciphertext).unwrap(),
            b"hello"
        );
    }

    #[test]
    fn aes_256_gcm_matches_nist_known_answer() {
        let key = [0_u8; 32];
        let nonce = [0_u8; 12];
        let ciphertext_and_tag = hex(concat!(
            "cea7403d4d606b6e074ec5d3baf39d18",
            "d0d1c8a799996bf0265b98b5d48ab919"
        ));
        assert_eq!(
            aes_256_gcm_decrypt(&key, &nonce, &ciphertext_and_tag).unwrap(),
            [0_u8; 16]
        );
    }

    #[test]
    fn aes_256_cbc_pkcs7_rejects_bad_padding_and_wrong_key_length() {
        // No independent 256-bit CBC+PKCS7 known-answer vector is at hand in
        // this offline environment. This only pins the error paths this
        // crate relies on: a too-short key, and ciphertext whose last block
        // is not valid PKCS7 padding, are both refused rather than silently
        // producing wrong plaintext. Real decryption is exercised by
        // `aries-stores`' NSS importer tests against a real `key4.db`.
        assert!(aes_256_cbc_pkcs7_decrypt(&[0u8; 16], &[0u8; 16], &[0u8; 16]).is_err());
        assert!(aes_256_cbc_pkcs7_decrypt(&[0u8; 32], &[0u8; 16], &[0u8; 16]).is_err());
    }

    // `des_ede3_cbc_pkcs7_decrypt` has no unit test here beyond the error
    // path: it needs a published 3DES-CBC-PKCS7 test vector, and this
    // environment has no network access to fetch one. It is exercised
    // indirectly by `aries-stores`' NSS importer tests against a hand-built
    // `key4.db`.
    #[test]
    fn des_ede3_cbc_pkcs7_rejects_wrong_key_length() {
        assert!(des_ede3_cbc_pkcs7_decrypt(&[0u8; 8], &[0u8; 8], &[0u8; 8]).is_err());
    }

    #[test]
    fn pbkdf2_sha256_and_hmac_sha256_are_distinct_from_sha1_variants() {
        let mut sha256_output = [0u8; 32];
        derive_pbkdf2_hmac_sha256(b"password", b"salt", NonZeroU32::new(1).unwrap(), &mut sha256_output);
        let mut sha1_output = [0u8; 32];
        derive_pbkdf2_hmac_sha1(b"password", b"salt", NonZeroU32::new(1).unwrap(), &mut sha1_output[..20]);
        assert_ne!(sha256_output[..20], sha1_output[..20]);

        let mut tag_a = [0u8; 32];
        let mut tag_b = [0u8; 32];
        hmac_sha256(b"key", b"message", &mut tag_a);
        hmac_sha256(b"key", b"different", &mut tag_b);
        assert_ne!(tag_a, tag_b);
    }

    #[test]
    fn pbkdf2_sha1_matches_rfc_6070() {
        let mut output = [0_u8; 20];
        derive_pbkdf2_hmac_sha1(
            b"password",
            b"salt",
            NonZeroU32::new(1).unwrap(),
            &mut output,
        );
        assert_eq!(
            output,
            [
                0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9, 0xb5, 0x24, 0xaf, 0x60,
                0x12, 0x06, 0x2f, 0xe0, 0x37, 0xa6,
            ]
        );
    }
}

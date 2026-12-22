//! Saved logins from Firefox-family profiles (`key4.db` + `logins.json`).
//!
//! Original implementation, written against the public NSS on-disk format
//! (documented by Mozilla's own NSS source comments and independently
//! reverse-engineered write-ups such as drh-consultancy's key3.html and
//! philsmd/pswRecovery4Moz; no NSS or Mozilla source, and no other importer's
//! source, was copied). No NSS library call is made and no master-password
//! prompt is implemented: a profile protected by a master password/primary
//! password is reported as [`ImportError::Permission`], matching how Zephium
//! reports Safari's permission wall.
//!
//! # The two schemes Firefox has used
//!
//! `key4.db` is a SQLite database with two tables:
//! - `metadata` (`id = 'password'`): `item1` is the 32-byte *global salt*,
//!   `item2` is a DER blob that decrypts to the fixed bytes
//!   `b"password-check\x02\x02"` -- decrypting it is how a login (and an
//!   empty master password) is checked.
//! - `nssPrivate`: one row has `a102` (`CKA_ID`) equal to a fixed 16-byte
//!   constant and `a11` (`CKA_VALUE`) holding the wrapped master key, in the
//!   same DER shape as `item2`.
//!
//! The DER blob is always one of two fixed shapes (Firefox never mixes them
//! within one `key4.db`):
//!
//! - **Modern (PBES2, Firefox 58+):**
//!   `SEQUENCE { SEQUENCE { OID pbes2, SEQUENCE { SEQUENCE { OID pbkdf2,
//!   SEQUENCE { OCTETSTRING entrySalt, INTEGER iterations, INTEGER keyLength,
//!   SEQUENCE { OID hmacWithSHA256 } } }, SEQUENCE { OID aes256-CBC,
//!   OCTETSTRING iv14 } } }, OCTETSTRING encrypted }`. The key is
//!   `PBKDF2-HMAC-SHA256(SHA1(globalSalt), entrySalt, iterations, keyLength)`
//!   and `iv = 0x04 0x0e <iv14>` (that pair is literally an embedded ASN.1
//!   OCTETSTRING tag+length NSS left in the IV field; it must be kept to
//!   match NSS's own decryption).
//! - **Legacy (`pbeWithSha1AndTripleDES-CBC`, pre-58 profiles not yet
//!   upgraded):** `SEQUENCE { SEQUENCE { OID pbeWithSha1AndTripleDES-CBC,
//!   SEQUENCE { OCTETSTRING entrySalt, INTEGER 1 } }, OCTETSTRING encrypted }`.
//!   The key comes from NSS's own 3DES key-stretch (see
//!   [`decrypt_legacy_3des`]) over `SHA1(globalSalt + password)`.
//!
//! `logins.json` holds one entry per saved login:
//! `{"hostname", "encryptedUsername", "encryptedPassword", ...}`, each
//! encrypted field base64-decoding to
//! `SEQUENCE { OCTETSTRING keyId, SEQUENCE { OID cipher, OCTETSTRING iv },
//! OCTETSTRING ciphertext }`, encrypted with the master key above (3DES or
//! AES-256 depending on `cipher`).

use std::path::Path;

use aries_crypto::{
    aes_256_cbc_pkcs7_decrypt, derive_pbkdf2_hmac_sha256, des_ede3_cbc_pkcs7_decrypt, sha1_digest,
};
use rusqlite::OptionalExtension;
use serde::Deserialize;

use super::{ImportError, snapshot};
use super::passwords::ImportedPassword;

const MAX_LOGINS: usize = 20_000;

/// OID DER encodings (tag `06`, length, then the OID bytes), as the format
/// comment above names them.
const OID_PBES2: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d];
const OID_PBKDF2: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c];
const OID_AES_256_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2a];
const OID_PBE_SHA1_3DES: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x0c, 0x05, 0x01, 0x03];
const OID_DES_EDE3_CBC: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x03, 0x07];

const PASSWORD_CHECK_PLAINTEXT: &[u8] = b"password-check\x02\x02";
/// `CKA_ID` of the master key row in `nssPrivate` (NSS's fixed constant).
const MASTER_KEY_ID: [u8; 17] = [
    0xf8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
];

// --- A tiny amount of DER reading: only SEQUENCE, OCTET STRING, INTEGER and
// OBJECT IDENTIFIER, with definite (possibly multi-byte) lengths, are needed
// for these two fixed shapes. This is not a general ASN.1/DER parser, and it
// refuses anything it does not expect rather than guessing.

#[derive(Debug)]
struct Tlv<'a> {
    tag: u8,
    value: &'a [u8],
    /// Byte length of the whole tag+length+value.
    consumed: usize,
}

fn read_tlv(data: &[u8]) -> Option<Tlv<'_>> {
    let tag = *data.first()?;
    let first_len = *data.get(1)? as usize;
    if first_len & 0x80 == 0 {
        let value = data.get(2..2 + first_len)?;
        Some(Tlv { tag, value, consumed: 2 + first_len })
    } else {
        let octets = first_len & 0x7f;
        if octets == 0 || octets > 4 {
            return None; // indefinite length or absurdly large; both refused
        }
        let mut length = 0usize;
        for &byte in data.get(2..2 + octets)? {
            length = length.checked_shl(8)?.checked_add(byte as usize)?;
        }
        let start = 2 + octets;
        let value = data.get(start..start + length)?;
        Some(Tlv { tag, value, consumed: start + length })
    }
}

/// Reads the elements of a `SEQUENCE`'s content in order.
fn sequence_items(content: &[u8]) -> Option<Vec<Tlv<'_>>> {
    let mut items = Vec::new();
    let mut offset = 0;
    while offset < content.len() {
        let item = read_tlv(&content[offset..])?;
        offset += item.consumed;
        items.push(item);
    }
    (offset == content.len()).then_some(items)
}

fn as_sequence<'a>(tlv: &Tlv<'a>) -> Option<Vec<Tlv<'a>>> {
    (tlv.tag == 0x30).then(|| sequence_items(tlv.value)).flatten()
}

fn as_octet_string<'a>(tlv: &Tlv<'a>) -> Option<&'a [u8]> {
    (tlv.tag == 0x04).then_some(tlv.value)
}

fn as_oid<'a>(tlv: &Tlv<'a>) -> Option<&'a [u8]> {
    (tlv.tag == 0x06).then_some(tlv.value)
}

/// A DER `INTEGER`'s value as `u32`, for the small non-negative values this
/// format uses (iteration counts, key lengths).
fn as_small_uint(tlv: &Tlv<'_>) -> Option<u32> {
    if tlv.tag != 0x02 || tlv.value.is_empty() || tlv.value.len() > 5 {
        return None;
    }
    let mut value = 0u32;
    for (index, &byte) in tlv.value.iter().enumerate() {
        if index == 0 && byte == 0 && tlv.value.len() > 1 {
            continue; // DER's leading zero that marks a positive high bit
        }
        value = value.checked_shl(8)?.checked_add(byte as u32)?;
    }
    Some(value)
}

/// What one wrapped blob decrypts to, independent of which scheme wrapped it.
struct Unwrapped {
    plaintext: Vec<u8>,
}

/// Unwraps the `item2` / `a11` / `encryptedUsername` / `encryptedPassword`
/// DER shape described in the module docs, given the raw bytes (already
/// base64-decoded, for `logins.json` fields).
fn unwrap_der(der: &[u8], global_salt: &[u8], password: &[u8]) -> Option<Unwrapped> {
    let outer = read_tlv(der)?;
    let outer = as_sequence(&outer)?;
    let [algorithm, ciphertext] = outer.as_slice() else { return None };
    let ciphertext = as_octet_string(ciphertext)?;
    let algorithm = as_sequence(algorithm)?;
    let [scheme_oid, params] = algorithm.as_slice() else { return None };
    let scheme_oid = as_oid(scheme_oid)?;

    if scheme_oid == OID_PBES2 {
        let params = as_sequence(params)?;
        let [kdf, cipher] = params.as_slice() else { return None };
        let kdf = as_sequence(kdf)?;
        let [kdf_oid, kdf_params] = kdf.as_slice() else { return None };
        if as_oid(kdf_oid)? != OID_PBKDF2 {
            return None;
        }
        let kdf_params = as_sequence(kdf_params)?;
        // `SEQUENCE { OCTETSTRING salt, INTEGER iterations, INTEGER keyLength, SEQUENCE { OID prf } }`
        let [salt, iterations, key_length, _prf] = kdf_params.as_slice() else { return None };
        let salt = as_octet_string(salt)?;
        let iterations = as_small_uint(iterations)?;
        let key_length = as_small_uint(key_length)? as usize;
        if key_length != 32 || iterations == 0 {
            return None; // only the 32-byte AES-256 shape NSS writes is supported
        }

        let cipher = as_sequence(cipher)?;
        let [cipher_oid, iv] = cipher.as_slice() else { return None };
        if as_oid(cipher_oid)? != OID_AES_256_CBC {
            return None;
        }
        let iv14 = as_octet_string(iv)?;
        if iv14.len() != 14 {
            return None;
        }
        // NSS's own decoder keeps the DER OCTETSTRING tag+length (0x04 0x0e)
        // in front of the 14 stored bytes to make a 16-byte CBC IV; this is
        // not re-parsed, only reproduced, to match NSS bit for bit.
        let mut iv16 = [0u8; 16];
        iv16[0] = 0x04;
        iv16[1] = 0x0e;
        iv16[2..].copy_from_slice(iv14);

        let stretched = sha1_digest(&[global_salt, password].concat());
        let mut key = [0u8; 32];
        derive_pbkdf2_hmac_sha256(&stretched, salt, std::num::NonZeroU32::new(iterations)?, &mut key);
        let plaintext = aes_256_cbc_pkcs7_decrypt(&key, &iv16, ciphertext).ok()?;
        Some(Unwrapped { plaintext })
    } else if scheme_oid == OID_PBE_SHA1_3DES {
        let params = as_sequence(params)?;
        let [salt, iterations] = params.as_slice() else { return None };
        let salt = as_octet_string(salt)?;
        // NSS always writes `INTEGER 1` here; its 3DES key-stretch ignores
        // the value and runs its own fixed derivation (see below), so it is
        // only checked for shape, not used.
        let _ = as_small_uint(iterations)?;
        let plaintext = decrypt_legacy_3des(global_salt, password, salt, ciphertext)?;
        Some(Unwrapped { plaintext })
    } else {
        None
    }
}

/// NSS's `key3.db`-era 3DES key stretch: not PBKDF2. `entry_salt` is padded
/// to 20 bytes; two HMAC-SHA1 passes over `chp` build a 40-byte `k1 || k2`,
/// whose last 8 bytes are the IV and first 24 are the 3DES key.
fn decrypt_legacy_3des(
    global_salt: &[u8],
    password: &[u8],
    entry_salt: &[u8],
    ciphertext: &[u8],
) -> Option<Vec<u8>> {
    // The legacy key stretch is HMAC-SHA1 (not the HMAC-SHA256 `aries-crypto`
    // exports for the modern PBES2 path), so it is implemented inline below.
    let hp = sha1_digest(&[global_salt, password].concat());
    let mut padded_entry_salt = entry_salt.to_vec();
    padded_entry_salt.resize(20, 0);
    let chp = sha1_digest(&[hp.as_ref(), entry_salt].concat());
    let k1 = hmac_sha1(&chp, &[&padded_entry_salt[..], entry_salt].concat());
    let tk = hmac_sha1(&chp, &padded_entry_salt);
    let k2 = hmac_sha1(&chp, &[&tk[..], entry_salt].concat());
    let mut iv = [0u8; 8];
    iv.copy_from_slice(&k2[12..20]);
    let mut key = [0u8; 24];
    key[..20].copy_from_slice(&k1);
    key[20..].copy_from_slice(&k2[..4]);
    des_ede3_cbc_pkcs7_decrypt(&key, &iv, ciphertext).ok()
}

/// HMAC-SHA1, matching the construction NSS uses for the legacy key stretch.
/// `aries-crypto` has no public HMAC-SHA1 (only its PBKDF2 use); it is small
/// enough to inline here rather than widen that crate's API for one caller.
fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    const BLOCK: usize = 64;
    let mut block_key = [0u8; BLOCK];
    if key.len() > BLOCK {
        block_key[..20].copy_from_slice(&sha1_digest(key));
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK];
    let mut outer_pad = [0x5cu8; BLOCK];
    for index in 0..BLOCK {
        inner_pad[index] ^= block_key[index];
        outer_pad[index] ^= block_key[index];
    }
    let inner = sha1_digest(&[&inner_pad[..], message].concat());
    let mut outer_input = outer_pad.to_vec();
    outer_input.extend_from_slice(&inner);
    sha1_digest(&outer_input)
}

/// The master key, once `password-check` has been verified. The global salt
/// itself is only needed to derive this key and is not kept past that.
struct MasterKey {
    key: Vec<u8>,
}

fn load_master_key(dir: &Path) -> Result<MasterKey, ImportError> {
    let snapshot = snapshot::open(&dir.join("key4.db"))?;
    let (global_salt, check_der): (Vec<u8>, Vec<u8>) = snapshot
        .conn
        .query_row(
            "SELECT item1, item2 FROM metadata WHERE id = 'password'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(ImportError::Unreadable)?;

    // An empty primary password is overwhelmingly the common case (Firefox
    // calls a saved-but-empty primary password "no primary password"); a
    // profile that needs a real one fails this check and is reported as
    // `Permission`, same as Safari's permission wall, rather than guessing.
    let check = unwrap_der(&check_der, &global_salt, b"").ok_or(ImportError::Unreadable)?;
    if check.plaintext != PASSWORD_CHECK_PLAINTEXT {
        return Err(ImportError::Permission);
    }

    let (a11, a102): (Vec<u8>, Vec<u8>) = snapshot
        .conn
        .query_row(
            "SELECT a11, a102 FROM nssPrivate WHERE a102 = ?1",
            [MASTER_KEY_ID.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(ImportError::Unreadable)?;
    if a102 != MASTER_KEY_ID {
        return Err(ImportError::Unreadable);
    }
    let unwrapped = unwrap_der(&a11, &global_salt, b"").ok_or(ImportError::Unreadable)?;
    Ok(MasterKey { key: unwrapped.plaintext })
}

/// One `logins.json` entry, matching the fields this importer reads.
#[derive(Deserialize)]
struct LoginsFile {
    logins: Vec<LoginEntry>,
}

#[derive(Deserialize)]
struct LoginEntry {
    hostname: String,
    #[serde(rename = "formActionOrigin")]
    form_action_origin: Option<String>,
    #[serde(rename = "encryptedUsername")]
    encrypted_username: String,
    #[serde(rename = "encryptedPassword")]
    encrypted_password: String,
    #[serde(rename = "timeCreated")]
    time_created: Option<i64>,
}

fn decode_field(base64_der: &str, master: &MasterKey) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let der = base64::engine::general_purpose::STANDARD.decode(base64_der).ok()?;
    // The field's own DER wraps the already-unwrapped key material: the
    // outer shape is the same `SEQUENCE { keyId, SEQUENCE { OID, iv }, ciphertext }`
    // read generically below, but it is encrypted with the master key
    // directly (not PBES2/PBKDF2), so it is parsed by hand rather than
    // through `unwrap_der` (which expects a key-derivation header).
    let outer = read_tlv(&der)?;
    let outer = as_sequence(&outer)?;
    let [_key_id, cipher, ciphertext] = outer.as_slice() else { return None };
    let ciphertext = as_octet_string(ciphertext)?;
    let cipher = as_sequence(cipher)?;
    let [cipher_oid, iv] = cipher.as_slice() else { return None };
    let cipher_oid = as_oid(cipher_oid)?;
    let iv = as_octet_string(iv)?;
    // The master key's own length already says which cipher it belongs to
    // (24 bytes from the legacy 3DES path, 32 from the modern AES-256 path);
    // a field claiming the other cipher against this key is refused rather
    // than silently truncated into a different, wrong key.
    if cipher_oid == OID_DES_EDE3_CBC {
        if master.key.len() != 24 || iv.len() != 8 {
            return None;
        }
        let mut iv8 = [0u8; 8];
        iv8.copy_from_slice(iv);
        des_ede3_cbc_pkcs7_decrypt(&master.key, &iv8, ciphertext).ok()
    } else if cipher_oid == OID_AES_256_CBC {
        if master.key.len() != 32 || iv.len() != 16 {
            return None;
        }
        let mut iv16 = [0u8; 16];
        iv16.copy_from_slice(iv);
        aes_256_cbc_pkcs7_decrypt(&master.key, &iv16, ciphertext).ok()
    } else {
        None
    }
}

/// Reads and decrypts the logins of one Firefox-family profile.
///
/// A profile protected by a primary (master) password is reported as
/// [`ImportError::Permission`]: there is no prompt in this importer.
pub fn read(dir: &Path) -> Result<super::passwords::PasswordRead, ImportError> {
    let logins_path = dir.join("logins.json");
    if !logins_path.is_file() {
        return Ok(super::passwords::PasswordRead::default());
    }
    let master = load_master_key(dir)?;
    let text = std::fs::read_to_string(&logins_path)?;
    let parsed: LoginsFile = serde_json::from_str(&text).map_err(|_| ImportError::Unreadable)?;

    let mut read = super::passwords::PasswordRead::default();
    for entry in parsed.logins.into_iter().take(MAX_LOGINS) {
        let username = decode_field(&entry.encrypted_username, &master)
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let password = decode_field(&entry.encrypted_password, &master)
            .and_then(|bytes| String::from_utf8(bytes).ok());
        match (username, password) {
            (Some(username), Some(password)) => read.logins.push(ImportedPassword {
                origin_url: entry.hostname.clone(),
                action_url: entry.form_action_origin,
                username,
                password,
                realm: entry.hostname,
                created_at: entry.time_created.map(|ms| ms / 1000).unwrap_or(0),
            }),
            _ => read.undecryptable += 1,
        }
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn der_reader_parses_nested_sequences_and_refuses_truncated_input() {
        // SEQUENCE { OCTETSTRING "ab", INTEGER 5 }
        let der = [0x30, 0x07, 0x04, 0x02, b'a', b'b', 0x02, 0x01, 0x05];
        let top = read_tlv(&der).unwrap();
        let items = as_sequence(&top).unwrap();
        assert_eq!(as_octet_string(&items[0]).unwrap(), b"ab");
        assert_eq!(as_small_uint(&items[1]).unwrap(), 5);
        assert!(read_tlv(&der[..3]).is_none());
    }

    #[test]
    fn multi_byte_der_length_is_read_correctly() {
        let mut der = vec![0x04, 0x81, 0x80]; // OCTETSTRING, long-form length 0x80 = 128
        der.extend(std::iter::repeat(7u8).take(128));
        let tlv = read_tlv(&der).unwrap();
        assert_eq!(tlv.value.len(), 128);
        assert_eq!(tlv.consumed, der.len());
    }

    #[test]
    fn hmac_sha1_matches_rfc_2202_case_1() {
        let key = [0x0bu8; 20];
        let digest = hmac_sha1(&key, b"Hi There");
        assert_eq!(
            digest,
            [
                0xb6, 0x17, 0x31, 0x86, 0x55, 0x05, 0x72, 0x64, 0xe2, 0x8b, 0xc0, 0xb6, 0xfb, 0x37,
                0x8c, 0x8e, 0xf1, 0x46, 0xbe, 0x00,
            ]
        );
    }

    #[test]
    fn unwrap_der_rejects_unknown_scheme() {
        // SEQUENCE { SEQUENCE { OID 2a0304, NULL }, OCTETSTRING "x" } -- not a
        // scheme this importer understands.
        let der = [0x30, 0x0a, 0x30, 0x06, 0x06, 0x02, 0x2a, 0x03, 0x05, 0x00, 0x04, 0x01, b'x'];
        assert!(unwrap_der(&der, b"salt", b"").is_none());
    }

    #[test]
    fn missing_logins_json_is_an_empty_read_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let result = read(dir.path());
        assert!(result.unwrap().logins.is_empty());
    }
}

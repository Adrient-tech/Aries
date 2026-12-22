//! Aries' own (platform) WebAuthn authenticator.
//!
//! Credentials are ES256 (P-256) key pairs. The private scalar is stored in
//! the encrypted vault; this module only builds the WebAuthn byte structures
//! (authenticator data, "none" attestation, COSE key, assertion signature).
//!
//! Choices made on purpose:
//! * Attestation is always `none` and the AAGUID is all zeros, so a site
//!   learns nothing about the browser or the machine.
//! * Flags: user present (UP) and backup eligible (BE). User verification (UV)
//!   is never claimed, because Aries confirms presence with a prompt but does
//!   not verify the user. Sites that require UV must use a security key.
//! * The signature counter stays 0, as synced passkeys do, so two devices
//!   never disagree about it.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::PasswordError;
use crate::records::{Passkey, now_ms};

const FLAG_UP: u8 = 0x01;
const FLAG_AT: u8 = 0x40;
const FLAG_BE: u8 = 0x08;

/// DER prefix of a SubjectPublicKeyInfo for an uncompressed P-256 point.
const SPKI_P256_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
    0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// What `navigator.credentials.create()` needs back.
pub struct Created {
    pub credential_id: Vec<u8>,
    pub auth_data: Vec<u8>,
    pub attestation_object: Vec<u8>,
    /// SubjectPublicKeyInfo DER, for `getPublicKey()`.
    pub public_key_spki: Vec<u8>,
    /// COSE algorithm id (-7, ES256).
    pub public_key_algorithm: i32,
    /// The record to put in the vault.
    pub record: Passkey,
}

/// What `navigator.credentials.get()` needs back.
pub struct Asserted {
    pub credential_id: Vec<u8>,
    pub auth_data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user_handle: Vec<u8>,
}

/// Arguments of a registration.
pub struct CreateRequest<'a> {
    pub rp_id: &'a str,
    pub rp_name: &'a str,
    pub user_handle: &'a [u8],
    pub user_name: &'a str,
    pub display_name: &'a str,
}

/// Minimal CBOR writer: only what WebAuthn structures use.
pub(crate) mod cbor {
    fn head(out: &mut Vec<u8>, major: u8, value: u64) {
        let major = major << 5;
        if value < 24 {
            out.push(major | value as u8);
        } else if value <= 0xff {
            out.push(major | 24);
            out.push(value as u8);
        } else if value <= 0xffff {
            out.push(major | 25);
            out.extend_from_slice(&(value as u16).to_be_bytes());
        } else {
            out.push(major | 26);
            out.extend_from_slice(&(value as u32).to_be_bytes());
        }
    }
    pub fn uint(out: &mut Vec<u8>, value: u64) {
        head(out, 0, value);
    }
    /// A negative integer `-1 - n`.
    pub fn negative(out: &mut Vec<u8>, n: u64) {
        head(out, 1, n);
    }
    pub fn bytes(out: &mut Vec<u8>, data: &[u8]) {
        head(out, 2, data.len() as u64);
        out.extend_from_slice(data);
    }
    pub fn text(out: &mut Vec<u8>, data: &str) {
        head(out, 3, data.len() as u64);
        out.extend_from_slice(data.as_bytes());
    }
    pub fn map(out: &mut Vec<u8>, entries: u64) {
        head(out, 5, entries);
    }
}

fn signing_key(bytes: &[u8; 32]) -> Result<SigningKey, PasswordError> {
    SigningKey::from_bytes(bytes.into()).map_err(|_| PasswordError::Crypto)
}

fn public_point(key: &SigningKey) -> [u8; 65] {
    let point = key.verifying_key().to_encoded_point(false);
    let mut out = [0u8; 65];
    out.copy_from_slice(point.as_bytes());
    out
}

/// COSE_Key for ES256: {1: 2, 3: -7, -1: 1, -2: x, -3: y}.
fn cose_key(point: &[u8; 65]) -> Vec<u8> {
    let mut out = Vec::with_capacity(77);
    cbor::map(&mut out, 5);
    cbor::uint(&mut out, 1);
    cbor::uint(&mut out, 2); // kty: EC2
    cbor::uint(&mut out, 3);
    cbor::negative(&mut out, 6); // alg: -7 (ES256)
    cbor::negative(&mut out, 0); // crv key (-1)
    cbor::uint(&mut out, 1); // P-256
    cbor::negative(&mut out, 1); // x key (-2)
    cbor::bytes(&mut out, &point[1..33]);
    cbor::negative(&mut out, 2); // y key (-3)
    cbor::bytes(&mut out, &point[33..65]);
    out
}

fn rp_hash(rp_id: &str) -> [u8; 32] {
    Sha256::digest(rp_id.as_bytes()).into()
}

/// `{"fmt": "none", "attStmt": {}, "authData": h'...'}` as CBOR. Aries never
/// sends an attestation statement, so sites learn nothing about the device.
pub(crate) fn none_attestation(auth_data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(auth_data.len() + 40);
    cbor::map(&mut out, 3);
    cbor::text(&mut out, "fmt");
    cbor::text(&mut out, "none");
    cbor::text(&mut out, "attStmt");
    cbor::map(&mut out, 0);
    cbor::text(&mut out, "authData");
    cbor::bytes(&mut out, auth_data);
    out
}

/// SubjectPublicKeyInfo for the ES256 key inside attested credential data
/// (for `getPublicKey()` on a credential made by a security key). Looks for
/// the COSE `-2` (x) and `-3` (y) byte strings of 32 bytes each.
#[cfg_attr(not(feature = "usb-keys"), allow(dead_code))]
pub(crate) fn spki_from_auth_data(auth_data: &[u8]) -> Option<Vec<u8>> {
    // After rpIdHash(32) flags(1) counter(4) aaguid(16) idLen(2) id(n).
    let id_len = u16::from_be_bytes([*auth_data.get(53)?, *auth_data.get(54)?]) as usize;
    let cose = auth_data.get(55 + id_len..)?;
    // x: 0x21 0x58 0x20 <32>, y: 0x22 0x58 0x20 <32>
    let find = |label: u8| -> Option<&[u8]> {
        let at = cose.windows(3).position(|w| w == [label, 0x58, 0x20])?;
        cose.get(at + 3..at + 35)
    };
    let (x, y) = (find(0x21)?, find(0x22)?);
    let mut out = SPKI_P256_PREFIX.to_vec();
    out.push(0x04);
    out.extend_from_slice(x);
    out.extend_from_slice(y);
    Some(out)
}

/// Makes a new credential. The caller stores `record` in the vault.
pub fn make_credential(request: &CreateRequest<'_>) -> Result<Created, PasswordError> {
    if request.rp_id.is_empty() || request.user_handle.is_empty() || request.user_handle.len() > 64 {
        return Err(PasswordError::Invalid("bad relying party or user handle".into()));
    }
    // A fresh private key; retry in the (astronomically rare) case the bytes
    // fall outside the curve order.
    let mut scalar = Zeroizing::new([0u8; 32]);
    let key = loop {
        rand::rngs::OsRng.fill_bytes(&mut *scalar);
        if let Ok(key) = signing_key(&scalar) {
            break key;
        }
    };
    let mut credential_id = vec![0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut credential_id);

    let point = public_point(&key);
    let cose = cose_key(&point);

    let mut auth_data = Vec::with_capacity(37 + 16 + 2 + credential_id.len() + cose.len());
    auth_data.extend_from_slice(&rp_hash(request.rp_id));
    auth_data.push(FLAG_UP | FLAG_BE | FLAG_AT);
    auth_data.extend_from_slice(&0u32.to_be_bytes());
    auth_data.extend_from_slice(&[0u8; 16]); // AAGUID: none
    auth_data.extend_from_slice(&(credential_id.len() as u16).to_be_bytes());
    auth_data.extend_from_slice(&credential_id);
    auth_data.extend_from_slice(&cose);

    let attestation = none_attestation(&auth_data);

    let mut spki = SPKI_P256_PREFIX.to_vec();
    spki.extend_from_slice(&point);

    let now = now_ms();
    let record = Passkey {
        id: B64URL.encode(&credential_id),
        rp_id: request.rp_id.to_owned(),
        rp_name: request.rp_name.to_owned(),
        user_handle: B64URL.encode(request.user_handle),
        user_name: request.user_name.to_owned(),
        display_name: request.display_name.to_owned(),
        private_key: B64.encode(scalar.as_slice()),
        created_ms: now,
        modified_ms: now,
        last_used_ms: 0,
        deleted: false,
    };
    Ok(Created {
        credential_id,
        auth_data,
        attestation_object: attestation,
        public_key_spki: spki,
        public_key_algorithm: -7,
        record,
    })
}

/// Signs an assertion with `passkey` for the given clientDataJSON bytes.
pub fn assert_credential(passkey: &Passkey, client_data_json: &[u8]) -> Result<Asserted, PasswordError> {
    let scalar_bytes = Zeroizing::new(B64.decode(&passkey.private_key).map_err(|_| PasswordError::Corrupt)?);
    let scalar: Zeroizing<[u8; 32]> = Zeroizing::new(
        scalar_bytes.as_slice().try_into().map_err(|_| PasswordError::Corrupt)?,
    );
    let key = signing_key(&scalar)?;

    let mut auth_data = Vec::with_capacity(37);
    auth_data.extend_from_slice(&rp_hash(&passkey.rp_id));
    auth_data.push(FLAG_UP | FLAG_BE);
    auth_data.extend_from_slice(&0u32.to_be_bytes());

    let mut message = auth_data.clone();
    message.extend_from_slice(&Sha256::digest(client_data_json));
    let signature: Signature = key.sign(&message);

    Ok(Asserted {
        credential_id: B64URL.decode(&passkey.id).map_err(|_| PasswordError::Corrupt)?,
        auth_data,
        signature: signature.to_der().as_bytes().to_vec(),
        user_handle: B64URL.decode(&passkey.user_handle).map_err(|_| PasswordError::Corrupt)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{VerifyingKey, signature::Verifier};

    #[test]
    fn credential_verifies() {
        let request = CreateRequest {
            rp_id: "example.com",
            rp_name: "Example",
            user_handle: b"user-1",
            user_name: "a@example.com",
            display_name: "A",
        };
        let created = make_credential(&request).unwrap();
        assert_eq!(created.public_key_spki.len(), 26 + 65);
        assert_eq!(created.auth_data[32] & FLAG_AT, FLAG_AT);
        let client_data = br#"{"type":"webauthn.get"}"#;
        let asserted = assert_credential(&created.record, client_data).unwrap();
        let verifying =
            VerifyingKey::from_sec1_bytes(&created.public_key_spki[26..]).unwrap();
        let mut message = asserted.auth_data.clone();
        message.extend_from_slice(&Sha256::digest(client_data));
        let signature = Signature::from_der(&asserted.signature).unwrap();
        assert!(verifying.verify(&message, &signature).is_ok());
    }
}

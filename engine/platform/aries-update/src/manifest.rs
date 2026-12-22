//! The signed release manifest.
//!
//! A release publishes two files next to each other:
//!
//! * `manifest.json`: version, notes and one archive per target.
//! * `manifest.json.sig`: base64 of the 64-byte ed25519 signature over
//!   `"aries-update-manifest-v1\n"` followed by the exact bytes of
//!   `manifest.json`.
//!
//! The archive is a `.tar.gz` holding the `aries` binary at its top level and
//! an optional `resources/` folder. The manifest carries the archive's SHA-256
//! and a second ed25519 signature per archive (`signature` in each asset),
//! made over `"aries-update-package-v1\n<target>\n<version>\n<sha256>\n<size>"`.
//! Both signatures use the one release key built into the binary. The context
//! line keeps a signature made for one purpose (manifest, package, revocation
//! list, log list) from being accepted for another.
//!
//! The manifest also carries `expires` (unix seconds). A manifest past its
//! expiry is refused, which stops an attacker from replaying an old signed
//! manifest forever.

use base64::Engine as _;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub version: String,
    /// Short "what is new" lines shown after the update is installed.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Archives by Rust target triple, for example `x86_64-unknown-linux-gnu`.
    pub assets: BTreeMap<String, Asset>,
    /// Unix time (seconds) after which this manifest is no longer accepted.
    pub expires: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub url: String,
    /// Lower-case hex SHA-256 of the archive.
    pub sha256: String,
    pub size: u64,
    /// Base64 ed25519 signature over the package message (see the module
    /// documentation and [`package_message`]).
    pub signature: String,
}

pub const CONTEXT_MANIFEST: &str = "aries-update-manifest-v1";
pub const CONTEXT_PACKAGE: &str = "aries-update-package-v1";
/// Context for the pushed certificate revocation list.
pub const CONTEXT_CRLSET: &str = "aries-crlset-v1";
/// Context for the Certificate Transparency log list.
pub const CONTEXT_CT_LOGS: &str = "aries-ctlogs-v1";

/// Decodes a base64 ed25519 public key and checks that it is 32 bytes.
pub fn decode_public_key(public_key_b64: &str) -> Result<Vec<u8>, String> {
    let key = base64::engine::general_purpose::STANDARD
        .decode(public_key_b64.trim())
        .map_err(|_| "update public key is not base64".to_owned())?;
    if key.len() != 32 {
        return Err("update public key is not 32 bytes".to_owned());
    }
    Ok(key)
}

/// Verifies an ed25519 signature over `context`, a newline, then `bytes`.
pub fn verify_blob(
    context: &str,
    bytes: &[u8],
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<(), String> {
    let key = decode_public_key(public_key_b64)?;
    let signature = base64::engine::general_purpose::STANDARD
        .decode(signature_b64.trim())
        .map_err(|_| "signature is not base64".to_owned())?;
    let mut message = Vec::with_capacity(context.len() + 1 + bytes.len());
    message.extend_from_slice(context.as_bytes());
    message.push(b'\n');
    message.extend_from_slice(bytes);
    UnparsedPublicKey::new(&ED25519, &key)
        .verify(&message, &signature)
        .map_err(|_| "signature does not match".to_owned())
}

/// The text a package signature covers.
pub fn package_message(target: &str, version: &str, asset: &Asset) -> Vec<u8> {
    format!(
        "{target}\n{version}\n{}\n{}",
        asset.sha256.to_ascii_lowercase(),
        asset.size
    )
    .into_bytes()
}

/// Checks the per-package signature of `asset` for `target` and `version`.
pub fn verify_package(
    target: &str,
    version: &str,
    asset: &Asset,
    public_key_b64: &str,
) -> Result<(), String> {
    verify_blob(
        CONTEXT_PACKAGE,
        &package_message(target, version, asset),
        &asset.signature,
        public_key_b64,
    )
    .map_err(|_| "package signature does not match".to_owned())
}

/// Checks `signature_b64` over `manifest_bytes` with the 32-byte public key
/// `public_key_b64`, then parses the manifest and checks that it has not
/// expired at `now_secs` (unix time). Nothing is parsed before the signature
/// is good.
pub fn verify_and_parse(
    manifest_bytes: &[u8],
    signature_b64: &str,
    public_key_b64: &str,
    now_secs: u64,
) -> Result<Manifest, String> {
    verify_blob(CONTEXT_MANIFEST, manifest_bytes, signature_b64, public_key_b64)
        .map_err(|_| "update signature does not match".to_owned())?;
    let manifest: Manifest =
        serde_json::from_slice(manifest_bytes).map_err(|e| format!("bad manifest: {e}"))?;
    if parse_version(&manifest.version).is_none() {
        return Err("manifest version is not numeric".to_owned());
    }
    if manifest.expires <= now_secs {
        return Err("update manifest has expired".to_owned());
    }
    Ok(manifest)
}

/// `1.2.3` or `v1.2.3-beta` as numbers; the suffix after `-` or `+` is ignored.
pub fn parse_version(text: &str) -> Option<Vec<u64>> {
    let core = text.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// True when `candidate` is strictly newer than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parse_version(candidate), parse_version(current)) else {
        return false;
    };
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a > b
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1", "0.1.0"));
        assert!(!is_newer("junk", "0.1.0"));
    }

    fn signed(body: &[u8]) -> (String, String, ring::signature::Ed25519KeyPair) {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let engine = base64::engine::general_purpose::STANDARD;
        let public = engine.encode(pair.public_key().as_ref());
        let mut message = format!("{CONTEXT_MANIFEST}\n").into_bytes();
        message.extend_from_slice(body);
        let sig = engine.encode(pair.sign(&message).as_ref());
        (public, sig, pair)
    }

    #[test]
    fn verifies_signature() {
        let body = br#"{"version":"0.2.0","assets":{},"expires":2000}"#;
        let (public, sig, _) = signed(body);
        assert!(verify_and_parse(body, &sig, &public, 1000).is_ok());
        assert!(
            verify_and_parse(br#"{"version":"9.9.9","assets":{},"expires":2000}"#, &sig, &public, 1000)
                .is_err()
        );
    }

    #[test]
    fn refuses_expired_manifest() {
        let body = br#"{"version":"0.2.0","assets":{},"expires":2000}"#;
        let (public, sig, _) = signed(body);
        assert!(verify_and_parse(body, &sig, &public, 2000).is_err());
        assert!(verify_and_parse(body, &sig, &public, 5000).is_err());
    }

    #[test]
    fn signature_for_another_context_is_refused() {
        let body = b"payload";
        let (public, _, pair) = signed(body);
        let engine = base64::engine::general_purpose::STANDARD;
        let mut message = format!("{CONTEXT_CRLSET}\n").into_bytes();
        message.extend_from_slice(body);
        let sig = engine.encode(pair.sign(&message).as_ref());
        assert!(verify_blob(CONTEXT_CRLSET, body, &sig, &public).is_ok());
        assert!(verify_blob(CONTEXT_MANIFEST, body, &sig, &public).is_err());
    }

    #[test]
    fn verifies_package_signature() {
        let (public, _, pair) = signed(b"x");
        let engine = base64::engine::general_purpose::STANDARD;
        let mut asset = Asset {
            url: "https://example.test/a.tar.gz".to_owned(),
            sha256: "AB".repeat(32),
            size: 10,
            signature: String::new(),
        };
        let mut message = format!("{CONTEXT_PACKAGE}\n").into_bytes();
        message.extend_from_slice(&package_message("t", "0.2.0", &asset));
        asset.signature = engine.encode(pair.sign(&message).as_ref());
        assert!(verify_package("t", "0.2.0", &asset, &public).is_ok());
        assert!(verify_package("t", "0.2.1", &asset, &public).is_err());
        asset.size = 11;
        assert!(verify_package("t", "0.2.0", &asset, &public).is_err());
    }
}

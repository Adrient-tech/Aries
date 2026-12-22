//! A pushed revocation list in the style of Chrome's CRLSet: a compact list
//! of blocked public keys and revoked serial numbers that the browser
//! downloads regularly, instead of asking each CA at connection time.
//!
//! File format (`crlset.json`, signed by `crlset.json.sig`, see
//! `aries_update::manifest::CONTEXT_CRLSET`):
//!
//! ```json
//! {
//!   "version": 1,
//!   "sequence": 42,
//!   "issued": 1760000000,
//!   "expires": 1762592000,
//!   "blocked_spkis": ["<hex sha256 of a SubjectPublicKeyInfo>"],
//!   "revoked_serials": { "<hex sha256 of the issuer SPKI>": ["<hex serial>"] }
//! }
//! ```
//!
//! A certificate in the chain is refused when its own SPKI hash is in
//! `blocked_spkis`, or when its serial is listed under the SPKI hash of its
//! issuer. `sequence` only goes up: an older list never replaces a newer one.

use std::collections::{BTreeMap, HashMap, HashSet};

use ring::digest;
use serde::Deserialize;

use super::x509::Certificate;

#[derive(Deserialize)]
struct Raw {
    version: u32,
    sequence: u64,
    issued: u64,
    expires: u64,
    #[serde(default)]
    blocked_spkis: Vec<String>,
    #[serde(default)]
    revoked_serials: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Default)]
pub struct CrlSet {
    pub sequence: u64,
    pub issued: u64,
    pub expires: u64,
    blocked_spkis: HashSet<[u8; 32]>,
    revoked: HashMap<[u8; 32], HashSet<Vec<u8>>>,
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

fn hex_hash(text: &str) -> Option<[u8; 32]> {
    hex_decode(text)?.try_into().ok()
}

/// Strips leading zero bytes so serials compare as numbers.
fn normalise_serial(bytes: &[u8]) -> Vec<u8> {
    let skip = bytes.iter().take_while(|b| **b == 0).count().min(bytes.len().saturating_sub(1));
    bytes[skip..].to_vec()
}

pub fn spki_hash(spki: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, spki).as_ref());
    out
}

impl CrlSet {
    /// Parses a list. The caller has already verified the signature.
    pub fn parse(bytes: &[u8]) -> Result<CrlSet, String> {
        let raw: Raw = serde_json::from_slice(bytes).map_err(|e| format!("bad revocation list: {e}"))?;
        if raw.version != 1 {
            return Err("unsupported revocation list version".to_owned());
        }
        let blocked_spkis = raw
            .blocked_spkis
            .iter()
            .map(|h| hex_hash(h).ok_or_else(|| "bad blocked key hash".to_owned()))
            .collect::<Result<HashSet<_>, _>>()?;
        let mut revoked = HashMap::new();
        for (issuer, serials) in &raw.revoked_serials {
            let issuer = hex_hash(issuer).ok_or("bad issuer key hash")?;
            let set: &mut HashSet<Vec<u8>> = revoked.entry(issuer).or_default();
            for serial in serials {
                set.insert(normalise_serial(&hex_decode(serial).ok_or("bad serial number")?));
            }
        }
        Ok(CrlSet {
            sequence: raw.sequence,
            issued: raw.issued,
            expires: raw.expires,
            blocked_spkis,
            revoked,
        })
    }

    pub fn len(&self) -> usize {
        self.blocked_spkis.len() + self.revoked.values().map(HashSet::len).sum::<usize>()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns why a certificate in `chain` (leaf first) is revoked, if it is.
    pub fn find_revoked(&self, chain: &[Certificate<'_>]) -> Option<String> {
        for (index, cert) in chain.iter().enumerate() {
            if self.blocked_spkis.contains(&spki_hash(cert.key.spki)) {
                return Some(if index == 0 {
                    "the certificate's public key is blocked".to_owned()
                } else {
                    format!("the public key of chain certificate {index} is blocked")
                });
            }
            // The issuer is the certificate whose subject is this one's
            // issuer, normally the next one.
            let issuer = chain
                .get(index + 1)
                .filter(|c| c.subject == cert.issuer)
                .or_else(|| chain.iter().find(|c| c.subject == cert.issuer && c.der != cert.der));
            if let Some(issuer) = issuer
                && let Some(serials) = self.revoked.get(&spki_hash(issuer.key.spki))
                && serials.contains(cert.serial)
            {
                return Some(if index == 0 {
                    "the certificate's serial number is on the revocation list".to_owned()
                } else {
                    format!("chain certificate {index} is on the revocation list")
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::x509::test_support::cert;
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn serial_and_key_blocking() {
        let root_der = cert(&[9], "Root", "Inter", &[4u8; 65], &[]);
        let leaf_der = cert(&[0, 0x0a, 0x0b], "Inter", "Leaf", &[5u8; 65], &[]);
        let root = Certificate::parse(&root_der).unwrap();
        let leaf = Certificate::parse(&leaf_der).unwrap();
        let chain = [leaf.clone(), root.clone()];

        let by_serial = format!(
            r#"{{"version":1,"sequence":1,"issued":1,"expires":9,"revoked_serials":{{"{}":["0a0b"]}}}}"#,
            hex(&spki_hash(root.key.spki))
        );
        let set = CrlSet::parse(by_serial.as_bytes()).unwrap();
        assert!(set.find_revoked(&chain).is_some());

        let other_serial = by_serial.replace("0a0b", "0a0c");
        assert!(CrlSet::parse(other_serial.as_bytes()).unwrap().find_revoked(&chain).is_none());

        let by_key = format!(
            r#"{{"version":1,"sequence":1,"issued":1,"expires":9,"blocked_spkis":["{}"]}}"#,
            hex(&spki_hash(root.key.spki))
        );
        assert!(CrlSet::parse(by_key.as_bytes()).unwrap().find_revoked(&chain).is_some());
        assert!(CrlSet::parse(by_key.as_bytes()).unwrap().find_revoked(&chain[..1]).is_none());
    }

    #[test]
    fn rejects_bad_files() {
        assert!(CrlSet::parse(b"{}").is_err());
        assert!(CrlSet::parse(br#"{"version":2,"sequence":1,"issued":1,"expires":2}"#).is_err());
        assert!(
            CrlSet::parse(br#"{"version":1,"sequence":1,"issued":1,"expires":2,"blocked_spkis":["zz"]}"#)
                .is_err()
        );
    }
}

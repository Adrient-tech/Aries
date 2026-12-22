//! Just enough X.509 parsing for revocation and Certificate Transparency
//! checks. The TLS library has already validated the chain; this reads
//! fields out of it.

use ring::signature;

use super::der::{self, Tlv};

pub const OID_SCT_LIST: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0xd6, 0x79, 0x02, 0x04, 0x02];
pub const OID_PRECERT_POISON: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0xd6, 0x79, 0x02, 0x04, 0x03];
pub const OID_OCSP_SCT_LIST: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0xd6, 0x79, 0x02, 0x04, 0x05];
pub const OID_TLS_FEATURE: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x18];
pub const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
pub const OID_KP_OCSP_SIGNING: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x09];

const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const OID_RSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const OID_RSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
const OID_RSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];

#[derive(Clone, Copy, Debug)]
pub struct Extension<'a> {
    pub oid: &'a [u8],
    pub critical: bool,
    /// Content of the `extnValue` OCTET STRING.
    pub value: &'a [u8],
    /// The whole Extension item.
    pub full: &'a [u8],
}

/// A public key as found in a SubjectPublicKeyInfo.
#[derive(Clone, Copy, Debug)]
pub struct PublicKey<'a> {
    /// The whole SubjectPublicKeyInfo item.
    pub spki: &'a [u8],
    pub algorithm: &'a [u8],
    /// Curve OID for EC keys, empty otherwise.
    pub curve: &'a [u8],
    /// BIT STRING content without the unused-bits byte.
    pub key_bits: &'a [u8],
}

#[derive(Clone, Debug)]
pub struct Certificate<'a> {
    pub der: &'a [u8],
    /// The whole TBSCertificate item (what the signature covers).
    pub tbs: &'a [u8],
    /// Bytes of the TBSCertificate content that come before `[3] extensions`.
    pub tbs_before_extensions: &'a [u8],
    /// OID content of the signature algorithm.
    pub signature_algorithm: &'a [u8],
    pub signature: &'a [u8],
    /// INTEGER content, leading zeros removed.
    pub serial: &'a [u8],
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    pub not_before: u64,
    pub not_after: u64,
    pub key: PublicKey<'a>,
    pub extensions: Vec<Extension<'a>>,
}

fn parse_algorithm<'a>(item: &Tlv<'a>) -> Option<(&'a [u8], Option<Tlv<'a>>)> {
    let parts = der::children(item.content)?;
    let oid = parts.first().filter(|t| t.tag == der::OID)?.content;
    Some((oid, parts.get(1).copied()))
}

pub fn parse_public_key<'a>(spki: &Tlv<'a>) -> Option<PublicKey<'a>> {
    let parts = der::children(spki.content)?;
    let alg = parts.first().filter(|t| t.tag == der::SEQUENCE)?;
    let (algorithm, params) = parse_algorithm(alg)?;
    let bits = parts.get(1).filter(|t| t.tag == der::BIT_STRING)?;
    let key_bits = bits.content.get(1..)?;
    let curve: &'a [u8] = match params {
        Some(p) if p.tag == der::OID => p.content,
        _ => &[],
    };
    Some(PublicKey {
        spki: spki.full,
        algorithm,
        curve,
        key_bits,
    })
}

fn parse_extension<'a>(item: &Tlv<'a>) -> Option<Extension<'a>> {
    let parts = der::children(item.content)?;
    let oid = parts.first().filter(|t| t.tag == der::OID)?.content;
    let mut index = 1;
    let mut critical = false;
    if parts.get(index)?.tag == der::BOOLEAN {
        critical = parts[index].content.first().is_some_and(|b| *b != 0);
        index += 1;
    }
    let value = parts.get(index).filter(|t| t.tag == der::OCTET_STRING)?.content;
    Some(Extension {
        oid,
        critical,
        value,
        full: item.full,
    })
}

impl<'a> Certificate<'a> {
    pub fn parse(der_bytes: &'a [u8]) -> Option<Certificate<'a>> {
        let cert = der::read_exact(der_bytes, der::SEQUENCE)?;
        let parts = der::children(cert.content)?;
        let tbs = *parts.first().filter(|t| t.tag == der::SEQUENCE)?;
        let sig_alg = parts.get(1).filter(|t| t.tag == der::SEQUENCE)?;
        let sig_bits = parts.get(2).filter(|t| t.tag == der::BIT_STRING)?;
        let (signature_algorithm, _) = parse_algorithm(sig_alg)?;
        let signature = sig_bits.content.get(1..)?;

        let mut rest: &'a [u8] = tbs.content;
        let (mut item, after) = der::read(rest)?;
        rest = after;
        if item.tag == der::context(0) {
            let (serial_item, after) = der::read(rest)?; // version present: serial follows
            item = serial_item;
            rest = after;
        }
        if item.tag != der::INTEGER {
            return None;
        }
        let serial = der::integer_bytes(item.content);
        let mut fields = Vec::with_capacity(5);
        for _ in 0..5 {
            // signature algorithm, issuer, validity, subject, SPKI
            let (field, after) = der::read(rest)?;
            fields.push(field);
            rest = after;
        }
        let (issuer, validity, subject, spki) = (fields[1], fields[2], fields[3], fields[4]);
        if issuer.tag != der::SEQUENCE || subject.tag != der::SEQUENCE || validity.tag != der::SEQUENCE
        {
            return None;
        }
        let times = der::children(validity.content)?;
        let not_before = der::parse_time(times.first()?)?;
        let not_after = der::parse_time(times.get(1)?)?;
        let key = parse_public_key(&spki)?;

        let mut extensions = Vec::new();
        let mut before_len = tbs.content.len() - rest.len();
        while !rest.is_empty() {
            let (field, after) = der::read(rest)?;
            if field.tag == der::context(3) {
                let list = der::read_exact(field.content, der::SEQUENCE)?;
                for ext in der::children(list.content)? {
                    extensions.push(parse_extension(&ext)?);
                }
                break;
            }
            rest = after;
            before_len = tbs.content.len() - rest.len();
        }
        Some(Certificate {
            der: der_bytes,
            tbs: tbs.full,
            tbs_before_extensions: &tbs.content[..before_len],
            signature_algorithm,
            signature,
            serial,
            issuer: issuer.full,
            subject: subject.full,
            not_before,
            not_after,
            key,
            extensions,
        })
    }

    pub fn extension(&self, oid: &[u8]) -> Option<&Extension<'a>> {
        self.extensions.iter().find(|e| e.oid == oid)
    }

    /// The TBSCertificate with the named extensions taken out, as a
    /// Certificate Transparency log signs it for a precertificate.
    pub fn tbs_without_extensions(&self, remove: &[&[u8]]) -> Vec<u8> {
        let mut list = Vec::new();
        for ext in self.extensions.iter().filter(|e| !remove.contains(&e.oid)) {
            list.extend_from_slice(ext.full);
        }
        let mut content = self.tbs_before_extensions.to_vec();
        if !list.is_empty() {
            let seq = der::encode(der::SEQUENCE, &list);
            content.extend_from_slice(&der::encode(der::context(3), &seq));
        }
        der::encode(der::SEQUENCE, &content)
    }

    /// True when this certificate carries a valid signature from `issuer_key`.
    pub fn signed_by(&self, issuer_key: &PublicKey<'_>) -> bool {
        verify_signature(issuer_key, self.signature_algorithm, self.tbs, self.signature)
    }
}

/// Verifies `sig` over `message` with `key` using the signature algorithm OID
/// `algorithm`. Unknown algorithms never verify.
pub fn verify_signature(key: &PublicKey<'_>, algorithm: &[u8], message: &[u8], sig: &[u8]) -> bool {
    use signature::{
        ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA384_ASN1, ECDSA_P384_SHA256_ASN1,
        ECDSA_P384_SHA384_ASN1, ED25519, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA384,
        RSA_PKCS1_2048_8192_SHA512,
    };
    let verification: &'static dyn signature::VerificationAlgorithm =
        if key.algorithm == OID_EC_PUBLIC_KEY {
            let p256 = key.curve == OID_P256;
            let p384 = key.curve == OID_P384;
            if p256 && algorithm == OID_ECDSA_SHA256 {
                &ECDSA_P256_SHA256_ASN1
            } else if p256 && algorithm == OID_ECDSA_SHA384 {
                &ECDSA_P256_SHA384_ASN1
            } else if p384 && algorithm == OID_ECDSA_SHA256 {
                &ECDSA_P384_SHA256_ASN1
            } else if p384 && algorithm == OID_ECDSA_SHA384 {
                &ECDSA_P384_SHA384_ASN1
            } else {
                return false;
            }
        } else if key.algorithm == OID_RSA {
            if algorithm == OID_RSA_SHA256 {
                &RSA_PKCS1_2048_8192_SHA256
            } else if algorithm == OID_RSA_SHA384 {
                &RSA_PKCS1_2048_8192_SHA384
            } else if algorithm == OID_RSA_SHA512 {
                &RSA_PKCS1_2048_8192_SHA512
            } else {
                return false;
            }
        } else if key.algorithm == OID_ED25519 && algorithm == OID_ED25519 {
            &ED25519
        } else {
            return false;
        };
    signature::UnparsedPublicKey::new(verification, key.key_bits)
        .verify(message, sig)
        .is_ok()
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Builds small certificates for the unit tests.
    use super::super::der;

    pub fn name(common: &str) -> Vec<u8> {
        let cn_oid = der::encode(der::OID, &[0x55, 0x04, 0x03]);
        let value = der::encode(0x0c, common.as_bytes());
        let atv = der::encode(der::SEQUENCE, &[cn_oid, value].concat());
        let set = der::encode(0x31, &atv);
        der::encode(der::SEQUENCE, &set)
    }

    /// A certificate with an EC P-256 key `point` (65 bytes) and the given
    /// extension items. Not signed by anyone; the signature is a dummy.
    pub fn cert(serial: &[u8], issuer: &str, subject: &str, point: &[u8], exts: &[Vec<u8>]) -> Vec<u8> {
        let ecdsa256 = der::encode(der::OID, super::OID_ECDSA_SHA256);
        let sig_alg = der::encode(der::SEQUENCE, &ecdsa256);
        let validity = der::encode(
            der::SEQUENCE,
            &[
                der::encode(der::UTC_TIME, b"250101000000Z"),
                der::encode(der::UTC_TIME, b"250601000000Z"),
            ]
            .concat(),
        );
        let alg = der::encode(
            der::SEQUENCE,
            &[
                der::encode(der::OID, super::OID_EC_PUBLIC_KEY),
                der::encode(der::OID, super::OID_P256),
            ]
            .concat(),
        );
        let mut bits = vec![0u8];
        bits.extend_from_slice(point);
        let spki = der::encode(
            der::SEQUENCE,
            &[alg, der::encode(der::BIT_STRING, &bits)].concat(),
        );
        let mut tbs = Vec::new();
        tbs.extend(der::encode(der::context(0), &der::encode(der::INTEGER, &[2])));
        tbs.extend(der::encode(der::INTEGER, serial));
        tbs.extend(sig_alg.clone());
        tbs.extend(name(issuer));
        tbs.extend(validity);
        tbs.extend(name(subject));
        tbs.extend(spki);
        if !exts.is_empty() {
            let list = der::encode(der::SEQUENCE, &exts.concat());
            tbs.extend(der::encode(der::context(3), &list));
        }
        let tbs = der::encode(der::SEQUENCE, &tbs);
        der::encode(
            der::SEQUENCE,
            &[tbs, sig_alg, der::encode(der::BIT_STRING, &[0, 1, 2, 3])].concat(),
        )
    }

    pub fn extension(oid: &[u8], value: &[u8]) -> Vec<u8> {
        der::encode(
            der::SEQUENCE,
            &[der::encode(der::OID, oid), der::encode(der::OCTET_STRING, value)].concat(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    #[test]
    fn parses_fields_and_extensions() {
        let point = [4u8; 65];
        let ext = extension(OID_TLS_FEATURE, &[0x30, 0x03, 0x02, 0x01, 0x05]);
        let der_bytes = cert(&[0, 0x12, 0x34], "Issuer", "Leaf", &point, &[ext]);
        let cert = Certificate::parse(&der_bytes).unwrap();
        assert_eq!(cert.serial, &[0x12, 0x34]);
        assert_eq!(cert.key.key_bits, &point);
        assert_eq!(cert.key.curve, OID_P256);
        assert_eq!(cert.not_before, 1_735_689_600);
        assert!(cert.extension(OID_TLS_FEATURE).is_some());
        assert_ne!(cert.issuer, cert.subject);
    }

    #[test]
    fn tbs_without_extension_drops_only_that_extension() {
        let point = [4u8; 65];
        let keep = extension(OID_TLS_FEATURE, &[0x30, 0x03, 0x02, 0x01, 0x05]);
        let drop = extension(OID_SCT_LIST, &[0x04, 0x00]);
        let with = cert(&[1], "I", "L", &point, &[keep.clone(), drop]);
        let without = cert(&[1], "I", "L", &point, &[keep]);
        let a = Certificate::parse(&with).unwrap();
        let b = Certificate::parse(&without).unwrap();
        assert_eq!(a.tbs_without_extensions(&[OID_SCT_LIST]), b.tbs);
    }
}

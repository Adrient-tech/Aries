//! OCSP stapling: read the response the server stapled to the handshake,
//! check it, and report whether it says the leaf certificate is revoked.
//!
//! A staple that cannot be verified (bad signature, wrong certificate, out
//! of date, damaged) says nothing and is ignored, because only the issuer or
//! its delegate can produce a verifiable "revoked" answer. A verified
//! `revoked` answer is final.

use ring::digest;

use super::der::{self, Tlv};
use super::x509::{self, Certificate};

const OID_BASIC_OCSP: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01, 0x01];
const OID_SHA1: &[u8] = &[0x2b, 0x0e, 0x03, 0x02, 0x1a];
const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];

/// Allowed clock difference between the server's clock and ours.
const SKEW_SECS: u64 = 300;
/// A staple without `nextUpdate` is trusted for this long after `thisUpdate`.
const NO_NEXT_UPDATE_MAX_AGE: u64 = 7 * 86_400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Good,
    Revoked,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Staple {
    /// A verified answer about the leaf. `scts` is the SCT list carried in
    /// the response's extensions, when there is one.
    Answer { status: Status, scts: Option<Vec<u8>> },
    /// Not usable; the reason is for logs.
    Ignored(&'static str),
}

fn hash(algorithm: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let alg = if algorithm == OID_SHA1 {
        &digest::SHA1_FOR_LEGACY_USE_ONLY
    } else if algorithm == OID_SHA256 {
        &digest::SHA256
    } else {
        return None;
    };
    Some(digest::digest(alg, data).as_ref().to_vec())
}

struct Single {
    status: Status,
    this_update: u64,
    next_update: Option<u64>,
    scts: Option<Vec<u8>>,
    cert_id_matches: bool,
}

fn parse_single(item: &Tlv<'_>, leaf: &Certificate<'_>, issuer: &Certificate<'_>) -> Option<Single> {
    let parts = der::children(item.content)?;
    let cert_id = parts.first().filter(|t| t.tag == der::SEQUENCE)?;
    let id_parts = der::children(cert_id.content)?;
    let alg_seq = id_parts.first().filter(|t| t.tag == der::SEQUENCE)?;
    let alg_oid = der::children(alg_seq.content)?
        .first()
        .filter(|t| t.tag == der::OID)?
        .content;
    let name_hash = id_parts.get(1).filter(|t| t.tag == der::OCTET_STRING)?.content;
    let key_hash = id_parts.get(2).filter(|t| t.tag == der::OCTET_STRING)?.content;
    let serial = id_parts.get(3).filter(|t| t.tag == der::INTEGER)?;
    let cert_id_matches = der::integer_bytes(serial.content) == leaf.serial
        && hash(alg_oid, leaf.issuer).as_deref() == Some(name_hash)
        && hash(alg_oid, issuer.key.key_bits).as_deref() == Some(key_hash);

    let status_item = parts.get(1)?;
    let status = match status_item.tag {
        t if t == der::context_primitive(0) => Status::Good,
        t if t == der::context(1) => Status::Revoked,
        t if t == der::context_primitive(2) => Status::Unknown,
        _ => return None,
    };
    let this_update = der::parse_time(parts.get(2)?)?;
    let mut next_update = None;
    let mut scts = None;
    for extra in parts.iter().skip(3) {
        if extra.tag == der::context(0) {
            let (time, _) = der::read(extra.content)?;
            next_update = Some(der::parse_time(&time)?);
        } else if extra.tag == der::context(1) {
            let list = der::read_exact(extra.content, der::SEQUENCE)?;
            for ext in der::children(list.content)? {
                let parts = der::children(ext.content)?;
                let oid = parts.first().filter(|t| t.tag == der::OID)?.content;
                if oid == x509::OID_OCSP_SCT_LIST {
                    let value = parts.last().filter(|t| t.tag == der::OCTET_STRING)?;
                    scts = Some(value.content.to_vec());
                }
            }
        }
    }
    Some(Single {
        status,
        this_update,
        next_update,
        scts,
        cert_id_matches,
    })
}

/// Checks a stapled OCSP response about `leaf`, whose issuer is `issuer`,
/// at unix time `now`.
pub fn check_staple(staple: &[u8], leaf: &Certificate<'_>, issuer: &Certificate<'_>, now: u64) -> Staple {
    check_inner(staple, leaf, issuer, now).unwrap_or(Staple::Ignored("malformed OCSP response"))
}

fn check_inner(staple: &[u8], leaf: &Certificate<'_>, issuer: &Certificate<'_>, now: u64) -> Option<Staple> {
    let response = der::read_exact(staple, der::SEQUENCE)?;
    let parts = der::children(response.content)?;
    let status = parts.first().filter(|t| t.tag == der::ENUMERATED)?;
    if status.content != [0] {
        return Some(Staple::Ignored("OCSP responder did not answer successfully"));
    }
    let bytes_wrap = parts.get(1).filter(|t| t.tag == der::context(0))?;
    let response_bytes = der::read_exact(bytes_wrap.content, der::SEQUENCE)?;
    let rb = der::children(response_bytes.content)?;
    if rb.first().filter(|t| t.tag == der::OID)?.content != OID_BASIC_OCSP {
        return Some(Staple::Ignored("unsupported OCSP response type"));
    }
    let basic = der::read_exact(rb.get(1).filter(|t| t.tag == der::OCTET_STRING)?.content, der::SEQUENCE)?;
    let bp = der::children(basic.content)?;
    let tbs = bp.first().filter(|t| t.tag == der::SEQUENCE)?;
    let sig_alg = bp.get(1).filter(|t| t.tag == der::SEQUENCE)?;
    let sig_oid = der::children(sig_alg.content)?
        .first()
        .filter(|t| t.tag == der::OID)?
        .content;
    let signature = bp.get(2).filter(|t| t.tag == der::BIT_STRING)?.content.get(1..)?;
    let certs = bp.get(3).filter(|t| t.tag == der::context(0));

    // Who signed it: the issuer, or a responder certificate the issuer signed
    // for OCSP signing and the response carries.
    let mut verified = x509::verify_signature(&issuer.key, sig_oid, tbs.full, signature);
    if !verified && let Some(wrapper) = certs {
        let list = der::read_exact(wrapper.content, der::SEQUENCE)?;
        for item in der::children(list.content)? {
            let Some(responder) = Certificate::parse(item.full) else {
                continue;
            };
            let may_sign = responder
                .extension(x509::OID_EXT_KEY_USAGE)
                .is_some_and(|e| contains_oid(e.value, x509::OID_KP_OCSP_SIGNING));
            if may_sign
                && responder.not_before <= now + SKEW_SECS
                && responder.not_after >= now.saturating_sub(SKEW_SECS)
                && responder.signed_by(&issuer.key)
                && x509::verify_signature(&responder.key, sig_oid, tbs.full, signature)
            {
                verified = true;
                break;
            }
        }
    }
    if !verified {
        return Some(Staple::Ignored("OCSP response signature does not verify"));
    }

    let data = der::children(tbs.content)?;
    let mut index = 0;
    if data.get(index)?.tag == der::context(0) {
        index += 1; // version
    }
    index += 1; // responderID
    data.get(index)?; // producedAt
    index += 1;
    let responses = data.get(index).filter(|t| t.tag == der::SEQUENCE)?;
    for single in der::children(responses.content)? {
        let Some(single) = parse_single(&single, leaf, issuer) else {
            continue;
        };
        if !single.cert_id_matches {
            continue;
        }
        if single.this_update > now + SKEW_SECS {
            return Some(Staple::Ignored("OCSP response is dated in the future"));
        }
        let fresh = match single.next_update {
            Some(next) => next + SKEW_SECS >= now && next >= single.this_update,
            None => now <= single.this_update + NO_NEXT_UPDATE_MAX_AGE,
        };
        if !fresh {
            return Some(Staple::Ignored("OCSP response is out of date"));
        }
        return Some(Staple::Answer {
            status: single.status,
            scts: single.scts,
        });
    }
    Some(Staple::Ignored("OCSP response is not about this certificate"))
}

/// True when the DER-encoded SEQUENCE OF OID in `value` lists `oid`.
fn contains_oid(value: &[u8], oid: &[u8]) -> bool {
    der::read_exact(value, der::SEQUENCE)
        .and_then(|seq| der::children(seq.content))
        .is_some_and(|items| items.iter().any(|i| i.tag == der::OID && i.content == oid))
}

/// True when the certificate has the TLS Feature extension asking for
/// `status_request` (OCSP "must staple").
pub fn requires_staple(leaf: &Certificate<'_>) -> bool {
    leaf.extension(x509::OID_TLS_FEATURE)
        .and_then(|e| der::read_exact(e.value, der::SEQUENCE))
        .and_then(|seq| der::children(seq.content))
        .is_some_and(|items| items.iter().any(|i| i.tag == der::INTEGER && i.content == [5]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_is_ignored_not_trusted() {
        let leaf_der = x509::test_support::cert(&[1], "I", "L", &[4u8; 65], &[]);
        let issuer_der = x509::test_support::cert(&[2], "R", "I", &[4u8; 65], &[]);
        let leaf = Certificate::parse(&leaf_der).unwrap();
        let issuer = Certificate::parse(&issuer_der).unwrap();
        assert!(matches!(check_staple(b"junk", &leaf, &issuer, 1), Staple::Ignored(_)));
        // A well-formed envelope with an unsuccessful status.
        let wrapper = der::encode(der::SEQUENCE, &der::encode(der::ENUMERATED, &[1]));
        assert!(matches!(check_staple(&wrapper, &leaf, &issuer, 1), Staple::Ignored(_)));
    }

    #[test]
    fn must_staple_detection() {
        let ext = x509::test_support::extension(x509::OID_TLS_FEATURE, &[0x30, 0x03, 0x02, 0x01, 0x05]);
        let with = x509::test_support::cert(&[1], "I", "L", &[4u8; 65], &[ext]);
        let without = x509::test_support::cert(&[1], "I", "L", &[4u8; 65], &[]);
        assert!(requires_staple(&Certificate::parse(&with).unwrap()));
        assert!(!requires_staple(&Certificate::parse(&without).unwrap()));
    }
}

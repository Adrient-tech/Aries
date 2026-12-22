//! Certificate Transparency: a publicly trusted certificate issued after
//! April 2018 must carry signed certificate timestamps (SCTs) from enough
//! known logs. SCTs can arrive embedded in the certificate, as a TLS
//! extension, or inside a stapled OCSP response.
//!
//! The log list ships with the build (`data/ct_log_list.json`, made by
//! `scripts/release/gen-security-data.py`) and can be replaced by a newer
//! list signed with the release key.

use std::collections::{HashMap, HashSet};

use ring::{digest, signature};
use serde::Deserialize;

use super::der;
use super::x509::{self, Certificate};

/// Certificates issued before this (2018-04-30 00:00 UTC) are exempt.
pub const ENFORCE_AFTER: u64 = 1_525_046_400;
/// Chrome stops enforcing when its log list is older than this.
const MAX_LIST_AGE_SECS: u64 = 70 * 86_400;
/// Longest certificate lifetime that needs only two SCTs.
const SHORT_LIFETIME_SECS: u64 = 180 * 86_400;
/// SCT timestamps may be this far ahead of our clock.
const FUTURE_SKEW_MS: u64 = 5 * 60 * 1000;

static SHIPPED_LIST: &str = include_str!("../../data/ct_log_list.json");

#[derive(Deserialize)]
struct RawList {
    #[serde(default)]
    log_list_timestamp: String,
    logs: Vec<RawLog>,
}

#[derive(Deserialize)]
struct RawLog {
    id: String,
    key: String,
    operator: String,
    state: String,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    not_after_start: Option<String>,
    #[serde(default)]
    not_after_end: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogState {
    /// Accepts and counts new SCTs.
    Active,
    /// Counts only SCTs issued before `since`.
    Retired,
}

#[derive(Debug, Clone)]
struct Log {
    spki: Vec<u8>,
    operator: String,
    state: LogState,
    /// Unix milliseconds of the last state change.
    since_ms: u64,
    /// Certificates must expire inside this window (unix seconds).
    interval: Option<(u64, u64)>,
}

#[derive(Debug, Clone, Default)]
pub struct LogList {
    /// Unix seconds of the list itself.
    pub timestamp: u64,
    logs: HashMap<[u8; 32], Log>,
}

fn b64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()
}

impl LogList {
    pub fn parse(bytes: &[u8]) -> Result<LogList, String> {
        let raw: RawList = serde_json::from_slice(bytes).map_err(|e| format!("bad log list: {e}"))?;
        let timestamp = der::parse_rfc3339(&raw.log_list_timestamp).ok_or("log list has no valid timestamp")?;
        let mut logs = HashMap::new();
        for log in raw.logs {
            let id: [u8; 32] = b64(&log.id)
                .and_then(|v| v.try_into().ok())
                .ok_or("bad log id")?;
            let state = match log.state.as_str() {
                "usable" | "qualified" | "readonly" => LogState::Active,
                "retired" => LogState::Retired,
                _ => continue,
            };
            let interval = match (&log.not_after_start, &log.not_after_end) {
                (Some(a), Some(b)) => Some((
                    der::parse_rfc3339(a).ok_or("bad log interval")?,
                    der::parse_rfc3339(b).ok_or("bad log interval")?,
                )),
                _ => None,
            };
            logs.insert(
                id,
                Log {
                    spki: b64(&log.key).ok_or("bad log key")?,
                    operator: log.operator,
                    state,
                    since_ms: log
                        .since
                        .as_deref()
                        .and_then(der::parse_rfc3339)
                        .map_or(0, |s| s * 1000),
                    interval,
                },
            );
        }
        Ok(LogList { timestamp, logs })
    }

    /// The list that ships with this build.
    pub fn shipped() -> LogList {
        LogList::parse(SHIPPED_LIST.as_bytes()).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }

    /// Enforcement stops when the list is too old to be trusted to name the
    /// current logs.
    pub fn is_stale(&self, now: u64) -> bool {
        now.saturating_sub(self.timestamp) > MAX_LIST_AGE_SECS
    }
}

#[derive(Debug, Clone)]
pub struct Sct {
    pub log_id: [u8; 32],
    pub timestamp_ms: u64,
    extensions: Vec<u8>,
    hash_alg: u8,
    sig_alg: u8,
    signature: Vec<u8>,
}

/// Where an SCT came from; it decides what the log signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Embedded,
    /// TLS extension or OCSP response: the log signed the final certificate.
    Delivered,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let head = self.0.get(..n)?;
        self.0 = &self.0[n..];
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<usize> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64::from_be_bytes(b.try_into().unwrap()))
    }
}

/// Parses a TLS-encoded `SignedCertificateTimestampList`. Entries that
/// cannot be parsed are skipped.
pub fn parse_sct_list(list: &[u8]) -> Vec<Sct> {
    let mut out = Vec::new();
    let mut outer = Reader(list);
    let Some(total) = outer.u16() else {
        return out;
    };
    let Some(body) = outer.take(total) else {
        return out;
    };
    let mut body = Reader(body);
    while let Some(len) = body.u16() {
        let Some(entry) = body.take(len) else { break };
        let mut r = Reader(entry);
        let parsed = (|| {
            if r.u8()? != 0 {
                return None; // only v1 SCTs exist
            }
            let log_id: [u8; 32] = r.take(32)?.try_into().ok()?;
            let timestamp_ms = r.u64()?;
            let ext_len = r.u16()?;
            let extensions = r.take(ext_len)?.to_vec();
            let hash_alg = r.u8()?;
            let sig_alg = r.u8()?;
            let sig_len = r.u16()?;
            let signature = r.take(sig_len)?.to_vec();
            Some(Sct {
                log_id,
                timestamp_ms,
                extensions,
                hash_alg,
                sig_alg,
                signature,
            })
        })();
        if let Some(sct) = parsed {
            out.push(sct);
        }
    }
    out
}

/// The SCT list inside an extension value is wrapped in an OCTET STRING.
pub fn unwrap_extension_list(value: &[u8]) -> &[u8] {
    der::read_exact(value, der::OCTET_STRING).map_or(value, |t| t.content)
}

fn push_u24(out: &mut Vec<u8>, len: usize) {
    out.extend_from_slice(&(len as u32).to_be_bytes()[1..]);
}

/// The bytes a log signed for this SCT.
fn signed_data(
    sct: &Sct,
    source: Source,
    leaf: &Certificate<'_>,
    issuer: Option<&Certificate<'_>>,
) -> Option<Vec<u8>> {
    let mut out = vec![0u8, 0u8]; // sct version v1, signature type certificate_timestamp
    out.extend_from_slice(&sct.timestamp_ms.to_be_bytes());
    match source {
        Source::Delivered => {
            out.extend_from_slice(&0u16.to_be_bytes()); // x509_entry
            push_u24(&mut out, leaf.der.len());
            out.extend_from_slice(leaf.der);
        }
        Source::Embedded => {
            out.extend_from_slice(&1u16.to_be_bytes()); // precert_entry
            let issuer = issuer?;
            out.extend_from_slice(digest::digest(&digest::SHA256, issuer.key.spki).as_ref());
            let tbs = leaf.tbs_without_extensions(&[x509::OID_SCT_LIST, x509::OID_PRECERT_POISON]);
            push_u24(&mut out, tbs.len());
            out.extend_from_slice(&tbs);
        }
    }
    out.extend_from_slice(&(sct.extensions.len() as u16).to_be_bytes());
    out.extend_from_slice(&sct.extensions);
    Some(out)
}

fn verify_sct_signature(log: &Log, sct: &Sct, data: &[u8]) -> bool {
    let Some(spki) = der::read_exact(&log.spki, der::SEQUENCE) else {
        return false;
    };
    let Some(key) = x509::parse_public_key(&spki) else {
        return false;
    };
    // hash 4 = SHA-256; signature 3 = ECDSA, 1 = RSA.
    if sct.hash_alg != 4 {
        return false;
    }
    let algorithm: &'static dyn signature::VerificationAlgorithm = match sct.sig_alg {
        3 => &signature::ECDSA_P256_SHA256_ASN1,
        1 => &signature::RSA_PKCS1_2048_8192_SHA256,
        _ => return false,
    };
    signature::UnparsedPublicKey::new(algorithm, key.key_bits)
        .verify(data, &sct.signature)
        .is_ok()
}

/// Everything the checker needs about one handshake.
pub struct Evidence<'a> {
    pub leaf: &'a Certificate<'a>,
    pub issuer: Option<&'a Certificate<'a>>,
    /// Raw TLS-encoded list from the `signed_certificate_timestamp` extension.
    pub tls_extension_scts: Option<&'a [u8]>,
    /// Raw list taken from a verified stapled OCSP response.
    pub ocsp_scts: Option<&'a [u8]>,
}

/// Checks the SCT policy. `Ok(count)` carries the number of valid SCTs.
pub fn check(list: &LogList, evidence: &Evidence<'_>, now: u64) -> Result<usize, String> {
    let leaf = evidence.leaf;
    let mut candidates: Vec<(Sct, Source)> = Vec::new();
    if let Some(ext) = leaf.extension(x509::OID_SCT_LIST) {
        candidates.extend(parse_sct_list(unwrap_extension_list(ext.value)).into_iter().map(|s| (s, Source::Embedded)));
    }
    if let Some(raw) = evidence.tls_extension_scts {
        candidates.extend(parse_sct_list(raw).into_iter().map(|s| (s, Source::Delivered)));
    }
    if let Some(raw) = evidence.ocsp_scts {
        candidates.extend(parse_sct_list(unwrap_extension_list(raw)).into_iter().map(|s| (s, Source::Delivered)));
    }
    if candidates.is_empty() {
        return Err("the certificate has no Certificate Transparency timestamps".to_owned());
    }

    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut operators: HashSet<&str> = HashSet::new();
    let mut valid = 0usize;
    for (sct, source) in &candidates {
        let Some(log) = list.logs.get(&sct.log_id) else {
            continue;
        };
        if seen.contains(&sct.log_id) {
            continue;
        }
        if sct.timestamp_ms > now * 1000 + FUTURE_SKEW_MS {
            continue;
        }
        if log.state == LogState::Retired && sct.timestamp_ms >= log.since_ms {
            continue;
        }
        if let Some((start, end)) = log.interval
            && !(start <= leaf.not_after && leaf.not_after < end)
        {
            continue;
        }
        let Some(data) = signed_data(sct, *source, leaf, evidence.issuer) else {
            continue;
        };
        if !verify_sct_signature(log, sct, &data) {
            continue;
        }
        seen.insert(sct.log_id);
        operators.insert(log.operator.as_str());
        valid += 1;
    }

    let lifetime = leaf.not_after.saturating_sub(leaf.not_before);
    let required = if lifetime <= SHORT_LIFETIME_SECS { 2 } else { 3 };
    if valid < required {
        return Err(format!(
            "the certificate has {valid} valid Certificate Transparency timestamps; {required} are required"
        ));
    }
    if operators.len() < 2 {
        return Err("the Certificate Transparency timestamps come from a single log operator".to_owned());
    }
    Ok(valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_list_parses() {
        let list = LogList::shipped();
        assert!(!list.is_empty());
        assert!(list.timestamp > ENFORCE_AFTER);
    }

    #[test]
    fn sct_list_round_trip() {
        let mut sct = vec![0u8];
        sct.extend_from_slice(&[7u8; 32]);
        sct.extend_from_slice(&1234u64.to_be_bytes());
        sct.extend_from_slice(&0u16.to_be_bytes());
        sct.extend_from_slice(&[4, 3]);
        sct.extend_from_slice(&3u16.to_be_bytes());
        sct.extend_from_slice(&[1, 2, 3]);
        let mut list = Vec::new();
        list.extend_from_slice(&((sct.len() + 2) as u16).to_be_bytes());
        list.extend_from_slice(&(sct.len() as u16).to_be_bytes());
        list.extend_from_slice(&sct);
        let parsed = parse_sct_list(&list);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].log_id, [7u8; 32]);
        assert_eq!(parsed[0].timestamp_ms, 1234);
        assert!(parse_sct_list(&list[..10]).is_empty());
    }

    #[test]
    fn certificate_without_scts_is_refused() {
        let der_bytes = x509::test_support::cert(&[1], "I", "L", &[4u8; 65], &[]);
        let leaf = Certificate::parse(&der_bytes).unwrap();
        let evidence = Evidence {
            leaf: &leaf,
            issuer: None,
            tls_extension_scts: None,
            ocsp_scts: None,
        };
        assert!(check(&LogList::shipped(), &evidence, 1_760_000_000).is_err());
    }

    #[test]
    fn list_age_limit() {
        let list = LogList { timestamp: 1_000_000, logs: HashMap::new() };
        assert!(!list.is_stale(1_000_000 + 69 * 86_400));
        assert!(list.is_stale(1_000_000 + 71 * 86_400));
    }
}

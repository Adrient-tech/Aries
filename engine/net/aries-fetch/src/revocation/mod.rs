//! Certificate revocation and transparency checks for TLS handshakes.
//!
//! The TLS library (libcurl with AWS-LC) validates the chain. This module
//! adds the checks a browser layers on top, from evidence the handshake
//! hook hands over in a [`HandshakeEvidence`]:
//!
//! 1. A pushed revocation list ([`crlset`]): blocked public keys and revoked
//!    serial numbers for the leaf and every intermediate. The list is
//!    downloaded from the URL in settings and must carry a signature made
//!    with the release key.
//! 2. OCSP stapling ([`ocsp`]): a verified stapled "revoked" answer fails the
//!    handshake, and a certificate marked "must staple" fails without a good
//!    staple.
//! 3. Certificate Transparency ([`ct`]): publicly trusted certificates issued
//!    after 30 April 2018 need valid SCTs from known logs.
//!
//! Nothing here opens a connection while a page loads. The only network use
//! is the background refresh of the two lists (see [`start`]).
//!
//! Wiring into the handshake is described in
//! `.agents/design/H3-update-revocation.md`.

pub mod crlset;
pub mod ct;
pub mod der;
pub mod ocsp;
pub mod x509;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;

use crlset::CrlSet;
use ct::LogList;
use x509::Certificate;

/// What the TLS hook saw during one handshake.
pub struct HandshakeEvidence<'a> {
    /// Certificates as the server sent them, DER, leaf first.
    pub chain: &'a [&'a [u8]],
    /// The stapled OCSP response, when the server sent one.
    pub stapled_ocsp: Option<&'a [u8]>,
    /// The TLS-encoded SCT list from the `signed_certificate_timestamp`
    /// extension, when the server sent one.
    pub tls_extension_scts: Option<&'a [u8]>,
    /// False when the chain ends in a trust anchor the user added (a private
    /// CA). Certificate Transparency applies to public certificates only.
    pub publicly_trusted: bool,
}

/// Why a handshake must fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// Listed on the pushed revocation list.
    Revoked(String),
    /// A verified stapled OCSP response says the certificate is revoked.
    StapledRevoked,
    /// The certificate demands a stapled response and none that verifies came.
    MissingStaple,
    /// Not enough valid Certificate Transparency timestamps.
    Transparency(String),
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Revoked(why) => write!(f, "certificate revoked: {why}"),
            Self::StapledRevoked => f.write_str("certificate revoked (stapled OCSP response)"),
            Self::MissingStaple => {
                f.write_str("certificate requires a stapled OCSP response and none was valid")
            }
            Self::Transparency(why) => write!(f, "certificate transparency: {why}"),
        }
    }
}

impl std::error::Error for Rejection {}

/// What a passing handshake learned, for logs and diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    /// A verified stapled OCSP response said "good".
    pub ocsp_good: bool,
    /// Number of valid SCTs, when Certificate Transparency was enforced.
    pub valid_scts: Option<usize>,
    /// Checks that did not apply or could not run, and why.
    pub skipped: Vec<&'static str>,
}

/// The revocation lists in force and the rules that use them.
pub struct RevocationPolicy {
    crlset: RwLock<Option<Arc<CrlSet>>>,
    log_list: RwLock<Arc<LogList>>,
    public_key: Option<String>,
}

impl RevocationPolicy {
    /// A policy with the shipped log list, no revocation list yet, and the
    /// compiled-in release key as the only accepted signer for updates.
    pub fn new(public_key: Option<String>) -> Self {
        Self {
            crlset: RwLock::new(None),
            log_list: RwLock::new(Arc::new(LogList::shipped())),
            public_key,
        }
    }

    /// Checks one handshake at unix time `now`.
    pub fn check_handshake(
        &self,
        evidence: &HandshakeEvidence<'_>,
        now: u64,
    ) -> Result<Verdict, Rejection> {
        let mut verdict = Verdict::default();
        let chain: Vec<Certificate<'_>> = evidence
            .chain
            .iter()
            .filter_map(|der| Certificate::parse(der))
            .collect();
        // The chain was validated by the TLS library, so a certificate this
        // reader cannot parse is a reader gap, not an attack. Say so and go on.
        if chain.len() != evidence.chain.len() || chain.is_empty() {
            verdict.skipped.push("some certificates could not be read");
        }
        let Some(leaf) = chain.first().filter(|first| first.der == evidence.chain[0]) else {
            verdict.skipped.push("the leaf certificate could not be read");
            return Ok(verdict);
        };

        if let Some(list) = self.crlset.read().clone()
            && let Some(why) = list.find_revoked(&chain)
        {
            return Err(Rejection::Revoked(why));
        }

        let issuer = chain
            .iter()
            .skip(1)
            .find(|c| c.subject == leaf.issuer && c.der != leaf.der);

        let mut ocsp_scts: Option<Vec<u8>> = None;
        match (evidence.stapled_ocsp, issuer) {
            (Some(staple), Some(issuer)) => match ocsp::check_staple(staple, leaf, issuer, now) {
                ocsp::Staple::Answer { status: ocsp::Status::Revoked, .. } => {
                    return Err(Rejection::StapledRevoked);
                }
                ocsp::Staple::Answer { status: ocsp::Status::Good, scts } => {
                    verdict.ocsp_good = true;
                    ocsp_scts = scts;
                }
                ocsp::Staple::Answer { .. } | ocsp::Staple::Ignored(_) => {
                    verdict.skipped.push("stapled OCSP response was not usable");
                }
            },
            (Some(_), None) => verdict.skipped.push("no issuer in the chain to check the staple"),
            (None, _) => {}
        }
        if ocsp::requires_staple(leaf) && !verdict.ocsp_good {
            return Err(Rejection::MissingStaple);
        }

        if !evidence.publicly_trusted {
            verdict.skipped.push("transparency: private trust anchor");
        } else if leaf.not_before < ct::ENFORCE_AFTER {
            verdict.skipped.push("transparency: issued before 30 April 2018");
        } else {
            let list = self.log_list.read().clone();
            if list.is_empty() {
                verdict.skipped.push("transparency: no log list");
            } else if list.is_stale(now) {
                tracing::warn!("Certificate Transparency log list is out of date; not enforcing");
                verdict.skipped.push("transparency: log list is out of date");
            } else {
                let ct_evidence = ct::Evidence {
                    leaf,
                    issuer,
                    tls_extension_scts: evidence.tls_extension_scts,
                    ocsp_scts: ocsp_scts.as_deref(),
                };
                match ct::check(&list, &ct_evidence, now) {
                    Ok(count) => verdict.valid_scts = Some(count),
                    Err(why) => return Err(Rejection::Transparency(why)),
                }
            }
        }
        Ok(verdict)
    }

    fn signing_key(&self) -> Result<&str, String> {
        self.public_key
            .as_deref()
            .ok_or_else(|| "this build has no release signing key".to_owned())
    }

    /// Verifies and installs a revocation list. A list with a lower sequence
    /// number than the one in force is refused. An expired list is refused
    /// unless `allow_expired` (used for a copy already saved on disk, which
    /// keeps protecting until a newer one arrives). Returns the sequence.
    pub fn install_crlset(
        &self,
        bytes: &[u8],
        signature_b64: &str,
        now: u64,
        allow_expired: bool,
    ) -> Result<u64, String> {
        aries_update::manifest::verify_blob(
            aries_update::manifest::CONTEXT_CRLSET,
            bytes,
            signature_b64,
            self.signing_key()?,
        )?;
        let list = CrlSet::parse(bytes)?;
        if !allow_expired && list.expires <= now {
            return Err("revocation list has expired".to_owned());
        }
        let mut slot = self.crlset.write();
        if let Some(current) = slot.as_ref()
            && list.sequence < current.sequence
        {
            return Err("revocation list is older than the one in use".to_owned());
        }
        let sequence = list.sequence;
        *slot = Some(Arc::new(list));
        Ok(sequence)
    }

    /// Verifies and installs a Certificate Transparency log list that is
    /// newer than the one in use.
    pub fn install_log_list(&self, bytes: &[u8], signature_b64: &str) -> Result<(), String> {
        aries_update::manifest::verify_blob(
            aries_update::manifest::CONTEXT_CT_LOGS,
            bytes,
            signature_b64,
            self.signing_key()?,
        )?;
        let list = LogList::parse(bytes)?;
        if list.is_empty() {
            return Err("log list has no logs".to_owned());
        }
        let mut slot = self.log_list.write();
        if list.timestamp < slot.timestamp {
            return Err("log list is older than the one in use".to_owned());
        }
        *slot = Arc::new(list);
        Ok(())
    }

    /// Sequence number of the revocation list in force, if any.
    pub fn crlset_sequence(&self) -> Option<u64> {
        self.crlset.read().as_ref().map(|c| c.sequence)
    }
}

static POLICY: OnceLock<RevocationPolicy> = OnceLock::new();

/// The process-wide policy the handshake hook consults.
pub fn policy() -> &'static RevocationPolicy {
    POLICY.get_or_init(|| RevocationPolicy::new(aries_update::embedded_public_key()))
}

/// Where the lists come from and where copies are kept.
#[derive(Debug, Clone)]
pub struct RevocationConfig {
    /// `crlset_url` from settings. Empty turns the download off.
    pub crlset_url: String,
    /// `ct_log_list_url` from settings. Empty keeps the shipped list.
    pub ct_log_list_url: String,
    /// Folder for the saved copies (for example `~/.cache/aries/revocation`).
    pub dir: PathBuf,
}

const REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 3600);
const MAX_LIST_BYTES: usize = 32 * 1024 * 1024;

fn write_atomic(path: &Path, bytes: &[u8]) {
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn download_signed(url: &str) -> Result<(Vec<u8>, String), String> {
    if !url.starts_with("https://") {
        return Err("list address is not https".to_owned());
    }
    let body = aries_update::fetch_bytes(url, MAX_LIST_BYTES)?;
    let sig = aries_update::fetch_bytes(&format!("{url}.sig"), 4096)?;
    Ok((body, String::from_utf8_lossy(&sig).into_owned()))
}

/// Downloads both lists once and installs what verifies. Failures keep the
/// lists already in force.
pub fn refresh_now(policy: &RevocationPolicy, config: &RevocationConfig) {
    let now = aries_update::now_secs();
    let _ = std::fs::create_dir_all(&config.dir);
    if !config.crlset_url.trim().is_empty() {
        match download_signed(config.crlset_url.trim()) {
            Ok((body, sig)) => match policy.install_crlset(&body, &sig, now, false) {
                Ok(sequence) => {
                    write_atomic(&config.dir.join("crlset.json"), &body);
                    write_atomic(&config.dir.join("crlset.json.sig"), sig.as_bytes());
                    tracing::debug!("revocation list installed, sequence {sequence}");
                }
                Err(error) => tracing::warn!("revocation list not installed: {error}"),
            },
            Err(error) => tracing::warn!("revocation list download failed: {error}"),
        }
    }
    if !config.ct_log_list_url.trim().is_empty() {
        match download_signed(config.ct_log_list_url.trim()) {
            Ok((body, sig)) => match policy.install_log_list(&body, &sig) {
                Ok(()) => {
                    write_atomic(&config.dir.join("ct_log_list.json"), &body);
                    write_atomic(&config.dir.join("ct_log_list.json.sig"), sig.as_bytes());
                }
                Err(error) => tracing::warn!("CT log list not installed: {error}"),
            },
            Err(error) => tracing::warn!("CT log list download failed: {error}"),
        }
    }
}

/// Loads the copies saved by an earlier run. Each is verified again.
pub fn load_saved(policy: &RevocationPolicy, dir: &Path) {
    let now = aries_update::now_secs();
    let read = |name: &str| -> Option<(Vec<u8>, String)> {
        Some((
            std::fs::read(dir.join(name)).ok()?,
            std::fs::read_to_string(dir.join(format!("{name}.sig"))).ok()?,
        ))
    };
    if let Some((body, sig)) = read("crlset.json")
        && let Err(error) = policy.install_crlset(&body, &sig, now, true)
    {
        tracing::warn!("saved revocation list ignored: {error}");
    }
    if let Some((body, sig)) = read("ct_log_list.json")
        && let Err(error) = policy.install_log_list(&body, &sig)
    {
        tracing::warn!("saved CT log list ignored: {error}");
    }
}

/// Bridges `aries-curl`'s handshake evidence to [`RevocationPolicy`].
fn curl_handshake_check(evidence: &aries_curl::HandshakeEvidence<'_>) -> Result<(), String> {
    let evidence = HandshakeEvidence {
        chain: evidence.chain,
        stapled_ocsp: evidence.stapled_ocsp,
        tls_extension_scts: evidence.tls_extension_scts,
        publicly_trusted: evidence.publicly_trusted,
    };
    policy()
        .check_handshake(&evidence, aries_update::now_secs())
        .map(|_| ())
        .map_err(|rejection| rejection.to_string())
}

/// Starts the background refresh: loads the saved copies, then downloads
/// the lists now and every six hours. Call once per process that makes TLS
/// connections; later calls do nothing.
pub fn start(config: RevocationConfig) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    // `aries-curl` cannot depend on this crate, so it calls back through a
    // function pointer from the TLS library's certificate verify hook.
    aries_curl::set_handshake_check(curl_handshake_check);
    let policy = policy();
    load_saved(policy, &config.dir);
    let spawned = std::thread::Builder::new()
        .name("aries-revocation".to_owned())
        .spawn(move || {
            loop {
                refresh_now(policy, &config);
                std::thread::sleep(REFRESH_INTERVAL);
            }
        });
    if let Err(error) = spawned {
        tracing::warn!("cannot start the revocation list refresh: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::x509::test_support::{cert, extension};
    use super::*;

    fn evidence<'a>(chain: &'a [&'a [u8]], trusted: bool) -> HandshakeEvidence<'a> {
        HandshakeEvidence {
            chain,
            stapled_ocsp: None,
            tls_extension_scts: None,
            publicly_trusted: trusted,
        }
    }

    #[test]
    fn private_anchor_skips_transparency() {
        let leaf = cert(&[1], "I", "L", &[4u8; 65], &[]);
        let issuer = cert(&[2], "R", "I", &[5u8; 65], &[]);
        let chain: Vec<&[u8]> = vec![&leaf, &issuer];
        let policy = RevocationPolicy::new(None);
        let verdict = policy.check_handshake(&evidence(&chain, false), 1_760_000_000).unwrap();
        assert!(verdict.valid_scts.is_none());
    }

    #[test]
    fn public_certificate_without_scts_is_refused() {
        // The test leaf is valid from 2025, so it is subject to the rule.
        let leaf = cert(&[1], "I", "L", &[4u8; 65], &[]);
        let issuer = cert(&[2], "R", "I", &[5u8; 65], &[]);
        let chain: Vec<&[u8]> = vec![&leaf, &issuer];
        let policy = RevocationPolicy::new(None);
        let now = LogList::shipped().timestamp + 86_400;
        let result = policy.check_handshake(&evidence(&chain, true), now);
        assert!(matches!(result, Err(Rejection::Transparency(_))));
    }

    #[test]
    fn must_staple_without_staple_is_refused() {
        let must = extension(x509::OID_TLS_FEATURE, &[0x30, 0x03, 0x02, 0x01, 0x05]);
        let leaf = cert(&[1], "I", "L", &[4u8; 65], &[must]);
        let issuer = cert(&[2], "R", "I", &[5u8; 65], &[]);
        let chain: Vec<&[u8]> = vec![&leaf, &issuer];
        let policy = RevocationPolicy::new(None);
        let result = policy.check_handshake(&evidence(&chain, false), 1_760_000_000);
        assert_eq!(result, Err(Rejection::MissingStaple));
    }

    #[test]
    fn unsigned_lists_are_not_installed() {
        let policy = RevocationPolicy::new(None);
        assert!(policy.install_crlset(b"{}", "AAAA", 1, false).is_err());
        assert!(policy.install_log_list(b"{}", "AAAA").is_err());
        assert!(policy.crlset_sequence().is_none());
    }
}

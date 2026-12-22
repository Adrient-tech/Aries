//! HTTP Strict Transport Security, like the reference engine's `HSTSStore`: hosts that
//! asked to be reached over HTTPS only, remembered until `max-age` runs out.
//!
//! This store keeps what sites send. It has no built-in preload list.

use std::sync::Arc;

use rusqlite::params;

use crate::db::{Db, Result};

/// Entries with a longer `max-age` are capped (two years, the common maximum).
const MAX_AGE_CAP: i64 = 2 * 365 * 24 * 3600;

/// Parsed `Strict-Transport-Security` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HstsPolicy {
    pub max_age: i64,
    pub include_subdomains: bool,
}

/// Parses a header value such as `max-age=31536000; includeSubDomains`.
/// Returns `None` when `max-age` is missing or not a number (RFC 6797 says to
/// ignore the header then).
pub fn parse_header(value: &str) -> Option<HstsPolicy> {
    let mut max_age = None;
    let mut include_subdomains = false;
    for directive in value.split(';') {
        let directive = directive.trim();
        let (name, argument) = match directive.split_once('=') {
            Some((name, argument)) => (name.trim(), Some(argument.trim().trim_matches('"'))),
            None => (directive, None),
        };
        if name.eq_ignore_ascii_case("max-age") {
            max_age = argument.and_then(|text| text.parse::<i64>().ok());
        } else if name.eq_ignore_ascii_case("includeSubDomains") {
            include_subdomains = true;
        }
    }
    max_age.filter(|age| *age >= 0).map(|max_age| HstsPolicy { max_age, include_subdomains })
}

fn is_ip_literal(host: &str) -> bool {
    host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok()
}

#[derive(Clone)]
pub struct HstsStore {
    db: Arc<Db>,
}

impl HstsStore {
    pub fn new(db: Arc<Db>) -> HstsStore {
        HstsStore { db }
    }

    /// Handles a header received over HTTPS from `host`. `max-age=0` removes
    /// the entry. IP addresses never get entries.
    pub fn note_header(&self, host: &str, header: &str, at: i64) -> Result<()> {
        let host = host.trim().trim_end_matches('.').to_lowercase();
        if host.is_empty() || is_ip_literal(&host) {
            return Ok(());
        }
        let Some(policy) = parse_header(header) else {
            return Ok(());
        };
        self.db.with(|conn| {
            if policy.max_age == 0 {
                conn.execute("DELETE FROM hsts WHERE host = ?1", [&host])?;
            } else {
                conn.execute(
                    "INSERT INTO hsts (host, include_subdomains, expires_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (host) DO UPDATE SET include_subdomains = ?2, expires_at = ?3",
                    params![host, policy.include_subdomains, at + policy.max_age.min(MAX_AGE_CAP)],
                )?;
            }
            Ok(())
        })
    }

    /// Whether requests to `host` must use HTTPS: the host itself has a live
    /// entry, or a parent domain has one with `includeSubDomains`.
    pub fn is_secure(&self, host: &str, at: i64) -> Result<bool> {
        let host = host.trim().trim_end_matches('.').to_lowercase();
        if host.is_empty() || is_ip_literal(&host) {
            return Ok(false);
        }
        self.db.with(|conn| {
            let mut candidate = host.as_str();
            let mut exact = true;
            loop {
                let found: Option<(bool, i64)> = conn
                    .query_row(
                        "SELECT include_subdomains, expires_at FROM hsts WHERE host = ?1",
                        [candidate],
                        |row| Ok((row.get::<_, i64>(0)? != 0, row.get(1)?)),
                    )
                    .map(Some)
                    .or_else(|error| match error {
                        rusqlite::Error::QueryReturnedNoRows => Ok(None),
                        other => Err(other),
                    })?;
                if let Some((include_subdomains, expires_at)) = found
                    && expires_at > at
                    && (exact || include_subdomains)
                {
                    return Ok(true);
                }
                exact = false;
                match candidate.split_once('.') {
                    Some((_, parent)) if parent.contains('.') => candidate = parent,
                    _ => return Ok(false),
                }
            }
        })
    }

    /// Drops entries that have expired. Call occasionally (at start-up).
    pub fn purge_expired(&self, at: i64) -> Result<()> {
        self.db
            .with(|conn| conn.execute("DELETE FROM hsts WHERE expires_at <= ?1", [at]).map(|_| ()))
    }

    pub fn clear(&self) -> Result<()> {
        self.db.with(|conn| conn.execute("DELETE FROM hsts", []).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_parsing() {
        assert_eq!(
            parse_header("max-age=100; includeSubDomains; preload"),
            Some(HstsPolicy { max_age: 100, include_subdomains: true })
        );
        assert_eq!(parse_header("includeSubDomains"), None);
        assert_eq!(parse_header("max-age=abc"), None);
        assert_eq!(parse_header("max-age=\"5\"").map(|p| p.max_age), Some(5));
    }

    #[test]
    fn subdomains_expiry_and_removal() {
        let hsts = HstsStore::new(Db::open_in_memory().unwrap());
        hsts.note_header("example.com", "max-age=100; includeSubDomains", 1000).unwrap();
        hsts.note_header("other.org", "max-age=100", 1000).unwrap();
        assert!(hsts.is_secure("example.com", 1050).unwrap());
        assert!(hsts.is_secure("a.b.example.com", 1050).unwrap());
        assert!(!hsts.is_secure("example.com", 1100).unwrap());
        assert!(hsts.is_secure("other.org", 1050).unwrap());
        assert!(!hsts.is_secure("www.other.org", 1050).unwrap());
        hsts.note_header("example.com", "max-age=0", 1060).unwrap();
        assert!(!hsts.is_secure("example.com", 1061).unwrap());
        assert!(!hsts.is_secure("127.0.0.1", 1).unwrap());
    }
}

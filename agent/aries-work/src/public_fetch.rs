// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Anonymous reads of public HTTPS pages, for the search map.
//!
//! Follows the contract of the upstream UI's `public-fetch` (MPL-2.0): no
//! cookies, credentials, referrer or page state; bounded time, size and
//! redirects; only the public internet; the bytes are untrusted data. Every
//! address a host resolves to must be public, and the connection is pinned to
//! the address that was checked (so a DNS answer cannot change between the
//! check and the connect). Each redirect is checked again.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::time::Duration;

use curl::easy::{Easy, List};

/// Largest body kept (bytes).
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_URL_BYTES: usize = 2048;
const USER_AGENT: &str = "Aries/0.1 (public reader)";

/// Why a read was refused or failed. No address, header or body is included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchError {
    /// Not an `https://` URL on port 443 with a plain host name.
    BadUrl,
    /// The host resolves to (or is) a non-public address.
    NotPublic,
    /// The host did not resolve.
    Unresolved,
    /// Network or TLS failure, or the time limit passed.
    Network,
    /// The body is larger than [`MAX_BODY_BYTES`].
    TooLarge,
    /// More than the allowed redirects.
    TooManyRedirects,
    /// The server answered with an error status.
    Status(u32),
}

/// A page read anonymously.
#[derive(Debug, Clone)]
pub struct PublicPage {
    pub final_url: String,
    pub status: u32,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || (o[0] == 100 && (64..128).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (18..20).contains(&o[1]))
        || o[0] >= 240
        || o[0] == 0)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
        || (s[0] == 0x2001 && s[1] == 0x0db8))
}

/// Whether `ip` is on the public internet.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

/// The host of an acceptable URL: `https`, no credentials, port 443 or none,
/// a name (not an IP literal).
fn host_of(url: &str) -> Result<&str, FetchError> {
    if url.len() > MAX_URL_BYTES || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(FetchError::BadUrl);
    }
    let rest = url.strip_prefix("https://").ok_or(FetchError::BadUrl)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
        return Err(FetchError::BadUrl);
    }
    let host = match authority.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err(FetchError::BadUrl),
        None => authority,
    };
    let valid = !host.is_empty()
        && host.len() <= 253
        && host.contains('.')
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && host.parse::<IpAddr>().is_err()
        && !host.ends_with(".local")
        && !host.ends_with(".internal")
        && !host.ends_with(".localhost");
    if valid { Ok(host) } else { Err(FetchError::BadUrl) }
}

/// Reads one public page. Redirects are followed by hand, each checked.
pub fn fetch_public(url: &str) -> Result<PublicPage, FetchError> {
    let mut current = url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        let host = host_of(&current)?.to_owned();
        let addrs: Vec<IpAddr> = (host.as_str(), 443)
            .to_socket_addrs()
            .map_err(|_| FetchError::Unresolved)?
            .map(|a| a.ip())
            .collect();
        if addrs.is_empty() {
            return Err(FetchError::Unresolved);
        }
        if !addrs.iter().all(|ip| is_public(*ip)) {
            return Err(FetchError::NotPublic);
        }
        let mut easy = Easy::new();
        let setup = (|| -> Result<(), curl::Error> {
            easy.url(&current)?;
            easy.follow_location(false)?;
            easy.useragent(USER_AGENT)?;
            easy.timeout(Duration::from_secs(20))?;
            easy.connect_timeout(Duration::from_secs(8))?;
            easy.accept_encoding("")?;
            // Pin the connection to the address that was checked.
            let mut pin = List::new();
            pin.append(&format!("{host}:443:{}", addrs[0]))?;
            easy.resolve(pin)?;
            Ok(())
        })();
        setup.map_err(|_| FetchError::Network)?;
        let mut body = Vec::new();
        let mut too_large = false;
        let performed = {
            let mut transfer = easy.transfer();
            let _ = transfer.write_function(|chunk| {
                if body.len() + chunk.len() > MAX_BODY_BYTES {
                    too_large = true;
                    return Ok(0);
                }
                body.extend_from_slice(chunk);
                Ok(chunk.len())
            });
            transfer.perform()
        };
        if too_large {
            return Err(FetchError::TooLarge);
        }
        performed.map_err(|_| FetchError::Network)?;
        let status = easy.response_code().map_err(|_| FetchError::Network)?;
        if (300..400).contains(&status) {
            match easy.redirect_url().map_err(|_| FetchError::Network)? {
                Some(next) => {
                    current = next.to_owned();
                    continue;
                }
                None => return Err(FetchError::Status(status)),
            }
        }
        if status >= 400 {
            return Err(FetchError::Status(status));
        }
        let content_type = easy.content_type().ok().flatten().map(str::to_owned);
        return Ok(PublicPage { final_url: current, status, content_type, body });
    }
    Err(FetchError::TooManyRedirects)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_non_public_and_odd_urls() {
        assert_eq!(fetch_public("http://example.com/").unwrap_err(), FetchError::BadUrl);
        assert_eq!(fetch_public("https://127.0.0.1/").unwrap_err(), FetchError::BadUrl);
        assert_eq!(fetch_public("https://user@example.com/").unwrap_err(), FetchError::BadUrl);
        assert_eq!(fetch_public("https://example.com:8443/").unwrap_err(), FetchError::BadUrl);
        assert!(!is_public("10.0.0.1".parse().unwrap()));
        assert!(!is_public("::1".parse().unwrap()));
        assert!(!is_public("::ffff:192.168.1.1".parse().unwrap()));
        assert!(is_public("93.184.216.34".parse().unwrap()));
    }
}

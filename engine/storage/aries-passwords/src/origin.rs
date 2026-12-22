//! Origin helpers for matching saved logins to the page being filled.

/// Splits `scheme://host[:port]/...` into (scheme, host, port-suffix). Only
/// http and https are accepted. The host is lower-cased.
fn split(url: &str) -> Option<(&'static str, String, String)> {
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        ("http", rest)
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    let (host, port) = match authority.rfind(':') {
        // Not an IPv6 literal's inner colon.
        Some(index) if !authority[index..].contains(']') => {
            (&authority[..index], &authority[index..])
        }
        _ => (authority, ""),
    };
    let default_port = if scheme == "https" { ":443" } else { ":80" };
    let port = if port == default_port { "" } else { port };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host.to_ascii_lowercase(), port.to_owned()))
}

/// The normalized origin of a page URL (`https://example.com`), or `None` for
/// anything but http(s).
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, host, port) = split(url)?;
    Some(format!("{scheme}://{host}{port}"))
}

/// The host name of a URL or origin.
pub fn host_of(url: &str) -> Option<String> {
    split(url).map(|(_, host, _)| host)
}

fn bare(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

/// Whether a login saved for `saved` may be offered on `page`. Hosts must be
/// equal (a leading `www.` is ignored) and the ports must match. A login saved
/// on https is never offered on plain http.
pub fn matches(saved: &str, page: &str) -> bool {
    let (Some((saved_scheme, saved_host, saved_port)), Some((page_scheme, page_host, page_port))) =
        (split(saved), split(page))
    else {
        return false;
    };
    if bare(&saved_host) != bare(&page_host) {
        return false;
    }
    if saved_scheme == "https" && page_scheme == "http" {
        return false;
    }
    saved_port == page_port
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert_eq!(origin_of("https://Example.com:443/a?b").as_deref(), Some("https://example.com"));
        assert_eq!(origin_of("http://x.test:8080/").as_deref(), Some("http://x.test:8080"));
        assert_eq!(origin_of("aries://settings/"), None);
        assert_eq!(origin_of("https://user:pw@evil.test/").as_deref(), Some("https://evil.test"));
    }

    #[test]
    fn matching() {
        assert!(matches("https://example.com", "https://www.example.com/login"));
        assert!(!matches("https://example.com", "http://example.com/"));
        assert!(matches("http://example.com", "https://example.com/"));
        assert!(!matches("https://example.com", "https://example.com.evil.test/"));
        assert!(!matches("https://example.com", "https://sub.example.com/"));
    }
}

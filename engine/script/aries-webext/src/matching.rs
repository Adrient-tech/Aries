//! Chrome match patterns (`https://*.example.com/*`, `<all_urls>`) and the
//! content-script plan for a page address.

use url::Url;

use crate::manifest::{ContentScript, RunAt, World};

/// One parsed match pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchPattern {
    all: bool,
    /// `None` matches http, https, ws, wss, ftp (the `*` scheme).
    scheme: Option<String>,
    /// Lower-case host without a leading `*.`; empty means any host.
    host: String,
    /// Host started with `*.`: the host or any subdomain of it.
    subdomains: bool,
    path: String,
}

impl MatchPattern {
    pub fn parse(pattern: &str) -> Option<Self> {
        if pattern == "<all_urls>" {
            return Some(Self {
                all: true,
                scheme: None,
                host: String::new(),
                subdomains: false,
                path: "/*".to_owned(),
            });
        }
        let (scheme, rest) = pattern.split_once("://")?;
        let scheme = match scheme {
            "*" => None,
            "http" | "https" | "ws" | "wss" | "ftp" | "file" => Some(scheme.to_owned()),
            _ => return None,
        };
        let (host, path) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            // A pattern without a path is invalid in Chrome.
            None => return None,
        };
        let host = host.to_ascii_lowercase();
        let (host, subdomains) = if host == "*" {
            (String::new(), false)
        } else if let Some(domain) = host.strip_prefix("*.") {
            (domain.to_owned(), true)
        } else if host.contains('*') {
            return None;
        } else {
            (host, false)
        };
        if scheme.as_deref() != Some("file") && host.is_empty() && !pattern.contains("://*/") {
            // `https:///x` is not a valid pattern.
            return None;
        }
        Some(Self {
            all: false,
            scheme,
            host,
            subdomains,
            path: path.to_owned(),
        })
    }

    pub fn matches(&self, url: &Url) -> bool {
        let scheme = url.scheme();
        let scheme_ok = match (&self.scheme, self.all) {
            (_, true) => matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file"),
            (None, false) => matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp"),
            (Some(wanted), false) => wanted == scheme,
        };
        if !scheme_ok {
            return false;
        }
        if !self.all && !self.host.is_empty() {
            let Some(host) = url.host_str() else {
                return false;
            };
            let host = host.to_ascii_lowercase();
            let ok = if self.subdomains {
                host == self.host || host.ends_with(&format!(".{}", self.host))
            } else {
                host == self.host
            };
            if !ok {
                return false;
            }
        }
        let mut target = url.path().to_owned();
        if let Some(query) = url.query() {
            target.push('?');
            target.push_str(query);
        }
        glob(&self.path, &target)
    }
}

/// `*` matches any run of characters; everything else is literal.
fn glob(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// Whether any of `patterns` matches `url`.
pub fn any_matches(patterns: &[String], url: &Url) -> bool {
    patterns
        .iter()
        .filter_map(|pattern| MatchPattern::parse(pattern))
        .any(|pattern| pattern.matches(url))
}

/// A content script that applies to a page, with the files it loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptPlan {
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub run_at: RunAt,
    pub world: World,
    pub all_frames: bool,
}

/// The scripts in `scripts` that run on `page_url`. Sub-frame matching is
/// not done here: Aries evaluates in the top document only.
pub fn plan_for(scripts: &[ContentScript], page_url: &str) -> Vec<ScriptPlan> {
    let Ok(url) = Url::parse(page_url) else {
        return Vec::new();
    };
    scripts
        .iter()
        .filter(|script| {
            any_matches(&script.matches, &url) && !any_matches(&script.exclude_matches, &url)
        })
        .map(|script| ScriptPlan {
            js: script.js.clone(),
            css: script.css.clone(),
            run_at: script.run_at,
            world: script.world,
            all_frames: script.all_frames,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, url: &str) -> bool {
        MatchPattern::parse(pattern).unwrap().matches(&Url::parse(url).unwrap())
    }

    #[test]
    fn matches_hosts_and_paths() {
        assert!(m("https://*.example.com/*", "https://example.com/"));
        assert!(m("https://*.example.com/*", "https://a.b.example.com/x?y=1"));
        assert!(!m("https://*.example.com/*", "https://badexample.com/"));
        assert!(!m("https://example.com/*", "http://example.com/"));
        assert!(m("*://example.com/a*", "http://example.com/abc"));
        assert!(!m("*://example.com/a*", "http://example.com/b"));
        assert!(m("<all_urls>", "https://x.test/y"));
        assert!(!m("<all_urls>", "aries://settings/"));
        assert!(m("file:///*", "file:///tmp/a.html"));
    }

    #[test]
    fn rejects_bad_patterns() {
        assert!(MatchPattern::parse("https://example.com").is_none());
        assert!(MatchPattern::parse("chrome://*/*").is_none());
        assert!(MatchPattern::parse("https://a*b.com/*").is_none());
    }
}

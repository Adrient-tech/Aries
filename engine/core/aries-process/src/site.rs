//! Which renderer process may hold a page: one per schemeful site.

use url::Url;

/// The site a URL belongs to, such as `https://example.com`. Hosts under the
/// same registrable domain share a site (`a.example.com` and `b.example.com`).
/// Opaque and local pages (`about:`, `data:`, `file:`) each get a fixed key so
/// they never share a process with a web site.
pub fn site_key(url: &Url) -> String {
    match url.scheme() {
        "http" | "https" | "ws" | "wss" => aries_site::schemeful_site_for_url(url),
        // These belong to the page that made them: `blob:https://a.test/id`
        // and `view-source:https://a.test/` live in the site of the inner address.
        "blob" | "filesystem" | "view-source" => match Url::parse(url.path()) {
            Ok(inner) if inner.scheme() != url.scheme() => site_key(&inner),
            _ => format!("{}:", url.scheme()),
        },
        // Built-in pages hold privileged commands: keep them in their own process.
        "aries" => "aries://internal".to_owned(),
        "file" => "file://".to_owned(),
        other => format!("{other}:"),
    }
}

/// Whether a navigation from `from` to `to` has to move to another process.
pub fn needs_new_process(from: &Url, to: &Url) -> bool {
    !runs_in_current_page(to) && site_key(from) != site_key(to)
}

/// A `javascript:` address runs in the page that is showing, so it never
/// moves a tab to another process.
pub fn runs_in_current_page(url: &Url) -> bool {
    url.scheme() == "javascript"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subdomains_share_a_site_and_schemes_do_not() {
        let a = Url::parse("https://a.example.com/x").unwrap();
        let b = Url::parse("https://b.example.com/y").unwrap();
        let c = Url::parse("https://example.org/").unwrap();
        let d = Url::parse("aries://settings/").unwrap();
        assert!(!needs_new_process(&a, &b));
        assert!(needs_new_process(&a, &c));
        assert!(needs_new_process(&a, &d));
    }

    #[test]
    fn blob_and_view_source_follow_the_inner_address() {
        let page = Url::parse("https://a.example.com/").unwrap();
        let blob = Url::parse("blob:https://b.example.com/3f2a").unwrap();
        let source = Url::parse("view-source:https://example.org/x").unwrap();
        assert_eq!(site_key(&blob), site_key(&page));
        assert_eq!(site_key(&source), site_key(&Url::parse("https://example.org/").unwrap()));
        assert!(!needs_new_process(&page, &blob));
    }

    #[test]
    fn javascript_addresses_never_move_a_page() {
        let page = Url::parse("https://a.example.com/").unwrap();
        let script = Url::parse("javascript:void(0)").unwrap();
        assert!(!needs_new_process(&page, &script));
    }
}

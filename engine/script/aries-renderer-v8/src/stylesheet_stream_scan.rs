//! Work done on a stylesheet from its first downloaded chunk.
//!
//! A stylesheet cannot be applied before its last byte (it is render
//! blocking and the style engine parses one complete sheet), but the URLs it
//! will need can be found while it downloads. This scanner reads the body as
//! it streams, finds `@import` targets and `url(...)` references (fonts,
//! images) and warms DNS for their hosts, so those fetches do not wait for
//! the whole sheet before they even resolve a name.
//!
//! The scanner is a small incremental tokenizer: it keeps its state across
//! chunks, skips comments and string contents that are not URL arguments,
//! and never allocates more than one URL at a time.

use std::{collections::HashSet, sync::Arc};

use parking_lot::Mutex;
use url::Url;

use crate::network::ResourceRequestClient;

/// Longest URL text kept. Longer ones (data: URLs) are skipped.
const MAX_URL_BYTES: usize = 2048;
/// Distinct hosts warmed per stylesheet.
const MAX_HOSTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Normal,
    /// Saw `/`, maybe a comment start.
    Slash,
    Comment,
    /// Saw `*` inside a comment.
    CommentStar,
    /// Inside a quoted string; the quote byte and whether it is a URL argument.
    Str { quote: u8, capture: bool },
    /// Inside `url(` before its argument ends.
    UrlArg,
}

/// Incremental CSS reference scanner.
pub(crate) struct StylesheetReferenceScanner {
    state: State,
    /// Recent identifier bytes, to spot `url(` and `@import`.
    word: Vec<u8>,
    /// Set after `@import` until `;`: a bare string is an import target.
    after_import: bool,
    /// A block was opened: later `@import` rules are invalid and ignored by
    /// the style engine, so they are not reported as imports.
    imports_closed: bool,
    current: Vec<u8>,
    escape: bool,
}

impl Default for StylesheetReferenceScanner {
    fn default() -> Self {
        Self {
            state: State::Normal,
            word: Vec::new(),
            after_import: false,
            imports_closed: false,
            current: Vec::new(),
            escape: false,
        }
    }
}

impl StylesheetReferenceScanner {
    /// Feed bytes; calls `found(url_text, is_import)` for each reference.
    pub(crate) fn feed(&mut self, bytes: &[u8], found: &mut dyn FnMut(&str, bool)) {
        for &byte in bytes {
            match self.state {
                State::Normal => self.normal(byte, found),
                State::Slash => {
                    if byte == b'*' {
                        self.state = State::Comment;
                    } else {
                        self.state = State::Normal;
                        self.normal(byte, found);
                    }
                }
                State::Comment => {
                    if byte == b'*' {
                        self.state = State::CommentStar;
                    }
                }
                State::CommentStar => {
                    self.state = match byte {
                        b'/' => State::Normal,
                        b'*' => State::CommentStar,
                        _ => State::Comment,
                    };
                }
                State::Str { quote, capture } => {
                    if self.escape {
                        self.escape = false;
                        self.push_current(byte, capture);
                    } else if byte == b'\\' {
                        self.escape = true;
                    } else if byte == quote {
                        self.state = State::Normal;
                        if capture {
                            self.emit(found);
                        }
                    } else if byte == b'\n' {
                        self.state = State::Normal;
                        self.current.clear();
                    } else {
                        self.push_current(byte, capture);
                    }
                }
                State::UrlArg => {
                    if self.current.is_empty() && (byte == b'"' || byte == b'\'') {
                        self.state = State::Str {
                            quote: byte,
                            capture: true,
                        };
                    } else if byte == b')' {
                        self.state = State::Normal;
                        self.emit(found);
                    } else if !byte.is_ascii_whitespace() {
                        self.push_current(byte, true);
                    }
                }
            }
        }
    }

    fn normal(&mut self, byte: u8, found: &mut dyn FnMut(&str, bool)) {
        match byte {
            b'/' => self.state = State::Slash,
            b'"' | b'\'' => {
                let capture = self.after_import;
                self.current.clear();
                self.state = State::Str {
                    quote: byte,
                    capture,
                };
            }
            b'(' => {
                if self.word.eq_ignore_ascii_case(b"url") {
                    self.current.clear();
                    self.state = State::UrlArg;
                }
                self.word.clear();
            }
            b';' | b'{' | b'}' => {
                if byte == b'{' {
                    self.imports_closed = true;
                }
                self.after_import = false;
                self.word.clear();
            }
            b'@' | b'-' | b'_' | b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => {
                if byte == b'@' {
                    self.word.clear();
                }
                if self.word.len() < 16 {
                    self.word.push(byte);
                }
                if self.word.eq_ignore_ascii_case(b"@import") && !self.imports_closed {
                    self.after_import = true;
                }
            }
            _ => self.word.clear(),
        }
        let _ = found;
    }

    fn push_current(&mut self, byte: u8, capture: bool) {
        if capture && self.current.len() <= MAX_URL_BYTES {
            self.current.push(byte);
        }
    }

    fn emit(&mut self, found: &mut dyn FnMut(&str, bool)) {
        let is_import = self.after_import;
        if !self.current.is_empty()
            && self.current.len() <= MAX_URL_BYTES
            && let Ok(text) = std::str::from_utf8(&self.current)
        {
            found(text.trim(), is_import);
        }
        self.current.clear();
    }
}

/// Starts the import request for a URL found in a downloading sheet.
pub(crate) type EarlyImportStarter = Arc<dyn Fn(Url) + Send + Sync>;

/// Body observer that runs the scanner, warms DNS for found hosts and starts
/// `@import` fetches early (see `stylesheet_early_imports`).
pub(crate) struct StylesheetStreamScan {
    /// Base for relative references: the request URL until the response
    /// reports its final URL (after redirects).
    base: Mutex<Url>,
    /// Behind a mutex so the observer is `Sync` whatever the client is made of.
    loader: Mutex<ResourceRequestClient>,
    early_import_starter: Option<EarlyImportStarter>,
    state: Mutex<(StylesheetReferenceScanner, HashSet<String>, usize)>,
}

// Observers run on network tasks of other threads: prove the bounds here,
// where a change to a field type fails the build at this line.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<StylesheetStreamScan>();
};

/// Imports started early per sheet.
const MAX_EARLY_IMPORTS: usize = 16;

impl StylesheetStreamScan {
    pub(crate) fn new(
        base: Url,
        loader: ResourceRequestClient,
        early_import_starter: Option<EarlyImportStarter>,
    ) -> Self {
        let mut hosts = HashSet::new();
        if let Some(host) = base.host_str() {
            hosts.insert(host.to_owned());
        }
        Self {
            base: Mutex::new(base),
            loader: Mutex::new(loader),
            early_import_starter,
            state: Mutex::new((StylesheetReferenceScanner::default(), hosts, 0)),
        }
    }
}

impl aries_fetch::BodyChunkObserver for StylesheetStreamScan {
    fn start(&self, final_url: &Url) {
        *self.base.lock() = final_url.clone();
    }

    fn chunk(&self, bytes: &[u8]) {
        let base = self.base.lock().clone();
        let mut found = Vec::new();
        {
            let mut state = self.state.lock();
            let (scanner, _, _) = &mut *state;
            scanner.feed(bytes, &mut |text, is_import| {
                if let Ok(url) = base.join(text)
                    && matches!(url.scheme(), "http" | "https")
                {
                    found.push((url, is_import));
                }
            });
        }
        if found.is_empty() {
            return;
        }
        let mut dns = Vec::new();
        let mut imports = Vec::new();
        {
            let mut state = self.state.lock();
            let (_, hosts, started) = &mut *state;
            for (url, is_import) in found {
                if let Some(host) = url.host_str()
                    && hosts.len() < MAX_HOSTS
                    && hosts.insert(host.to_owned())
                {
                    dns.push(url.clone());
                }
                if is_import && *started < MAX_EARLY_IMPORTS {
                    *started += 1;
                    imports.push(url);
                }
            }
        }
        if !dns.is_empty() {
            let loader = self.loader.lock().clone();
            for url in &dns {
                loader.prefetch_dns(url);
            }
        }
        if let Some(starter) = &self.early_import_starter {
            for url in imports {
                starter(url);
            }
        }
    }

    fn end(&self, _complete: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(chunks: &[&str]) -> Vec<(String, bool)> {
        let mut scanner = StylesheetReferenceScanner::default();
        let mut out = Vec::new();
        for chunk in chunks {
            scanner.feed(chunk.as_bytes(), &mut |text, import| {
                out.push((text.to_owned(), import));
            });
        }
        out
    }

    #[test]
    fn finds_imports_and_urls_across_chunk_boundaries() {
        let found = scan(&[
            "@imp",
            "ort \"https://cdn.test/a.css\";\n/* url(skip.png) */ .x{background:u",
            "rl( 'https://img.test/b.png' )}@font-face{src:url(https://fonts.test/f.woff2)}",
        ]);
        assert_eq!(
            found,
            vec![
                ("https://cdn.test/a.css".to_owned(), true),
                ("https://img.test/b.png".to_owned(), false),
                ("https://fonts.test/f.woff2".to_owned(), false),
            ]
        );
    }

    #[test]
    fn imports_after_the_first_rule_block_are_not_imports() {
        let found = scan(&[".a{}@import url(late.css);"]);
        assert_eq!(found, vec![("late.css".to_owned(), false)]);
    }

    #[test]
    fn plain_strings_outside_import_are_ignored() {
        assert!(scan(&[".a::before{content:\"https://not.test/x\"}"]).is_empty());
    }
}

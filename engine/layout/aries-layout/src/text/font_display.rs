//! CSS `font-display` for downloadable fonts.
//!
//! The descriptor picks what text does while a web font loads:
//!
//! | value      | block period | swap period | effect                                   |
//! |------------|--------------|-------------|------------------------------------------|
//! | `auto`     | 3 s          | infinite    | same as `block` (as in Chrome, the reference engine)  |
//! | `block`    | 3 s          | infinite    | invisible text, then swap in on arrival  |
//! | `swap`     | 0            | infinite    | fallback text at once, swap in on arrival|
//! | `fallback` | 100 ms       | 3 s         | a font arriving later than 3.1 s is unused|
//! | `optional` | 100 ms       | 0           | a font arriving later than 100 ms is unused|
//!
//! Two parts live here. `WebFontDisplay` is the descriptor value and the pure
//! timing rules. The document-level state (which families are inside a block
//! period right now) lives on `DocumentLayoutServices`
//! (`set_pending_web_font_blocks`), because only layout sees the glyph runs
//! that must be hidden.

use std::time::Duration;

/// The `font-display` descriptor of one `@font-face` / `FontFace`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WebFontDisplay {
    #[default]
    Auto,
    Block,
    Swap,
    Fallback,
    Optional,
}

const SHORT_BLOCK: Duration = Duration::from_millis(100);
const LONG_BLOCK: Duration = Duration::from_secs(3);

impl WebFontDisplay {
    /// Parses the descriptor value. Unknown keywords return `None`; the
    /// declaration is then invalid and the initial value (`auto`) applies.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        // Descriptor values are ASCII keywords, matched case-insensitively.
        for (keyword, display) in [
            ("auto", Self::Auto),
            ("block", Self::Block),
            ("swap", Self::Swap),
            ("fallback", Self::Fallback),
            ("optional", Self::Optional),
        ] {
            if value.eq_ignore_ascii_case(keyword) {
                return Some(display);
            }
        }
        None
    }

    /// How long text that wants this font stays invisible while it loads.
    pub const fn block_period(self) -> Duration {
        match self {
            Self::Auto | Self::Block => LONG_BLOCK,
            Self::Swap => Duration::ZERO,
            Self::Fallback | Self::Optional => SHORT_BLOCK,
        }
    }

    /// How long after the block period a late font may still replace the
    /// fallback. `None` means for as long as the document lives.
    pub const fn swap_period(self) -> Option<Duration> {
        match self {
            Self::Auto | Self::Block | Self::Swap => None,
            Self::Fallback => Some(LONG_BLOCK),
            Self::Optional => Some(Duration::ZERO),
        }
    }

    /// Whether a font that took `load_time` (request start to bytes ready)
    /// may be used by the document. A font that misses its swap period stays
    /// out of this document; the HTTP cache lets the next navigation use it
    /// within the block period.
    pub fn is_usable_after(self, load_time: Duration) -> bool {
        match self.swap_period() {
            None => true,
            Some(swap) => load_time <= self.block_period() + swap,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keywords_case_insensitively() {
        assert_eq!(WebFontDisplay::parse(" Swap "), Some(WebFontDisplay::Swap));
        assert_eq!(WebFontDisplay::parse("OPTIONAL"), Some(WebFontDisplay::Optional));
        assert_eq!(WebFontDisplay::parse("later"), None);
    }

    #[test]
    fn optional_rejects_a_font_after_the_block_period() {
        let display = WebFontDisplay::Optional;
        assert!(display.is_usable_after(Duration::from_millis(99)));
        assert!(!display.is_usable_after(Duration::from_millis(150)));
    }

    #[test]
    fn fallback_allows_the_swap_period() {
        let display = WebFontDisplay::Fallback;
        assert!(display.is_usable_after(Duration::from_secs(3)));
        assert!(!display.is_usable_after(Duration::from_secs(4)));
    }

    #[test]
    fn auto_block_and_swap_always_accept_the_font() {
        for display in [
            WebFontDisplay::Auto,
            WebFontDisplay::Block,
            WebFontDisplay::Swap,
        ] {
            assert!(display.is_usable_after(Duration::from_secs(60)));
        }
        assert_eq!(WebFontDisplay::Auto.block_period(), Duration::from_secs(3));
        assert_eq!(WebFontDisplay::Swap.block_period(), Duration::ZERO);
    }
}

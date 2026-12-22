//! Accessibility for Aries.
//!
//! * [`page`]: the page's accessibility tree on the wire (full and incremental updates).
//! * [`access`]: turns the page tree into AccessKit nodes, which the window
//!   toolkit publishes to Orca over AT-SPI2 together with the browser's own controls.
//! * [`tree`] and `bridge` (Linux): a standalone AT-SPI2 provider with its own
//!   D-Bus service. The browser does not start it (the toolkit's adapter already
//!   registers the application); it stays for tools that have no toolkit.
//! * [`prefs`]: high contrast, reduced motion and caret browsing.
//!
//! Page zoom per site is kept by the site-settings store (`zoom_call`), not here.

pub mod access;
#[cfg(target_os = "linux")]
pub mod bridge;
pub mod page;
pub mod prefs;
pub mod tree;

pub use prefs::{Effective, Overrides, Preferences};
pub use tree::{AccessNode, Rect, Role, States};

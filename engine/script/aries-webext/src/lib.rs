//! Extensions for Aries.
//!
//! Parts of this crate (CRX3 verification, safe extraction, manifest reading,
//! install warnings and Web Store URL handling) are ported from the upstream UI's
//! `webext` crate (MPL-2.0, https://github.com/upstream-browser/the upstream UI)
//! and rebranded; see `THIRD_PARTY_NOTICES.md`.
//!
//! * [`crx`], [`archive`], [`manifest`], [`permissions`], [`store`], [`id`]:
//!   platform-neutral package handling (ported).
//! * [`limits`]: what Aries cannot do for an extension yet.
//! * [`matching`]: Chrome match patterns and the content-script plan for a URL.
//! * [`repo`]: the on-disk extension store under the profile (install, enable,
//!   pin, access, uninstall) and the review step before an install.
//! * [`download`]: fetches CRX packages from the Chrome Web Store.
//! * [`host`]: a loopback HTTP server that serves extension pages and the
//!   `chrome.*`/`browser.*` API shim, and routes extension messages.
#![forbid(unsafe_code)]

pub mod archive;
pub mod crx;
pub mod dnr;
pub mod download;
pub mod host;
pub mod id;
pub mod limits;
pub mod manifest;
pub mod matching;
pub mod permissions;
pub mod repo;
pub mod store;

pub use id::ExtensionId;

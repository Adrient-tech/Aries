//! Speculation Rules: `<script type="speculationrules">` prefetch and prerender
//! rules, and `HTMLScriptElement.supports('speculationrules')`.
//!
//! The implementation is JavaScript (`speculation.js`) on the page's own
//! `fetch()`, so cookies, CSP `connect-src`, the HTTP cache and DevTools apply to
//! speculative requests like any other request. The script has no native entry
//! point. See the header of `speculation.js` for what prefetch and prerender do
//! and for the safe limits.
//!
//! Hook (runtime_state.rs, after `webtransport::install`; Window realms only):
//! `super::speculation_rules::install(scope, global)?;`

use anyhow::Result;

/// Installs the rule-set reader on a Window global.
pub(in crate::context_bootstrap) fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
) -> Result<()> {
    let nothing: v8::Local<'s, v8::Value> = v8::undefined(scope).into();
    super::webcodecs::run_script_installer(
        scope,
        global,
        include_str!("speculation.js"),
        nothing,
        "speculation_rules",
    )
}

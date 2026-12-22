//! Page-side scripts of the Aries password manager.
//!
//! * `form_agent.js`: finds login, sign-up, address and card forms, reports
//!   focus and submit events, and fills fields on request.
//! * `credentials_shim.js`: `navigator.credentials.create/get({publicKey})`
//!   bridged to the browser, which holds the passkeys and talks to USB keys.
//!
//! The scripts keep no secrets. The browser window (`password_prompt.rs`)
//! reads events with `poll()`, shows its own prompts and sends values back
//! only after the user chose. They are injected as one script into top-level
//! http(s) pages once the document is ready (or at document start, once the
//! engine offers a start hook): see `agent_script`.

/// Form detection, save capture and fill.
pub const FORM_AGENT_JS: &str = include_str!("form_agent.js");
/// `navigator.credentials` for WebAuthn.
pub const CREDENTIALS_SHIM_JS: &str = include_str!("credentials_shim.js");

/// Both scripts for one page. `nonce` must be 8 to 64 ASCII letters or digits
/// (random per page, known only to the browser); anything else yields `None`.
pub fn agent_script(nonce: &str) -> Option<String> {
    let valid = (8..=64).contains(&nonce.len()) && nonce.bytes().all(|b| b.is_ascii_alphanumeric());
    valid.then(|| {
        format!("{FORM_AGENT_JS}\n{CREDENTIALS_SHIM_JS}").replace("__NONCE__", nonce)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_is_checked_and_replaced() {
        assert!(agent_script("short").is_none());
        assert!(agent_script("abc def12345").is_none());
        let script = agent_script("a1b2c3d4e5").unwrap();
        assert!(!script.contains("__NONCE__"));
        assert!(script.contains("__ariesPw_\" + \"a1b2c3d4e5"));
    }
}

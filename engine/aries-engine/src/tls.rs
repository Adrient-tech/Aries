//! Process-wide rustls setup.
//!
//! The engine links two rustls providers: `aws-lc-rs` (the HTTP/3 and WebSocket
//! stacks) and `ring` (the `dtls` crate that `webrtc` pulls in unconditionally).
//! With both features enabled rustls refuses to guess a process default, and
//! every `ServerConfig::builder()`/`ClientConfig::builder()` call panics unless
//! a provider was installed first. Install the aws-lc-rs provider once, at
//! startup, before any TLS code runs.

use std::sync::OnceLock;

static INSTALLED: OnceLock<()> = OnceLock::new();

/// Installs the aws-lc-rs crypto provider as the process default.
///
/// Safe to call more than once and from more than one entry point; the first
/// call wins and later calls are no-ops.
pub fn install_default_crypto_provider() {
    INSTALLED.get_or_init(|| {
        // Another dependency may have installed a provider already; that is
        // fine, the process default only has to exist.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

#[cfg(test)]
mod tests {
    use super::install_default_crypto_provider;

    #[test]
    fn a_rustls_default_provider_is_available_after_startup() {
        install_default_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
        // The panic this guards against happens inside `builder()`, before any
        // certificate is supplied; building it must no longer panic.
        let _builder = rustls::ServerConfig::builder();
        let _builder = rustls::ClientConfig::builder();
    }
}

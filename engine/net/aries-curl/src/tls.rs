use std::{fmt, path::PathBuf};

use anyhow::{Context, Result};
use curl::easy::{Easy2, Handler};

#[cfg(target_env = "ohos")]
const OHOS_SYSTEM_CA_PATH: &str = "/etc/security/certificates";

const CHROME_TLS12_CIPHER_LIST: &str = "ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305:ECDHE-RSA-AES128-SHA:ECDHE-RSA-AES256-SHA:AES128-GCM-SHA256:AES256-GCM-SHA384:AES128-SHA:AES256-SHA";

/// Chrome's supported_groups order: X25519MLKEM768, X25519, P-256, P-384.
/// AWS-LC sends key shares for the first group and X25519.
pub const CHROME_TLS_GROUPS: &str = "X25519MLKEM768:X25519:P-256:P-384";

/// curl `CURLOPT_SSL_EC_CURVES` (string option 298).
const CURLOPT_SSL_EC_CURVES: curl_sys::CURLoption = curl_sys::CURLOPTTYPE_OBJECTPOINT + 298;

/// Owned TLS settings shared by HTTP and WebSocket connections.
#[derive(Clone, PartialEq, Eq)]
pub struct CurlTlsConfig {
    /// Verify both the server certificate chain and hostname.
    pub verify: bool,
    pub ca_cert: Option<PathBuf>,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
    pub client_cert_password: Option<String>,
}

impl Default for CurlTlsConfig {
    fn default() -> Self {
        Self {
            verify: true,
            ca_cert: None,
            client_cert: None,
            client_key: None,
            client_cert_password: None,
        }
    }
}

impl fmt::Debug for CurlTlsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CurlTlsConfig")
            .field("verify", &self.verify)
            .field("ca_cert", &self.ca_cert)
            .field("client_cert", &self.client_cert)
            .field("client_key", &self.client_key)
            .field(
                "client_cert_password",
                &self.client_cert_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl CurlTlsConfig {
    /// Install TLS settings on a fresh handle, before its first transfer.
    ///
    /// The caller decides whether credentials are allowed for the current URL.
    /// CA trust applies even when the client identity is omitted. Using a fresh
    /// handle lets curl isolate reusable connections by their TLS settings.
    pub fn configure<H: Handler>(
        &self,
        easy: &mut Easy2<H>,
        include_client_identity: bool,
    ) -> Result<()> {
        easy.ssl_verify_peer(self.verify)
            .context("failed to configure curl TLS peer verification")?;
        easy.ssl_verify_host(self.verify)
            .context("failed to configure curl TLS host verification")?;
        // TLS 1.2 cipher preference in the same order Chrome offers. Servers
        // and bot-defence systems read this list as part of the handshake
        // fingerprint. TLS 1.3 suites already default to Chrome's order.
        // ARIES_TLS_MIMIC=0 restores the library default.
        if mimic_enabled()
            && let Err(error) = easy.ssl_cipher_list(CHROME_TLS12_CIPHER_LIST)
        {
            tracing::debug!("failed to configure Chrome TLS cipher list: {error}");
        }
        if mimic_enabled() {
            set_string_option(easy, CURLOPT_SSL_EC_CURVES, CHROME_TLS_GROUPS)?;
        }
        if let Some(ca_cert) = &self.ca_cert {
            easy.cainfo(ca_cert).with_context(|| {
                format!(
                    "failed to configure curl CA certificate `{}`",
                    ca_cert.display()
                )
            })?;
        }
        #[cfg(target_env = "ohos")]
        if self.ca_cert.is_none()
            && std::env::var_os("SSL_CERT_FILE").is_none()
            && std::env::var_os("SSL_CERT_DIR").is_none()
        {
            easy.capath(OHOS_SYSTEM_CA_PATH)
                .context("configure HarmonyOS system CA certificates")?;
        }
        #[cfg(any(target_os = "macos", target_env = "ohos"))]
        if self.ca_cert.is_some() {
            // An explicit CA file overrides SSL_CERT_DIR as well as
            // SSL_CERT_FILE, which curl-rust applies to a fresh handle.
            clear_ca_directory(easy, curl_sys::CURLOPT_CAPATH)?;
        }
        if include_client_identity {
            if let Some(client_cert) = &self.client_cert {
                easy.ssl_cert(client_cert).with_context(|| {
                    format!(
                        "failed to configure curl client certificate `{}`",
                        client_cert.display()
                    )
                })?;
                let cert_type = match client_cert
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("p12" | "pfx") => "P12",
                    Some("cer" | "der") => "DER",
                    _ => "PEM",
                };
                easy.ssl_cert_type(cert_type)
                    .context("failed to configure curl client certificate type")?;
            }
            if let Some(client_key) = &self.client_key {
                easy.ssl_key(client_key).with_context(|| {
                    format!(
                        "failed to configure curl client private key `{}`",
                        client_key.display()
                    )
                })?;
                easy.ssl_key_type("PEM")
                    .context("failed to configure curl client private key type")?;
            }
            if let Some(password) = &self.client_cert_password {
                easy.key_password(password)
                    .context("failed to configure curl client certificate password")?;
            }
        }
        Ok(())
    }

    /// Install certificate-chain and hostname verification for an HTTPS proxy.
    ///
    /// libcurl keeps proxy TLS settings separate from origin TLS settings. The
    /// configured CA is shared, but client identities remain origin-only unless
    /// a dedicated proxy identity is added in the future.
    pub fn configure_https_proxy<H: Handler>(&self, easy: &mut Easy2<H>) -> Result<()> {
        easy.proxy_ssl_verify_peer(self.verify)
            .context("failed to configure curl HTTPS proxy peer verification")?;
        easy.proxy_ssl_verify_host(self.verify)
            .context("failed to configure curl HTTPS proxy host verification")?;
        if let Some(ca_cert) = &self.ca_cert {
            let ca_cert_text = ca_cert.to_str().with_context(|| {
                format!(
                    "curl HTTPS proxy CA certificate path is not valid UTF-8: `{}`",
                    ca_cert.display()
                )
            })?;
            easy.proxy_cainfo(ca_cert_text).with_context(|| {
                format!(
                    "failed to configure curl HTTPS proxy CA certificate `{}`",
                    ca_cert.display()
                )
            })?;
        }
        #[cfg(any(target_os = "macos", target_env = "ohos"))]
        if self.ca_cert.is_some() {
            clear_ca_directory(easy, curl_sys::CURLOPT_PROXY_CAPATH)?;
        } else if self.verify {
            // curl-rust applies explicit certificate environment variables
            // to the origin. Share the same trust sources with HTTPS proxies.
            let file = std::env::var_os("SSL_CERT_FILE");
            let directory = std::env::var_os("SSL_CERT_DIR");
            if let Some(file) = &file {
                easy.proxy_cainfo(file.to_str().context("SSL_CERT_FILE is not valid UTF-8")?)
                    .context("failed to configure HTTPS proxy SSL_CERT_FILE")?;
            }
            if let Some(directory) = &directory {
                easy.proxy_capath(std::path::Path::new(directory))
                    .context("failed to configure HTTPS proxy SSL_CERT_DIR")?;
            }
            #[cfg(target_env = "ohos")]
            if file.is_none() && directory.is_none() {
                easy.proxy_capath(OHOS_SYSTEM_CA_PATH)
                    .context("configure HarmonyOS system CA certificates for the proxy")?;
            }
        }
        Ok(())
    }
}

/// What the TLS handshake hands to the revocation / Certificate Transparency
/// check, after the library has built and validated the chain.
pub struct HandshakeEvidence<'a> {
    /// DER certificates, leaf first.
    pub chain: &'a [&'a [u8]],
    pub stapled_ocsp: Option<&'a [u8]>,
    pub tls_extension_scts: Option<&'a [u8]>,
    /// No user CA override: the chain was validated against the system roots.
    pub publicly_trusted: bool,
}

/// Returns `Err(reason)` to fail the handshake as revoked.
pub type HandshakeCheck = fn(&HandshakeEvidence<'_>) -> Result<(), String>;

static HANDSHAKE_CHECK: std::sync::OnceLock<HandshakeCheck> = std::sync::OnceLock::new();

type RawHandshakeCheck = unsafe extern "C" fn(
    chain: *const *const u8,
    chain_lens: *const usize,
    chain_count: usize,
    ocsp: *const u8,
    ocsp_len: usize,
    sct: *const u8,
    sct_len: usize,
    publicly_trusted: std::ffi::c_int,
) -> std::ffi::c_int;

unsafe extern "C" {
    /// Defined in the vendored libcurl (`vtls/openssl.c`, patch "Aries").
    fn aries_curl_set_handshake_check(check: Option<RawHandshakeCheck>);
}

/// Called by libcurl from the certificate verify callback.
///
/// # Safety
/// `chain` and `chain_lens` must point to `chain_count` valid entries; each
/// non-null pointer/length pair must describe readable memory. libcurl
/// guarantees this for the duration of the call.
unsafe extern "C" fn raw_handshake_check(
    chain: *const *const u8,
    chain_lens: *const usize,
    chain_count: usize,
    ocsp: *const u8,
    ocsp_len: usize,
    sct: *const u8,
    sct_len: usize,
    publicly_trusted: std::ffi::c_int,
) -> std::ffi::c_int {
    let Some(check) = HANDSHAKE_CHECK.get() else {
        return 0;
    };
    let slice = |ptr: *const u8, len: usize| -> Option<&'static [u8]> {
        // SAFETY: see the function contract; lengths come from libcurl.
        (!ptr.is_null() && len > 0).then(|| unsafe { std::slice::from_raw_parts(ptr, len) })
    };
    let certs: Vec<&[u8]> = (0..chain_count)
        .filter_map(|index| {
            // SAFETY: `index < chain_count` and both arrays have that length.
            let (ptr, len) = unsafe { (*chain.add(index), *chain_lens.add(index)) };
            slice(ptr, len)
        })
        .collect();
    let evidence = HandshakeEvidence {
        chain: &certs,
        stapled_ocsp: slice(ocsp, ocsp_len),
        tls_extension_scts: slice(sct, sct_len),
        publicly_trusted: publicly_trusted != 0,
    };
    // A panic must not unwind into C.
    let outcome = std::panic::catch_unwind(|| check(&evidence));
    match outcome {
        Ok(Ok(())) => 0,
        Ok(Err(reason)) => {
            tracing::warn!("TLS handshake rejected by revocation policy: {reason}");
            1
        }
        Err(_) => 0,
    }
}

/// Register the revocation / Certificate Transparency check. `aries-fetch`
/// calls this once at startup; without it the handshake only does the TLS
/// library's own validation. A second call is ignored.
pub fn set_handshake_check(check: HandshakeCheck) {
    if HANDSHAKE_CHECK.set(check).is_ok() {
        // SAFETY: the trampoline has the C signature libcurl expects and
        // lives for the whole process.
        unsafe { aries_curl_set_handshake_check(Some(raw_handshake_check)) };
    }
}

/// `ARIES_TLS_MIMIC=0` restores the TLS library's own ClientHello. The
/// vendored libcurl reads the same variable for the AWS-LC-only settings
/// (GREASE, extension shuffling, ALPS, certificate compression, ECH GREASE).
fn mimic_enabled() -> bool {
    std::env::var_os("ARIES_TLS_MIMIC").is_none_or(|value| value != "0")
}

fn set_string_option<H: Handler>(
    easy: &mut Easy2<H>,
    option: curl_sys::CURLoption,
    value: &str,
) -> Result<()> {
    let value = std::ffi::CString::new(value).context("TLS option contains a NUL byte")?;
    // SAFETY: `easy` is exclusively borrowed, `option` is a string option and
    // libcurl copies the NUL-terminated string during the call.
    let result = unsafe { curl_sys::curl_easy_setopt(easy.raw(), option, value.as_ptr()) };
    if result != curl_sys::CURLE_OK {
        return Err(curl::Error::new(result)).context("failed to configure Chrome TLS groups");
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_env = "ohos"))]
fn clear_ca_directory<H: Handler>(easy: &mut Easy2<H>, option: curl_sys::CURLoption) -> Result<()> {
    // SAFETY: the caller supplies a CA directory string option, `easy` is
    // exclusively borrowed, and libcurl accepts NULL to clear this setting.
    let result = unsafe {
        curl_sys::curl_easy_setopt(easy.raw(), option, std::ptr::null::<std::ffi::c_char>())
    };
    if result != curl_sys::CURLE_OK {
        return Err(curl::Error::new(result)).context("failed to clear curl CA directory override");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_omits_client_certificate_password() {
        let config = CurlTlsConfig {
            client_cert_password: Some("private-certificate-password".to_owned()),
            ..CurlTlsConfig::default()
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("private-certificate-password"));
        assert!(debug.contains("[REDACTED]"));
    }
}

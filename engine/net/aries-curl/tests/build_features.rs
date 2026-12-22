//! The vendored network library must report the codecs and protocols the
//! browser advertises (`Accept-Encoding: zstd`, HTTP/3 via Alt-Svc).

#[test]
fn vendored_libcurl_reports_zstd_brotli_http2_and_http3() {
    let version = curl::Version::get();
    assert!(version.feature_zstd(), "zstd decoding is not built in");
    assert!(version.feature_brotli(), "brotli decoding is not built in");
    assert!(version.feature_http2(), "HTTP/2 is not built in");
    assert!(version.feature_http3(), "HTTP/3 is not built in");
    assert!(version.feature_altsvc(), "Alt-Svc is not built in");
}

/// Needs the internet: `cargo test -p aries-curl --test build_features -- --ignored`.
#[test]
#[ignore]
fn live_http3_and_zstd() {
    use curl::easy::{Easy, HttpVersion};

    let mut easy = Easy::new();
    easy.url("https://cloudflare-quic.com/").unwrap();
    easy.http_version(HttpVersion::V3).unwrap();
    easy.perform().expect("HTTP/3 request failed");
    assert_eq!(easy.response_code().unwrap(), 200);
    // CURLINFO_HTTP_VERSION reports CURL_HTTP_VERSION_3 (30).
    let mut version: std::os::raw::c_long = 0;
    let rc = unsafe {
        curl_sys::curl_easy_getinfo(easy.raw(), curl_sys::CURLINFO_LONG + 46, &mut version)
    };
    assert_eq!(rc, curl_sys::CURLE_OK);
    assert_eq!(version, 30, "the response did not come over HTTP/3");

    let mut easy = Easy::new();
    easy.url("https://www.instagram.com/").unwrap();
    easy.useragent(
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
         Chrome/156.0.0.0 Safari/537.36",
    )
    .unwrap();
    easy.accept_encoding("zstd").unwrap();
    let mut body = Vec::new();
    let mut encoding = String::new();
    {
        let mut transfer = easy.transfer();
        transfer
            .header_function(|line| {
                let line = String::from_utf8_lossy(line).to_ascii_lowercase();
                if let Some(value) = line.strip_prefix("content-encoding:") {
                    encoding = value.trim().to_owned();
                }
                true
            })
            .unwrap();
        transfer
            .write_function(|data| {
                body.extend_from_slice(data);
                Ok(data.len())
            })
            .unwrap();
        transfer.perform().expect("zstd request failed");
    }
    assert_eq!(encoding, "zstd", "the server did not send zstd");
    // libcurl decoded it: the body is HTML text, not zstd frames.
    let text = String::from_utf8_lossy(&body[..body.len().min(4096)]).to_ascii_lowercase();
    assert!(text.contains("<html") || text.contains("<!doctype"), "zstd body was not decoded");
}

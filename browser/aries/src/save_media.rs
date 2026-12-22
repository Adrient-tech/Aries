//! "Save image as…" and "Save link as…" from the page context menu.
//!
//! The context menu runs in the window, but only the engine's network client
//! has the page's cookies and credentials, so the file is fetched the way the
//! favicon loader fetches icons, written next to the download list's own
//! files, and adopted into the list so it shows like any other download.

use std::path::PathBuf;

use aries_fetch::{
    BrowserRequestMetadata, FetchCancelHandle, Request, RequestCredentialsMode, RequestMode,
    RequestResourceType, ensure_http_status_success,
};
use url::Url;

/// The largest resource this path saves. A Google-Images preview or an
/// original photo stays far below this; a direct stream to a video file does
/// not belong in the context menu.
const MAX_SAVE_BYTES: usize = 512 * 1024 * 1024;

/// One saved resource: where the file landed and what it is called in the
/// download list.
#[derive(Debug, Clone)]
pub struct SavedMedia {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
}

/// The page script that makes a remote tab download `url`, the way a link
/// with `download` does. Runs in the page so the request carries its cookies.
pub fn download_script(url: &str, document: Option<&str>) -> String {
    let name = Url::parse(url)
        .ok()
        .or_else(|| document.and_then(|document| Url::parse(document).ok()))
        .map(|resource| file_name(&resource, None, "download"))
        .unwrap_or_else(|| "download".to_owned());
    let url = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_owned());
    let name = serde_json::to_string(&name).unwrap_or_else(|_| "\"download\"".to_owned());
    format!(
        "(() => {{ const link = document.createElement('a');\
         link.href = {url}; link.download = {name}; link.rel = 'noopener';\
         document.body.appendChild(link); link.click(); link.remove();\
         return 'started'; }})()"
    )
}

/// Fetches `url` with the page's credentials and writes it into `directory`.
pub async fn save_resource(
    client: &aries_core::network::ResourceRequestClient,
    document: &Url,
    url: &Url,
    fallback_name: &str,
    directory: &std::path::Path,
) -> anyhow::Result<SavedMedia> {
    let (bytes, final_url, content_type) = fetch_resource(client, document, url).await?;
    let name = file_name(&final_url, content_type.as_deref(), fallback_name);
    let path = free_path(directory, &name)?;
    tokio::fs::create_dir_all(directory).await?;
    tokio::fs::write(&path, &bytes).await?;
    Ok(SavedMedia {
        size: bytes.len() as u64,
        name,
        path,
    })
}

/// Fetches `url` with the page's credentials and returns the bytes.
///
/// `document` is the page the menu was opened on; it drives referrer and
/// credential decisions.
async fn fetch_resource(
    client: &aries_core::network::ResourceRequestClient,
    document: &Url,
    url: &Url,
) -> anyhow::Result<(Vec<u8>, Url, Option<String>)> {
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https" | "data"),
        "only http, https and data URLs can be saved"
    );
    let request = Request::new_browser("GET", url.clone(), None, Vec::new(), document.into())
        .with_initiator_url(document)
        .without_inferred_referrer()
        .with_request_mode(RequestMode::NoCors)
        .with_credentials_mode(RequestCredentialsMode::Include)
        .with_browser_request_metadata(BrowserRequestMetadata::Image)
        .with_resource_type(RequestResourceType::Image)
        .with_page_network_policy();
    let mut response = client
        .fetch_raw_stream_with_cancel(request, FetchCancelHandle::new())
        .await?;
    ensure_http_status_success(response.final_url.as_str(), response.status, false)?;

    let mut bytes = Vec::new();
    while let Some(chunk) = response.next_chunk().await {
        anyhow::ensure!(
            chunk.len() <= MAX_SAVE_BYTES - bytes.len(),
            "the file is too large to save"
        );
        bytes.extend_from_slice(&chunk);
    }
    let content_type = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| String::from_utf8_lossy(value).to_string());
    let final_url = response.final_url.clone();
    response.finish().await?;
    Ok((bytes, final_url, content_type))
}

/// Decodes `%XX` escapes so a file keeps the name the page shows instead of
/// `%20` sequences. Invalid escapes are left as written.
fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = bytes.get(index + 1..index + 3).and_then(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        });
        match (bytes[index], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                index += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Picks a file name from the URL's last path segment; falls back to the
/// content-type's subtype, then the caller's fallback.
pub fn file_name(url: &Url, content_type: Option<&str>, fallback: &str) -> String {
    let from_path = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .map(percent_decode)
        .map(|segment| segment.trim().to_owned())
        .filter(|segment| !segment.is_empty() && *segment != "/");
    if let Some(name) = from_path {
        return aries_core::download::sanitize_filename(&name);
    }
    let extension = content_type
        .and_then(|mime| mime.split(';').next())
        .and_then(|mime| mime.trim().rsplit('/').next())
        .filter(|subtype| !subtype.is_empty());
    match extension {
        Some(extension) => {
            aries_core::download::sanitize_filename(&format!("{fallback}.{extension}"))
        }
        None => aries_core::download::sanitize_filename(fallback),
    }
}

/// A free path in `directory` for `name`, adding " (2)", " (3)"… before the
/// extension.
pub fn free_path(directory: &std::path::Path, name: &str) -> anyhow::Result<PathBuf> {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_owned(), extension.to_owned()),
        _ => (name.to_owned(), String::new()),
    };
    let mut candidate = directory.join(name);
    let mut number = 1;
    while candidate.exists() {
        number += 1;
        candidate = directory.join(if extension.is_empty() {
            format!("{stem} ({number})")
        } else {
            format!("{stem} ({number}).{extension}")
        });
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn name_from_url_path_wins() {
        let url = url::Url::parse("https://example.test/photos/harbour%20view.png?v=2").unwrap();
        assert_eq!(
            file_name(&url, Some("image/jpeg"), "image"),
            "harbour view.png"
        );
    }

    #[test]
    fn bare_url_falls_back_to_the_content_type_subtype() {
        let url = url::Url::parse("https://example.test/").unwrap();
        assert_eq!(file_name(&url, Some("image/avif"), "image"), "image.avif");
        assert_eq!(file_name(&url, None, "image"), "image");
    }

    #[test]
    fn names_stay_sanitized() {
        let url = url::Url::parse("https://example.test/x/../../y").unwrap();
        let name = file_name(&url, None, "save");
        assert!(!name.contains(".."), "{name}");
        assert!(!name.contains('/'), "{name}");
    }
}

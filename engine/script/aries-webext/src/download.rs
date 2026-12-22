//! Fetching extension packages. Blocking: call from a worker thread.

use std::time::Duration;

use curl::easy::Easy;
use thiserror::Error;

use crate::{ExtensionId, crx::MAX_CRX_SIZE, store};

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("network error: {0}")]
    Curl(#[from] curl::Error),
    #[error("the server answered HTTP {0}")]
    Status(u32),
    #[error("the package is larger than the {MAX_CRX_SIZE}-byte limit")]
    TooLarge,
    #[error("the package does not match the hash the store reported")]
    HashMismatch,
}

/// GETs `url` (following redirects) into memory, capped at `limit` bytes.
pub fn get(url: &str, limit: usize) -> Result<Vec<u8>, DownloadError> {
    let mut easy = Easy::new();
    easy.url(url)?;
    easy.follow_location(true)?;
    easy.max_redirections(5)?;
    easy.connect_timeout(Duration::from_secs(15))?;
    easy.timeout(Duration::from_secs(180))?;
    easy.useragent(&format!("Aries/{} (extension install)", env!("CARGO_PKG_VERSION")))?;
    let mut body: Vec<u8> = Vec::new();
    let too_large = std::cell::Cell::new(false);
    {
        let mut transfer = easy.transfer();
        transfer.write_function(|data| {
            if body.len() + data.len() > limit {
                too_large.set(true);
                // Returning a short count aborts the transfer.
                return Ok(0);
            }
            body.extend_from_slice(data);
            Ok(data.len())
        })?;
        let result = transfer.perform();
        if too_large.get() {
            return Err(DownloadError::TooLarge);
        }
        result?;
    }
    let code = easy.response_code()?;
    if code != 200 {
        return Err(DownloadError::Status(code));
    }
    Ok(body)
}

/// Downloads the current CRX of a Web Store extension.
pub fn download_crx(id: &ExtensionId) -> Result<Vec<u8>, DownloadError> {
    get(&store::download_url(id, store::CHROME_VERSION), MAX_CRX_SIZE)
}

/// Asks the store which version is current; `None` when it has no answer.
pub fn latest_version(id: &ExtensionId) -> Option<store::UpdateInfo> {
    let url = store::update_check_url(&[(id.clone(), "0.0.0.1")], store::CHROME_VERSION);
    let body = get(&url, 1024 * 1024).ok()?;
    let xml = String::from_utf8(body).ok()?;
    store::parse_update_response(&xml).into_iter().find(|info| info.id == *id)
}

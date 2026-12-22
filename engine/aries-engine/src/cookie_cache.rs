use std::path::Path;

use anyhow::{Context, Result};
use aries_cookie_cache::{
    load_cookie_cache as load_persisted_cookie_cache,
    save_cookie_cache as save_persisted_cookie_cache,
};
use aries_cookie_jar::StoredCookie;
use aries_core::runtime::Browser;

pub use aries_cookie_cache::{load_cookie_file, save_cookie_file, write_cookie_file};

pub fn load_browser_cookie_cache(browser: &Browser, path: impl AsRef<Path>) -> Result<usize> {
    browser.import_cookies(load_cookie_cache(path)?)
}

pub fn load_cookie_cache(path: impl AsRef<Path>) -> Result<Vec<StoredCookie>> {
    load_persisted_cookie_cache(path)
}

pub fn load_browser_cookie_file(browser: &Browser, path: impl AsRef<Path>) -> Result<usize> {
    browser.import_cookies(load_cookie_file(path)?)
}

pub fn save_browser_cookie_file(
    browser: &Browser,
    path: impl AsRef<Path>,
) -> Result<aries_cookie_cache::CookieFileSaveReport> {
    let path = path.as_ref();
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        anyhow::ensure!(parent.is_dir(), "cookie jar directory does not exist");
    }
    let cookies = browser
        .cookies()
        .context("failed to snapshot browser cookies for cookie jar")?;
    aries_cookie_cache::save_cookie_file(path, cookies)
}

pub fn write_browser_cookie_file(
    browser: &Browser,
    writer: impl std::io::Write,
) -> Result<aries_cookie_cache::CookieFileSaveReport> {
    let cookies = browser
        .cookies()
        .context("failed to snapshot browser cookies for cookie jar")?;
    aries_cookie_cache::write_cookie_file(writer, cookies)
}

pub fn save_browser_cookie_cache(browser: &Browser, path: impl AsRef<Path>) -> Result<()> {
    save_cookie_cache(
        path,
        browser
            .cookies()
            .context("failed to snapshot browser cookies for cache")?,
    )
}

pub fn save_cookie_cache(
    path: impl AsRef<Path>,
    cookies: impl IntoIterator<Item = StoredCookie>,
) -> Result<()> {
    save_persisted_cookie_cache(path, cookies)
}

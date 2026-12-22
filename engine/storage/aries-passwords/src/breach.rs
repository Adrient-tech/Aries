//! Breach check with Have I Been Pwned's k-anonymity range API.
//!
//! Only the first five hex characters of a password's SHA-1 leave the
//! device, never the password or the full hash. The `Add-Padding` header asks
//! the service to pad answers so their size does not hint at the match.
//! Service: https://haveibeenpwned.com/API/v3#PwnedPasswords

use std::collections::HashMap;
use std::time::Duration;

use curl::easy::{Easy, List};
use sha1::{Digest, Sha1};

use crate::PasswordError;

const RANGE_URL: &str = "https://api.pwnedpasswords.com/range/";

/// Uppercase hex SHA-1 split into the 5-character prefix and the rest.
fn hash_parts(password: &str) -> (String, String) {
    let digest = hex::encode_upper(Sha1::digest(password.as_bytes()));
    let (prefix, suffix) = digest.split_at(5);
    (prefix.to_owned(), suffix.to_owned())
}

/// Fetches the suffix -> count table for one prefix.
fn fetch_range(prefix: &str) -> Result<HashMap<String, u64>, PasswordError> {
    let mut easy = Easy::new();
    let net = |e: curl::Error| PasswordError::Network(e.to_string());
    easy.url(&format!("{RANGE_URL}{prefix}")).map_err(net)?;
    easy.useragent(concat!("Aries-Passwords/", env!("CARGO_PKG_VERSION"))).map_err(net)?;
    easy.connect_timeout(Duration::from_secs(10)).map_err(net)?;
    easy.timeout(Duration::from_secs(20)).map_err(net)?;
    let mut headers = List::new();
    headers.append("Add-Padding: true").map_err(net)?;
    easy.http_headers(headers).map_err(net)?;
    let mut body = Vec::new();
    {
        let mut transfer = easy.transfer();
        transfer
            .write_function(|data| {
                body.extend_from_slice(data);
                Ok(data.len())
            })
            .map_err(net)?;
        transfer.perform().map_err(net)?;
    }
    let status = easy.response_code().map_err(net)?;
    if status != 200 {
        return Err(PasswordError::Network(format!("breach service answered {status}")));
    }
    let text = String::from_utf8_lossy(&body);
    let mut table = HashMap::new();
    for line in text.lines() {
        if let Some((suffix, count)) = line.trim().split_once(':')
            && let Ok(count) = count.trim().parse::<u64>()
            && count > 0
        {
            table.insert(suffix.trim().to_ascii_uppercase(), count);
        }
    }
    Ok(table)
}

/// How many times `password` appears in known breaches (0 = not found).
pub fn pwned_count(password: &str) -> Result<u64, PasswordError> {
    let (prefix, suffix) = hash_parts(password);
    Ok(fetch_range(&prefix)?.get(&suffix).copied().unwrap_or(0))
}

/// Checks many passwords with one request per distinct prefix. Returns the
/// breach count for each input, in order.
pub fn pwned_counts(passwords: &[&str]) -> Result<Vec<u64>, PasswordError> {
    let parts: Vec<(String, String)> = passwords.iter().map(|p| hash_parts(p)).collect();
    let mut tables: HashMap<String, HashMap<String, u64>> = HashMap::new();
    let mut out = Vec::with_capacity(parts.len());
    for (prefix, suffix) in &parts {
        if !tables.contains_key(prefix) {
            tables.insert(prefix.clone(), fetch_range(prefix)?);
        }
        out.push(tables[prefix].get(suffix).copied().unwrap_or(0));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_known_hash() {
        // SHA-1("password") = 5BAA61E4C9B93F3F0682250B6CF8331B7EE68FD8
        let (prefix, suffix) = hash_parts("password");
        assert_eq!(prefix, "5BAA6");
        assert_eq!(suffix, "1E4C9B93F3F0682250B6CF8331B7EE68FD8");
    }
}

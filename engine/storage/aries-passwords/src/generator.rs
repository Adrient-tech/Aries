//! Password generator. Uses the operating system's random source and picks
//! characters without modulo bias.

use rand::RngCore;
use rand::rngs::OsRng;
use serde::Deserialize;

use crate::PasswordError;

const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz"; // no 'l'
const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ"; // no 'I', 'O'
const DIGITS: &[u8] = b"23456789"; // no '0', '1'
const SYMBOLS: &[u8] = b"!@#$%^&*-_=+?";

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct GeneratorOptions {
    pub length: usize,
    pub lowercase: bool,
    pub uppercase: bool,
    pub digits: bool,
    pub symbols: bool,
}

impl Default for GeneratorOptions {
    fn default() -> Self {
        Self { length: 20, lowercase: true, uppercase: true, digits: true, symbols: true }
    }
}

/// A uniform random index in `0..bound` (rejection sampling).
fn below(bound: usize) -> usize {
    debug_assert!(bound > 0 && bound <= 256);
    let limit = 256 - (256 % bound);
    loop {
        let mut byte = [0u8; 1];
        OsRng.fill_bytes(&mut byte);
        if (byte[0] as usize) < limit {
            return byte[0] as usize % bound;
        }
    }
}

/// Makes a password with at least one character from every chosen set.
pub fn generate(options: &GeneratorOptions) -> Result<String, PasswordError> {
    let mut sets: Vec<&[u8]> = Vec::new();
    if options.lowercase {
        sets.push(LOWER);
    }
    if options.uppercase {
        sets.push(UPPER);
    }
    if options.digits {
        sets.push(DIGITS);
    }
    if options.symbols {
        sets.push(SYMBOLS);
    }
    if sets.is_empty() {
        return Err(PasswordError::Invalid("choose at least one kind of character".into()));
    }
    if options.length < sets.len().max(8) || options.length > 128 {
        return Err(PasswordError::Invalid("length must be 8 to 128".into()));
    }
    let all: Vec<u8> = sets.iter().flat_map(|set| set.iter().copied()).collect();
    let mut out: Vec<u8> = sets.iter().map(|set| set[below(set.len())]).collect();
    while out.len() < options.length {
        out.push(all[below(all.len())]);
    }
    // Fisher-Yates shuffle so the guaranteed characters are not up front.
    for i in (1..out.len()).rev() {
        out.swap(i, below(i + 1));
    }
    Ok(String::from_utf8(out).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_every_set() {
        let password = generate(&GeneratorOptions::default()).unwrap();
        assert_eq!(password.len(), 20);
        assert!(password.bytes().any(|b| b.is_ascii_digit()));
        assert!(password.bytes().any(|b| b.is_ascii_uppercase()));
        assert!(password.bytes().any(|b| b.is_ascii_lowercase()));
        assert!(password.bytes().any(|b| SYMBOLS.contains(&b)));
    }

    #[test]
    fn rejects_empty_choice() {
        let options = GeneratorOptions {
            lowercase: false,
            uppercase: false,
            digits: false,
            symbols: false,
            ..Default::default()
        };
        assert!(generate(&options).is_err());
    }
}

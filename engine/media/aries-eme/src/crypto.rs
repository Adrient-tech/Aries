//! AES-128 sample decryption for the four Common Encryption schemes
//! (ISO/IEC 23001-7): `cenc` (CTR), `cens` (CTR with a block pattern),
//! `cbc1` (CBC) and `cbcs` (CBC with a block pattern and a constant IV).

use openssl::symm::{Cipher, Crypter, Mode};
use std::ops::Range;

pub const BLOCK: usize = 16;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Scheme {
    Cenc,
    Cens,
    Cbc1,
    Cbcs,
}

impl Scheme {
    pub fn from_fourcc(code: &[u8]) -> Option<Self> {
        match code {
            b"cenc" => Some(Self::Cenc),
            b"cens" => Some(Self::Cens),
            b"cbc1" => Some(Self::Cbc1),
            b"cbcs" => Some(Self::Cbcs),
            _ => None,
        }
    }
}

/// One subsample entry: `clear` bytes, then `encrypted` bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Subsample {
    pub clear: u32,
    pub encrypted: u32,
}

fn crypt(cipher: Cipher, mode: Mode, key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) -> Result<(), String> {
    if data.is_empty() {
        return Ok(());
    }
    let mut crypter = Crypter::new(cipher, mode, key, Some(iv)).map_err(|error| error.to_string())?;
    crypter.pad(false);
    let mut out = vec![0_u8; data.len() + BLOCK];
    let mut written = crypter.update(data, &mut out).map_err(|error| error.to_string())?;
    written += crypter.finalize(&mut out[written..]).map_err(|error| error.to_string())?;
    if written != data.len() {
        return Err("the cipher produced an unexpected length".to_owned());
    }
    data.copy_from_slice(&out[..written]);
    Ok(())
}

/// Runs `mode` over `ranges` of `data` as one continuous stream.
fn stream(
    cipher: Cipher,
    mode: Mode,
    key: &[u8; 16],
    iv: &[u8; 16],
    data: &mut [u8],
    ranges: &[Range<usize>],
) -> Result<(), String> {
    let mut joined = Vec::new();
    for range in ranges {
        joined.extend_from_slice(&data[range.clone()]);
    }
    crypt(cipher, mode, key, iv, &mut joined)?;
    let mut at = 0;
    for range in ranges {
        data[range.clone()].copy_from_slice(&joined[at..at + range.len()]);
        at += range.len();
    }
    Ok(())
}

/// Byte ranges inside `range` a pattern scheme encrypts: `crypt` whole blocks,
/// then `skip` blocks left clear, repeating. A final partial block is clear.
/// `crypt == 0` means every whole block.
fn pattern_ranges(range: Range<usize>, crypt: u8, skip: u8, out: &mut Vec<Range<usize>>) {
    let (crypt, skip) = if crypt == 0 { (1_usize, 0_usize) } else { (usize::from(crypt), usize::from(skip)) };
    let mut at = range.start;
    while at + BLOCK <= range.end {
        let take = crypt.min((range.end - at) / BLOCK);
        out.push(at..at + take * BLOCK);
        at += (take + skip) * BLOCK;
    }
}

fn whole_blocks(range: Range<usize>) -> Range<usize> {
    range.start..range.start + (range.len() / BLOCK) * BLOCK
}

fn counter_block(iv: &[u8]) -> Result<[u8; 16], String> {
    let mut block = [0_u8; 16];
    match iv.len() {
        8 | 16 => block[..iv.len()].copy_from_slice(iv),
        other => return Err(format!("unsupported IV size {other}")),
    }
    Ok(block)
}

fn encrypted_ranges(length: usize, subsamples: &[Subsample]) -> Result<Vec<Range<usize>>, String> {
    if subsamples.is_empty() {
        return Ok(vec![0..length]);
    }
    let mut at = 0_usize;
    let mut ranges = Vec::with_capacity(subsamples.len());
    for subsample in subsamples {
        let start = at.checked_add(subsample.clear as usize).ok_or("subsample overflow")?;
        let end = start.checked_add(subsample.encrypted as usize).ok_or("subsample overflow")?;
        if end > length {
            return Err("the subsamples are longer than the sample".to_owned());
        }
        ranges.push(start..end);
        at = end;
    }
    Ok(ranges)
}

fn apply(
    mode: Mode,
    scheme: Scheme,
    key: &[u8; 16],
    iv: &[u8],
    subsamples: &[Subsample],
    pattern: (u8, u8),
    data: &mut [u8],
) -> Result<(), String> {
    let ranges = encrypted_ranges(data.len(), subsamples)?;
    let iv = counter_block(iv)?;
    match scheme {
        Scheme::Cenc => stream(Cipher::aes_128_ctr(), mode, key, &iv, data, &ranges),
        Scheme::Cens => {
            let mut blocks = Vec::new();
            for range in ranges {
                pattern_ranges(range, pattern.0, pattern.1, &mut blocks);
            }
            stream(Cipher::aes_128_ctr(), mode, key, &iv, data, &blocks)
        }
        Scheme::Cbc1 => {
            let blocks: Vec<Range<usize>> = ranges.into_iter().map(whole_blocks).collect();
            stream(Cipher::aes_128_cbc(), mode, key, &iv, data, &blocks)
        }
        Scheme::Cbcs => {
            // The chain restarts from the constant IV at every subsample.
            for range in ranges {
                let mut blocks = Vec::new();
                pattern_ranges(range, pattern.0, pattern.1, &mut blocks);
                stream(Cipher::aes_128_cbc(), mode, key, &iv, data, &blocks)?;
            }
            Ok(())
        }
    }
}

/// Decrypts one sample in place.
pub fn decrypt_sample(
    scheme: Scheme,
    key: &[u8; 16],
    iv: &[u8],
    subsamples: &[Subsample],
    pattern: (u8, u8),
    data: &mut [u8],
) -> Result<(), String> {
    apply(Mode::Decrypt, scheme, key, iv, subsamples, pattern, data)
}

/// Encrypts with the same layout (fixtures for tests).
#[cfg(test)]
pub(crate) fn encrypt_sample(
    scheme: Scheme,
    key: &[u8; 16],
    iv: &[u8],
    subsamples: &[Subsample],
    pattern: (u8, u8),
    data: &mut [u8],
) {
    apply(Mode::Encrypt, scheme, key, iv, subsamples, pattern, data).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = *b"0123456789abcdef";

    fn sample(length: usize) -> Vec<u8> {
        (0..length).map(|index| (index * 7 + 3) as u8).collect()
    }

    #[test]
    fn every_scheme_round_trips_with_subsamples() {
        let subsamples = [Subsample { clear: 5, encrypted: 70 }, Subsample { clear: 3, encrypted: 45 }];
        for (scheme, iv, pattern) in [
            (Scheme::Cenc, vec![9_u8; 8], (0, 0)),
            (Scheme::Cenc, vec![9_u8; 16], (0, 0)),
            (Scheme::Cens, vec![1_u8; 16], (1, 9)),
            (Scheme::Cbc1, vec![2_u8; 16], (0, 0)),
            (Scheme::Cbcs, vec![3_u8; 16], (1, 9)),
            (Scheme::Cbcs, vec![3_u8; 16], (0, 0)),
        ] {
            let clear = sample(5 + 70 + 3 + 45 + 4);
            let mut data = clear.clone();
            encrypt_sample(scheme, &KEY, &iv, &subsamples, pattern, &mut data);
            assert_ne!(data, clear, "{scheme:?} changed nothing");
            assert_eq!(&data[..5], &clear[..5]);
            assert_eq!(&data[123..], &clear[123..]);
            decrypt_sample(scheme, &KEY, &iv, &subsamples, pattern, &mut data).unwrap();
            assert_eq!(data, clear, "{scheme:?}");
        }
    }

    #[test]
    fn cbc_leaves_a_trailing_partial_block_clear() {
        let clear = sample(40);
        let mut data = clear.clone();
        encrypt_sample(Scheme::Cbc1, &KEY, &[5; 16], &[], (0, 0), &mut data);
        assert_eq!(&data[32..], &clear[32..]);
        assert_ne!(&data[..32], &clear[..32]);
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        let mut data = sample(10);
        assert!(decrypt_sample(Scheme::Cenc, &KEY, &[1; 5], &[], (0, 0), &mut data).is_err());
        let long = [Subsample { clear: 0, encrypted: 99 }];
        assert!(decrypt_sample(Scheme::Cenc, &KEY, &[1; 8], &long, (0, 0), &mut data).is_err());
    }
}

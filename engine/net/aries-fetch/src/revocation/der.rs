//! Minimal DER reader: just enough to take apart certificates, OCSP
//! responses and extensions. Single-byte tags only; lengths up to 4 bytes.

/// One tag-length-value item.
#[derive(Clone, Copy, Debug)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    /// The whole item: tag, length and content.
    pub full: &'a [u8],
}

pub const SEQUENCE: u8 = 0x30;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const OID: u8 = 0x06;
pub const ENUMERATED: u8 = 0x0a;
pub const UTC_TIME: u8 = 0x17;
pub const GENERALIZED_TIME: u8 = 0x18;
pub const BOOLEAN: u8 = 0x01;

/// `[n]` constructed, context specific.
pub const fn context(n: u8) -> u8 {
    0xa0 | n
}

/// `[n]` primitive, context specific.
pub const fn context_primitive(n: u8) -> u8 {
    0x80 | n
}

/// Reads the first item of `input`, returning it and the bytes after it.
pub fn read(input: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    let tag = *input.first()?;
    if tag & 0x1f == 0x1f {
        return None;
    }
    let first = *input.get(1)?;
    let (len, header) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let count = (first & 0x7f) as usize;
        if count == 0 || count > 4 {
            return None;
        }
        let bytes = input.get(2..2 + count)?;
        let len = bytes.iter().fold(0usize, |acc, b| (acc << 8) | *b as usize);
        (len, 2 + count)
    };
    let end = header.checked_add(len)?;
    let full = input.get(..end)?;
    Some((
        Tlv {
            tag,
            content: &full[header..],
            full,
        },
        &input[end..],
    ))
}

/// All items directly inside `content`.
pub fn children(content: &[u8]) -> Option<Vec<Tlv<'_>>> {
    let mut items = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let (item, next) = read(rest)?;
        items.push(item);
        rest = next;
    }
    Some(items)
}

/// Reads one item that must have `tag` and must fill `input` exactly.
pub fn read_exact(input: &[u8], tag: u8) -> Option<Tlv<'_>> {
    let (item, rest) = read(input)?;
    (item.tag == tag && rest.is_empty()).then_some(item)
}

/// Encodes a DER length.
pub fn encode_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
}

/// Encodes one item.
pub fn encode(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    encode_len(content.len(), &mut out);
    out.extend_from_slice(content);
    out
}

/// Value of an INTEGER with leading zero bytes removed, so equal numbers
/// compare equal as bytes.
pub fn integer_bytes(content: &[u8]) -> &[u8] {
    let skip = content
        .iter()
        .take_while(|b| **b == 0)
        .count()
        .min(content.len().saturating_sub(1));
    &content[skip..]
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn digits(text: &[u8], from: usize, count: usize) -> Option<i64> {
    let slice = text.get(from..from + count)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(slice.iter().fold(0i64, |acc, d| acc * 10 + (*d - b'0') as i64))
}

fn civil_to_unix(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<u64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    u64::try_from(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s).ok()
}

/// UTCTime or GeneralizedTime item (UTC, `Z` suffix) to unix seconds.
pub fn parse_time(item: &Tlv<'_>) -> Option<u64> {
    let text = item.content;
    match item.tag {
        UTC_TIME => {
            let yy = digits(text, 0, 2)?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            civil_to_unix(
                year,
                digits(text, 2, 2)?,
                digits(text, 4, 2)?,
                digits(text, 6, 2)?,
                digits(text, 8, 2)?,
                digits(text, 10, 2)?,
            )
        }
        GENERALIZED_TIME => civil_to_unix(
            digits(text, 0, 4)?,
            digits(text, 4, 2)?,
            digits(text, 6, 2)?,
            digits(text, 8, 2)?,
            digits(text, 10, 2)?,
            digits(text, 12, 2)?,
        ),
        _ => None,
    }
}

/// `2020-01-01T08:00:00Z` to unix seconds.
pub fn parse_rfc3339(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    civil_to_unix(
        digits(b, 0, 4)?,
        digits(b, 5, 2)?,
        digits(b, 8, 2)?,
        digits(b, 11, 2)?,
        digits(b, 14, 2)?,
        digits(b, 17, 2)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_items() {
        let inner = encode(INTEGER, &[0x01, 0x02]);
        let outer = encode(SEQUENCE, &inner);
        let (item, rest) = read(&outer).unwrap();
        assert!(rest.is_empty());
        assert_eq!(item.tag, SEQUENCE);
        let kids = children(item.content).unwrap();
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].content, &[1, 2]);
    }

    #[test]
    fn long_lengths_round_trip() {
        let body = vec![7u8; 300];
        let encoded = encode(OCTET_STRING, &body);
        assert_eq!(&encoded[..4], &[0x04, 0x82, 0x01, 0x2c]);
        assert_eq!(read(&encoded).unwrap().0.content, &body[..]);
    }

    #[test]
    fn truncated_input_is_refused() {
        assert!(read(&[0x30, 0x05, 0x01]).is_none());
        assert!(read(&[]).is_none());
    }

    #[test]
    fn parses_times() {
        assert_eq!(parse_rfc3339("2018-04-30T00:00:00Z"), Some(1_525_046_400));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        let t = encode(UTC_TIME, b"180430000000Z");
        assert_eq!(parse_time(&read(&t).unwrap().0), Some(1_525_046_400));
        let g = encode(GENERALIZED_TIME, b"20180430000000Z");
        assert_eq!(parse_time(&read(&g).unwrap().0), Some(1_525_046_400));
    }

    #[test]
    fn integer_normalisation() {
        assert_eq!(integer_bytes(&[0, 0, 5]), &[5]);
        assert_eq!(integer_bytes(&[0]), &[0]);
    }
}

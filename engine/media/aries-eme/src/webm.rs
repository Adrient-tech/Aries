//! WebM Encryption (the WebM container's Common Encryption profile).
//!
//! Initialization segment: every `TrackEntry` with `ContentEncodings` →
//! `ContentEncryption` (AES, `ContentEncKeyID`) is recorded and its
//! `ContentEncodings` element is replaced by a `Void` element of the same
//! size, so the decoder sees a clear track and no other size changes.
//! The key ids are reported as `webm` init data.
//!
//! Media segment: the encrypted frame of each `SimpleBlock` / `Block` is
//! `signal byte`, then (when encrypted) an 8-byte IV and, when partitioned, a
//! partition count and offsets. Frames are decrypted with AES-128-CTR (IV ‖ 0),
//! the signal/IV/partition header is removed, and the sizes of the enclosing
//! `BlockGroup`, `Cluster` and `Segment` are rewritten (unknown sizes stay unknown).
//!
//! Limits: laced blocks are passed through unchanged (WebM Encryption does not
//! define lacing with encryption); an element that runs past the appended bytes
//! makes the whole buffer pass through unchanged, so clusters must be appended
//! whole (players do).

use crate::cdm::{ContentDecryptionModule, DecryptRequest};
use crate::crypto::{Scheme, Subsample};
use std::collections::HashMap;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_CONTENT_ENCODINGS: u32 = 0x6D80;
const ID_CONTENT_ENCODING: u32 = 0x6240;
const ID_CONTENT_ENCRYPTION: u32 = 0x5035;
const ID_CONTENT_ENC_KEY_ID: u32 = 0x47E2;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_VOID: u32 = 0xEC;
/// Segment-level elements that end an unknown-size Cluster.
const SEGMENT_LEVEL: &[u32] = &[ID_CLUSTER, 0x1C53_BB6B, 0x1254_C367, 0x1043_A770, 0x1941_A469, 0x114D_9B74, 0x1549_A966, ID_TRACKS];
const UNKNOWN: u64 = u64::MAX;

pub(crate) fn looks_like_webm(data: &[u8]) -> bool {
    matches!(read_id(data, 0), Some((ID_EBML | ID_SEGMENT | ID_CLUSTER, _)))
}

fn read_id(data: &[u8], at: usize) -> Option<(u32, usize)> {
    let first = *data.get(at)?;
    let length = first.leading_zeros() as usize + 1;
    if length > 4 {
        return None;
    }
    let mut id = 0_u32;
    for byte in data.get(at..at + length)? {
        id = (id << 8) | u32::from(*byte);
    }
    Some((id, length))
}

fn read_size(data: &[u8], at: usize) -> Option<(u64, usize)> {
    let first = *data.get(at)?;
    let length = first.leading_zeros() as usize + 1;
    if length > 8 {
        return None;
    }
    let mut value = u64::from(first) & ((1_u64 << (8 - length)) - 1);
    let mut all_ones = value == (1_u64 << (8 - length)) - 1;
    for byte in data.get(at + 1..at + length)? {
        value = (value << 8) | u64::from(*byte);
        all_ones &= *byte == 0xff;
    }
    Some((if all_ones { UNKNOWN } else { value }, length))
}

fn write_id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
    out.extend_from_slice(&bytes[skip..]);
}

fn write_size(out: &mut Vec<u8>, size: u64) {
    if size == UNKNOWN {
        out.extend_from_slice(&[0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        return;
    }
    let mut length = 1;
    while length < 8 && size >= (1_u64 << (7 * length)) - 1 {
        length += 1;
    }
    let marked = size | (1_u64 << (7 * length));
    out.extend_from_slice(&marked.to_be_bytes()[8 - length..]);
}

#[derive(Clone, Copy)]
struct Element {
    id: u32,
    start: usize,
    data: usize,
    /// End of the element, or of the buffer for an unknown size.
    end: usize,
    unknown: bool,
}

fn element(data: &[u8], at: usize, limit: usize) -> Option<Element> {
    let (id, id_len) = read_id(data, at)?;
    let (size, size_len) = read_size(data, at + id_len)?;
    let body = at + id_len + size_len;
    if size == UNKNOWN {
        return Some(Element { id, start: at, data: body, end: limit, unknown: true });
    }
    let end = body.checked_add(usize::try_from(size).ok()?)?;
    (end <= limit).then_some(Element { id, start: at, data: body, end, unknown: false })
}

fn read_uint(data: &[u8]) -> u64 {
    data.iter().take(8).fold(0, |acc, &byte| (acc << 8) | u64::from(byte))
}

/// Track number -> key id of the encrypted tracks seen in initialization segments.
#[derive(Default)]
pub(crate) struct WebmState {
    keys: HashMap<u64, Vec<u8>>,
}

pub(crate) struct WebmOutcome {
    pub data: Vec<u8>,
    pub key_ids: Vec<Vec<u8>>,
    pub missing: Vec<Vec<u8>>,
    pub decrypted: usize,
}

struct Ctx<'a> {
    cdm: &'a dyn ContentDecryptionModule,
    patches: Vec<(usize, usize)>,
    key_ids: Vec<Vec<u8>>,
    missing: Vec<Vec<u8>>,
    decrypted: usize,
}

impl WebmState {
    /// Processes one appended buffer. On a parse problem the input is returned unchanged.
    pub(crate) fn process(&mut self, input: &[u8], cdm: &dyn ContentDecryptionModule) -> WebmOutcome {
        let mut ctx = Ctx { cdm, patches: Vec::new(), key_ids: Vec::new(), missing: Vec::new(), decrypted: 0 };
        let mut data = input.to_vec();
        // Pass 1: track headers (sizes unchanged).
        let length = data.len();
        self.scan_tracks(&mut data, 0, length, &mut ctx);
        for (start, length) in std::mem::take(&mut ctx.patches) {
            write_void(&mut data[start..start + length]);
        }
        // Pass 2: blocks (sizes change).
        let output = match self.rewrite_level(&data, 0, data.len(), &mut ctx, 0) {
            Some((bytes, _)) if ctx.missing.is_empty() => bytes,
            // A missing key or a parse problem keeps the (header-patched) input.
            _ => data,
        };
        ctx.missing.sort();
        ctx.missing.dedup();
        WebmOutcome { data: output, key_ids: ctx.key_ids, missing: ctx.missing, decrypted: ctx.decrypted }
    }

    fn scan_tracks(&mut self, data: &mut [u8], from: usize, to: usize, ctx: &mut Ctx<'_>) {
        let mut at = from;
        while at < to {
            let Some(el) = element(data, at, to) else { return };
            match el.id {
                ID_EBML => {}
                ID_SEGMENT | ID_TRACKS => self.scan_tracks(data, el.data, el.end, ctx),
                ID_TRACK_ENTRY => self.track_entry(data, el, ctx),
                _ => {}
            }
            if el.unknown {
                return;
            }
            at = el.end;
        }
    }

    fn track_entry(&mut self, data: &[u8], entry: Element, ctx: &mut Ctx<'_>) {
        let mut number = None;
        let mut encodings = None;
        let mut key_id = None;
        let mut at = entry.data;
        while at < entry.end {
            let Some(el) = element(data, at, entry.end) else { break };
            match el.id {
                ID_TRACK_NUMBER => number = Some(read_uint(&data[el.data..el.end])),
                ID_CONTENT_ENCODINGS => {
                    encodings = Some(el);
                    key_id = find_key_id(data, el);
                }
                _ => {}
            }
            at = el.end;
        }
        if let (Some(number), Some(encodings), Some(key_id)) = (number, encodings, key_id) {
            if !ctx.key_ids.contains(&key_id) {
                ctx.key_ids.push(key_id.clone());
            }
            self.keys.insert(number, key_id);
            ctx.patches.push((encodings.start, encodings.end - encodings.start));
        }
    }

    /// Copies elements `from..to`, rewriting blocks of encrypted tracks.
    /// Returns the bytes and where the level ended.
    fn rewrite_level(&self, data: &[u8], from: usize, to: usize, ctx: &mut Ctx<'_>, depth: u8) -> Option<(Vec<u8>, usize)> {
        let mut out = Vec::with_capacity(to - from);
        let mut at = from;
        while at < to {
            let el = element(data, at, to)?;
            match el.id {
                ID_SEGMENT | ID_CLUSTER | ID_BLOCK_GROUP if depth < 4 => {
                    let stop = if el.unknown && el.id == ID_CLUSTER { cluster_end(data, el.data, to) } else { el.end };
                    let (body, _) = self.rewrite_level(data, el.data, stop, ctx, depth + 1)?;
                    write_id(&mut out, el.id);
                    write_size(&mut out, if el.unknown { UNKNOWN } else { body.len() as u64 });
                    out.extend_from_slice(&body);
                    at = stop;
                    continue;
                }
                ID_SIMPLE_BLOCK | ID_BLOCK => {
                    let body = self.block(&data[el.data..el.end], ctx)?;
                    write_id(&mut out, el.id);
                    write_size(&mut out, body.len() as u64);
                    out.extend_from_slice(&body);
                }
                _ => out.extend_from_slice(&data[el.start..el.end]),
            }
            if el.unknown {
                at = to;
            } else {
                at = el.end;
            }
        }
        Some((out, at))
    }

    fn block(&self, block: &[u8], ctx: &mut Ctx<'_>) -> Option<Vec<u8>> {
        let (track, track_len) = read_size(block, 0)?;
        let header = track_len + 3;
        let flags = *block.get(track_len + 2)?;
        let Some(key_id) = self.keys.get(&track) else { return Some(block.to_vec()) };
        if flags & 0x06 != 0 {
            // Laced: not defined for encrypted WebM; leave it to the decoder.
            return Some(block.to_vec());
        }
        let frame = block.get(header..)?;
        let signal = *frame.first()?;
        let mut out = block[..header].to_vec();
        if signal & 0x01 == 0 {
            out.extend_from_slice(&frame[1..]);
            return Some(out);
        }
        let iv = frame.get(1..9)?;
        let mut cursor = 9;
        let mut subsamples = Vec::new();
        if signal & 0x02 != 0 {
            let count = usize::from(*frame.get(cursor)?);
            cursor += 1;
            let mut offsets = Vec::with_capacity(count);
            for _ in 0..count {
                let bytes = frame.get(cursor..cursor + 4)?;
                offsets.push(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize);
                cursor += 4;
            }
            let length = frame.len() - cursor;
            let mut bounds = vec![0];
            bounds.extend(offsets);
            bounds.push(length);
            if bounds.windows(2).any(|w| w[0] > w[1]) {
                return None;
            }
            // Partitions alternate clear, encrypted, clear, ...
            for pair in bounds.windows(2).collect::<Vec<_>>().chunks(2) {
                let clear = pair[0][1] - pair[0][0];
                let encrypted = pair.get(1).map_or(0, |w| w[1] - w[0]);
                subsamples.push(Subsample { clear: clear as u32, encrypted: encrypted as u32 });
            }
        }
        let mut payload = frame.get(cursor..)?.to_vec();
        if !ctx.cdm.has_key(key_id) {
            if !ctx.missing.contains(key_id) {
                ctx.missing.push(key_id.clone());
            }
            return Some(block.to_vec());
        }
        let mut request = DecryptRequest { key_id, scheme: Scheme::Cenc, iv, subsamples: &subsamples, pattern: (0, 0), data: &mut payload };
        ctx.cdm.decrypt(&mut request).ok()?;
        ctx.decrypted += 1;
        out.extend_from_slice(&payload);
        Some(out)
    }
}

fn find_key_id(data: &[u8], encodings: Element) -> Option<Vec<u8>> {
    let mut stack = vec![encodings];
    while let Some(parent) = stack.pop() {
        let mut at = parent.data;
        while at < parent.end {
            let el = element(data, at, parent.end)?;
            match el.id {
                ID_CONTENT_ENCODING | ID_CONTENT_ENCRYPTION => stack.push(el),
                ID_CONTENT_ENC_KEY_ID => return Some(data[el.data..el.end].to_vec()),
                _ => {}
            }
            at = el.end;
        }
    }
    None
}

/// End of an unknown-size Cluster: the next segment-level element or the buffer end.
fn cluster_end(data: &[u8], from: usize, to: usize) -> usize {
    let mut at = from;
    while at < to {
        match read_id(data, at) {
            Some((id, _)) if SEGMENT_LEVEL.contains(&id) => return at,
            _ => {}
        }
        match element(data, at, to) {
            Some(el) if !el.unknown => at = el.end,
            _ => return to,
        }
    }
    to
}

/// Overwrites `region` with one Void element of exactly its length.
fn write_void(region: &mut [u8]) {
    let total = region.len();
    let mut header = Vec::new();
    write_id(&mut header, ID_VOID);
    // An 8-byte size field fits any payload; shorter regions use the 1-byte form.
    if total >= 10 {
        header.push(0x01);
        header.extend_from_slice(&((total - 9) as u64).to_be_bytes()[1..]);
    } else {
        header.push(0x80 | (total - 2) as u8);
    }
    region[..header.len()].copy_from_slice(&header);
    region[header.len()..].fill(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdm::{CdmFactory, SessionType};
    use crate::clearkey::ClearKeyFactory;
    use crate::crypto::encrypt_sample;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        write_id(&mut out, id);
        write_size(&mut out, body.len() as u64);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn sizes_round_trip() {
        for size in [0_u64, 1, 126, 127, 128, 16_382, 16_383, 1 << 30] {
            let mut out = Vec::new();
            write_size(&mut out, size);
            assert_eq!(read_size(&out, 0).unwrap().0, size, "{size}");
        }
        let mut out = Vec::new();
        write_size(&mut out, UNKNOWN);
        assert_eq!(read_size(&out, 0).unwrap().0, UNKNOWN);
    }

    #[test]
    fn void_keeps_the_length() {
        for length in [2_usize, 9, 10, 300] {
            let mut region = vec![0xaa; length];
            write_void(&mut region);
            let e = element(&region, 0, length).unwrap();
            assert_eq!((e.id, e.end), (ID_VOID, length));
        }
    }

    #[test]
    fn an_encrypted_webm_block_is_decrypted_and_its_header_removed() {
        let (kid, key) = (b"webm-key-id-0001".to_vec(), *b"0123456789abcdef");
        let encryption = el(ID_CONTENT_ENCRYPTION, &el(ID_CONTENT_ENC_KEY_ID, &kid));
        let encodings = el(ID_CONTENT_ENCODINGS, &el(ID_CONTENT_ENCODING, &encryption));
        let entry = el(ID_TRACK_ENTRY, &[el(ID_TRACK_NUMBER, &[1]), encodings].concat());
        let init = el(ID_SEGMENT, &el(ID_TRACKS, &entry));

        let plain = b"vp9 frame payload".to_vec();
        let iv = [4_u8; 8];
        let mut cipher = plain.clone();
        encrypt_sample(Scheme::Cenc, &key, &iv, &[], (0, 0), &mut cipher);
        let block = [&[0x81, 0, 0, 0x80, 0x01][..], &iv, &cipher].concat();
        let media = el(ID_CLUSTER, &[el(0xE7, &[0]), el(ID_SIMPLE_BLOCK, &block)].concat());

        let cdm = ClearKeyFactory.create(&crate::cdm::CdmContext::default()).unwrap();
        let mut session = cdm.create_session(SessionType::Temporary, "s".into()).unwrap();
        session.generate_request("webm", &kid).unwrap();
        let mut state = WebmState::default();
        let outcome = state.process(&init, cdm.as_ref());
        assert_eq!(outcome.key_ids, vec![kid.clone()]);
        assert_eq!(outcome.data.len(), init.len());
        assert!(!outcome.data.windows(kid.len()).any(|w| w == kid.as_slice()));

        assert_eq!(state.process(&media, cdm.as_ref()).missing, vec![kid.clone()]);
        let license = serde_json::json!({ "keys": [{ "kty": "oct", "kid": URL_SAFE_NO_PAD.encode(&kid), "k": URL_SAFE_NO_PAD.encode(key) }] });
        session.update(license.to_string().as_bytes()).unwrap();
        let done = state.process(&media, cdm.as_ref());
        assert_eq!(done.decrypted, 1);
        let expected = el(ID_CLUSTER, &[el(0xE7, &[0]), el(ID_SIMPLE_BLOCK, &[&[0x81, 0, 0, 0x80][..], &plain].concat())].concat());
        assert_eq!(done.data, expected);
    }
}

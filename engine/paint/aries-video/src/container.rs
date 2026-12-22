//! Splits Media Source byte streams into initialization and media segments.
//! MP4 streams use `moov` / `moof`+`mdat` boxes; WebM streams use the EBML
//! header plus Segment Info and Tracks, then one Cluster per media segment.

use anyhow::{Result, anyhow, ensure};
use bytes::{Buf, Bytes, BytesMut};

use crate::fragmented::{MAX_TRACK_BYTES, next_mp4_box};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Container {
    Mp4,
    WebM,
}

impl Container {
    pub(super) fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 8 {
            return None;
        }
        if bytes[..4] == EBML_HEADER.to_be_bytes() {
            Some(Self::WebM)
        } else {
            Some(Self::Mp4)
        }
    }
}

/// The bytes to open when only an initialization segment is known.
/// FFmpeg's WebM reader stops with "end of file" if no Cluster follows the
/// Tracks, so an empty Cluster (timestamp 0) is added after them.
pub(super) fn init_only(kind: Option<Container>, init: Bytes) -> Vec<Bytes> {
    const EMPTY_CLUSTER: &[u8] = &[0x1F, 0x43, 0xB6, 0x75, 0x83, 0xE7, 0x81, 0x00];
    match kind {
        Some(Container::WebM) => vec![init, Bytes::from_static(EMPTY_CLUSTER)],
        _ => vec![init],
    }
}

pub(super) enum Segment {
    Init(Bytes),
    Media(Vec<Bytes>),
}

const EBML_HEADER: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const CLUSTER: u32 = 0x1F43_B675;
const TRACKS: u32 = 0x1654_AE6B;
const INFO: u32 = 0x1549_A966;
/// The size field "unknown" in an 8-byte EBML length.
const UNKNOWN_SIZE: [u8; 8] = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];

#[derive(Default)]
pub(super) struct Segmenter {
    kind: Option<Container>,
    pending: BytesMut,
    moof: Option<Bytes>,
    webm_init: BytesMut,
}

impl Segmenter {
    pub(super) fn kind(&self) -> Option<Container> {
        self.kind
    }

    pub(super) fn buffered(&self) -> usize {
        self.pending.len() + self.webm_init.len() + self.moof.as_ref().map_or(0, Bytes::len)
    }

    /// `SourceBuffer.abort()`: drops a half-received segment. The container
    /// kind stays; the next append starts at a segment boundary.
    pub(super) fn reset_parser(&mut self) {
        self.pending.clear();
        self.moof = None;
        self.webm_init.clear();
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        if self.kind.is_none() {
            self.kind = Container::sniff(&self.pending);
        }
    }

    pub(super) fn next(&mut self) -> Result<Option<Segment>> {
        match self.kind {
            None => Ok(None),
            Some(Container::Mp4) => self.next_mp4(),
            Some(Container::WebM) => self.next_webm(),
        }
    }

    fn next_mp4(&mut self) -> Result<Option<Segment>> {
        while let Some((kind, data)) = next_mp4_box(&mut self.pending)? {
            match &kind {
                b"moov" => return Ok(Some(Segment::Init(data))),
                b"moof" => {
                    ensure!(self.moof.is_none(), "MP4 fragment has no media data");
                    self.moof = Some(data);
                }
                b"mdat" => {
                    let moof = self
                        .moof
                        .take()
                        .ok_or_else(|| anyhow!("MP4 media data has no fragment header"))?;
                    return Ok(Some(Segment::Media(vec![moof, data])));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    fn next_webm(&mut self) -> Result<Option<Segment>> {
        loop {
            let Some(header) = ebml_header(&self.pending)? else {
                return Ok(None);
            };
            match header.id {
                SEGMENT => {
                    // Enter the Segment. Rewrite its size as unknown so the
                    // demuxer reads whatever children follow.
                    let id = self.pending.split_to(header.id_len);
                    self.pending.advance(header.header_len - header.id_len);
                    self.webm_init.extend_from_slice(&id);
                    self.webm_init.extend_from_slice(&UNKNOWN_SIZE);
                    continue;
                }
                CLUSTER => {
                    let size = header
                        .size
                        .ok_or_else(|| anyhow!("live WebM clusters of unknown size are unsupported"))?;
                    let total = header.header_len + size;
                    if self.pending.len() < total {
                        return Ok(None);
                    }
                    return Ok(Some(Segment::Media(vec![
                        self.pending.split_to(total).freeze(),
                    ])));
                }
                _ => {}
            }
            let size = header
                .size
                .ok_or_else(|| anyhow!("WebM element of unknown size"))?;
            let total = header.header_len + size;
            if self.pending.len() < total {
                return Ok(None);
            }
            let element = self.pending.split_to(total);
            match header.id {
                EBML_HEADER => {
                    // A new initialization segment starts here.
                    self.webm_init.clear();
                    self.webm_init.extend_from_slice(&element);
                }
                INFO => self.webm_init.extend_from_slice(&element),
                TRACKS => {
                    self.webm_init.extend_from_slice(&element);
                    return Ok(Some(Segment::Init(self.webm_init.split().freeze())));
                }
                // SeekHead, Cues, Tags, Void and others are not needed to
                // decode, and SeekHead offsets would point outside the
                // bytes we hand to the demuxer.
                _ => {}
            }
        }
    }
}

struct EbmlHeader {
    id: u32,
    id_len: usize,
    size: Option<usize>,
    header_len: usize,
}

fn ebml_header(bytes: &[u8]) -> Result<Option<EbmlHeader>> {
    let Some(&first) = bytes.first() else {
        return Ok(None);
    };
    let id_len = first.leading_zeros() as usize + 1;
    ensure!(id_len <= 4, "invalid WebM element id");
    if bytes.len() < id_len + 1 {
        return Ok(None);
    }
    let id = bytes[..id_len]
        .iter()
        .fold(0_u32, |id, byte| (id << 8) | u32::from(*byte));
    let size_first = bytes[id_len];
    let size_len = size_first.leading_zeros() as usize + 1;
    ensure!(size_len <= 8, "invalid WebM element size");
    if bytes.len() < id_len + size_len {
        return Ok(None);
    }
    let mask = if size_len == 8 { 0 } else { 0xFF_u8 >> size_len };
    let mut value = u64::from(size_first & mask);
    let mut all_ones = (size_first & mask) == mask;
    for byte in &bytes[id_len + 1..id_len + size_len] {
        value = (value << 8) | u64::from(*byte);
        all_ones &= *byte == 0xFF;
    }
    let size = if all_ones {
        None
    } else {
        ensure!(
            value <= MAX_TRACK_BYTES as u64,
            "WebM element is larger than the media buffer"
        );
        Some(value as usize)
    };
    Ok(Some(EbmlHeader {
        id,
        id_len,
        size,
        header_len: id_len + size_len,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.push(0x80 | body.len() as u8);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn splits_webm_into_init_and_clusters() {
        let mut stream = element(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x86, 0x81, 0x01]);
        stream.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0, 0, 0, 0, 0, 0x10, 0]);
        stream.extend(element(&[0x11, 0x4D, 0x9B, 0x74], &[0; 4]));
        stream.extend(element(&[0x15, 0x49, 0xA9, 0x66], &[1, 2]));
        stream.extend(element(&[0x16, 0x54, 0xAE, 0x6B], &[3, 4]));
        stream.extend(element(&[0x1F, 0x43, 0xB6, 0x75], &[5, 6, 7]));

        let mut segmenter = Segmenter::default();
        let mut found = Vec::new();
        for byte in &stream {
            segmenter.push(&[*byte]);
            while let Some(segment) = segmenter.next().unwrap() {
                found.push(segment);
            }
        }
        assert_eq!(segmenter.kind(), Some(Container::WebM));
        assert_eq!(found.len(), 2);
        let Segment::Init(init) = &found[0] else {
            panic!("first segment must be init");
        };
        // EBML header, Segment with unknown size, Info, Tracks; no SeekHead.
        assert_eq!(init.len(), 9 + 12 + 7 + 7);
        assert_eq!(&init[9 + 4..9 + 12], &UNKNOWN_SIZE);
        let Segment::Media(parts) = &found[1] else {
            panic!("second segment must be media");
        };
        assert_eq!(parts[0].len(), 8);
    }
}

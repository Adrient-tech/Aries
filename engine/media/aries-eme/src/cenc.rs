//! Common Encryption for fragmented MP4 appended through Media Source Extensions.
//!
//! [`Decryptor::process`] takes the bytes of one `appendBuffer` call. For an
//! initialization segment it learns each track's protection scheme (`sinf`
//! and `tenc`), collects the `pssh` boxes (the `encrypted` event's init data)
//! and returns the segment with the protection boxes disabled (`encv`/`enca`
//! restored to their original format, `sinf` and `pssh` turned into `free`
//! boxes of the same size). For a media segment (`moof` + `mdat`) it reads
//! the per-sample IVs and subsamples (`senc`), including per-fragment key
//! rotation (`sbgp`/`sgpd` of type `seig`), asks the CDM to decrypt every
//! protected sample in place and disables the `senc`, `saiz`, `saio`, `sbgp`
//! and `sgpd` boxes. Samples whose key is missing stay encrypted and their key
//! ids are reported, so the caller can wait for a license.
//!
//! Limits: a sample must lie inside the appended bytes (segments appended
//! whole, as players do); `saiz`/`saio` auxiliary information without `senc`,
//! and track-level `seig` groups in `moov`, are not read. WebM encryption is
//! not handled here.

use crate::cdm::{ContentDecryptionModule, DecryptRequest};
use crate::crypto::{Scheme, Subsample};
use std::collections::HashMap;

const MAX_SAMPLES: u32 = 1_000_000;

#[derive(Clone, Copy, Debug)]
struct BoxAt {
    kind: [u8; 4],
    start: usize,
    payload: usize,
    end: usize,
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}
fn be16(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

/// Child boxes in `start..end`; stops at the first malformed header.
fn boxes(data: &[u8], start: usize, end: usize) -> Vec<BoxAt> {
    let end = end.min(data.len());
    let mut out = Vec::new();
    let mut at = start;
    while at + 8 <= end {
        let size32 = be32(data, at).unwrap_or(0) as usize;
        let kind = [data[at + 4], data[at + 5], data[at + 6], data[at + 7]];
        let (header, size) = match size32 {
            0 => (8, end - at),
            1 => match data.get(at + 8..at + 16) {
                Some(b) => (16, u64::from_be_bytes(b.try_into().unwrap_or([0; 8])) as usize),
                None => break,
            },
            n => (8, n),
        };
        if size < header || at.checked_add(size).is_none_or(|stop| stop > end) {
            break;
        }
        out.push(BoxAt { kind, start: at, payload: at + header, end: at + size });
        at += size;
    }
    out
}

fn child(data: &[u8], parent: BoxAt, kind: &[u8; 4]) -> Option<BoxAt> {
    boxes(data, parent.payload, parent.end).into_iter().find(|b| &b.kind == kind)
}

/// Protection of one track, from its `sinf`.
#[derive(Clone, Debug)]
pub struct TrackEncryption {
    pub track_id: u32,
    pub scheme: Scheme,
    pub is_protected: bool,
    pub iv_size: u8,
    pub key_id: [u8; 16],
    pub constant_iv: Vec<u8>,
    pub pattern: (u8, u8),
    /// `seig` sample group entries of the track (`stbl/sgpd`), for key rotation.
    pub groups: Vec<Seig>,
    /// `sgpd` version 2 default entry (1-based, 0 = none).
    pub default_group: u32,
}

/// What [`Decryptor::process`] produced.
#[derive(Debug, Default)]
pub struct Processed {
    /// The bytes to hand to the decoder pipeline.
    pub data: Vec<u8>,
    /// `encrypted` event init data found in an initialization segment:
    /// (`"cenc"`, concatenated `pssh` boxes) or (`"webm"`, one key id each).
    pub init_data: Vec<(&'static str, Vec<u8>)>,
    /// Key ids of the protected tracks seen in an initialization segment.
    pub key_ids: Vec<Vec<u8>>,
    /// Key ids that were needed and not available; those samples stay encrypted.
    pub missing: Vec<Vec<u8>>,
    pub decrypted_samples: usize,
}

#[derive(Default)]
pub struct Decryptor {
    tracks: HashMap<u32, TrackEncryption>,
    webm: crate::webm::WebmState,
}

fn parse_tenc(data: &[u8], tenc: BoxAt, track_id: u32, scheme: Scheme) -> Option<TrackEncryption> {
    let p = tenc.payload;
    let version = *data.get(p)?;
    let pattern_byte = *data.get(p + 5)?;
    let is_protected = *data.get(p + 6)? != 0;
    let iv_size = *data.get(p + 7)?;
    let key_id: [u8; 16] = data.get(p + 8..p + 24)?.try_into().ok()?;
    let mut constant_iv = Vec::new();
    if is_protected && iv_size == 0 {
        let size = usize::from(*data.get(p + 24)?);
        constant_iv = data.get(p + 25..p + 25 + size)?.to_vec();
    }
    let pattern = if version >= 1 { (pattern_byte >> 4, pattern_byte & 0x0f) } else { (0, 0) };
    Some(TrackEncryption { track_id, scheme, is_protected, iv_size, key_id, constant_iv, pattern, groups: Vec::new(), default_group: 0 })
}

/// `(sample entry, protection)` for every protected entry of a `trak`.
fn parse_trak(data: &[u8], trak: BoxAt, patches: &mut Vec<(usize, [u8; 4])>) -> Option<TrackEncryption> {
    let tkhd = child(data, trak, b"tkhd")?;
    let track_id = if *data.get(tkhd.payload)? == 1 { be32(data, tkhd.payload + 20)? } else { be32(data, tkhd.payload + 12)? };
    let mdia = child(data, trak, b"mdia")?;
    let minf = child(data, mdia, b"minf")?;
    let stbl = child(data, minf, b"stbl")?;
    let stsd = child(data, stbl, b"stsd")?;
    let mut found = None;
    for entry in boxes(data, stsd.payload + 8, stsd.end) {
        let fixed = match &entry.kind {
            b"encv" => 78,
            b"enca" => 28 + match be16(data, entry.payload + 8)? { 1 => 16, 2 => 36, _ => 0 },
            _ => continue,
        };
        let Some(sinf) = boxes(data, entry.payload + fixed, entry.end).into_iter().find(|b| &b.kind == b"sinf") else { continue };
        let frma = child(data, sinf, b"frma")?;
        let original: [u8; 4] = data.get(frma.payload..frma.payload + 4)?.try_into().ok()?;
        let schm = child(data, sinf, b"schm")?;
        let scheme = Scheme::from_fourcc(data.get(schm.payload + 4..schm.payload + 8)?)?;
        let tenc = child(data, child(data, sinf, b"schi")?, b"tenc")?;
        found = parse_tenc(data, tenc, track_id, scheme);
        patches.push((entry.start + 4, original));
        patches.push((sinf.start + 4, *b"free"));
    }
    if let Some(track) = found.as_mut() {
        let (groups, default_group) = parse_sgpd_seig(data, stbl);
        track.groups = groups;
        track.default_group = default_group;
        for b in boxes(data, stbl.payload, stbl.end) {
            if matches!(&b.kind, b"sgpd" | b"sbgp") && data.get(b.payload + 4..b.payload + 8) == Some(b"seig") {
                patches.push((b.start + 4, *b"free"));
            }
        }
    }
    found
}

struct SampleInfo {
    iv: Vec<u8>,
    subsamples: Vec<Subsample>,
}

/// Parses `senc` entries; `iv_size` of each sample comes from `iv_size_of`.
fn parse_senc(data: &[u8], senc: BoxAt, iv_size_of: &dyn Fn(usize) -> usize) -> Option<Vec<SampleInfo>> {
    let flags = be32(data, senc.payload)? & 0x00ff_ffff;
    let count = be32(data, senc.payload + 4)?;
    if count > MAX_SAMPLES {
        return None;
    }
    let mut at = senc.payload + 8;
    let mut samples = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let size = iv_size_of(index);
        let iv = data.get(at..at + size)?.to_vec();
        at += size;
        let mut subsamples = Vec::new();
        if flags & 2 != 0 {
            let n = usize::from(be16(data, at)?);
            at += 2;
            for _ in 0..n {
                subsamples.push(Subsample { clear: u32::from(be16(data, at)?), encrypted: be32(data, at + 2)? });
                at += 6;
            }
        }
        samples.push(SampleInfo { iv, subsamples });
    }
    (at <= senc.end).then_some(samples)
}

/// A `seig` group description entry.
#[derive(Clone, Debug)]
pub struct Seig {
    pub is_protected: bool,
    pub iv_size: u8,
    pub key_id: [u8; 16],
    pub constant_iv: Vec<u8>,
    pub pattern: (u8, u8),
}

/// `seig` entries of every `sgpd` under `parent`, and the version 2 default index.
fn parse_sgpd_seig(data: &[u8], parent: BoxAt) -> (Vec<Seig>, u32) {
    let mut entries = Vec::new();
    let mut default_index = 0;
    for sgpd in boxes(data, parent.payload, parent.end).into_iter().filter(|b| &b.kind == b"sgpd") {
        let version = data.get(sgpd.payload).copied().unwrap_or(0);
        if data.get(sgpd.payload + 4..sgpd.payload + 8) != Some(b"seig") {
            continue;
        }
        let mut at = sgpd.payload + 8;
        let default_length = if version >= 1 {
            let value = be32(data, at).unwrap_or(0);
            at += 4;
            value
        } else {
            0
        };
        if version >= 2 {
            default_index = be32(data, at).unwrap_or(0);
            at += 4;
        }
        let count = be32(data, at).unwrap_or(0);
        at += 4;
        for _ in 0..count.min(4096) {
            let mut length = default_length as usize;
            if version >= 1 && default_length == 0 {
                length = be32(data, at).unwrap_or(0) as usize;
                at += 4;
            }
            let (Some(pattern), Some(prot), Some(iv_size)) = (data.get(at + 1), data.get(at + 2), data.get(at + 3)) else { break };
            let Some(Ok(key_id)) = data.get(at + 4..at + 20).map(<[u8; 16]>::try_from) else { break };
            let mut entry_len = 20;
            let mut constant_iv = Vec::new();
            if *prot != 0 && *iv_size == 0 {
                let n = usize::from(data.get(at + 20).copied().unwrap_or(0));
                constant_iv = data.get(at + 21..at + 21 + n).unwrap_or_default().to_vec();
                entry_len = 21 + n;
            }
            entries.push(Seig { is_protected: *prot != 0, iv_size: *iv_size, key_id, constant_iv, pattern: (pattern >> 4, pattern & 15) });
            at += if length > 0 { length } else { entry_len };
        }
    }
    (entries, default_index)
}

/// Group description index of every sample from the `sbgp` boxes of type `seig`.
fn parse_sbgp_seig(data: &[u8], traf: BoxAt) -> Vec<u32> {
    let mut per_sample = Vec::new();
    for sbgp in boxes(data, traf.payload, traf.end).into_iter().filter(|b| &b.kind == b"sbgp") {
        let version = data.get(sbgp.payload).copied().unwrap_or(0);
        if data.get(sbgp.payload + 4..sbgp.payload + 8) != Some(b"seig") {
            continue;
        }
        let mut at = sbgp.payload + 8 + if version >= 1 { 4 } else { 0 };
        let count = be32(data, at).unwrap_or(0);
        at += 4;
        for _ in 0..count.min(1 << 20) {
            let (Some(samples), Some(index)) = (be32(data, at), be32(data, at + 4)) else { break };
            at += 8;
            for _ in 0..samples.min(MAX_SAMPLES) {
                if per_sample.len() >= MAX_SAMPLES as usize {
                    break;
                }
                per_sample.push(index);
            }
        }
    }
    per_sample
}

/// Reads one auxiliary-information entry: IV then, when longer, subsamples.
fn parse_aux_entry(data: &[u8], at: usize, size: usize, iv_size: usize) -> Option<SampleInfo> {
    let entry = data.get(at..at.checked_add(size)?)?;
    let iv = entry.get(..iv_size)?.to_vec();
    let mut subsamples = Vec::new();
    if size > iv_size {
        let count = usize::from(be16(entry, iv_size)?);
        let mut cursor = iv_size + 2;
        for _ in 0..count {
            subsamples.push(Subsample { clear: u32::from(be16(entry, cursor)?), encrypted: be32(entry, cursor + 2)? });
            cursor += 6;
        }
    }
    Some(SampleInfo { iv, subsamples })
}

/// Sample encryption from `saiz` + `saio` (used when a fragment has no `senc`).
/// Offsets are relative to the `moof` start (the base used for appended segments).
fn parse_saiz_saio(data: &[u8], traf: BoxAt, moof: BoxAt, iv_size_of: &dyn Fn(usize) -> usize) -> Option<Vec<SampleInfo>> {
    let children = boxes(data, traf.payload, traf.end);
    let is_cenc_aux = |b: &BoxAt| {
        let flags = be32(data, b.payload).unwrap_or(0) & 0x00ff_ffff;
        flags & 1 == 0 || data.get(b.payload + 4..b.payload + 8).is_some_and(|t| crate::crypto::Scheme::from_fourcc(t).is_some())
    };
    let saiz = children.iter().find(|b| &b.kind == b"saiz" && is_cenc_aux(b)).copied()?;
    let saio = children.iter().find(|b| &b.kind == b"saio" && is_cenc_aux(b)).copied()?;
    let mut at = saiz.payload + 4;
    if be32(data, saiz.payload)? & 1 != 0 {
        at += 8;
    }
    let default_size = usize::from(*data.get(at)?);
    let count = be32(data, at + 1)?;
    if count > MAX_SAMPLES {
        return None;
    }
    at += 5;
    let sizes: Vec<usize> = if default_size == 0 {
        data.get(at..at + count as usize)?.iter().map(|&size| usize::from(size)).collect()
    } else {
        vec![default_size; count as usize]
    };
    let version = *data.get(saio.payload)?;
    let mut at = saio.payload + 4;
    if be32(data, saio.payload)? & 1 != 0 {
        at += 8;
    }
    let entries = be32(data, at)? as usize;
    at += 4;
    let mut offsets = Vec::with_capacity(entries.min(count as usize));
    for _ in 0..entries.min(count as usize) {
        let offset = if version == 0 {
            let value = u64::from(be32(data, at)?);
            at += 4;
            value
        } else {
            let value = u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?);
            at += 8;
            value
        };
        offsets.push(moof.start.checked_add(usize::try_from(offset).ok()?)?);
    }
    let mut samples = Vec::with_capacity(sizes.len());
    let mut cursor = *offsets.first()?;
    for (index, size) in sizes.into_iter().enumerate() {
        // One offset: entries are contiguous. One offset per sample: use each.
        if offsets.len() == count as usize {
            cursor = offsets[index];
        }
        samples.push(parse_aux_entry(data, cursor, size, iv_size_of(index))?);
        cursor += size;
    }
    Some(samples)
}

impl Decryptor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Processes one appended buffer.
    /// Fragmented MP4 and WebM are both accepted; the container is sniffed.
    pub fn process(&mut self, mut data: Vec<u8>, cdm: &dyn ContentDecryptionModule) -> Processed {
        if crate::webm::looks_like_webm(&data) {
            let outcome = self.webm.process(&data, cdm);
            return Processed {
                init_data: outcome.key_ids.iter().map(|kid| ("webm", kid.clone())).collect(),
                key_ids: outcome.key_ids,
                missing: outcome.missing,
                decrypted_samples: outcome.decrypted,
                data: outcome.data,
            };
        }
        let mut patches: Vec<(usize, [u8; 4])> = Vec::new();
        let mut result = Processed::default();
        let mut pssh = Vec::new();
        let top = boxes(&data, 0, data.len());
        for moov in top.iter().filter(|b| &b.kind == b"moov") {
            for trak in boxes(&data, moov.payload, moov.end).into_iter().filter(|b| &b.kind == b"trak") {
                if let Some(track) = parse_trak(&data, trak, &mut patches) {
                    if track.is_protected {
                        result.key_ids.push(track.key_id.to_vec());
                    }
                    self.tracks.insert(track.track_id, track);
                }
            }
            for pssh_box in boxes(&data, moov.payload, moov.end).into_iter().filter(|b| &b.kind == b"pssh") {
                pssh.extend_from_slice(&data[pssh_box.start..pssh_box.end]);
                patches.push((pssh_box.start + 4, *b"free"));
            }
        }
        for moof in top.iter().filter(|b| &b.kind == b"moof") {
            for traf in boxes(&data, moof.payload, moof.end).into_iter().filter(|b| &b.kind == b"traf") {
                self.decrypt_traf(&mut data, *moof, traf, cdm, &mut patches, &mut result);
            }
        }
        for (at, kind) in patches {
            data[at..at + 4].copy_from_slice(&kind);
        }
        if !pssh.is_empty() {
            result.init_data.push(("cenc", pssh));
        }
        result.missing.sort_unstable();
        result.missing.dedup();
        result.data = data;
        result
    }

    fn decrypt_traf(
        &self,
        data: &mut [u8],
        moof: BoxAt,
        traf: BoxAt,
        cdm: &dyn ContentDecryptionModule,
        patches: &mut Vec<(usize, [u8; 4])>,
        result: &mut Processed,
    ) {
        let children = boxes(data, traf.payload, traf.end);
        let Some(tfhd) = children.iter().find(|b| &b.kind == b"tfhd").copied() else { return };
        let (Some(flags), Some(track_id)) = (be32(data, tfhd.payload), be32(data, tfhd.payload + 4)) else { return };
        let flags = flags & 0x00ff_ffff;
        let Some(track) = self.tracks.get(&track_id).cloned() else { return };
        let mut at = tfhd.payload + 8;
        let mut base = moof.start;
        if flags & 1 != 0 {
            // An absolute base offset has no meaning for appended segments.
            at += 8;
        }
        if flags & 2 != 0 {
            at += 4;
        }
        if flags & 8 != 0 {
            at += 4;
        }
        let default_size = if flags & 0x10 != 0 { be32(data, at).unwrap_or(0) } else { 0 };
        if flags & 0x20000 != 0 {
            base = moof.start;
        }

        // Sample positions from every trun.
        let mut samples: Vec<(usize, usize)> = Vec::new();
        let mut next = base;
        for trun in children.iter().filter(|b| &b.kind == b"trun") {
            let (Some(tflags), Some(count)) = (be32(data, trun.payload), be32(data, trun.payload + 4)) else { return };
            let tflags = tflags & 0x00ff_ffff;
            if count > MAX_SAMPLES {
                return;
            }
            let mut p = trun.payload + 8;
            if tflags & 1 != 0 {
                let Some(offset) = be32(data, p) else { return };
                next = (base as i64 + i64::from(offset as i32)) as usize;
                p += 4;
            }
            if tflags & 4 != 0 {
                p += 4;
            }
            for _ in 0..count {
                if tflags & 0x100 != 0 {
                    p += 4;
                }
                let size = if tflags & 0x200 != 0 {
                    let Some(size) = be32(data, p) else { return };
                    p += 4;
                    size
                } else {
                    default_size
                } as usize;
                if tflags & 0x400 != 0 {
                    p += 4;
                }
                if tflags & 0x800 != 0 {
                    p += 4;
                }
                samples.push((next, size));
                next += size;
            }
        }

        // Key rotation: fragment-local groups (index > 0x10000) and track groups (1-based).
        let (seig, _) = parse_sgpd_seig(data, traf);
        let groups = parse_sbgp_seig(data, traf);
        let group_for = |index: usize| -> Option<&Seig> {
            let g = groups.get(index).copied().unwrap_or(track.default_group);
            match g {
                0 => None,
                g if g > 0x10000 => seig.get((g - 0x10001) as usize),
                g => track.groups.get((g - 1) as usize),
            }
        };
        let iv_size_of = |index: usize| -> usize {
            group_for(index).map_or(usize::from(track.iv_size), |g| usize::from(g.iv_size))
        };
        let infos = match children.iter().find(|b| &b.kind == b"senc").copied() {
            Some(senc) => parse_senc(data, senc, &iv_size_of),
            None => parse_saiz_saio(data, traf, moof, &iv_size_of),
        };
        let Some(infos) = infos else { return };
        for (index, ((offset, size), info)) in samples.iter().zip(&infos).enumerate() {
            let group = group_for(index);
            let (is_protected, key_id, constant, pattern) = match group {
                Some(g) => (g.is_protected, g.key_id, g.constant_iv.as_slice(), g.pattern),
                None => (track.is_protected, track.key_id, track.constant_iv.as_slice(), track.pattern),
            };
            if !is_protected {
                continue;
            }
            let Some(region) = data.get_mut(*offset..offset.saturating_add(*size)) else { continue };
            if !cdm.has_key(&key_id) {
                result.missing.push(key_id.to_vec());
                continue;
            }
            let iv = if info.iv.is_empty() { constant } else { info.iv.as_slice() };
            let mut request = DecryptRequest { key_id: &key_id, scheme: track.scheme, iv, subsamples: &info.subsamples, pattern, data: region };
            if cdm.decrypt(&mut request).is_ok() {
                result.decrypted_samples += 1;
            }
        }
        // The auxiliary boxes described the encryption that is now gone.
        for b in children.iter().filter(|b| matches!(&b.kind, b"senc" | b"saiz" | b"saio" | b"sbgp" | b"sgpd")) {
            patches.push((b.start + 4, *b"free"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdm::{CdmFactory, SessionType};
    use crate::clearkey::ClearKeyFactory;
    use crate::crypto::encrypt_sample;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn init_segment(kid: &[u8; 16]) -> Vec<u8> {
        let mut tkhd = vec![0, 0, 0, 0];
        tkhd.extend_from_slice(&[0; 8]);
        tkhd.extend_from_slice(&1_u32.to_be_bytes());
        tkhd.extend_from_slice(&[0; 68]);
        let mut tenc = vec![0, 0, 0, 0, 0, 0, 1, 8];
        tenc.extend_from_slice(kid);
        let schi = make_box(b"schi", &make_box(b"tenc", &tenc));
        let mut schm = vec![0, 0, 0, 0];
        schm.extend_from_slice(b"cenc");
        schm.extend_from_slice(&[0, 1, 0, 0]);
        let mut sinf = make_box(b"frma", b"avc1");
        sinf.extend(make_box(b"schm", &schm));
        sinf.extend(schi);
        let mut entry = vec![0_u8; 78];
        entry.extend(make_box(b"sinf", &sinf));
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(make_box(b"encv", &entry));
        let stbl = make_box(b"stbl", &make_box(b"stsd", &stsd));
        let trak = make_box(b"trak", &[make_box(b"tkhd", &tkhd), make_box(b"mdia", &make_box(b"minf", &stbl))].concat());
        make_box(b"moov", &trak)
    }

    fn media_segment(plain: &[u8], key: &[u8; 16], iv: [u8; 8]) -> Vec<u8> {
        let mut encrypted = plain.to_vec();
        encrypt_sample(Scheme::Cenc, key, &iv, &[], (0, 0), &mut encrypted);
        let tfhd = make_box(b"tfhd", &[&[0, 2, 0, 0][..], &1_u32.to_be_bytes()].concat());
        let mut senc = vec![0, 0, 0, 0];
        senc.extend_from_slice(&1_u32.to_be_bytes());
        senc.extend_from_slice(&iv);
        // trun: data offset present + sample size present, one sample; offset patched below
        let mut trun = vec![0, 0, 0x02, 0x01];
        trun.extend_from_slice(&1_u32.to_be_bytes());
        trun.extend_from_slice(&0_u32.to_be_bytes());
        trun.extend_from_slice(&(plain.len() as u32).to_be_bytes());
        let traf_children = [tfhd, make_box(b"trun", &trun), make_box(b"senc", &senc)].concat();
        let mut moof = make_box(b"moof", &make_box(b"traf", &traf_children));
        let offset = (moof.len() + 8) as u32;
        let at = moof.windows(4).position(|w| w == b"trun").unwrap() + 4 + 8;
        moof[at..at + 4].copy_from_slice(&offset.to_be_bytes());
        [moof, make_box(b"mdat", &encrypted)].concat()
    }

    /// Same fragment, with the IV in `saiz`/`saio` auxiliary information instead of `senc`.
    fn media_segment_with_aux_info(plain: &[u8], key: &[u8; 16], iv: [u8; 8]) -> Vec<u8> {
        let mut encrypted = plain.to_vec();
        encrypt_sample(Scheme::Cenc, key, &iv, &[], (0, 0), &mut encrypted);
        let tfhd = make_box(b"tfhd", &[&[0, 2, 0, 0][..], &1_u32.to_be_bytes()].concat());
        let mut trun = vec![0, 0, 0x02, 0x01];
        trun.extend_from_slice(&1_u32.to_be_bytes());
        trun.extend_from_slice(&0_u32.to_be_bytes());
        trun.extend_from_slice(&(plain.len() as u32).to_be_bytes());
        // saiz: default size 8, one sample. saio: one offset (patched), version 0.
        let saiz = make_box(b"saiz", &[&[0, 0, 0, 0, 8][..], &1_u32.to_be_bytes()].concat());
        let saio = make_box(b"saio", &[&[0, 0, 0, 0][..], &1_u32.to_be_bytes(), &0_u32.to_be_bytes()].concat());
        let traf_children = [tfhd, make_box(b"trun", &trun), saiz, saio].concat();
        let mut moof = make_box(b"moof", &make_box(b"traf", &traf_children));
        // The auxiliary data sits at the start of mdat, before the sample.
        let aux_offset = (moof.len() + 8) as u32;
        let sample_offset = aux_offset + 8;
        let trun_at = moof.windows(4).position(|w| w == b"trun").unwrap() + 4 + 8;
        moof[trun_at..trun_at + 4].copy_from_slice(&sample_offset.to_be_bytes());
        let saio_at = moof.windows(4).position(|w| w == b"saio").unwrap() + 4 + 8;
        moof[saio_at..saio_at + 4].copy_from_slice(&aux_offset.to_be_bytes());
        [moof, make_box(b"mdat", &[&iv[..], &encrypted].concat())].concat()
    }

    #[test]
    fn auxiliary_information_without_senc_is_used() {
        let (kid, key) = ([4_u8; 16], *b"fedcba9876543210");
        let cdm = ClearKeyFactory.create(&crate::cdm::CdmContext::default()).unwrap();
        let mut session = cdm.create_session(SessionType::Temporary, "s".into()).unwrap();
        session.generate_request("keyids", format!(r#"{{"kids":["{}"]}}"#, URL_SAFE_NO_PAD.encode(kid)).as_bytes()).unwrap();
        session
            .update(serde_json::json!({ "keys": [{ "kty": "oct", "kid": URL_SAFE_NO_PAD.encode(kid), "k": URL_SAFE_NO_PAD.encode(key) }] }).to_string().as_bytes())
            .unwrap();
        let mut decryptor = Decryptor::new();
        decryptor.process(init_segment(&kid), cdm.as_ref());
        let plain = b"audio frame bytes 0123".to_vec();
        let done = decryptor.process(media_segment_with_aux_info(&plain, &key, [6; 8]), cdm.as_ref());
        assert_eq!(done.decrypted_samples, 1);
        assert!(done.data.windows(plain.len()).any(|w| w == plain.as_slice()));
    }

    #[test]
    fn an_encrypted_fragment_is_decrypted_and_the_protection_boxes_are_disabled() {
        let (kid, key) = ([3_u8; 16], *b"0123456789abcdef");
        let cdm = ClearKeyFactory.create(&crate::cdm::CdmContext::default()).unwrap();
        let mut session = cdm.create_session(SessionType::Temporary, "s".into()).unwrap();
        session.generate_request("keyids", format!(r#"{{"kids":["{}"]}}"#, URL_SAFE_NO_PAD.encode(kid)).as_bytes()).unwrap();

        let mut decryptor = Decryptor::new();
        let init = decryptor.process(init_segment(&kid), cdm.as_ref());
        assert_eq!(init.key_ids, vec![kid.to_vec()]);
        assert!(init.data.windows(4).any(|w| w == b"avc1"));
        assert!(!init.data.windows(4).any(|w| w == b"sinf"));

        let plain = b"video frame bytes: 0123456789".to_vec();
        let waiting = decryptor.process(media_segment(&plain, &key, [5; 8]), cdm.as_ref());
        assert_eq!(waiting.missing, vec![kid.to_vec()]);
        assert!(!waiting.data.windows(plain.len()).any(|w| w == plain.as_slice()));

        session
            .update(serde_json::json!({ "keys": [{ "kty": "oct", "kid": URL_SAFE_NO_PAD.encode(kid), "k": URL_SAFE_NO_PAD.encode(key) }] }).to_string().as_bytes())
            .unwrap();
        let done = decryptor.process(media_segment(&plain, &key, [5; 8]), cdm.as_ref());
        assert!(done.missing.is_empty());
        assert_eq!(done.decrypted_samples, 1);
        assert!(done.data.windows(plain.len()).any(|w| w == plain.as_slice()));
        assert!(!done.data.windows(4).any(|w| w == b"senc"));
    }
}

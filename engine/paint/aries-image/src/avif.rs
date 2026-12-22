//! AVIF stills and image sequences.
//!
//! The container (ISO base media file format with HEIF items) is parsed here
//! in safe Rust with bounds-checked reads. The AV1 pictures are decoded by the
//! FFmpeg build Aries already links for video playback (dav1d), see
//! [`av1`]. Supported: single `av01` items, `grid` items made of `av01` tiles,
//! alpha planes (separate or premultiplied), `clap`, `irot` and `imir`
//! transforms, 8, 10 and 12 bit, 4:0:0, 4:2:0, 4:2:2, 4:4:4 and RGB (identity
//! matrix), full and limited range, and `avis` sequences (`moov` tracks).
//! HDR transfer functions are shown as if they were sRGB.

use std::collections::HashMap;

use crate::{MAX_DECODED_RGBA_BYTES, MAX_ENCODED_IMAGE_BYTES};

const MAX_BOXES: usize = 200_000;
const MAX_GRID_TILES: usize = 4096;
const MAX_SEQUENCE_SAMPLES: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AvifError(pub(crate) String);

pub(crate) type AvifResult<T> = Result<T, AvifError>;

fn fail<T>(message: impl Into<String>) -> AvifResult<T> {
    Err(AvifError(message.into()))
}

// ------------------------------------------------------------ byte reading

struct Cur<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn rest(&self) -> &'a [u8] {
        self.data.get(self.pos..).unwrap_or(&[])
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(count)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        self.take(count).map(|_| ())
    }

    fn uint(&mut self, count: usize) -> Option<u64> {
        if count > 8 {
            return None;
        }
        Some(
            self.take(count)?
                .iter()
                .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte)),
        )
    }

    fn u8(&mut self) -> Option<u8> {
        self.uint(1).map(|value| value as u8)
    }

    fn u16(&mut self) -> Option<u16> {
        self.uint(2).map(|value| value as u16)
    }

    fn u32(&mut self) -> Option<u32> {
        self.uint(4).map(|value| value as u32)
    }

    fn fourcc(&mut self) -> Option<[u8; 4]> {
        let bytes = self.take(4)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }
}

/// Splits a run of boxes into (type, payload). Stops at the first malformed box.
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut cur = Cur::new(data);
    while cur.rest().len() >= 8 && out.len() < MAX_BOXES {
        let Some(size) = cur.u32() else { break };
        let Some(kind) = cur.fourcc() else { break };
        let (header, total) = match size {
            0 => (8_u64, (cur.rest().len() as u64) + 8),
            1 => {
                let Some(large) = cur.uint(8) else { break };
                (16_u64, large)
            }
            other => (8_u64, u64::from(other)),
        };
        if total < header {
            break;
        }
        let Ok(payload_len) = usize::try_from(total - header) else {
            break;
        };
        let Some(payload) = cur.take(payload_len) else {
            break;
        };
        out.push((kind, payload));
    }
    out
}

fn find_box<'a>(list: &[([u8; 4], &'a [u8])], kind: &[u8; 4]) -> Option<&'a [u8]> {
    list.iter()
        .find(|(candidate, _)| candidate == kind)
        .map(|(_, payload)| *payload)
}

/// Payload after the version and flags of a full box, with the version.
fn full_box(payload: &[u8]) -> Option<(u8, &[u8])> {
    let version = *payload.first()?;
    Some((version, payload.get(4..)?))
}

// ------------------------------------------------------------ item model

#[derive(Clone, Debug)]
enum Prop {
    Ispe(u32, u32),
    Av1C(Vec<u8>),
    /// nclx colour description: matrix coefficients and full range flag.
    Colr { matrix: u16, full_range: bool },
    Irot(u8),
    Imir(u8),
    Clap([u32; 8]),
    AuxC(String),
    Other,
}

#[derive(Clone, Debug)]
struct Loc {
    method: u8,
    base: u64,
    extents: Vec<(u64, u64)>,
}

#[derive(Clone, Debug)]
struct Reference {
    kind: [u8; 4],
    from: u32,
    to: Vec<u32>,
}

#[derive(Default)]
struct Meta<'a> {
    primary: Option<u32>,
    kinds: HashMap<u32, [u8; 4]>,
    props: Vec<Prop>,
    assoc: HashMap<u32, Vec<usize>>,
    locs: HashMap<u32, Loc>,
    refs: Vec<Reference>,
    idat: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transform {
    Clap([u32; 8]),
    Irot(u8),
    Imir(u8),
}

impl<'a> Meta<'a> {
    fn parse(payload: &'a [u8]) -> AvifResult<Self> {
        let Some((_, body)) = full_box(payload) else {
            return fail("AVIF meta box is truncated");
        };
        let children = boxes(body);
        let mut meta = Meta::default();
        if let Some(pitm) = find_box(&children, b"pitm") {
            let (version, rest) = full_box(pitm).ok_or_else(|| AvifError("bad pitm".into()))?;
            let mut cur = Cur::new(rest);
            meta.primary = if version == 0 {
                cur.u16().map(u32::from)
            } else {
                cur.u32()
            };
        }
        if let Some(iinf) = find_box(&children, b"iinf") {
            meta.parse_iinf(iinf);
        }
        if let Some(iloc) = find_box(&children, b"iloc") {
            meta.parse_iloc(iloc);
        }
        if let Some(iref) = find_box(&children, b"iref") {
            meta.parse_iref(iref);
        }
        if let Some(iprp) = find_box(&children, b"iprp") {
            meta.parse_iprp(iprp);
        }
        meta.idat = find_box(&children, b"idat").unwrap_or(&[]);
        Ok(meta)
    }

    fn parse_iinf(&mut self, payload: &[u8]) {
        let Some((version, rest)) = full_box(payload) else {
            return;
        };
        let mut cur = Cur::new(rest);
        if (if version == 0 { cur.u16().map(u32::from) } else { cur.u32() }).is_none() {
            return;
        }
        for (kind, body) in boxes(cur.rest()) {
            if &kind != b"infe" {
                continue;
            }
            let Some((infe_version, fields)) = full_box(body) else {
                continue;
            };
            if infe_version < 2 {
                continue;
            }
            let mut fields = Cur::new(fields);
            let id = if infe_version == 2 {
                fields.u16().map(u32::from)
            } else {
                fields.u32()
            };
            let (Some(id), Some(_), Some(item_type)) = (id, fields.u16(), fields.fourcc()) else {
                continue;
            };
            self.kinds.insert(id, item_type);
        }
    }

    fn parse_iloc(&mut self, payload: &[u8]) {
        let Some((version, rest)) = full_box(payload) else {
            return;
        };
        let mut cur = Cur::new(rest);
        let (Some(sizes), Some(sizes2)) = (cur.u8(), cur.u8()) else {
            return;
        };
        let offset_size = usize::from(sizes >> 4);
        let length_size = usize::from(sizes & 15);
        let base_size = usize::from(sizes2 >> 4);
        let index_size = if version == 1 || version == 2 {
            usize::from(sizes2 & 15)
        } else {
            0
        };
        let count = if version < 2 {
            cur.u16().map(u32::from)
        } else {
            cur.u32()
        };
        let Some(count) = count else { return };
        for _ in 0..count {
            let id = if version < 2 {
                cur.u16().map(u32::from)
            } else {
                cur.u32()
            };
            let Some(id) = id else { return };
            let method = if version == 1 || version == 2 {
                match cur.u16() {
                    Some(value) => (value & 15) as u8,
                    None => return,
                }
            } else {
                0
            };
            let (Some(_), Some(base), Some(extent_count)) =
                (cur.u16(), cur.uint(base_size), cur.u16())
            else {
                return;
            };
            let mut extents = Vec::new();
            for _ in 0..extent_count {
                if index_size > 0 && cur.uint(index_size).is_none() {
                    return;
                }
                let (Some(offset), Some(length)) = (cur.uint(offset_size), cur.uint(length_size))
                else {
                    return;
                };
                extents.push((offset, length));
            }
            self.locs.insert(
                id,
                Loc {
                    method,
                    base,
                    extents,
                },
            );
        }
    }

    fn parse_iref(&mut self, payload: &[u8]) {
        let Some((version, rest)) = full_box(payload) else {
            return;
        };
        for (kind, body) in boxes(rest) {
            let mut cur = Cur::new(body);
            let from = if version == 0 {
                cur.u16().map(u32::from)
            } else {
                cur.u32()
            };
            let (Some(from), Some(count)) = (from, cur.u16()) else {
                continue;
            };
            let mut to = Vec::new();
            for _ in 0..count {
                let id = if version == 0 {
                    cur.u16().map(u32::from)
                } else {
                    cur.u32()
                };
                match id {
                    Some(id) => to.push(id),
                    None => break,
                }
            }
            self.refs.push(Reference { kind, from, to });
        }
    }

    fn parse_iprp(&mut self, payload: &[u8]) {
        let children = boxes(payload);
        if let Some(ipco) = find_box(&children, b"ipco") {
            for (kind, body) in boxes(ipco) {
                self.props.push(parse_property(&kind, body));
            }
        }
        for (kind, body) in &children {
            if kind != b"ipma" {
                continue;
            }
            let Some((version, rest)) = full_box(body) else {
                continue;
            };
            let flags_wide = body.get(3).is_some_and(|flags| flags & 1 != 0);
            let mut cur = Cur::new(rest);
            let Some(entries) = cur.u32() else { continue };
            for _ in 0..entries {
                let id = if version < 1 {
                    cur.u16().map(u32::from)
                } else {
                    cur.u32()
                };
                let (Some(id), Some(count)) = (id, cur.u8()) else {
                    break;
                };
                let list = self.assoc.entry(id).or_default();
                for _ in 0..count {
                    let index = if flags_wide {
                        cur.u16().map(|value| usize::from(value & 0x7fff))
                    } else {
                        cur.u8().map(|value| usize::from(value & 0x7f))
                    };
                    match index {
                        Some(index) => list.push(index),
                        None => break,
                    }
                }
            }
        }
    }

    fn item_props(&self, id: u32) -> impl Iterator<Item = &Prop> {
        self.assoc
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(|index| index.checked_sub(1).and_then(|index| self.props.get(index)))
    }

    fn ispe(&self, id: u32) -> Option<(u32, u32)> {
        self.item_props(id).find_map(|prop| match prop {
            Prop::Ispe(width, height) => Some((*width, *height)),
            _ => None,
        })
    }

    fn av1c(&self, id: u32) -> Option<&[u8]> {
        self.item_props(id).find_map(|prop| match prop {
            Prop::Av1C(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
    }

    fn colr(&self, id: u32) -> Option<(u16, bool)> {
        self.item_props(id).find_map(|prop| match prop {
            Prop::Colr { matrix, full_range } => Some((*matrix, *full_range)),
            _ => None,
        })
    }

    fn transforms(&self, id: u32) -> Vec<Transform> {
        self.item_props(id)
            .filter_map(|prop| match prop {
                Prop::Clap(values) => Some(Transform::Clap(*values)),
                Prop::Irot(angle) => Some(Transform::Irot(*angle)),
                Prop::Imir(axis) => Some(Transform::Imir(*axis)),
                _ => None,
            })
            .collect()
    }

    fn item_bytes(&self, file: &[u8], id: u32) -> AvifResult<Vec<u8>> {
        let Some(loc) = self.locs.get(&id) else {
            return fail("AVIF item has no location");
        };
        let source = match loc.method {
            0 => file,
            1 => self.idat,
            _ => return fail("AVIF item uses an unsupported construction method"),
        };
        let mut out = Vec::new();
        for (offset, length) in &loc.extents {
            let Some(start) = loc.base.checked_add(*offset) else {
                return fail("AVIF extent offset overflows");
            };
            let Ok(start) = usize::try_from(start) else {
                return fail("AVIF extent offset overflows");
            };
            let end = if *length == 0 {
                source.len()
            } else {
                let Some(end) = start.checked_add(usize::try_from(*length).unwrap_or(usize::MAX))
                else {
                    return fail("AVIF extent length overflows");
                };
                end
            };
            let Some(slice) = source.get(start..end) else {
                return fail("AVIF extent lies outside the file");
            };
            if out.len().saturating_add(slice.len()) > MAX_ENCODED_IMAGE_BYTES {
                return fail("AVIF item is too large");
            }
            out.extend_from_slice(slice);
        }
        Ok(out)
    }

    /// Item ids that reference `target` with reference type `kind`
    /// (`from` side), in file order.
    fn referencing(&self, kind: &[u8; 4], target: u32) -> Vec<u32> {
        self.refs
            .iter()
            .filter(|reference| &reference.kind == kind && reference.to.contains(&target))
            .map(|reference| reference.from)
            .collect()
    }

    fn alpha_item(&self, primary: u32) -> Option<u32> {
        self.referencing(b"auxl", primary).into_iter().find(|id| {
            self.item_props(*id).any(|prop| match prop {
                Prop::AuxC(urn) => urn.contains("alpha"),
                _ => false,
            })
        })
    }

    fn is_premultiplied(&self, primary: u32, alpha: u32) -> bool {
        self.refs.iter().any(|reference| {
            &reference.kind == b"prem" && reference.from == primary && reference.to.contains(&alpha)
        })
    }
}

fn parse_property(kind: &[u8; 4], body: &[u8]) -> Prop {
    let parsed = (|| -> Option<Prop> {
        match kind {
            b"ispe" => {
                let (_, rest) = full_box(body)?;
                let mut cur = Cur::new(rest);
                Some(Prop::Ispe(cur.u32()?, cur.u32()?))
            }
            b"av1C" => Some(Prop::Av1C(body.to_vec())),
            b"colr" => {
                let mut cur = Cur::new(body);
                if &cur.fourcc()? != b"nclx" {
                    return Some(Prop::Other);
                }
                let _primaries = cur.u16()?;
                let _transfer = cur.u16()?;
                let matrix = cur.u16()?;
                let full_range = cur.u8()? & 0x80 != 0;
                Some(Prop::Colr { matrix, full_range })
            }
            b"irot" => Some(Prop::Irot(*body.first()? & 3)),
            b"imir" => Some(Prop::Imir(*body.first()? & 1)),
            b"clap" => {
                let mut cur = Cur::new(body);
                let mut values = [0_u32; 8];
                for value in &mut values {
                    *value = cur.u32()?;
                }
                Some(Prop::Clap(values))
            }
            b"auxC" => {
                let (_, rest) = full_box(body)?;
                let end = rest.iter().position(|byte| *byte == 0).unwrap_or(rest.len());
                Some(Prop::AuxC(String::from_utf8_lossy(&rest[..end]).into_owned()))
            }
            _ => Some(Prop::Other),
        }
    })();
    parsed.unwrap_or(Prop::Other)
}

// ------------------------------------------------------------ top level

/// True when the file declares an AVIF brand.
pub(crate) fn is_avif(bytes: &[u8]) -> bool {
    let top = boxes_prefix(bytes);
    let Some(ftyp) = top else { return false };
    let mut cur = Cur::new(ftyp);
    let Some(major) = cur.fourcc() else {
        return false;
    };
    if &major == b"avif" || &major == b"avis" {
        return true;
    }
    let _ = cur.u32();
    while let Some(brand) = cur.fourcc() {
        if &brand == b"avif" || &brand == b"avis" {
            return true;
        }
    }
    false
}

/// The `ftyp` payload when the file starts with one.
fn boxes_prefix(bytes: &[u8]) -> Option<&[u8]> {
    let mut cur = Cur::new(bytes);
    let size = cur.u32()? as usize;
    if &cur.fourcc()? != b"ftyp" || size < 16 {
        return None;
    }
    bytes.get(8..size.min(bytes.len()))
}

struct Parsed<'a> {
    meta: Option<Meta<'a>>,
    moov: Option<&'a [u8]>,
}

fn parse_file(bytes: &[u8]) -> AvifResult<Parsed<'_>> {
    if bytes.len() > MAX_ENCODED_IMAGE_BYTES {
        return fail("AVIF file is too large");
    }
    if !is_avif(bytes) {
        return fail("not an AVIF file");
    }
    let top = boxes(bytes);
    let meta = match find_box(&top, b"meta") {
        Some(payload) => Some(Meta::parse(payload)?),
        None => None,
    };
    Ok(Parsed {
        meta,
        moov: find_box(&top, b"moov"),
    })
}

fn checked_surface(width: u32, height: u32, channels: usize) -> AvifResult<usize> {
    if width == 0 || height == 0 {
        return fail("AVIF image has no pixels");
    }
    let bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(channels));
    match bytes {
        Some(bytes) if bytes <= MAX_DECODED_RGBA_BYTES => Ok(bytes),
        _ => fail("AVIF image exceeds the decoded image budget"),
    }
}

/// Size of the image before transforms.
fn raw_dimensions(meta: &Meta<'_>, file: &[u8], id: u32) -> AvifResult<(u32, u32)> {
    if let Some(size) = meta.ispe(id) {
        return Ok(size);
    }
    if meta.kinds.get(&id) == Some(&*b"grid") {
        let grid = Grid::parse(&meta.item_bytes(file, id)?)?;
        return Ok((grid.width, grid.height));
    }
    fail("AVIF item has no ispe property")
}

fn transformed_dimensions(width: u32, height: u32, transforms: &[Transform]) -> (u32, u32) {
    let (mut width, mut height) = (width, height);
    for transform in transforms {
        match transform {
            Transform::Clap(values) => {
                if let Some((_, _, w, h)) = clap_rect(width, height, values) {
                    width = w;
                    height = h;
                }
            }
            Transform::Irot(angle) if angle & 1 == 1 => std::mem::swap(&mut width, &mut height),
            _ => {}
        }
    }
    (width, height)
}

/// (left, top, width, height) of a clean aperture, clamped to the image.
fn clap_rect(width: u32, height: u32, values: &[u32; 8]) -> Option<(u32, u32, u32, u32)> {
    let ratio = |num: u32, den: u32| (den != 0).then(|| f64::from(num) / f64::from(den));
    let clean_width = ratio(values[0], values[1])?.floor();
    let clean_height = ratio(values[2], values[3])?.floor();
    // Offsets are signed rationals stored as i32 / u32.
    let signed = |num: u32, den: u32| (den != 0).then(|| f64::from(num as i32) / f64::from(den));
    let off_x = signed(values[4], values[5])?;
    let off_y = signed(values[6], values[7])?;
    if clean_width < 1.0 || clean_height < 1.0 {
        return None;
    }
    let left = ((f64::from(width) - clean_width) / 2.0 + off_x).round();
    let top = ((f64::from(height) - clean_height) / 2.0 + off_y).round();
    if left < 0.0 || top < 0.0 {
        return None;
    }
    let (left, top) = (left as u32, top as u32);
    if left >= width || top >= height {
        return None;
    }
    let crop_width = (clean_width as u32).min(width - left);
    let crop_height = (clean_height as u32).min(height - top);
    Some((left, top, crop_width, crop_height))
}

/// Pixel size the decoder will return for a still AVIF.
pub(crate) fn probe(bytes: &[u8]) -> AvifResult<(u32, u32)> {
    let parsed = parse_file(bytes)?;
    if let Some(meta) = &parsed.meta
        && let Some(primary) = meta.primary
    {
        let (width, height) = raw_dimensions(meta, bytes, primary)?;
        let (width, height) = transformed_dimensions(width, height, &meta.transforms(primary));
        checked_surface(width, height, 4)?;
        return Ok((width, height));
    }
    let Some(moov) = parsed.moov else {
        return fail("AVIF file has neither a primary item nor a track");
    };
    let tracks = parse_tracks(moov);
    let track = tracks
        .iter()
        .find(|track| &track.handler == b"pict")
        .ok_or_else(|| AvifError("AVIF sequence has no picture track".into()))?;
    checked_surface(track.width, track.height, 4)?;
    Ok((track.width, track.height))
}

/// True for a file whose picture track has more than one sample.
pub(crate) fn is_animated(bytes: &[u8]) -> bool {
    let Ok(parsed) = parse_file(bytes) else {
        return false;
    };
    let Some(moov) = parsed.moov else {
        return false;
    };
    parse_tracks(moov)
        .iter()
        .any(|track| &track.handler == b"pict" && track.samples.len() > 1)
}

// ------------------------------------------------------------ grid

struct Grid {
    rows: usize,
    columns: usize,
    width: u32,
    height: u32,
}

impl Grid {
    fn parse(payload: &[u8]) -> AvifResult<Self> {
        let mut cur = Cur::new(payload);
        let (Some(_version), Some(flags), Some(rows), Some(columns)) =
            (cur.u8(), cur.u8(), cur.u8(), cur.u8())
        else {
            return fail("AVIF grid is truncated");
        };
        let wide = if flags & 1 == 1 { 4 } else { 2 };
        let (Some(width), Some(height)) = (cur.uint(wide), cur.uint(wide)) else {
            return fail("AVIF grid is truncated");
        };
        let rows = usize::from(rows) + 1;
        let columns = usize::from(columns) + 1;
        if rows * columns > MAX_GRID_TILES {
            return fail("AVIF grid has too many tiles");
        }
        Ok(Self {
            rows,
            columns,
            width: u32::try_from(width).unwrap_or(0),
            height: u32::try_from(height).unwrap_or(0),
        })
    }
}

// ------------------------------------------------------------ pixels

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Chroma {
    Mono,
    C420,
    C422,
    C444,
    /// Planes are green, blue, red at full size (identity matrix).
    Identity,
}

/// One decoded AV1 picture with samples widened to 16 bit.
pub(crate) struct Yuv {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) chroma: Chroma,
    pub(crate) depth: u8,
    pub(crate) full_range: bool,
    /// AVColorSpace value reported by the decoder.
    pub(crate) matrix: u16,
    pub(crate) chroma_width: usize,
    pub(crate) planes: [Vec<u16>; 3],
}

fn matrix_coefficients(matrix: u16) -> (f32, f32) {
    match matrix {
        1 => (0.2126, 0.0722),
        7 => (0.212, 0.087),
        9 | 10 => (0.2627, 0.0593),
        _ => (0.299, 0.114),
    }
}

/// `(matrix, full_range)` taken from the container when it carries one,
/// otherwise from the decoder.
type ColorOverride = Option<(u16, bool)>;

fn yuv_to_rgba(yuv: &Yuv, color: ColorOverride) -> Vec<u8> {
    let (matrix, full_range) = match color {
        Some((matrix, full)) => (matrix, full),
        None => (yuv.matrix, yuv.full_range),
    };
    let depth = u32::from(yuv.depth.clamp(8, 16));
    let shift = (1_u32 << (depth - 8)) as f32;
    let max_value = ((1_u32 << depth) - 1) as f32;
    let (y_offset, y_scale, c_scale) = if full_range {
        (0.0, 255.0 / max_value, 255.0 / max_value)
    } else {
        (16.0 * shift, 255.0 / (219.0 * shift), 255.0 / (224.0 * shift))
    };
    let c_offset = 128.0 * shift;
    let (kr, kb) = matrix_coefficients(matrix);
    let kg = 1.0 - kr - kb;
    let cr_to_r = 2.0 * (1.0 - kr);
    let cb_to_b = 2.0 * (1.0 - kb);
    let cb_to_g = -2.0 * kb * (1.0 - kb) / kg;
    let cr_to_g = -2.0 * kr * (1.0 - kr) / kg;
    let clamp = |value: f32| (value.clamp(0.0, 255.0) + 0.5) as u8;

    let mut out = vec![255_u8; yuv.width * yuv.height * 4];
    for y in 0..yuv.height {
        let row = &mut out[y * yuv.width * 4..(y + 1) * yuv.width * 4];
        let luma = &yuv.planes[0][y * yuv.width..(y + 1) * yuv.width];
        match yuv.chroma {
            Chroma::Identity => {
                let scale = |value: u16| {
                    clamp((f32::from(value) - y_offset) * y_scale)
                };
                let blue = &yuv.planes[1][y * yuv.width..(y + 1) * yuv.width];
                let red = &yuv.planes[2][y * yuv.width..(y + 1) * yuv.width];
                for x in 0..yuv.width {
                    row[x * 4] = scale(red[x]);
                    row[x * 4 + 1] = scale(luma[x]);
                    row[x * 4 + 2] = scale(blue[x]);
                }
            }
            Chroma::Mono => {
                for x in 0..yuv.width {
                    let value = clamp((f32::from(luma[x]) - y_offset) * y_scale);
                    row[x * 4] = value;
                    row[x * 4 + 1] = value;
                    row[x * 4 + 2] = value;
                }
            }
            chroma => {
                let cy = if chroma == Chroma::C420 { y >> 1 } else { y };
                let base = cy * yuv.chroma_width;
                let u_row = &yuv.planes[1][base..base + yuv.chroma_width];
                let v_row = &yuv.planes[2][base..base + yuv.chroma_width];
                let horizontal_shift = usize::from(chroma != Chroma::C444);
                for x in 0..yuv.width {
                    let cx = x >> horizontal_shift;
                    let luma_value = (f32::from(luma[x]) - y_offset) * y_scale;
                    let cb = (f32::from(u_row[cx]) - c_offset) * c_scale;
                    let cr = (f32::from(v_row[cx]) - c_offset) * c_scale;
                    row[x * 4] = clamp(luma_value + cr_to_r * cr);
                    row[x * 4 + 1] = clamp(luma_value + cb_to_g * cb + cr_to_g * cr);
                    row[x * 4 + 2] = clamp(luma_value + cb_to_b * cb);
                }
            }
        }
    }
    out
}

fn yuv_to_alpha(yuv: &Yuv) -> Vec<u8> {
    let depth = u32::from(yuv.depth.clamp(8, 16));
    let shift = (1_u32 << (depth - 8)) as f32;
    let max_value = ((1_u32 << depth) - 1) as f32;
    let (offset, scale) = if yuv.full_range {
        (0.0, 255.0 / max_value)
    } else {
        (16.0 * shift, 255.0 / (219.0 * shift))
    };
    yuv.planes[0]
        .iter()
        .take(yuv.width * yuv.height)
        .map(|value| ((f32::from(*value) - offset) * scale).clamp(0.0, 255.0).round() as u8)
        .collect()
}

// ------------------------------------------------------------ rendering

struct Surface {
    width: u32,
    height: u32,
    channels: usize,
    data: Vec<u8>,
}

impl Surface {
    fn new(width: u32, height: u32, channels: usize, fill: u8) -> AvifResult<Self> {
        let len = checked_surface(width, height, channels)?;
        Ok(Self {
            width,
            height,
            channels,
            data: vec![fill; len],
        })
    }

    fn crop(&self, left: u32, top: u32, width: u32, height: u32) -> AvifResult<Self> {
        let mut out = Surface::new(width, height, self.channels, 0)?;
        let row_bytes = width as usize * self.channels;
        for row in 0..height as usize {
            let source = ((top as usize + row) * self.width as usize + left as usize) * self.channels;
            let Some(slice) = self.data.get(source..source + row_bytes) else {
                return fail("AVIF crop lies outside the image");
            };
            out.data[row * row_bytes..(row + 1) * row_bytes].copy_from_slice(slice);
        }
        Ok(out)
    }

    /// Rotates counter-clockwise by `quarter_turns * 90` degrees.
    fn rotate(&self, quarter_turns: u8) -> AvifResult<Self> {
        let turns = quarter_turns & 3;
        if turns == 0 {
            return Ok(Self {
                width: self.width,
                height: self.height,
                channels: self.channels,
                data: self.data.clone(),
            });
        }
        let (new_width, new_height) = if turns == 2 {
            (self.width, self.height)
        } else {
            (self.height, self.width)
        };
        let mut out = Surface::new(new_width, new_height, self.channels, 0)?;
        let channels = self.channels;
        let (width, height) = (self.width as usize, self.height as usize);
        for y in 0..height {
            for x in 0..width {
                let (nx, ny) = match turns {
                    1 => (y, width - 1 - x),
                    2 => (width - 1 - x, height - 1 - y),
                    _ => (height - 1 - y, x),
                };
                let source = (y * width + x) * channels;
                let target = (ny * new_width as usize + nx) * channels;
                out.data[target..target + channels]
                    .copy_from_slice(&self.data[source..source + channels]);
            }
        }
        Ok(out)
    }

    /// axis 0 flips top and bottom, axis 1 flips left and right.
    fn mirror(&mut self, axis: u8) {
        let channels = self.channels;
        let (width, height) = (self.width as usize, self.height as usize);
        if axis == 0 {
            for y in 0..height / 2 {
                let (upper, lower) = self.data.split_at_mut((height - 1 - y) * width * channels);
                let top = &mut upper[y * width * channels..(y + 1) * width * channels];
                top.swap_with_slice(&mut lower[..width * channels]);
            }
        } else {
            for y in 0..height {
                let row = &mut self.data[y * width * channels..(y + 1) * width * channels];
                for x in 0..width / 2 {
                    for c in 0..channels {
                        row.swap(x * channels + c, (width - 1 - x) * channels + c);
                    }
                }
            }
        }
    }

    fn blit(&mut self, tile: &Surface, left: u32, top: u32) {
        let copy_width = tile.width.min(self.width.saturating_sub(left)) as usize;
        let copy_height = tile.height.min(self.height.saturating_sub(top)) as usize;
        let channels = self.channels;
        for row in 0..copy_height {
            let source = row * tile.width as usize * channels;
            let target = ((top as usize + row) * self.width as usize + left as usize) * channels;
            let length = copy_width * channels;
            self.data[target..target + length].copy_from_slice(&tile.data[source..source + length]);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plane {
    Color,
    Alpha,
}

fn render_leaf(
    meta: &Meta<'_>,
    file: &[u8],
    id: u32,
    plane: Plane,
    decoder: &mut Option<av1::Decoder>,
) -> AvifResult<Surface> {
    if meta.kinds.get(&id) != Some(&*b"av01") {
        return fail("AVIF item is not an AV1 image");
    }
    let (width, height) = raw_dimensions(meta, file, id)?;
    checked_surface(width, height, 4)?;
    let config = meta.av1c(id).map(|bytes| bytes.get(4..).unwrap_or(&[])).unwrap_or(&[]);
    let data = meta.item_bytes(file, id)?;
    // A fresh decoder per item keeps tiles independent; tiles of one grid
    // share a decoder and are all intra coded, so reuse is safe and avoids
    // re-opening the codec for every tile.
    if decoder.is_none() {
        *decoder = Some(av1::Decoder::new(width, height)?);
    }
    let Some(decoder) = decoder.as_mut() else {
        return fail("AVIF decoder is unavailable");
    };
    let yuv = decoder.decode_still(config, &data)?;
    if yuv.width < width as usize || yuv.height < height as usize {
        return fail("AVIF picture is smaller than its declared size");
    }
    let yuv = crop_yuv(yuv, width as usize, height as usize);
    let surface = match plane {
        Plane::Color => Surface {
            width,
            height,
            channels: 4,
            data: yuv_to_rgba(&yuv, meta.colr(id)),
        },
        Plane::Alpha => Surface {
            width,
            height,
            channels: 1,
            data: yuv_to_alpha(&yuv),
        },
    };
    Ok(surface)
}

/// Drops padding when the decoder returned a larger picture than `ispe`.
fn crop_yuv(yuv: Yuv, width: usize, height: usize) -> Yuv {
    if yuv.width == width && yuv.height == height {
        return yuv;
    }
    let crop = |plane: &Vec<u16>, stride: usize, w: usize, h: usize| {
        let mut out = Vec::with_capacity(w * h);
        for row in 0..h {
            out.extend_from_slice(&plane[row * stride..row * stride + w]);
        }
        out
    };
    let (cw, ch) = match yuv.chroma {
        Chroma::Mono => (0, 0),
        Chroma::C420 => (width.div_ceil(2), height.div_ceil(2)),
        Chroma::C422 => (width.div_ceil(2), height),
        Chroma::C444 | Chroma::Identity => (width, height),
    };
    let planes = [
        crop(&yuv.planes[0], yuv.width, width, height),
        if cw == 0 { Vec::new() } else { crop(&yuv.planes[1], yuv.chroma_width, cw, ch) },
        if cw == 0 { Vec::new() } else { crop(&yuv.planes[2], yuv.chroma_width, cw, ch) },
    ];
    Yuv {
        width,
        height,
        chroma: yuv.chroma,
        depth: yuv.depth,
        full_range: yuv.full_range,
        matrix: yuv.matrix,
        chroma_width: cw,
        planes,
    }
}

fn render_item(
    meta: &Meta<'_>,
    file: &[u8],
    id: u32,
    plane: Plane,
) -> AvifResult<Surface> {
    let mut decoder = None;
    if meta.kinds.get(&id) != Some(&*b"grid") {
        return render_leaf(meta, file, id, plane, &mut decoder);
    }
    let grid = Grid::parse(&meta.item_bytes(file, id)?)?;
    let channels = if plane == Plane::Color { 4 } else { 1 };
    let mut out = Surface::new(grid.width, grid.height, channels, 0)?;
    let tiles: Vec<u32> = meta
        .refs
        .iter()
        .find(|reference| &reference.kind == b"dimg" && reference.from == id)
        .map(|reference| reference.to.clone())
        .unwrap_or_default();
    if tiles.len() != grid.rows * grid.columns {
        return fail("AVIF grid tile count does not match its layout");
    }
    let (mut tile_width, mut tile_height) = (0_u32, 0_u32);
    for (index, tile_id) in tiles.iter().enumerate() {
        let tile = render_leaf(meta, file, *tile_id, plane, &mut decoder)?;
        if index == 0 {
            tile_width = tile.width;
            tile_height = tile.height;
        }
        let row = (index / grid.columns) as u32;
        let column = (index % grid.columns) as u32;
        let left = column.saturating_mul(tile_width);
        let top = row.saturating_mul(tile_height);
        if left >= out.width || top >= out.height {
            continue;
        }
        out.blit(&tile, left, top);
    }
    Ok(out)
}

fn apply_transforms(mut surface: Surface, transforms: &[Transform]) -> AvifResult<Surface> {
    for transform in transforms {
        surface = match transform {
            Transform::Clap(values) => {
                match clap_rect(surface.width, surface.height, values) {
                    Some((left, top, width, height)) => surface.crop(left, top, width, height)?,
                    None => surface,
                }
            }
            Transform::Irot(angle) => surface.rotate(*angle)?,
            Transform::Imir(axis) => {
                surface.mirror(*axis);
                surface
            }
        };
    }
    Ok(surface)
}

/// Decodes the primary image of an AVIF file to straight-alpha RGBA8.
pub(crate) fn decode_still(bytes: &[u8]) -> AvifResult<(u32, u32, Vec<u8>)> {
    let parsed = parse_file(bytes)?;
    if let Some(meta) = &parsed.meta
        && let Some(primary) = meta.primary
    {
        let mut color = render_item(meta, bytes, primary, Plane::Color)?;
        if let Some(alpha_id) = meta.alpha_item(primary) {
            let alpha = render_item(meta, bytes, alpha_id, Plane::Alpha)?;
            if (alpha.width, alpha.height) != (color.width, color.height) {
                return fail("AVIF alpha plane size differs from the colour image");
            }
            merge_alpha(&mut color, &alpha, meta.is_premultiplied(primary, alpha_id));
        }
        let color = apply_transforms(color, &meta.transforms(primary))?;
        return Ok((color.width, color.height, color.data));
    }
    // A sequence without a still item: show its first frame.
    let sequence = decode_sequence(bytes, MAX_DECODED_RGBA_BYTES, 1)?;
    let Some(frame) = sequence.frames.into_iter().next() else {
        return fail("AVIF sequence has no frames");
    };
    Ok((sequence.width, sequence.height, frame.0))
}

fn merge_alpha(color: &mut Surface, alpha: &Surface, premultiplied: bool) {
    for (pixel, value) in color.data.chunks_exact_mut(4).zip(alpha.data.iter()) {
        let a = *value;
        if premultiplied && a != 0 && a != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            }
        }
        pixel[3] = a;
    }
}

// ------------------------------------------------------------ sequences

#[derive(Clone, Debug, Default)]
struct Sample {
    offset: u64,
    size: u32,
    duration: u32,
}

#[derive(Clone, Debug, Default)]
struct Track {
    id: u32,
    handler: [u8; 4],
    timescale: u32,
    width: u32,
    height: u32,
    config: Vec<u8>,
    alpha_of: Option<u32>,
    samples: Vec<Sample>,
}

fn parse_tracks(moov: &[u8]) -> Vec<Track> {
    boxes(moov)
        .into_iter()
        .filter(|(kind, _)| kind == b"trak")
        .filter_map(|(_, body)| parse_track(body))
        .collect()
}

fn parse_track(body: &[u8]) -> Option<Track> {
    let children = boxes(body);
    let mut track = Track::default();
    let tkhd = find_box(&children, b"tkhd")?;
    let (version, rest) = full_box(tkhd)?;
    let mut cur = Cur::new(rest);
    if version == 1 {
        cur.skip(16)?;
    } else {
        cur.skip(8)?;
    }
    track.id = cur.u32()?;
    if let Some(tref) = find_box(&children, b"tref") {
        for (kind, ids) in boxes(tref) {
            if &kind == b"auxl" {
                track.alpha_of = Cur::new(ids).u32();
            }
        }
    }
    let mdia = boxes(find_box(&children, b"mdia")?);
    let mdhd = find_box(&mdia, b"mdhd")?;
    let (version, rest) = full_box(mdhd)?;
    let mut cur = Cur::new(rest);
    cur.skip(if version == 1 { 16 } else { 8 })?;
    track.timescale = cur.u32()?.max(1);
    let hdlr = find_box(&mdia, b"hdlr")?;
    let mut cur = Cur::new(hdlr.get(8..)?);
    track.handler = cur.fourcc()?;
    let minf = boxes(find_box(&mdia, b"minf")?);
    let stbl = boxes(find_box(&minf, b"stbl")?);

    // Sample description: width, height and the av1C configuration.
    let stsd = find_box(&stbl, b"stsd")?;
    let mut cur = Cur::new(stsd.get(8..)?);
    let entry_size = cur.u32()? as usize;
    let entry = cur.take(entry_size.checked_sub(4)?)?;
    let visual = entry.get(4..)?;
    let mut fields = Cur::new(visual.get(24..)?);
    track.width = u32::from(fields.u16()?);
    track.height = u32::from(fields.u16()?);
    if let Some(extra) = visual.get(78..) {
        for (kind, config) in boxes(extra) {
            if &kind == b"av1C" {
                track.config = config.get(4..).unwrap_or(&[]).to_vec();
            }
        }
    }

    // Sample table.
    let stsz = find_box(&stbl, b"stsz")?;
    let mut cur = Cur::new(stsz.get(4..)?);
    let fixed = cur.u32()?;
    let count = (cur.u32()? as usize).min(MAX_SEQUENCE_SAMPLES);
    let mut sizes = Vec::with_capacity(count);
    for _ in 0..count {
        sizes.push(if fixed != 0 { fixed } else { cur.u32()? });
    }
    let mut chunk_offsets = Vec::new();
    if let Some(stco) = find_box(&stbl, b"stco") {
        let mut cur = Cur::new(stco.get(4..)?);
        let n = cur.u32()? as usize;
        for _ in 0..n.min(MAX_SEQUENCE_SAMPLES) {
            chunk_offsets.push(u64::from(cur.u32()?));
        }
    } else if let Some(co64) = find_box(&stbl, b"co64") {
        let mut cur = Cur::new(co64.get(4..)?);
        let n = cur.u32()? as usize;
        for _ in 0..n.min(MAX_SEQUENCE_SAMPLES) {
            chunk_offsets.push(cur.uint(8)?);
        }
    }
    let stsc = find_box(&stbl, b"stsc")?;
    let mut cur = Cur::new(stsc.get(4..)?);
    let n = cur.u32()? as usize;
    let mut runs = Vec::new();
    for _ in 0..n.min(MAX_SEQUENCE_SAMPLES) {
        runs.push((cur.u32()? as usize, cur.u32()? as usize, cur.u32()?));
    }
    let mut durations = Vec::new();
    if let Some(stts) = find_box(&stbl, b"stts") {
        let mut cur = Cur::new(stts.get(4..)?);
        let n = cur.u32()? as usize;
        for _ in 0..n.min(MAX_SEQUENCE_SAMPLES) {
            let (samples, delta) = (cur.u32()? as usize, cur.u32()?);
            for _ in 0..samples.min(MAX_SEQUENCE_SAMPLES) {
                if durations.len() >= MAX_SEQUENCE_SAMPLES {
                    break;
                }
                durations.push(delta);
            }
        }
    }

    let mut sample_index = 0_usize;
    for (chunk_index, chunk_offset) in chunk_offsets.iter().enumerate() {
        let chunk_number = chunk_index + 1;
        let per_chunk = runs
            .iter()
            .rev()
            .find(|(first, _, _)| *first <= chunk_number)
            .map(|(_, per_chunk, _)| *per_chunk)
            .unwrap_or(0);
        let mut offset = *chunk_offset;
        for _ in 0..per_chunk {
            let Some(size) = sizes.get(sample_index) else {
                break;
            };
            track.samples.push(Sample {
                offset,
                size: *size,
                duration: durations.get(sample_index).copied().unwrap_or(0),
            });
            offset = offset.checked_add(u64::from(*size))?;
            sample_index += 1;
        }
    }
    Some(track)
}

pub(crate) struct Sequence {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// RGBA pixels and display time in milliseconds for each frame.
    pub(crate) frames: Vec<(Vec<u8>, u32)>,
    pub(crate) truncated: bool,
}

fn sample_bytes<'a>(file: &'a [u8], sample: &Sample) -> AvifResult<&'a [u8]> {
    let Ok(start) = usize::try_from(sample.offset) else {
        return fail("AVIF sample offset overflows");
    };
    let end = start.checked_add(sample.size as usize);
    match end.and_then(|end| file.get(start..end)) {
        Some(slice) => Ok(slice),
        None => fail("AVIF sample lies outside the file"),
    }
}

/// Decodes the picture track (and its alpha track) of an `avis` file.
pub(crate) fn decode_sequence(
    bytes: &[u8],
    max_decoded_bytes: usize,
    max_frames: usize,
) -> AvifResult<Sequence> {
    let parsed = parse_file(bytes)?;
    let Some(moov) = parsed.moov else {
        return fail("AVIF file has no image sequence");
    };
    let tracks = parse_tracks(moov);
    let Some(color_track) = tracks.iter().find(|track| &track.handler == b"pict") else {
        return fail("AVIF sequence has no picture track");
    };
    let alpha_track = tracks
        .iter()
        .find(|track| track.alpha_of == Some(color_track.id) && &track.handler == b"auxv");
    let (width, height) = (color_track.width, color_track.height);
    let frame_bytes = checked_surface(width, height, 4)?;
    let budget_frames = (max_decoded_bytes / frame_bytes.max(1)).max(1);
    let limit = budget_frames
        .min(max_frames.max(1))
        .min(crate::MAX_ANIMATION_FRAMES)
        .min(color_track.samples.len().max(1));

    let mut decoder = av1::Decoder::new(width, height)?;
    let mut colors: Vec<Yuv> = Vec::new();
    decode_track(&mut decoder, bytes, color_track, limit, &mut |yuv| colors.push(yuv))?;
    let mut alphas: Vec<Vec<u8>> = Vec::new();
    if let Some(alpha_track) = alpha_track {
        let mut alpha_decoder = av1::Decoder::new(width, height)?;
        decode_track(&mut alpha_decoder, bytes, alpha_track, limit, &mut |yuv| {
            alphas.push(yuv_to_alpha(&yuv));
        })?;
    }
    if colors.is_empty() {
        return fail("AVIF sequence produced no frames");
    }
    let truncated = colors.len() < color_track.samples.len();
    let timescale = u64::from(color_track.timescale);
    let mut frames = Vec::with_capacity(colors.len());
    for (index, yuv) in colors.into_iter().enumerate() {
        if yuv.width < width as usize || yuv.height < height as usize {
            return fail("AVIF picture is smaller than its declared size");
        }
        let yuv = crop_yuv(yuv, width as usize, height as usize);
        let mut rgba = yuv_to_rgba(&yuv, None);
        if let Some(alpha) = alphas.get(index)
            && alpha.len() * 4 == rgba.len()
        {
            for (pixel, value) in rgba.chunks_exact_mut(4).zip(alpha.iter()) {
                pixel[3] = *value;
            }
        }
        let ticks = color_track
            .samples
            .get(index)
            .map(|sample| u64::from(sample.duration))
            .unwrap_or(0);
        let milliseconds = (ticks * 1000 / timescale).min(u64::from(u32::MAX)) as u32;
        frames.push((rgba, milliseconds));
    }
    Ok(Sequence {
        width,
        height,
        frames,
        truncated,
    })
}

fn decode_track(
    decoder: &mut av1::Decoder,
    file: &[u8],
    track: &Track,
    limit: usize,
    sink: &mut dyn FnMut(Yuv),
) -> AvifResult<()> {
    let mut produced = 0_usize;
    for sample in track.samples.iter().take(limit) {
        let data = sample_bytes(file, sample)?;
        for yuv in decoder.push(&track.config, data)? {
            sink(yuv);
            produced += 1;
        }
    }
    for yuv in decoder.finish()? {
        if produced >= limit {
            break;
        }
        sink(yuv);
        produced += 1;
    }
    Ok(())
}

// ------------------------------------------------------------ AV1 decoder

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
mod av1 {
    use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
    use rsmpeg::avutil::AVFrame;
    use rsmpeg::error::RsmpegError;
    use rsmpeg::ffi;

    use super::{AvifError, AvifResult, Chroma, Yuv, fail};

    fn ffmpeg_error(error: RsmpegError) -> AvifError {
        AvifError(format!("FFmpeg: {error}"))
    }

    pub(super) struct Decoder {
        context: AVCodecContext,
        config_sent: bool,
    }

    impl Decoder {
        pub(super) fn new(width: u32, height: u32) -> AvifResult<Self> {
            static QUIET: std::sync::Once = std::sync::Once::new();
            QUIET.call_once(|| {
                // SAFETY: av_log_set_level only stores an integer.
                unsafe { ffi::av_log_set_level(ffi::AV_LOG_ERROR as i32) };
            });
            let decoder = AVCodec::find_decoder_by_name(c"libdav1d")
                .or_else(|| AVCodec::find_decoder_by_name(c"libaom-av1"))
                .ok_or_else(|| AvifError("no AV1 decoder is available in this FFmpeg".into()))?;
            let mut parameters = AVCodecParameters::new();
            let (Ok(width), Ok(height)) = (i32::try_from(width), i32::try_from(height)) else {
                return fail("AVIF dimensions are too large");
            };
            // SAFETY: `parameters` owns a valid, freshly allocated structure.
            unsafe {
                let raw = &mut *parameters.as_mut_ptr();
                raw.codec_type = ffi::AVMEDIA_TYPE_VIDEO;
                raw.codec_id = ffi::AV_CODEC_ID_AV1;
                raw.width = width;
                raw.height = height;
            }
            let mut context = AVCodecContext::new(&decoder);
            context.apply_codecpar(&parameters).map_err(ffmpeg_error)?;
            context.open(None).map_err(ffmpeg_error)?;
            Ok(Self {
                context,
                config_sent: false,
            })
        }

        /// Sends one temporal unit and returns the pictures that became ready.
        pub(super) fn push(&mut self, config: &[u8], data: &[u8]) -> AvifResult<Vec<Yuv>> {
            if data.is_empty() {
                return fail("AVIF sample is empty");
            }
            let mut unit = Vec::with_capacity(config.len() + data.len());
            if !self.config_sent {
                unit.extend_from_slice(config);
                self.config_sent = true;
            }
            unit.extend_from_slice(data);
            let packet = make_packet(&unit)?;
            let mut out = Vec::new();
            for _ in 0..4 {
                match self.context.send_packet(Some(&packet)) {
                    Ok(()) => {
                        self.drain(&mut out)?;
                        return Ok(out);
                    }
                    Err(RsmpegError::DecoderFullError) => self.drain(&mut out)?,
                    Err(error) => return Err(ffmpeg_error(error)),
                }
            }
            fail("AV1 decoder did not accept the picture")
        }

        /// Flushes the decoder and returns the remaining pictures.
        pub(super) fn finish(&mut self) -> AvifResult<Vec<Yuv>> {
            match self.context.send_packet(None) {
                Ok(()) | Err(RsmpegError::DecoderFlushedError) => {}
                Err(error) => return Err(ffmpeg_error(error)),
            }
            let mut out = Vec::new();
            self.drain(&mut out)?;
            Ok(out)
        }

        /// Decodes one still picture (an item of an AVIF file).
        pub(super) fn decode_still(&mut self, config: &[u8], data: &[u8]) -> AvifResult<Yuv> {
            // Each still starts a fresh coded video sequence.
            self.context.flush_buffers();
            self.config_sent = false;
            let mut ready = self.push(config, data)?;
            if ready.is_empty() {
                ready = self.finish()?;
                // Reopen the stream state after draining for the next tile.
                self.context.flush_buffers();
            }
            ready
                .into_iter()
                .next()
                .ok_or_else(|| AvifError("AV1 decoder produced no picture".into()))
        }

        fn drain(&mut self, out: &mut Vec<Yuv>) -> AvifResult<()> {
            loop {
                match self.context.receive_frame() {
                    Ok(frame) => out.push(frame_to_yuv(&frame)?),
                    Err(RsmpegError::DecoderDrainError | RsmpegError::DecoderFlushedError) => {
                        return Ok(());
                    }
                    Err(error) => return Err(ffmpeg_error(error)),
                }
            }
        }
    }

    fn make_packet(data: &[u8]) -> AvifResult<AVPacket> {
        let Ok(length) = i32::try_from(data.len()) else {
            return fail("AVIF sample is too large");
        };
        let mut packet = AVPacket::new();
        // SAFETY: av_new_packet allocates `length` writable bytes (plus
        // padding) into `packet.data`, which is filled completely.
        unsafe {
            let status = ffi::av_new_packet(packet.as_mut_ptr(), length);
            if status < 0 || packet.data.is_null() {
                return fail("out of memory for an AVIF sample");
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), packet.data, data.len());
        }
        Ok(packet)
    }

    fn frame_to_yuv(frame: &AVFrame) -> AvifResult<Yuv> {
        let (Ok(width), Ok(height)) = (usize::try_from(frame.width), usize::try_from(frame.height))
        else {
            return fail("AV1 picture has invalid dimensions");
        };
        if width == 0 || height == 0 {
            return fail("AV1 picture has no pixels");
        }
        let (chroma, depth) = match frame.format {
            ffi::AV_PIX_FMT_GRAY8 => (Chroma::Mono, 8),
            ffi::AV_PIX_FMT_GRAY10LE => (Chroma::Mono, 10),
            ffi::AV_PIX_FMT_GRAY12LE => (Chroma::Mono, 12),
            ffi::AV_PIX_FMT_YUV420P => (Chroma::C420, 8),
            ffi::AV_PIX_FMT_YUV420P10LE => (Chroma::C420, 10),
            ffi::AV_PIX_FMT_YUV420P12LE => (Chroma::C420, 12),
            ffi::AV_PIX_FMT_YUV422P => (Chroma::C422, 8),
            ffi::AV_PIX_FMT_YUV422P10LE => (Chroma::C422, 10),
            ffi::AV_PIX_FMT_YUV422P12LE => (Chroma::C422, 12),
            ffi::AV_PIX_FMT_YUV444P => (Chroma::C444, 8),
            ffi::AV_PIX_FMT_YUV444P10LE => (Chroma::C444, 10),
            ffi::AV_PIX_FMT_YUV444P12LE => (Chroma::C444, 12),
            ffi::AV_PIX_FMT_GBRP => (Chroma::Identity, 8),
            ffi::AV_PIX_FMT_GBRP10LE => (Chroma::Identity, 10),
            ffi::AV_PIX_FMT_GBRP12LE => (Chroma::Identity, 12),
            _ => return fail("AV1 picture uses an unsupported pixel format"),
        };
        let (chroma_width, chroma_height) = match chroma {
            Chroma::Mono => (0, 0),
            Chroma::C420 => (width.div_ceil(2), height.div_ceil(2)),
            Chroma::C422 => (width.div_ceil(2), height),
            Chroma::C444 | Chroma::Identity => (width, height),
        };
        let read_plane = |index: usize, plane_width: usize, plane_height: usize| {
            read_plane(frame, index, plane_width, plane_height, depth)
        };
        let planes = if chroma == Chroma::Mono {
            [read_plane(0, width, height)?, Vec::new(), Vec::new()]
        } else {
            [
                read_plane(0, width, height)?,
                read_plane(1, chroma_width, chroma_height)?,
                read_plane(2, chroma_width, chroma_height)?,
            ]
        };
        Ok(Yuv {
            width,
            height,
            chroma,
            depth,
            full_range: frame.color_range as i64 == ffi::AVCOL_RANGE_JPEG as i64,
            matrix: u16::try_from(frame.colorspace as i64).unwrap_or(2),
            chroma_width,
            planes,
        })
    }

    fn read_plane(
        frame: &AVFrame,
        index: usize,
        width: usize,
        height: usize,
        depth: u8,
    ) -> AvifResult<Vec<u16>> {
        let pointer = frame.data[index];
        let stride = frame.linesize[index];
        let bytes_per_sample = if depth == 8 { 1 } else { 2 };
        let row_bytes = width * bytes_per_sample;
        if pointer.is_null() || stride <= 0 || (stride as usize) < row_bytes {
            return fail("AV1 picture plane is missing");
        }
        let mut out = Vec::with_capacity(width * height);
        for row in 0..height {
            // SAFETY: the decoder allocated `height` rows of at least
            // `stride` bytes for this plane, and `row_bytes <= stride`.
            let line = unsafe {
                std::slice::from_raw_parts(pointer.add(row * stride as usize), row_bytes)
            };
            if bytes_per_sample == 1 {
                out.extend(line.iter().map(|value| u16::from(*value)));
            } else {
                out.extend(
                    line.chunks_exact(2)
                        .map(|pair| u16::from_le_bytes([pair[0], pair[1]])),
                );
            }
        }
        Ok(out)
    }
}

#[cfg(not(all(
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
)))]
mod av1 {
    use super::{AvifError, AvifResult, Yuv, fail};

    pub(super) struct Decoder;

    impl Decoder {
        pub(super) fn new(_width: u32, _height: u32) -> AvifResult<Self> {
            fail("AVIF decoding is not available on this platform")
        }

        pub(super) fn push(&mut self, _config: &[u8], _data: &[u8]) -> AvifResult<Vec<Yuv>> {
            Err(AvifError("AVIF decoding is not available on this platform".into()))
        }

        pub(super) fn finish(&mut self) -> AvifResult<Vec<Yuv>> {
            Ok(Vec::new())
        }

        pub(super) fn decode_still(&mut self, _config: &[u8], _data: &[u8]) -> AvifResult<Yuv> {
            fail("AVIF decoding is not available on this platform")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn full(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![version];
        body.extend_from_slice(&flags.to_be_bytes()[1..]);
        body.extend_from_slice(payload);
        make_box(kind, &body)
    }

    /// A minimal AVIF container with one `av01` item of the given size.
    fn container(width: u32, height: u32, irot: Option<u8>) -> Vec<u8> {
        let mut ftyp = b"avif".to_vec();
        ftyp.extend_from_slice(&0_u32.to_be_bytes());
        ftyp.extend_from_slice(b"avifmif1");
        let hdlr = full(b"hdlr", 0, 0, &[0; 20]);
        let pitm = full(b"pitm", 0, 0, &1_u16.to_be_bytes());
        let mut infe = Vec::new();
        infe.extend_from_slice(&1_u16.to_be_bytes());
        infe.extend_from_slice(&0_u16.to_be_bytes());
        infe.extend_from_slice(b"av01");
        infe.push(0);
        let iinf = full(
            b"iinf",
            0,
            0,
            &[&1_u16.to_be_bytes()[..], &full(b"infe", 2, 0, &infe)].concat(),
        );
        let mut iloc_body = vec![0x44, 0x00];
        iloc_body.extend_from_slice(&1_u16.to_be_bytes());
        iloc_body.extend_from_slice(&1_u16.to_be_bytes());
        iloc_body.extend_from_slice(&0_u16.to_be_bytes());
        iloc_body.extend_from_slice(&1_u16.to_be_bytes());
        iloc_body.extend_from_slice(&0_u32.to_be_bytes());
        iloc_body.extend_from_slice(&0_u32.to_be_bytes());
        let iloc = full(b"iloc", 0, 0, &iloc_body);
        let mut ispe = Vec::new();
        ispe.extend_from_slice(&width.to_be_bytes());
        ispe.extend_from_slice(&height.to_be_bytes());
        let mut ipco = full(b"ispe", 0, 0, &ispe);
        let mut associations = vec![1_u8];
        if let Some(angle) = irot {
            ipco.extend_from_slice(&make_box(b"irot", &[angle]));
            associations.push(2);
        }
        let mut ipma_body = 1_u32.to_be_bytes().to_vec();
        ipma_body.extend_from_slice(&1_u16.to_be_bytes());
        ipma_body.push(associations.len() as u8);
        ipma_body.extend_from_slice(&associations);
        let iprp = make_box(
            b"iprp",
            &[make_box(b"ipco", &ipco), full(b"ipma", 0, 0, &ipma_body)].concat(),
        );
        let meta = full(
            b"meta",
            0,
            0,
            &[hdlr, pitm, iinf, iloc, iprp].concat(),
        );
        [make_box(b"ftyp", &ftyp), meta].concat()
    }

    #[test]
    fn recognises_avif_brand() {
        assert!(is_avif(&container(8, 4, None)));
        assert!(!is_avif(b"\x89PNG\r\n\x1a\n"));
        assert!(!is_avif(b""));
    }

    #[test]
    fn probe_reads_dimensions_and_applies_rotation() {
        assert_eq!(probe(&container(8, 4, None)).unwrap(), (8, 4));
        assert_eq!(probe(&container(8, 4, Some(1))).unwrap(), (4, 8));
        assert_eq!(probe(&container(8, 4, Some(2))).unwrap(), (8, 4));
    }

    #[test]
    fn truncated_or_hostile_containers_are_errors_not_panics() {
        let good = container(8, 4, None);
        for length in 0..good.len() {
            let _ = probe(&good[..length]);
            let _ = is_animated(&good[..length]);
        }
        assert!(probe(&container(0, 4, None)).is_err());
        assert!(probe(&container(u32::MAX, u32::MAX, None)).is_err());
    }

    #[test]
    fn clean_aperture_is_centered_and_clamped() {
        let values = [4, 1, 2, 1, 0, 1, 0, 1];
        assert_eq!(clap_rect(8, 4, &values), Some((2, 1, 4, 2)));
        assert_eq!(clap_rect(8, 4, &[0, 1, 0, 1, 0, 1, 0, 1]), None);
    }

    #[test]
    fn limited_range_yuv_converts_to_expected_grey() {
        let yuv = Yuv {
            width: 2,
            height: 2,
            chroma: Chroma::C420,
            depth: 8,
            full_range: false,
            matrix: 1,
            chroma_width: 1,
            planes: [vec![16, 235, 126, 126], vec![128], vec![128]],
        };
        let rgba = yuv_to_rgba(&yuv, None);
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&rgba[4..8], &[255, 255, 255, 255]);
        assert!((i32::from(rgba[8]) - 128).abs() <= 1);
    }

    #[test]
    fn surface_rotation_and_mirror_move_pixels() {
        let mut surface = Surface::new(2, 1, 1, 0).unwrap();
        surface.data = vec![1, 2];
        let turned = surface.rotate(1).unwrap();
        assert_eq!((turned.width, turned.height), (1, 2));
        assert_eq!(turned.data, vec![2, 1]);
        let mut flipped = surface;
        flipped.mirror(1);
        assert_eq!(flipped.data, vec![2, 1]);
    }
}

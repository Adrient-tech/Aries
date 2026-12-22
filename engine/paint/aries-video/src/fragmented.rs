//! The video track of a Media Source buffer: MP4 or WebM fragments with any
//! supported codec. A new initialization segment (a quality switch) starts a
//! new generation; the decoder is rebuilt when playback reaches it.

use anyhow::{Result, anyhow, ensure};
use bytes::{Bytes, BytesMut};
use rsmpeg::avcodec::AVPacket;
use rsmpeg::ffi;
use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};

use super::container::{Segment, Segmenter, init_only};
use super::demux::{VideoMetadata, VideoTrack, as_seconds};
use super::video_decoder::{Decoded, OutputLimit, VideoDecoder, VideoFrame};

pub(super) const MAX_TRACK_BYTES: usize = 128 * 1024 * 1024;
const MAX_TRACK_PACKETS: usize = 200_000;
/// Buffered ranges closer than this are joined. WebM stores times in
/// milliseconds and audio frames do not line up with segment edges, so
/// neighbouring segments often leave 1-6 ms holes; playback must not stall
/// on them (Chrome joins such holes too).
pub(super) const RANGE_GAP_TOLERANCE: f64 = 0.05;

#[derive(Default)]
pub struct FragmentAppend {
    pub metadata: Option<VideoMetadata>,
    pub ranges: Vec<(f64, f64)>,
    pub audio_ranges: Option<Vec<(f64, f64)>>,
}

pub(super) enum ReadFragment {
    Frame(VideoFrame),
    Waiting,
    End,
}

#[derive(Default)]
pub(super) struct FragmentedVideo {
    segmenter: Segmenter,
    /// Initialization segments, one per generation.
    inits: Vec<Bytes>,
    metadata: Option<VideoMetadata>,
    decoder: Option<(usize, VideoDecoder)>,
    limit: OutputLimit,
    packets: BTreeMap<(i64, i64), (usize, AVPacket)>,
    bytes_retained: usize,
    ranges: Vec<(f64, f64)>,
    last_packet: Option<(i64, i64)>,
    next_timestamp: f64,
    ended: bool,
    draining: bool,
    /// `appendWindowStart` / `appendWindowEnd` in seconds.
    window: Option<(f64, f64)>,
    /// A frame was dropped at the append window: frames up to the next
    /// keyframe are dropped too (they could not be decoded).
    need_keyframe: bool,
}

impl FragmentedVideo {
    pub(super) fn append(&mut self, bytes: Bytes, offset: f64) -> Result<FragmentAppend> {
        ensure!(
            offset.is_finite() && offset.abs() <= 1e8,
            "invalid media timestamp offset"
        );
        let inits: usize = self.inits.iter().map(Bytes::len).sum();
        // Evict what already played instead of failing the append: a long
        // stream (a film, a live stream) never fits whole in memory.
        if self.bytes_retained + self.segmenter.buffered() + inits + bytes.len() > MAX_TRACK_BYTES {
            self.make_room();
        }
        ensure!(
            self.bytes_retained + self.segmenter.buffered() + inits + bytes.len()
                <= MAX_TRACK_BYTES,
            "video source buffer is full"
        );
        if self.draining {
            return Err(anyhow!("cannot append after the decoder drained"));
        }
        self.ended = false;
        self.segmenter.push(&bytes);
        while let Some(segment) = self.segmenter.next()? {
            match segment {
                Segment::Init(init) => self.add_init(init)?,
                Segment::Media(parts) => {
                    self.append_packets(parts, (offset * 1_000_000.0).round() as i64)?;
                }
            }
        }
        Ok(self.snapshot())
    }

    fn add_init(&mut self, init: Bytes) -> Result<()> {
        if self.inits.last() == Some(&init) {
            return Ok(());
        }
        let track = VideoTrack::open(
            self.segmenter.kind(),
            init_only(self.segmenter.kind(), init.clone()),
        )?;
        self.metadata = Some(track.metadata);
        if self.decoder.is_none() {
            let mut decoder = track.decoder(false)?;
            decoder.set_output_limit(self.limit.clone());
            self.decoder = Some((self.inits.len(), decoder));
        }
        self.inits.push(init);
        Ok(())
    }

    fn append_packets(&mut self, parts: Vec<Bytes>, offset: i64) -> Result<()> {
        let generation = self
            .inits
            .len()
            .checked_sub(1)
            .ok_or_else(|| anyhow!("media segment has no initialization segment"))?;
        let mut all = vec![self.inits[generation].clone()];
        all.extend(parts);
        let mut format = VideoTrack::open(self.segmenter.kind(), all)?;
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        let mut packets = Vec::new();
        while let Some(mut packet) = format.read_packet()? {
            if packet.pts == ffi::AV_NOPTS_VALUE {
                continue;
            }
            if packet.dts == ffi::AV_NOPTS_VALUE {
                packet.set_dts(packet.pts);
            }
            ensure!(
                packets.len() + self.packets.len() < MAX_TRACK_PACKETS,
                "media source sample limit exceeded"
            );
            let pts = packet.pts.saturating_add(offset);
            let dts = packet.dts.saturating_add(offset);
            let key = packet.flags & ffi::AV_PKT_FLAG_KEY as i32 != 0;
            if let Some((window_start, window_end)) = self.window {
                let begin = as_seconds(pts);
                let finish = as_seconds(pts.saturating_add(packet.duration));
                if begin < window_start || finish > window_end {
                    self.need_keyframe = true;
                    continue;
                }
            }
            if self.need_keyframe {
                if !key {
                    continue;
                }
                self.need_keyframe = false;
            }
            packet.set_pts(pts);
            packet.set_dts(dts);
            start = start.min(as_seconds(pts));
            end = end.max(as_seconds(pts.saturating_add(packet.duration)));
            packets.push(((dts, pts), (generation, packet)));
        }
        for (key, packet) in packets {
            self.bytes_retained += packet.1.size as usize;
            if let Some(previous) = self.packets.insert(key, packet) {
                self.bytes_retained -= previous.1.size as usize;
            }
        }
        if start < end {
            add_range(&mut self.ranges, start.max(0.0), end, RANGE_GAP_TOLERANCE);
        }
        Ok(())
    }

    /// Frames outside `[start, end)` seconds are not buffered.
    pub(super) fn set_append_window(&mut self, start: f64, end: f64) {
        self.window = (start > 0.0 || end.is_finite()).then_some((start, end));
    }

    /// `SourceBuffer.abort()`: forgets a half-received segment.
    pub(super) fn reset_parser(&mut self) {
        self.segmenter.reset_parser();
        self.need_keyframe = true;
    }

    pub(super) fn snapshot(&self) -> FragmentAppend {
        FragmentAppend {
            metadata: self.metadata,
            ranges: self.ranges.clone(),
            audio_ranges: None,
        }
    }

    pub(super) fn set_output_limit(&mut self, limit: OutputLimit) {
        self.limit = limit;
    }

    pub(super) const fn metadata(&self) -> Option<VideoMetadata> {
        self.metadata
    }

    fn ensure_decoder(&mut self, generation: usize) -> Result<()> {
        if self.decoder.as_ref().is_none_or(|(current, _)| *current != generation) {
            let init = self
                .inits
                .get(generation)
                .cloned()
                .ok_or_else(|| anyhow!("missing initialization segment"))?;
            let track = VideoTrack::open(self.segmenter.kind(), init_only(self.segmenter.kind(), init))?;
            self.metadata = Some(track.metadata);
            let mut decoder = track.decoder(false)?;
            decoder.set_output_limit(self.limit.clone());
            self.decoder = Some((generation, decoder));
        }
        Ok(())
    }

    pub(super) fn next_frame(&mut self) -> Result<ReadFragment> {
        if self.decoder.is_none() {
            return Ok(if self.ended {
                ReadFragment::End
            } else {
                ReadFragment::Waiting
            });
        }
        loop {
            let (_, decoder) = self.decoder.as_mut().expect("video decoder");
            match decoder.receive()? {
                Decoded::Frame(frame) => {
                    return decoder
                        .frame(frame, 0, &mut self.next_timestamp)
                        .map(ReadFragment::Frame);
                }
                Decoded::NeedsPacket => {
                    let lower = self.last_packet.map_or(Unbounded, Excluded);
                    let next = self
                        .packets
                        .range((lower, Unbounded))
                        .next()
                        .map(|(key, (generation, _))| (*key, *generation));
                    if let Some((key, generation)) = next {
                        self.ensure_decoder(generation)?;
                        let (_, packet) = &self.packets[&key];
                        let (_, decoder) = self.decoder.as_mut().expect("video decoder");
                        decoder.send(Some(packet))?;
                        self.last_packet = Some(key);
                    } else if !self.ended {
                        return Ok(ReadFragment::Waiting);
                    } else if !self.draining {
                        decoder.send(None)?;
                        self.draining = true;
                    } else {
                        return Ok(ReadFragment::End);
                    }
                }
                Decoded::EndOfStream => return Ok(ReadFragment::End),
            }
        }
    }

    pub(super) fn seek(&mut self, time: f64) -> Result<()> {
        ensure!(
            self.decoder.is_some(),
            "video track has no initialization segment"
        );
        let target = (time * 1_000_000.0).round() as i64;
        let sample = self
            .packets
            .iter()
            .rev()
            .find(|((_, pts), (_, packet))| {
                *pts <= target && packet.flags & ffi::AV_PKT_FLAG_KEY as i32 != 0
            })
            .map(|(key, (generation, _))| (*key, *generation));
        self.last_packet = sample.and_then(|(key, _)| {
            self.packets.range(..key).next_back().map(|(key, _)| *key)
        });
        self.next_timestamp = time;
        self.draining = false;
        if let Some((_, generation)) = sample {
            self.ensure_decoder(generation)?;
        }
        if let Some((_, decoder)) = self.decoder.as_mut() {
            decoder.reset();
        }
        Ok(())
    }

    pub(super) fn end(&mut self) {
        self.ended = true;
    }

    /// `SourceBuffer.remove(start, end)`: drops the packets presented in
    /// `[start, end)` seconds and the matching buffered range. Infinite
    /// bounds mean "from the beginning" or "to the end".
    pub(super) fn remove(&mut self, start: f64, end: f64) {
        let micros = |value: f64, empty: i64| {
            if value.is_finite() {
                (value * 1_000_000.0).round() as i64
            } else {
                empty
            }
        };
        let (from, to) = (micros(start, i64::MIN), micros(end, i64::MAX));
        let keys: Vec<(i64, i64)> = self
            .packets
            .keys()
            .filter(|(_, pts)| *pts >= from && *pts < to)
            .copied()
            .collect();
        for key in keys {
            if let Some((_, packet)) = self.packets.remove(&key) {
                self.bytes_retained = self.bytes_retained.saturating_sub(packet.size as usize);
            }
        }
        subtract_range(
            &mut self.ranges,
            if start.is_finite() { start.max(0.0) } else { 0.0 },
            if end.is_finite() { end } else { f64::MAX },
        );
    }

    /// Frees the packets more than `KEEP_BEHIND_US` behind the decoder, cut at
    /// a keyframe so the rest still decodes.
    fn make_room(&mut self) {
        let Some((_, last_pts)) = self.last_packet else {
            return;
        };
        let limit = last_pts.saturating_sub(KEEP_BEHIND_US);
        let cut = self
            .packets
            .iter()
            .rev()
            .find(|((_, pts), (_, packet))| {
                *pts <= limit && packet.flags & ffi::AV_PKT_FLAG_KEY as i32 != 0
            })
            .map(|((_, pts), _)| *pts);
        if let Some(cut) = cut {
            self.remove(f64::NEG_INFINITY, as_seconds(cut));
        }
    }
}

/// How much already decoded video stays buffered for small rewinds.
const KEEP_BEHIND_US: i64 = 30_000_000;

/// Removes `[start, end)` from sorted, disjoint `ranges`.
pub(super) fn subtract_range(ranges: &mut Vec<(f64, f64)>, start: f64, end: f64) {
    let mut kept = Vec::with_capacity(ranges.len() + 1);
    for &(left, right) in ranges.iter() {
        if right <= start || left >= end {
            kept.push((left, right));
            continue;
        }
        if left < start {
            kept.push((left, start));
        }
        if right > end {
            kept.push((end, right));
        }
    }
    *ranges = kept;
}

pub(super) fn add_range(
    ranges: &mut Vec<(f64, f64)>,
    mut start: f64,
    mut end: f64,
    tolerance: f64,
) {
    if end <= start {
        return;
    }
    let first = ranges.partition_point(|&(_, right)| right + tolerance < start);
    let len = ranges[first..].partition_point(|&(left, _)| left <= end + tolerance);
    for &(left, right) in &ranges[first..first + len] {
        start = start.min(left);
        end = end.max(right);
    }
    ranges.splice(first..first + len, [(start, end)]);
}

pub(super) fn next_mp4_box(input: &mut BytesMut) -> Result<Option<([u8; 4], Bytes)>> {
    let Some((kind, len)) = box_header(input)? else {
        return Ok(None);
    };
    Ok((input.len() >= len).then(|| (kind, input.split_to(len).freeze())))
}

fn box_header(header: &[u8]) -> Result<Option<([u8; 4], usize)>> {
    if header.len() < 8 {
        return Ok(None);
    }
    let short = u32::from_be_bytes(header[..4].try_into().expect("MP4 length"));
    let kind = header[4..8].try_into().expect("MP4 box type");
    let (len, header_len) = if short == 1 {
        if header.len() < 16 {
            return Ok(None);
        }
        (
            u64::from_be_bytes(header[8..16].try_into().expect("MP4 extended length")),
            16,
        )
    } else {
        (u64::from(short), 8)
    };
    ensure!(
        (header_len..=MAX_TRACK_BYTES as u64).contains(&len),
        "invalid fragmented MP4 box size"
    );
    Ok(Some((kind, len as usize)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_h264_accepts_partial_appends_and_drains() {
        let bytes = include_bytes!("../tests/fixtures/primary-colors-fragmented.mp4");
        let mut decoder = FragmentedVideo::default();
        assert!(matches!(
            decoder.next_frame().unwrap(),
            ReadFragment::Waiting
        ));
        for chunk in bytes.chunks(97) {
            decoder.append(Bytes::copy_from_slice(chunk), 0.0).unwrap();
        }
        let snapshot = decoder.snapshot();
        let metadata = snapshot.metadata.unwrap();
        assert_eq!((metadata.width, metadata.height), (48, 32));
        assert_eq!(snapshot.ranges.len(), 1);
        let (start, end) = snapshot.ranges[0];
        assert_eq!(end - start, 2.0);

        let mut frames = Vec::new();
        while let ReadFragment::Frame(frame) = decoder.next_frame().unwrap() {
            frames.push(frame);
        }
        decoder.end();
        loop {
            match decoder.next_frame().unwrap() {
                ReadFragment::Frame(frame) => frames.push(frame),
                ReadFragment::End => break,
                ReadFragment::Waiting => panic!("ended track requested more data"),
            }
        }
        assert_eq!(frames.len(), 8);
        assert!(frames[0].image.rgba[0] > 240);
        assert!(frames[7].image.rgba[2] > 240);
        assert!(
            frames
                .windows(2)
                .all(|frames| frames[0].timestamp < frames[1].timestamp)
        );
    }
}

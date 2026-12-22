//! Audio decoding and output. FFmpeg decodes AAC, Opus, Vorbis, MP3, FLAC,
//! ALAC and PCM from MP4, WebM, Ogg, MP3, FLAC and WAV; swresample converts
//! the result to 16-bit stereo or mono PCM. The output callback reads PCM by
//! media time, so audio follows the element's clock, rate and volume.

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use anyhow::{Result, anyhow, ensure};
use bytes::Bytes;
use parking_lot::Mutex;
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::{AVChannelLayout, AVFrame};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rsmpeg::swresample::SwrContext;

use crate::container::{Segment, Segmenter, init_only};
use crate::demux::{TrackInput, as_seconds, open_input};
use crate::fragmented::{MAX_TRACK_BYTES, RANGE_GAP_TOLERANCE, add_range, subtract_range};
use crate::video_decoder::MICROSECONDS;

const MAX_PCM_SAMPLES: usize = MAX_TRACK_BYTES / std::mem::size_of::<i16>();
/// How far ahead of the playhead file audio is decoded.
const FILE_AUDIO_AHEAD: f64 = 3.0;
/// How much already-played file audio is kept for small rewinds.
const FILE_AUDIO_BEHIND: f64 = 8.0;

/// Shares the media element's clock and gain with the audio output callback.
#[derive(Clone, Default)]
pub struct AudioPlayback(Arc<Mutex<AudioState>>);

#[derive(Default)]
struct AudioState {
    rate: u32,
    channels: usize,
    blocks: BTreeMap<i64, Vec<i16>>,
    sample_count: usize,
    clock: Option<(Instant, f64, f64)>,
    gain: f32,
    /// In the media helper process: decoded PCM is handed to this function
    /// (which sends it to the browser) instead of being kept and played here.
    forward: Option<Arc<dyn Fn(AudioEvent) + Send + Sync>>,
    /// Web Audio `MediaElementAudioSourceNode`: the element's sound goes to
    /// this sink (sample rate, channels, interleaved f32) instead of the
    /// speakers.
    capture: Option<AudioCaptureSink>,
}

/// Receives the sound of a captured media element: sample rate, channel
/// count and interleaved f32 samples, in 10 ms pieces.
pub type AudioCaptureSink = Arc<dyn Fn(f32, usize, &[f32]) + Send + Sync>;

/// Rate and piece size of the capture feed.
const CAPTURE_RATE: u32 = 48_000;
const CAPTURE_PIECE: std::time::Duration = std::time::Duration::from_millis(10);

/// A change to the decoded PCM, sent from the media helper to the browser.
pub(crate) enum AudioEvent {
    Insert {
        rate: u32,
        channels: usize,
        blocks: Vec<(i64, Vec<i16>)>,
    },
    Clear,
    PruneBefore(f64),
    /// `SourceBuffer.remove(start, end)` of decoded sound in the middle.
    RemoveRange(f64, f64),
}

impl AudioPlayback {
    /// A playback state that forwards decoded PCM instead of storing it
    /// (used inside the media helper process; it opens no audio output).
    pub(crate) fn forwarding(forward: Arc<dyn Fn(AudioEvent) + Send + Sync>) -> Self {
        let playback = Self::default();
        playback.0.lock().forward = Some(forward);
        playback
    }

    pub(crate) fn is_forwarding(&self) -> bool {
        self.0.lock().forward.is_some()
    }

    /// Applies an event that came from the media helper.
    pub(crate) fn apply(&self, event: AudioEvent) -> Result<()> {
        match event {
            AudioEvent::Insert { rate, channels, blocks } => {
                ensure!(rate > 0 && rate <= 384_000 && (1..=8).contains(&channels), "bad audio format");
                ensure!(blocks.iter().all(|(_, block)| block.len() % channels == 0), "bad audio block");
                self.insert(rate, channels, blocks, None)
            }
            AudioEvent::Clear => {
                self.clear();
                Ok(())
            }
            AudioEvent::PruneBefore(seconds) => {
                if seconds.is_finite() {
                    self.prune_before(seconds);
                }
                Ok(())
            }
            AudioEvent::RemoveRange(start, end) => {
                if start.is_finite() && !end.is_nan() && end > start {
                    self.remove_range(start, end);
                }
                Ok(())
            }
        }
    }

    /// Channels of the decoded sound (1, 2, 6 or 8), 0 before any arrived.
    pub fn channels(&self) -> usize {
        self.0.lock().channels
    }

    pub fn set_clock(&self, clock: Option<(Instant, f64, f64)>) {
        self.0.lock().clock = clock;
    }

    pub fn set_gain(&self, gain: f32) {
        self.0.lock().gain = gain;
    }

    /// Sends the element's sound to `sink` instead of the speakers (Web
    /// Audio `createMediaElementSource`), or back to the speakers with
    /// `None`. The sound follows the element's clock, rate and volume; a
    /// paused or muted element feeds nothing.
    pub fn set_capture(&self, sink: Option<AudioCaptureSink>) {
        let start = {
            let mut state = self.0.lock();
            let start = state.capture.is_none() && sink.is_some();
            state.capture = sink;
            start
        };
        if !start {
            return;
        }
        let weak = Arc::downgrade(&self.0);
        let _ = std::thread::Builder::new()
            .name("aries-audio-capture".into())
            .spawn(move || capture_loop(weak));
    }

    /// True while the element's sound goes to Web Audio.
    pub fn is_captured(&self) -> bool {
        self.0.lock().capture.is_some()
    }

    #[cfg(test)]
    pub(super) fn sample_count(&self) -> usize {
        self.0.lock().sample_count
    }

    fn clear(&self) {
        let forward = self.0.lock().forward.clone();
        if let Some(forward) = forward {
            forward(AudioEvent::Clear);
            return;
        }
        let mut state = self.0.lock();
        state.blocks.clear();
        state.sample_count = 0;
    }

    /// `SourceBuffer.remove` for sound: drops the decoded blocks that lie
    /// inside `[start, end)` seconds. A forwarding playback (media helper
    /// process) can only drop a prefix.
    fn remove_range(&self, start: f64, end: f64) {
        if !start.is_finite() || start <= 0.0 {
            if end.is_finite() {
                self.prune_before(end);
            } else {
                self.clear();
            }
            return;
        }
        let forward = self.0.lock().forward.clone();
        if let Some(forward) = forward {
            // The media helper: the browser's copy of the PCM drops the range.
            forward(AudioEvent::RemoveRange(start, end));
            return;
        }
        let mut state = self.0.lock();
        if state.rate == 0 || state.channels == 0 {
            return;
        }
        let rate = f64::from(state.rate);
        let (from, to) = (
            (start * rate) as i64,
            if end.is_finite() { (end * rate) as i64 } else { i64::MAX },
        );
        let channels = state.channels;
        let doomed: Vec<i64> = state
            .blocks
            .iter()
            .filter(|(first, block)| **first >= from && **first + (block.len() / channels) as i64 <= to)
            .map(|(first, _)| *first)
            .collect();
        for first in doomed {
            if let Some(block) = state.blocks.remove(&first) {
                state.sample_count -= block.len();
            }
        }
    }

    /// Drops decoded blocks that end before `seconds`.
    fn prune_before(&self, seconds: f64) {
        let forward = self.0.lock().forward.clone();
        if let Some(forward) = forward {
            forward(AudioEvent::PruneBefore(seconds));
            return;
        }
        let mut state = self.0.lock();
        if state.rate == 0 || state.channels == 0 {
            return;
        }
        let limit = (seconds * f64::from(state.rate)) as i64;
        let channels = state.channels;
        let stale: Vec<i64> = state
            .blocks
            .iter()
            .take_while(|(start, block)| **start + (block.len() / channels) as i64 <= limit)
            .map(|(start, _)| *start)
            .collect();
        for start in stale {
            if let Some(block) = state.blocks.remove(&start) {
                state.sample_count -= block.len();
            }
        }
    }

    /// Stores decoded PCM blocks keyed by their first sample.
    fn insert(
        &self,
        rate: u32,
        channels: usize,
        decoded: Vec<(i64, Vec<i16>)>,
        ranges: Option<&mut Vec<(f64, f64)>>,
    ) -> Result<()> {
        let forward = self.0.lock().forward.clone();
        if let Some(forward) = forward {
            // Buffered ranges are still computed here (MSE needs them).
            if let Some(ranges) = ranges {
                for (start, block) in &decoded {
                    let end = (start + (block.len() / channels.max(1)) as i64) as f64 / f64::from(rate.max(1));
                    add_range(ranges, (*start as f64 / f64::from(rate.max(1))).max(0.0), end, RANGE_GAP_TOLERANCE);
                }
            }
            forward(AudioEvent::Insert { rate, channels, blocks: decoded });
            return Ok(());
        }
        let added: usize = decoded.iter().map(|(_, block)| block.len()).sum();
        let mut state = self.0.lock();
        if state.sample_count + added > MAX_PCM_SAMPLES * 3 / 4 {
            // Make room: drop PCM that already played (30 s kept for rewinds).
            if let Some((anchor, position, speed)) = state.clock {
                let played = position + anchor.elapsed().as_secs_f64() * speed - 30.0;
                if played > 0.0 && state.rate != 0 && state.channels != 0 {
                    let limit = (played * f64::from(state.rate)) as i64;
                    let channels = state.channels;
                    let stale: Vec<i64> = state
                        .blocks
                        .iter()
                        .take_while(|(first, block)| **first + (block.len() / channels) as i64 <= limit)
                        .map(|(first, _)| *first)
                        .collect();
                    for first in stale {
                        if let Some(block) = state.blocks.remove(&first) {
                            state.sample_count -= block.len();
                        }
                    }
                }
            }
        }
        if (state.rate, state.channels) != (rate, channels) {
            // A new stream format (for example after a quality switch).
            // Old PCM cannot be mixed with the new one.
            state.blocks.clear();
            state.sample_count = 0;
            state.rate = rate;
            state.channels = channels;
        }
        ensure!(
            state.sample_count + added <= MAX_PCM_SAMPLES,
            "audio track buffer is full"
        );
        let mut ranges = ranges;
        for (start, block) in decoded {
            if let Some(ranges) = ranges.as_deref_mut() {
                let end = (start + (block.len() / channels) as i64) as f64 / f64::from(rate);
                add_range(
                    ranges,
                    (start as f64 / f64::from(rate)).max(0.0),
                    end,
                    RANGE_GAP_TOLERANCE,
                );
            }
            state.sample_count += block.len();
            if let Some(previous) = state.blocks.insert(start, block) {
                state.sample_count -= previous.len();
            }
        }
        Ok(())
    }
}

/// True for the audio codecs this build can decode.
pub(super) fn is_supported_audio(id: ffi::AVCodecID) -> bool {
    matches!(
        id,
        ffi::AV_CODEC_ID_AAC
            | ffi::AV_CODEC_ID_AAC_LATM
            | ffi::AV_CODEC_ID_MP3
            // Dolby Digital and Digital Plus decode with FFmpeg's own decoders
            // and are mixed down to stereo (surround output is not available).
            | ffi::AV_CODEC_ID_AC3
            | ffi::AV_CODEC_ID_EAC3
            | ffi::AV_CODEC_ID_OPUS
            | ffi::AV_CODEC_ID_VORBIS
            | ffi::AV_CODEC_ID_FLAC
            | ffi::AV_CODEC_ID_ALAC
            | ffi::AV_CODEC_ID_PCM_S16LE
            | ffi::AV_CODEC_ID_PCM_S24LE
            | ffi::AV_CODEC_ID_PCM_S32LE
            | ffi::AV_CODEC_ID_PCM_F32LE
            | ffi::AV_CODEC_ID_PCM_U8
            | ffi::AV_CODEC_ID_PCM_ALAW
            | ffi::AV_CODEC_ID_PCM_MULAW
    )
}

/// One decoded block: first sample index at the stream rate, interleaved PCM.
type PcmBlock = (i64, Vec<i16>);

pub(super) struct AudioDecoder {
    codec: AVCodecContext,
    resampler: Option<(SwrContext, (i32, i32, i32))>,
    next_timestamp: Option<f64>,
}

impl AudioDecoder {
    pub(super) fn new(parameters: &AVCodecParameters) -> Result<Self> {
        ensure!(
            is_supported_audio(parameters.codec_id),
            "unsupported audio codec"
        );
        let decoder = AVCodec::find_decoder(parameters.codec_id)
            .ok_or_else(|| anyhow!("FFmpeg audio decoder is unavailable"))?;
        let mut codec = AVCodecContext::new(&decoder);
        codec.apply_codecpar(parameters)?;
        codec.set_pkt_timebase(MICROSECONDS);
        codec.open(None)?;
        Ok(Self {
            codec,
            resampler: None,
            next_timestamp: None,
        })
    }

    pub(super) fn reset(&mut self) {
        self.codec.flush_buffers();
        self.next_timestamp = None;
    }

    /// Decodes one packet (or drains with `None`) and appends PCM blocks.
    /// Returns the PCM rate and channel count of what was produced.
    fn decode(
        &mut self,
        packet: Option<&AVPacket>,
        offset: f64,
        out: &mut Vec<PcmBlock>,
    ) -> Result<Option<(u32, usize)>> {
        if let Some(packet) = packet {
            if let Some(next) = self.next_timestamp {
                let time = as_seconds(packet.pts) + offset;
                if packet.pts != ffi::AV_NOPTS_VALUE && (next - time).abs() > 0.05 {
                    // A gap or overlap: start a fresh decode at the packet.
                    self.codec.flush_buffers();
                    self.next_timestamp = None;
                }
            }
        }
        match self.codec.send_packet(packet) {
            Ok(()) | Err(RsmpegError::DecoderFlushedError) => {}
            Err(error) => return Err(error.into()),
        }
        let mut format = None;
        loop {
            let frame = match self.codec.receive_frame() {
                Ok(frame) => frame,
                Err(RsmpegError::DecoderDrainError | RsmpegError::DecoderFlushedError) => break,
                Err(error) => return Err(error.into()),
            };
            let rate = u32::try_from(frame.sample_rate)?;
            ensure!(rate > 0, "audio frame has no sample rate");
            let samples = self.convert(&frame)?;
            let channels = output_channels(frame.ch_layout.nb_channels) as usize;
            let time = if frame.best_effort_timestamp == ffi::AV_NOPTS_VALUE {
                self.next_timestamp.unwrap_or(offset)
            } else {
                as_seconds(frame.best_effort_timestamp) + offset
            };
            let frames = samples.len() / channels;
            self.next_timestamp = Some(time + frames as f64 / f64::from(rate));
            if format.is_some_and(|format| format != (rate, channels)) {
                // Format change inside one call: keep the newest format only.
                out.clear();
            }
            format = Some((rate, channels));
            out.push(((time * f64::from(rate)).round() as i64, samples));
        }
        Ok(format)
    }

    fn convert(&mut self, frame: &AVFrame) -> Result<Vec<i16>> {
        let in_channels = frame.ch_layout.nb_channels;
        ensure!(in_channels > 0, "audio frame has no channels");
        // Surround (5.1, 7.1) stays surround; the speaker side downmixes
        // only when the device has fewer channels (`AudioState::mix_into`).
        let out_channels = output_channels(in_channels);
        let key = (frame.format, frame.sample_rate, in_channels);
        let out_layout = AVChannelLayout::from_nb_channels(out_channels);
        if self.resampler.as_ref().is_none_or(|(_, current)| *current != key) {
            let mut context = SwrContext::new(
                &out_layout,
                ffi::AV_SAMPLE_FMT_S16,
                frame.sample_rate,
                &frame.ch_layout,
                frame.format,
                frame.sample_rate,
            )?;
            context.init()?;
            self.resampler = Some((context, key));
        }
        let (resampler, _) = self.resampler.as_mut().expect("resampler");
        let in_count = frame.nb_samples;
        if in_count <= 0 || frame.extended_data.is_null() {
            return Ok(Vec::new());
        }
        let capacity = resampler.get_out_samples(in_count).max(in_count);
        let mut samples = vec![0_i16; capacity as usize * out_channels as usize];
        let mut out_plane = samples.as_mut_ptr().cast::<u8>();
        // The frame's planes hold `in_count` samples in its own format, and
        // `samples` has room for `capacity` interleaved S16 frames.
        let written = unsafe {
            resampler.convert(
                &mut out_plane,
                capacity,
                frame.extended_data as *const *const u8,
                in_count,
            )?
        };
        samples.truncate(written.max(0) as usize * out_channels as usize);
        Ok(samples)
    }
}

/// Channels kept after decoding: mono and stereo as they are, 3-4 channels
/// folded to stereo, 5-6 as 5.1 and 7 or more as 7.1, in FFmpeg's native
/// order (FL FR FC LFE [BL BR] SL SR).
pub(super) fn output_channels(input: i32) -> i32 {
    match input {
        ..=1 => 1,
        2..=4 => 2,
        5 | 6 => 6,
        _ => 8,
    }
}

/// Opens the speaker once audio is ready, and keeps it open.
#[derive(Default)]
pub(crate) struct AudioSink {
    #[cfg(target_os = "macos")]
    output: Option<coreaudio::audio_unit::AudioUnit>,
    #[cfg(all(target_os = "linux", feature = "linux-audio"))]
    output: Option<LinuxOutput>,
    #[allow(dead_code)]
    attempted: bool,
}

impl AudioSink {
    #[allow(unused_variables)]
    pub(crate) fn ensure_output(&mut self, playback: &AudioPlayback) {
        // The media helper never opens a speaker; the browser does.
        if playback.is_forwarding() {
            return;
        }
        #[cfg(target_os = "macos")]
        if !self.attempted {
            self.attempted = true;
            self.output = open_output(playback.clone()).ok();
        }
        #[cfg(all(target_os = "linux", feature = "linux-audio"))]
        if !self.attempted {
            self.attempted = true;
            self.output = open_linux_output(playback.clone())
                .map_err(|error| eprintln!("Aries: no audio output ({error:#})"))
                .ok();
        }
    }
}

/// Finds the first audio track this build can decode.
pub(super) fn audio_stream(format: &AVFormatContextInput) -> Result<(usize, ffi::AVRational)> {
    let (index, stream) = format
        .streams()
        .iter()
        .enumerate()
        .find(|(_, stream)| {
            let parameters = stream.codecpar();
            parameters.codec_type == ffi::AVMEDIA_TYPE_AUDIO
                && is_supported_audio(parameters.codec_id)
        })
        .ok_or_else(|| anyhow!("no supported audio track"))?;
    ensure!(
        stream.time_base.num > 0 && stream.time_base.den > 0,
        "invalid audio time base"
    );
    Ok((index, stream.time_base))
}

/// Audio for a Media Source buffer (MP4 or WebM fragments).
pub(super) struct FragmentedAudio {
    playback: AudioPlayback,
    segmenter: Segmenter,
    init: Option<Bytes>,
    decoder: Option<AudioDecoder>,
    ranges: Vec<(f64, f64)>,
    sink: AudioSink,
    /// `appendWindowStart` / `appendWindowEnd` in seconds.
    window: Option<(f64, f64)>,
}

impl FragmentedAudio {
    /// Sound outside `[start, end)` seconds is not buffered.
    pub(super) fn set_append_window(&mut self, start: f64, end: f64) {
        self.window = (start > 0.0 || end.is_finite()).then_some((start, end));
    }

    /// `SourceBuffer.abort()`: forgets a half-received segment.
    pub(super) fn reset_parser(&mut self) {
        self.segmenter.reset_parser();
    }

    pub(super) fn new(playback: AudioPlayback) -> Self {
        Self {
            playback,
            segmenter: Segmenter::default(),
            init: None,
            decoder: None,
            ranges: Vec::new(),
            sink: AudioSink::default(),
            window: None,
        }
    }

    pub(super) fn append(&mut self, bytes: Bytes, offset: f64) -> Result<Vec<(f64, f64)>> {
        ensure!(
            offset.is_finite() && offset.abs() <= 1e8,
            "invalid media timestamp offset"
        );
        ensure!(
            self.segmenter.buffered() + self.init.as_ref().map_or(0, Bytes::len) + bytes.len()
                <= MAX_TRACK_BYTES,
            "audio source buffer input is full"
        );
        self.segmenter.push(&bytes);
        while let Some(segment) = self.segmenter.next()? {
            match segment {
                Segment::Init(init) => self.set_init(init)?,
                Segment::Media(parts) => self.decode_segment(parts, offset)?,
            }
        }
        if !self.ranges.is_empty() {
            self.sink.ensure_output(&self.playback);
        }
        Ok(self.ranges.clone())
    }

    /// `SourceBuffer.remove(start, end)` for the sound track. Returns the
    /// remaining buffered ranges.
    pub(super) fn remove(&mut self, start: f64, end: f64) -> Vec<(f64, f64)> {
        self.playback.remove_range(start, end);
        subtract_range(
            &mut self.ranges,
            if start.is_finite() { start.max(0.0) } else { 0.0 },
            if end.is_finite() { end } else { f64::MAX },
        );
        self.ranges.clone()
    }

    fn set_init(&mut self, init: Bytes) -> Result<()> {
        if self.init.as_ref() == Some(&init) {
            return Ok(());
        }
        let format = open_input(
            self.segmenter.kind(),
            init_only(self.segmenter.kind(), init.clone()),
        )?;
        let (stream, _) = audio_stream(&format)?;
        self.decoder = Some(AudioDecoder::new(&format.streams()[stream].codecpar())?);
        self.init = Some(init);
        Ok(())
    }

    fn decode_segment(&mut self, parts: Vec<Bytes>, offset: f64) -> Result<()> {
        let init = self
            .init
            .clone()
            .ok_or_else(|| anyhow!("audio fragment has no initialization segment"))?;
        let mut all = vec![init];
        all.extend(parts);
        let format = open_input(self.segmenter.kind(), all)?;
        let (stream, time_base) = audio_stream(&format)?;
        let mut input = TrackInput::new(format, stream, time_base);
        let decoder = self
            .decoder
            .as_mut()
            .ok_or_else(|| anyhow!("missing audio decoder"))?;
        let mut decoded = Vec::new();
        let mut spec = None;
        while let Some(packet) = input.read_packet()? {
            if packet.size <= 0 || packet.data.is_null() {
                continue;
            }
            if let Some(format) = decoder.decode(Some(&packet), offset, &mut decoded)? {
                if spec.is_some_and(|spec| spec != format) {
                    decoded.retain(|_| false);
                }
                spec = Some(format);
            }
        }
        let Some((rate, channels)) = spec else {
            return Ok(());
        };
        if let Some((window_start, window_end)) = self.window {
            // Whole decoded blocks outside the append window are dropped.
            let rate_f = f64::from(rate);
            decoded.retain(|(first, block)| {
                let begin = *first as f64 / rate_f;
                let finish = begin + (block.len() / channels.max(1)) as f64 / rate_f;
                begin >= window_start && finish <= window_end
            });
        }
        let samples: usize = decoded.iter().map(|(_, block)| block.len()).sum();
        ensure!(
            samples <= MAX_PCM_SAMPLES,
            "audio fragment exceeds the decoded audio limit"
        );
        self.playback
            .insert(rate, channels, decoded, Some(&mut self.ranges))
    }
}

/// Audio for a whole file (`<audio src>` or `<video src>`), decoded a few
/// seconds ahead of the playhead.
pub(super) struct FileAudio {
    playback: AudioPlayback,
    input: TrackInput,
    decoder: AudioDecoder,
    start: f64,
    decoded_until: f64,
    ended: bool,
    sink: AudioSink,
}

impl FileAudio {
    pub(super) fn open_source(source: crate::demux::InputSource, playback: AudioPlayback) -> Result<Self> {
        let format = crate::demux::open_input_source(None, source)?;
        let (stream, time_base) = audio_stream(&format)?;
        let start = {
            let stream = &format.streams()[stream];
            if stream.start_time == ffi::AV_NOPTS_VALUE {
                0.0
            } else {
                as_seconds(crate::demux::rescale(
                    stream.start_time,
                    time_base,
                    MICROSECONDS,
                ))
            }
        };
        let decoder = AudioDecoder::new(&format.streams()[stream].codecpar())?;
        Ok(Self {
            playback,
            input: TrackInput::new(format, stream, time_base),
            decoder,
            start,
            decoded_until: 0.0,
            ended: false,
            sink: AudioSink::default(),
        })
    }

    pub(super) fn ended(&self) -> bool {
        self.ended
    }

    /// Decodes until audio reaches `playhead` plus the read-ahead window.
    pub(super) fn fill(&mut self, playhead: f64) -> Result<()> {
        let target = playhead + FILE_AUDIO_AHEAD;
        let mut decoded = Vec::new();
        let mut spec = None;
        while !self.ended && self.decoded_until < target {
            let packet = self.input.read_packet()?;
            self.ended = packet.is_none();
            if let Some(format) = self.decoder.decode(packet.as_ref(), -self.start, &mut decoded)? {
                spec = Some(format);
            }
            if let (Some((rate, channels)), Some((start, block))) = (spec, decoded.last()) {
                self.decoded_until =
                    (*start + (block.len() / channels) as i64) as f64 / f64::from(rate);
            }
        }
        if let Some((rate, channels)) = spec {
            self.playback.insert(rate, channels, decoded, None)?;
            self.sink.ensure_output(&self.playback);
        }
        self.playback.prune_before(playhead - FILE_AUDIO_BEHIND);
        Ok(())
    }

    pub(super) fn seek(&mut self, seconds: f64) -> Result<()> {
        self.input.seek(seconds + self.start)?;
        self.decoder.reset();
        self.playback.clear();
        self.decoded_until = seconds;
        self.ended = false;
        Ok(())
    }
}

/// Feeds a captured element's sound in 10 ms pieces until the capture ends
/// or the element's playback state is dropped.
fn capture_loop(state: std::sync::Weak<Mutex<AudioState>>) {
    let mut next: Option<f64> = None;
    let mut buffer = Vec::new();
    loop {
        std::thread::sleep(CAPTURE_PIECE);
        let Some(state) = state.upgrade() else { return };
        let sink = {
            let guard = state.lock();
            let Some(sink) = guard.capture.clone() else { return };
            buffer.clear();
            match guard.clock.filter(|_| guard.gain != 0.0 && guard.rate != 0) {
                Some((anchor, position, speed)) => {
                    let now = position + anchor.elapsed().as_secs_f64() * speed;
                    // Start where the last piece ended; resync after a seek or a long stall.
                    let start = next.filter(|start| (now - start).abs() < 0.25).unwrap_or(now - CAPTURE_PIECE.as_secs_f64() * speed);
                    let step = speed / f64::from(CAPTURE_RATE);
                    let frames = (((now - start) / step).max(0.0) as usize).min(CAPTURE_RATE as usize / 10);
                    for index in 0..frames {
                        buffer.extend_from_slice(&guard.frame(start + index as f64 * step));
                    }
                    next = Some(start + frames as f64 * step);
                }
                None => next = None,
            }
            sink
        };
        if !buffer.is_empty() {
            sink(CAPTURE_RATE as f32, 2, &buffer);
        }
    }
}

/// ITU-R BS.775 downmix weight of the centre and surround channels.
const DOWNMIX: f32 = std::f32::consts::FRAC_1_SQRT_2;

impl AudioState {
    /// One output frame at media time `time` for a device with `out.len()`
    /// channels. A stream with the device's channel count maps one to one; a
    /// mono or stereo stream on a surround device fills front left/right; a
    /// 7.1 stream on a 5.1 device folds its back pair into the sides; any
    /// other surround stream on a stereo or mono device is downmixed (LFE
    /// dropped, centre and surrounds at -3 dB, normalised so it cannot clip).
    fn mix_into(&self, time: f64, out: &mut [f32]) {
        out.fill(0.0);
        if self.rate == 0 || self.channels == 0 || out.is_empty() {
            return;
        }
        let position = time * f64::from(self.rate);
        let index = position.floor() as i64;
        let Some((&start, block)) = self.blocks.range(..=index).next_back() else {
            return;
        };
        let frames = block.len() / self.channels;
        let offset = index.saturating_sub(start) as usize;
        if offset >= frames {
            return;
        }
        let next = (offset + 1).min(frames - 1);
        let fraction = (position - position.floor()) as f32;
        let scale = self.gain / 32768.0;
        let sample = |channel: usize| {
            let a = f32::from(block[offset * self.channels + channel]);
            let b = f32::from(block[next * self.channels + channel]);
            (a + (b - a) * fraction) * scale
        };
        let source = self.channels;
        let device = out.len();
        if source == device || (source <= 2 && device > 2) {
            if source == 1 && device >= 2 {
                let mono = sample(0);
                out[0] = mono;
                out[1] = mono;
            } else {
                for (channel, slot) in out.iter_mut().enumerate().take(source) {
                    *slot = sample(channel);
                }
            }
            return;
        }
        if source == 8 && device == 6 {
            // 7.1 (FL FR FC LFE BL BR SL SR) on 5.1 (FL FR FC LFE SL SR).
            for (channel, slot) in out.iter_mut().enumerate().take(4) {
                *slot = sample(channel);
            }
            out[4] = (sample(4) + sample(6)) * DOWNMIX;
            out[5] = (sample(5) + sample(7)) * DOWNMIX;
            return;
        }
        let (left, right) = self.stereo_of(&sample);
        if device == 1 {
            out[0] = (left + right) * 0.5;
        } else {
            out[0] = left;
            out[1] = right;
        }
    }

    /// Stereo downmix of one stream frame.
    fn stereo_of(&self, sample: &impl Fn(usize) -> f32) -> (f32, f32) {
        match self.channels {
            1 => (sample(0), sample(0)),
            2 => (sample(0), sample(1)),
            6 | 8 => {
                // FL FR FC LFE, then surround pairs.
                let centre = sample(2) * DOWNMIX;
                let mut left = sample(0) + centre;
                let mut right = sample(1) + centre;
                let mut pairs = 0.0;
                let mut channel = 4;
                while channel + 1 < self.channels {
                    left += sample(channel) * DOWNMIX;
                    right += sample(channel + 1) * DOWNMIX;
                    pairs += 1.0;
                    channel += 2;
                }
                let norm = 1.0 / (1.0 + DOWNMIX + DOWNMIX * pairs);
                (left * norm, right * norm)
            }
            _ => (sample(0), sample(self.channels - 1)),
        }
    }

    /// The stereo frame at `time` (Web Audio capture and stereo outputs).
    fn frame(&self, time: f64) -> [f32; 2] {
        let mut out = [0.0; 2];
        self.mix_into(time, &mut out);
        out
    }
}

#[cfg(target_os = "macos")]
fn open_output(playback: AudioPlayback) -> Result<coreaudio::audio_unit::AudioUnit> {
    use coreaudio::audio_unit::{
        AudioUnit, Element, IOType, SampleFormat, Scope,
        audio_format::LinearPcmFlags,
        render_callback::{Args, data::NonInterleaved},
    };
    use objc2_core_audio::{AudioConvertHostTimeToNanos, AudioGetCurrentHostTime};

    let mut unit = AudioUnit::new(IOType::DefaultOutput)?;
    let mut format = unit.output_stream_format()?;
    format.sample_format = SampleFormat::F32;
    format.flags =
        LinearPcmFlags::IS_FLOAT | LinearPcmFlags::IS_PACKED | LinearPcmFlags::IS_NON_INTERLEAVED;
    unit.set_stream_format(format, Scope::Input, Element::Output)?;
    unit.set_render_callback(move |mut args: Args<NonInterleaved<f32>>| {
        let Some(state) = playback.0.try_lock() else {
            for plane in args.data.channels_mut() {
                plane.fill(0.0);
            }
            return Ok(());
        };
        let Some((anchor, position, speed)) = state.clock.filter(|_| state.gain != 0.0 && state.capture.is_none()) else {
            for plane in args.data.channels_mut() {
                plane.fill(0.0);
            }
            return Ok(());
        };
        // Convert the device's requested presentation time to the media clock's time base.
        let delay = unsafe {
            AudioConvertHostTimeToNanos(
                args.time_stamp
                    .mHostTime
                    .saturating_sub(AudioGetCurrentHostTime()),
            )
        } as f64
            / 1_000_000_000.0;
        let time = position + (anchor.elapsed().as_secs_f64() + delay) * speed;
        let step = speed / format.sample_rate;
        // The device's own channel layout: a 5.1 or 7.1 device gets the
        // stream's surround channels, a stereo device a downmix.
        let mut planes: Vec<&mut [f32]> = args.data.channels_mut().collect();
        let mut frame = vec![0.0_f32; planes.len()];
        let frames = planes.first().map_or(0, |plane| plane.len());
        for index in 0..frames {
            state.mix_into(time + index as f64 * step, &mut frame);
            for (plane, value) in planes.iter_mut().zip(&frame) {
                plane[index] = *value;
            }
        }
        Ok(())
    })?;
    unit.start()?;
    Ok(unit)
}

/// Keeps the Linux sound stream alive: PulseAudio (also served by
/// PipeWire) when available, otherwise ALSA.
#[cfg(all(target_os = "linux", feature = "linux-audio"))]
pub(super) enum LinuxOutput {
    Pulse(#[allow(dead_code)] pulse::PulseOutput),
    Alsa(#[allow(dead_code)] cpal::Stream),
}

// The stream is only created, kept and dropped by its owner; the audio
// thread shares nothing with it beyond `AudioPlayback`, which is `Sync`.
#[cfg(all(target_os = "linux", feature = "linux-audio"))]
unsafe impl Send for LinuxOutput {}

#[cfg(all(target_os = "linux", feature = "linux-audio"))]
fn open_linux_output(playback: AudioPlayback) -> Result<LinuxOutput> {
    match pulse::PulseOutput::open(playback.clone()) {
        Ok(output) => Ok(LinuxOutput::Pulse(output)),
        Err(pulse_error) => open_alsa_output(playback)
            .map(LinuxOutput::Alsa)
            .map_err(|alsa_error| anyhow!("PulseAudio: {pulse_error:#}; ALSA: {alsa_error:#}")),
    }
}

#[cfg(all(target_os = "linux", feature = "linux-audio"))]
fn open_alsa_output(playback: AudioPlayback) -> Result<cpal::Stream> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no default audio output device"))?;
    let default = device.default_output_config()?;
    // A surround stream opens the device with its own channel count when the
    // device offers it (f32 at the default rate); otherwise the default
    // (usually stereo) config is used and the stream is downmixed.
    let wanted = playback.channels().max(1) as u16;
    let rate_wanted = default.sample_rate();
    let surround = (wanted > 2)
        .then(|| device.supported_output_configs().ok())
        .flatten()
        .and_then(|mut configs| {
            configs.find(|range| {
                range.channels() == wanted
                    && range.sample_format() == cpal::SampleFormat::F32
                    && range.min_sample_rate() <= rate_wanted
                    && rate_wanted <= range.max_sample_rate()
            })
        })
        .map(|range| range.with_sample_rate(rate_wanted));
    let supported = surround.unwrap_or(default);
    let channels = usize::from(supported.channels());
    let rate = f64::from(supported.sample_rate().0);
    let config: cpal::StreamConfig = supported.into();
    let stream = device.build_output_stream(
        &config,
        move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
            let silent = |data: &mut [f32]| data.fill(0.0);
            let Some(state) = playback.0.try_lock() else {
                return silent(data);
            };
            let Some((anchor, position, speed)) = state.clock.filter(|_| state.gain != 0.0 && state.capture.is_none()) else {
                return silent(data);
            };
            if state.rate == 0 || state.channels == 0 {
                return silent(data);
            }
            // Time until these samples reach the speaker.
            let stamp = info.timestamp();
            let delay = stamp
                .playback
                .duration_since(&stamp.callback)
                .map_or(0.0, |d| d.as_secs_f64());
            let time = position + (anchor.elapsed().as_secs_f64() + delay) * speed;
            let step = speed / rate;
            for (index, frame) in data.chunks_mut(channels).enumerate() {
                state.mix_into(time + index as f64 * step, frame);
            }
        },
        |error| eprintln!("Aries: audio output error: {error}"),
        None,
    )?;
    stream.play()?;
    Ok(stream)
}

/// PulseAudio "simple" playback, loaded with dlopen. PipeWire desktops
/// serve the same API through pipewire-pulse.
#[cfg(all(target_os = "linux", feature = "linux-audio"))]
mod pulse {
    use super::AudioPlayback;
    use anyhow::{Result, anyhow};
    use std::ffi::{c_char, c_int, c_void};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    const RATE: u32 = 48_000;
    /// Stereo: the fallback when a surround stream cannot be opened.
    const CHANNELS: usize = 2;
    // `pa_channel_position_t` values.
    const FRONT_LEFT: c_int = 1;
    const FRONT_RIGHT: c_int = 2;
    const FRONT_CENTER: c_int = 3;
    const REAR_LEFT: c_int = 5;
    const REAR_RIGHT: c_int = 6;
    const LFE: c_int = 7;
    const SIDE_LEFT: c_int = 10;
    const SIDE_RIGHT: c_int = 11;

    #[repr(C)]
    struct ChannelMap {
        channels: u8,
        map: [c_int; 32],
    }

    /// FFmpeg's native order of the decoded PCM as a PulseAudio map.
    fn channel_map(channels: usize) -> Option<ChannelMap> {
        let positions: &[c_int] = match channels {
            6 => &[FRONT_LEFT, FRONT_RIGHT, FRONT_CENTER, LFE, SIDE_LEFT, SIDE_RIGHT],
            8 => &[FRONT_LEFT, FRONT_RIGHT, FRONT_CENTER, LFE, REAR_LEFT, REAR_RIGHT, SIDE_LEFT, SIDE_RIGHT],
            _ => return None,
        };
        let mut map = [0; 32];
        map[..positions.len()].copy_from_slice(positions);
        Some(ChannelMap { channels: channels as u8, map })
    }
    /// Samples written per call: 10 ms.
    const CHUNK_FRAMES: usize = 480;
    const PA_SAMPLE_FLOAT32LE: c_int = 5;
    const PA_STREAM_PLAYBACK: c_int = 1;

    #[repr(C)]
    struct SampleSpec {
        format: c_int,
        rate: u32,
        channels: u8,
    }

    #[repr(C)]
    struct BufferAttr {
        maxlength: u32,
        tlength: u32,
        prebuf: u32,
        minreq: u32,
        fragsize: u32,
    }

    type New = unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const SampleSpec,
        *const c_void,
        *const BufferAttr,
        *mut c_int,
    ) -> *mut c_void;
    type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
    type Latency = unsafe extern "C" fn(*mut c_void, *mut c_int) -> u64;
    type Free = unsafe extern "C" fn(*mut c_void);

    pub(crate) struct PulseOutput {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    struct Stream {
        _library: libloading::Library,
        handle: *mut c_void,
        channels: usize,
        write: Write,
        latency: Latency,
        free: Free,
    }

    // The stream is used only by the audio thread that owns it.
    unsafe impl Send for Stream {}

    impl Drop for Stream {
        fn drop(&mut self) {
            // The handle came from pa_simple_new and is freed once.
            unsafe { (self.free)(self.handle) };
        }
    }

    impl Stream {
        /// Opens a stream with `channels` (2, or 6/8 with their channel map).
        /// PulseAudio and PipeWire route a surround stream to a surround sink
        /// as it is and remix it themselves for a stereo sink.
        fn open(channels: usize) -> Result<Self> {
            let map = channel_map(channels);
            let channels = if map.is_some() { channels } else { CHANNELS };
            // Loading the system PulseAudio client library runs its
            // initializers only; the symbols below match its C API.
            unsafe {
                let library = libloading::Library::new("libpulse-simple.so.0")?;
                let new: New = *library.get::<New>(b"pa_simple_new\0")?;
                let write: Write = *library.get::<Write>(b"pa_simple_write\0")?;
                let latency: Latency = *library.get::<Latency>(b"pa_simple_get_latency\0")?;
                let free: Free = *library.get::<Free>(b"pa_simple_free\0")?;
                let spec = SampleSpec {
                    format: PA_SAMPLE_FLOAT32LE,
                    rate: RATE,
                    channels: channels as u8,
                };
                // Ask for about 40 ms of buffering so the clock stays tight.
                let bytes_per_ms = RATE / 1000 * (channels as u32) * 4;
                let attr = BufferAttr {
                    maxlength: u32::MAX,
                    tlength: bytes_per_ms * 40,
                    prebuf: u32::MAX,
                    minreq: u32::MAX,
                    fragsize: u32::MAX,
                };
                let mut error = 0;
                let handle = new(
                    std::ptr::null(),
                    c"Aries".as_ptr(),
                    PA_STREAM_PLAYBACK,
                    std::ptr::null(),
                    c"Media".as_ptr(),
                    &spec,
                    map.as_ref()
                        .map_or(std::ptr::null(), |map| (map as *const ChannelMap).cast::<c_void>()),
                    &attr,
                    &mut error,
                );
                if handle.is_null() {
                    return Err(anyhow!("pa_simple_new failed ({error})"));
                }
                Ok(Self {
                    _library: library,
                    handle,
                    channels,
                    write,
                    latency,
                    free,
                })
            }
        }
    }

    impl PulseOutput {
        pub(crate) fn open(playback: AudioPlayback) -> Result<Self> {
            // Surround first; stereo (our own downmix) when the server refuses.
            let wanted = playback.channels();
            let stream = match Stream::open(wanted) {
                Ok(stream) => stream,
                Err(_) if wanted > CHANNELS => Stream::open(CHANNELS)?,
                Err(error) => return Err(error),
            };
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let thread = std::thread::Builder::new()
                .name("aries-audio".into())
                .spawn(move || run(stream, playback, stopped))?;
            Ok(Self {
                stop,
                thread: Some(thread),
            })
        }
    }

    impl Drop for PulseOutput {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn run(stream: Stream, playback: AudioPlayback, stop: Arc<AtomicBool>) {
        let channels = stream.channels;
        let mut buffer = vec![0.0_f32; CHUNK_FRAMES * channels];
        let step_seconds = 1.0 / f64::from(RATE);
        while !stop.load(Ordering::Relaxed) {
            let mut error = 0;
            // Microseconds until a newly written sample is heard.
            let latency = unsafe { (stream.latency)(stream.handle, &mut error) } as f64 / 1e6;
            let playing = {
                let state = playback.0.lock();
                match state.clock.filter(|_| state.gain != 0.0 && state.capture.is_none() && state.rate != 0) {
                    Some((anchor, position, speed)) => {
                        let start = position + (anchor.elapsed().as_secs_f64() + latency) * speed;
                        let step = step_seconds * speed;
                        for (index, frame) in buffer.chunks_mut(channels).enumerate() {
                            state.mix_into(start + index as f64 * step, frame);
                        }
                        true
                    }
                    None => false,
                }
            };
            if !playing {
                // Paused or muted: let the stream run dry instead of
                // waking 100 times a second.
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let written = unsafe {
                (stream.write)(
                    stream.handle,
                    buffer.as_ptr().cast(),
                    buffer.len() * std::mem::size_of::<f32>(),
                    &mut error,
                )
            };
            if written < 0 {
                eprintln!("Aries: PulseAudio write failed ({error})");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_aac_decodes_stereo_at_the_media_timestamp() {
        let fixture = include_bytes!("../tests/fixtures/aac-fragmented.mp4");
        let playback = AudioPlayback::default();
        playback.set_gain(1.0);
        let mut track = FragmentedAudio::new(playback.clone());
        let mut ranges = Vec::new();
        for bytes in fixture.chunks(97) {
            ranges = track.append(Bytes::copy_from_slice(bytes), 0.5).unwrap();
        }
        assert_eq!(ranges.len(), 1);
        assert!((ranges[0].0 - 0.5).abs() < 0.03, "{ranges:?}");
        assert!(ranges[0].1 > 2.5);
        let state = playback.0.lock();
        assert_eq!((state.rate, state.channels), (44100, 2));
        assert_eq!(state.frame(0.25), [0.0, 0.0]);
        let values: Vec<_> = (0..40)
            .map(|i| state.frame(1.0 + f64::from(i) / 44100.0))
            .collect();
        assert!(
            values
                .iter()
                .any(|[left, right]| left.abs() > 0.03 && right.abs() > 0.03)
        );
        assert!(
            values
                .iter()
                .any(|[left, right]| (left - right).abs() > 0.03)
        );
        drop(state);
        playback.set_gain(0.0);
        assert_eq!(playback.0.lock().frame(1.0), [0.0, 0.0]);
    }
}

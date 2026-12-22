//! Out-of-process media decoding (on by default; `ARIES_MEDIA_PROCESS=0` turns it off).
//!
//! FFmpeg demuxing and decoding of `<video>`/`<audio>` files and Media Source
//! segments runs in `aries --aries-helper=media`, a process under the strictest
//! sandbox (no files, no sockets, no exec). `VideoWorker` keeps its API: its
//! commands go to one dispatcher thread here, which forwards them to the
//! helper. Decoded pictures come back as RGBA; decoded sound comes back as PCM
//! blocks that are stored in the element's `AudioPlayback`, and the speaker is
//! opened in this process (the helper has no audio device).
//!
//! When the helper cannot start or dies, decoders opened afterwards decode in
//! this process; decoders that lived in the dead helper report an error, and
//! the media element shows its usual decode error.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::Duration,
};

use anyhow::{Result, anyhow};
use aries_ipc::{Bytes as IpcBytes, Channel, DecodeError, Decoder, Encoder, IpcError, Wire};
use aries_web_mime::MediaSourceTracks;
use bytes::Bytes;

use crate::audio::{AudioEvent, AudioSink};
use crate::video_decoder::OutputLimit;
use crate::worker::{Command, WorkerDecoder};
use crate::{AudioPlayback, DecodeRequest, DecodeResult, FragmentAppend, VideoFrame, VideoMetadata};

/// Largest media file sent to the helper in one piece; bigger files decode here.
const MAX_REMOTE_FILE: usize = 512 * 1024 * 1024;
/// Largest message accepted from the helper (one 4096 x 2304 RGBA picture plus room).
const MAX_REPLY: usize = 64 * 1024 * 1024;
/// Failures in a row before the dispatcher stops starting helpers.
const MAX_FAILURES: u32 = 3;
const MAX_PICTURE_SIDE: u32 = 8192;
/// Largest byte range the helper may ask for at once.
const MAX_RANGE_READ: u64 = 4 * 1024 * 1024;

static REMOTE: OnceLock<mpsc::Sender<Command>> = OnceLock::new();

/// Turns on out-of-process media decoding. It is on by default; the kill
/// switch `ARIES_NO_PROCESSES=1`, `ARIES_DECODE_PROCESS=0` and
/// `ARIES_MEDIA_PROCESS=0` turn it off (`flags::media_process`). Call once at
/// startup, in the browser and in renderer processes; never in the media helper.
pub fn install_remote_media_if_enabled() {
    if !aries_process::flags::media_process() {
        return;
    }
    REMOTE.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("aries-media-remote".into())
            .spawn(move || run_dispatcher(receiver));
        if spawned.is_err() {
            eprintln!("aries: could not start the media dispatcher thread");
        }
        sender
    });
}

pub(crate) fn remote_sender() -> Option<mpsc::Sender<Command>> {
    REMOTE.get().cloned()
}

// ---- Protocol ---------------------------------------------------------------------

enum MediaRequest {
    Open { id: u64, bytes: IpcBytes, audio: bool, limit: (u32, u32) },
    OpenFragmented { id: u64, limit: (u32, u32) },
    EnableAudio { id: u64 },
    /// `tracks`: 1 video, 2 audio, 3 both.
    Append { id: u64, tracks: u8, bytes: IpcBytes, offset: f64 },
    End { id: u64 },
    Remove { id: u64, tracks: u8, start: f64, end: f64 },
    /// `kind`: 0 append window, 1 reset parser (`SourceBuffer.abort()`).
    Control { id: u64, kind: u8, tracks: u8, start: f64, end: f64 },
    /// `seek`: `None` for the next frame.
    /// `range`: the element's `dynamic-range-limit` (0 standard, 1 constrained, 2 no-limit).
    Decode { id: u64, seek: Option<f64>, limit: (u32, u32), range: u8 },
    Close { id: u64 },
    /// A file read over HTTP byte ranges, `len` bytes long. The helper asks
    /// for the bytes it needs with `MediaReply::ReadRange`; the renderer
    /// fetches them (its cookies, CORS mode and partition) and answers with
    /// `RangeData` or `RangeFailed`.
    OpenRanged { id: u64, len: u64, audio: bool, limit: (u32, u32) },
    RangeData { id: u64, start: u64, bytes: IpcBytes },
    RangeFailed { id: u64, start: u64, message: String },
}

impl Wire for MediaRequest {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Open { id, bytes, audio, limit } => {
                out.u8(0).u64(*id);
                bytes.encode(out);
                out.bool(*audio);
                limit.encode(out);
            }
            Self::OpenFragmented { id, limit } => {
                out.u8(1).u64(*id);
                limit.encode(out);
            }
            Self::EnableAudio { id } => {
                out.u8(2).u64(*id);
            }
            Self::Append { id, tracks, bytes, offset } => {
                out.u8(3).u64(*id).u8(*tracks);
                bytes.encode(out);
                out.f64(*offset);
            }
            Self::End { id } => {
                out.u8(4).u64(*id);
            }
            Self::Decode { id, seek, limit, range } => {
                out.u8(5).u64(*id);
                seek.encode(out);
                limit.encode(out);
                out.u8(*range);
            }
            Self::Close { id } => {
                out.u8(6).u64(*id);
            }
            Self::Remove { id, tracks, start, end } => {
                out.u8(7).u64(*id).u8(*tracks).f64(*start).f64(*end);
            }
            Self::Control { id, kind, tracks, start, end } => {
                out.u8(8).u64(*id).u8(*kind).u8(*tracks).f64(*start).f64(*end);
            }
            Self::OpenRanged { id, len, audio, limit } => {
                out.u8(9).u64(*id).u64(*len).bool(*audio);
                limit.encode(out);
            }
            Self::RangeData { id, start, bytes } => {
                out.u8(10).u64(*id).u64(*start);
                bytes.encode(out);
            }
            Self::RangeFailed { id, start, message } => {
                out.u8(11).u64(*id).u64(*start).str(message);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Open { id: input.u64()?, bytes: input.get()?, audio: input.bool()?, limit: input.get()? },
            1 => Self::OpenFragmented { id: input.u64()?, limit: input.get()? },
            2 => Self::EnableAudio { id: input.u64()? },
            3 => Self::Append { id: input.u64()?, tracks: input.u8()?, bytes: input.get()?, offset: input.f64()? },
            4 => Self::End { id: input.u64()? },
            5 => Self::Decode { id: input.u64()?, seek: input.get()?, limit: input.get()?, range: input.u8()? },
            6 => Self::Close { id: input.u64()? },
            7 => Self::Remove { id: input.u64()?, tracks: input.u8()?, start: input.f64()?, end: input.f64()? },
            8 => Self::Control {
                id: input.u64()?,
                kind: input.u8()?,
                tracks: input.u8()?,
                start: input.f64()?,
                end: input.f64()?,
            },
            9 => Self::OpenRanged { id: input.u64()?, len: input.u64()?, audio: input.bool()?, limit: input.get()? },
            10 => Self::RangeData { id: input.u64()?, start: input.u64()?, bytes: input.get()? },
            11 => Self::RangeFailed { id: input.u64()?, start: input.u64()?, message: input.string()? },
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

struct FrameWire {
    timestamp: f64,
    duration: f64,
    width: u32,
    height: u32,
    image_width: u32,
    image_height: u32,
    rgba: IpcBytes,
}

impl Wire for FrameWire {
    fn encode(&self, out: &mut Encoder) {
        out.f64(self.timestamp)
            .f64(self.duration)
            .u32(self.width)
            .u32(self.height)
            .u32(self.image_width)
            .u32(self.image_height);
        self.rgba.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            timestamp: input.f64()?,
            duration: input.f64()?,
            width: input.u32()?,
            height: input.u32()?,
            image_width: input.u32()?,
            image_height: input.u32()?,
            rgba: input.get()?,
        })
    }
}

impl FrameWire {
    fn from_frame(frame: &VideoFrame) -> Self {
        // A picture left on the GPU is read back; the helper normally has no GPU.
        let image = if frame.surface.is_some() { frame.cpu_image() } else { frame.image.clone() };
        Self {
            timestamp: frame.timestamp,
            duration: frame.duration,
            width: frame.width,
            height: frame.height,
            image_width: image.width,
            image_height: image.height,
            rgba: IpcBytes(image.rgba.clone()),
        }
    }

    /// Checked conversion: the helper is untrusted.
    fn into_frame(self) -> Result<VideoFrame> {
        let ok = |value: f64| value.is_finite() && value >= -1.0e9 && value <= 1.0e9;
        anyhow::ensure!(ok(self.timestamp) && ok(self.duration), "bad frame time");
        anyhow::ensure!(
            self.width <= MAX_PICTURE_SIDE
                && self.height <= MAX_PICTURE_SIDE
                && self.image_width <= MAX_PICTURE_SIDE
                && self.image_height <= MAX_PICTURE_SIDE,
            "bad frame size"
        );
        let image = aries_image::RgbaImage::try_new(self.image_width, self.image_height, self.rgba.0)?;
        Ok(VideoFrame::software_scaled(self.timestamp, self.duration, Arc::new(image), self.width, self.height))
    }
}

struct MetadataWire(VideoMetadata);

impl Wire for MetadataWire {
    fn encode(&self, out: &mut Encoder) {
        out.u32(self.0.width).u32(self.0.height);
        self.0.duration.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self(VideoMetadata { width: input.u32()?, height: input.u32()?, duration: input.get()? }))
    }
}

enum MediaReply {
    Opened { metadata: MetadataWire, first: FrameWire },
    Frame(Option<FrameWire>),
    Waiting,
    Appended { metadata: Option<MetadataWire>, ranges: Vec<(f64, f64)>, audio_ranges: Option<Vec<(f64, f64)>> },
    Done,
    Failed(String),
    AudioClear { id: u64 },
    AudioPrune { id: u64, seconds: f64 },
    AudioRemove { id: u64, start: f64, end: f64 },
    /// The helper needs `[start, start + len)` of ranged file `id`.
    ReadRange { id: u64, start: u64, len: u64 },
}

impl Wire for MediaReply {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Opened { metadata, first } => {
                out.u8(0);
                metadata.encode(out);
                first.encode(out);
            }
            Self::Frame(frame) => {
                out.u8(1);
                frame.encode(out);
            }
            Self::Waiting => {
                out.u8(2);
            }
            Self::Appended { metadata, ranges, audio_ranges } => {
                out.u8(3);
                metadata.encode(out);
                ranges.encode(out);
                audio_ranges.encode(out);
            }
            Self::Done => {
                out.u8(4);
            }
            Self::Failed(message) => {
                out.u8(5).str(message);
            }
            Self::AudioClear { id } => {
                out.u8(7).u64(*id);
            }
            Self::AudioPrune { id, seconds } => {
                out.u8(8).u64(*id).f64(*seconds);
            }
            Self::AudioRemove { id, start, end } => {
                out.u8(9).u64(*id).f64(*start).f64(*end);
            }
            Self::ReadRange { id, start, len } => {
                out.u8(10).u64(*id).u64(*start).u64(*len);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Opened { metadata: input.get()?, first: input.get()? },
            1 => Self::Frame(input.get()?),
            2 => Self::Waiting,
            3 => Self::Appended { metadata: input.get()?, ranges: input.get()?, audio_ranges: input.get()? },
            4 => Self::Done,
            5 => Self::Failed(input.string()?),
            // 6 (decoded sound) is handled by `FromHelper`.
            7 => Self::AudioClear { id: input.u64()? },
            8 => Self::AudioPrune { id: input.u64()?, seconds: input.f64()? },
            9 => Self::AudioRemove { id: input.u64()?, start: input.f64()?, end: input.f64()? },
            10 => Self::ReadRange { id: input.u64()?, start: input.u64()?, len: input.u64()? },
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

/// Everything the helper sends: a reply, or an audio insert with packed PCM.
enum FromHelper {
    Reply(MediaReply),
    Insert { id: u64, rate: u32, channels: u32, blocks: Vec<(i64, Vec<i16>)> },
}

impl Wire for FromHelper {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Reply(reply) => reply.encode(out),
            Self::Insert { id, rate, channels, blocks } => {
                out.u8(6).u64(*id).u32(*rate).u32(*channels).u32(blocks.len() as u32);
                for (start, samples) in blocks {
                    out.i64(*start);
                    let mut bytes = Vec::with_capacity(samples.len() * 2);
                    for sample in samples {
                        bytes.extend_from_slice(&sample.to_le_bytes());
                    }
                    out.bytes(&bytes);
                }
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        // Tag 6 is decoded sound (PCM as little-endian i16 bytes); every other
        // tag is a reply.
        if input.peek_u8() != Some(6) {
            return Ok(Self::Reply(MediaReply::decode(input)?));
        }
        input.u8()?;
        let id = input.u64()?;
        let rate = input.u32()?;
        let channels = input.u32()?;
        let count = input.u32()? as usize;
        if count > input.remaining() {
            return Err(DecodeError::TooLong);
        }
        let mut blocks = Vec::with_capacity(count);
        for _ in 0..count {
            let start = input.i64()?;
            let bytes = input.bytes()?;
            if bytes.len() % 2 != 0 {
                return Err(DecodeError::TooLong);
            }
            let samples = bytes
                .chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            blocks.push((start, samples));
        }
        Ok(Self::Insert { id, rate, channels, blocks })
    }
}

fn tracks_code(tracks: MediaSourceTracks) -> u8 {
    u8::from(tracks.has_video()) | u8::from(tracks.has_audio()) << 1
}

fn tracks_from_code(code: u8) -> Option<MediaSourceTracks> {
    match code {
        1 => Some(MediaSourceTracks::Video),
        2 => Some(MediaSourceTracks::Audio),
        3 => Some(MediaSourceTracks::VideoAndAudio),
        _ => None,
    }
}

fn check_ranges(ranges: &[(f64, f64)]) -> bool {
    ranges.len() <= 4096 && ranges.iter().all(|(a, b)| a.is_finite() && b.is_finite() && a <= b)
}

// ---- Browser side: the dispatcher ------------------------------------------------------

enum Backend {
    /// Decoded in this process (the helper was unavailable when it opened).
    Local(Box<WorkerDecoder>),
    /// Decoded in the helper. Audio, when enabled, is stored in `audio` here.
    Remote { audio: Option<AudioPlayback>, sink: AudioSink, limit: OutputLimit },
}

struct Dispatcher {
    helper: Option<aries_process::HelperProcess>,
    failures: u32,
    decoders: HashMap<u64, Backend>,
    /// Ranged files decoded in the helper: the renderer-side resource that
    /// fetches their bytes (cookies and CORS stay in this process).
    ranged: HashMap<u64, Arc<crate::RangedResource>>,
}

/// A dispatcher of its own, with its own helper process, for one ranged
/// file: its reads wait for the network and must not hold up other streams.
/// `None` when out-of-process decoding is off.
pub(crate) fn spawn_dedicated() -> Option<mpsc::Sender<Command>> {
    REMOTE.get()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("aries-media-ranged".into())
        .spawn(move || run_dispatcher(receiver))
        .ok()?;
    Some(sender)
}

fn run_dispatcher(receiver: mpsc::Receiver<Command>) {
    let mut dispatcher =
        Dispatcher { helper: None, failures: 0, decoders: HashMap::new(), ranged: HashMap::new() };
    while let Ok(command) = receiver.recv() {
        dispatcher.handle(command);
    }
}

impl Dispatcher {
    fn helper(&mut self) -> Option<&mut aries_process::HelperProcess> {
        if self.helper.is_none() && self.failures < MAX_FAILURES {
            match aries_process::spawn_helper("media", &[], Some(Duration::from_secs(30))) {
                Ok(mut helper) => {
                    helper.channel.set_max_frame(MAX_REPLY);
                    self.helper = Some(helper);
                }
                Err(error) => {
                    self.failures += 1;
                    eprintln!("aries: media helper did not start: {error}");
                }
            }
        }
        self.helper.as_mut()
    }

    /// The helper died: every decoder that lived there is gone.
    fn lose_helper(&mut self, error: &IpcError) {
        eprintln!("aries: media helper failed: {error}");
        self.failures += 1;
        self.helper = None;
        self.decoders.retain(|_, backend| matches!(backend, Backend::Local(_)));
    }

    /// Sends one request and applies audio events until the reply arrives.
    fn exchange(&mut self, request: &MediaRequest) -> Result<MediaReply> {
        let ranged = self.ranged.clone();
        let helper = self.helper().ok_or_else(|| anyhow!("media helper is unavailable"))?;
        let mut outcome = helper.channel.send(request).map(|()| None::<MediaReply>);
        let mut events = Vec::new();
        if outcome.is_ok() {
            outcome = loop {
                match helper.channel.recv::<FromHelper>() {
                    // The helper is reading a ranged file: fetch the bytes here
                    // (this thread is the file's own) and send them back.
                    Ok(FromHelper::Reply(MediaReply::ReadRange { id, start, len })) => {
                        let answer = match ranged.get(&id) {
                            Some(resource) if len <= MAX_RANGE_READ => match resource.read_exact_range(start, len) {
                                Ok(bytes) => MediaRequest::RangeData { id, start, bytes: IpcBytes(bytes) },
                                Err(message) => MediaRequest::RangeFailed { id, start, message },
                            },
                            _ => MediaRequest::RangeFailed { id, start, message: "unknown ranged file".to_owned() },
                        };
                        if let Err(error) = helper.channel.send(&answer) {
                            break Err(error);
                        }
                    }
                    Ok(FromHelper::Reply(MediaReply::AudioClear { id })) => events.push((id, AudioEvent::Clear)),
                    Ok(FromHelper::Reply(MediaReply::AudioPrune { id, seconds })) => {
                        events.push((id, AudioEvent::PruneBefore(seconds)))
                    }
                    Ok(FromHelper::Reply(MediaReply::AudioRemove { id, start, end })) => {
                        events.push((id, AudioEvent::RemoveRange(start, end)))
                    }
                    Ok(FromHelper::Insert { id, rate, channels, blocks }) => events.push((
                        id,
                        AudioEvent::Insert { rate, channels: channels as usize, blocks },
                    )),
                    Ok(FromHelper::Reply(reply)) => break Ok(Some(reply)),
                    Err(error) => break Err(error),
                }
            };
        }
        for (id, event) in events {
            if let Some(Backend::Remote { audio: Some(playback), sink, .. }) = self.decoders.get_mut(&id) {
                let inserted = matches!(event, AudioEvent::Insert { .. });
                if playback.apply(event).is_ok() && inserted {
                    sink.ensure_output(playback);
                }
            }
        }
        match outcome {
            Ok(Some(MediaReply::Failed(message))) => Err(anyhow!(message)),
            Ok(Some(reply)) => {
                // The helper works: earlier failures no longer count towards giving up.
                self.failures = 0;
                Ok(reply)
            }
            Ok(None) => Err(anyhow!("media helper sent nothing")),
            Err(error) => {
                self.lose_helper(&error);
                Err(anyhow!("media helper stopped"))
            }
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Open(id, bytes, audio, limit, complete) => {
                if bytes.len() <= MAX_REMOTE_FILE && self.helper().is_some() {
                    self.decoders.insert(
                        id,
                        Backend::Remote { audio: audio.clone(), sink: AudioSink::default(), limit: limit.clone() },
                    );
                    let request = MediaRequest::Open {
                        id,
                        bytes: IpcBytes(bytes.to_vec()),
                        audio: audio.is_some(),
                        limit: limit.get().unwrap_or((0, 0)),
                    };
                    let result = self.exchange(&request).and_then(|reply| match reply {
                        MediaReply::Opened { metadata, first } => Ok(DecodeResult::Opened {
                            metadata: metadata.0,
                            first_frame: first.into_frame()?,
                        }),
                        _ => Err(anyhow!("media helper sent an unexpected reply")),
                    });
                    if result.is_err() {
                        self.decoders.remove(&id);
                    }
                    complete(result);
                    return;
                }
                complete(WorkerDecoder::open(bytes, audio, limit).map(|(decoder, result)| {
                    self.decoders.insert(id, Backend::Local(Box::new(decoder)));
                    result
                }));
            }
            // A ranged file: decoded in the helper, its bytes fetched here
            // (`exchange` answers the helper's `ReadRange`s).
            Command::OpenRanged(id, resource, audio, limit, complete) => {
                if self.helper().is_some() {
                    self.ranged.insert(id, resource.clone());
                    self.decoders.insert(
                        id,
                        Backend::Remote { audio: audio.clone(), sink: AudioSink::default(), limit: limit.clone() },
                    );
                    let request = MediaRequest::OpenRanged {
                        id,
                        len: resource.len(),
                        audio: audio.is_some(),
                        limit: limit.get().unwrap_or((0, 0)),
                    };
                    let result = self.exchange(&request).and_then(|reply| match reply {
                        MediaReply::Opened { metadata, first } => Ok(DecodeResult::Opened {
                            metadata: metadata.0,
                            first_frame: first.into_frame()?,
                        }),
                        _ => Err(anyhow!("media helper sent an unexpected reply")),
                    });
                    if result.is_ok() {
                        complete(result);
                        return;
                    }
                    self.decoders.remove(&id);
                    self.ranged.remove(&id);
                }
                // No helper, or it could not open the file: decode here.
                complete(WorkerDecoder::open_ranged(resource, audio, limit).map(|(decoder, result)| {
                    self.decoders.insert(id, Backend::Local(Box::new(decoder)));
                    result
                }));
            }
            Command::OpenFragmented(id, limit) => {
                if self.helper().is_some() {
                    let request = MediaRequest::OpenFragmented { id, limit: limit.get().unwrap_or((0, 0)) };
                    self.decoders.insert(id, Backend::Remote { audio: None, sink: AudioSink::default(), limit });
                    if self.exchange(&request).is_ok() {
                        return;
                    }
                    self.decoders.remove(&id);
                    // Fall through to a local decoder only when the helper never
                    // held state for it (it refused or died at open).
                    self.decoders.insert(id, Backend::Local(Box::new(WorkerDecoder::fragmented(OutputLimit::default()))));
                    return;
                }
                self.decoders.insert(id, Backend::Local(Box::new(WorkerDecoder::fragmented(limit))));
            }
            Command::EnableAudio(id, playback) => match self.decoders.get_mut(&id) {
                Some(Backend::Local(decoder)) => decoder.enable_audio(playback),
                Some(Backend::Remote { audio, .. }) => {
                    *audio = Some(playback);
                    let _ = self.exchange(&MediaRequest::EnableAudio { id });
                }
                None => {}
            },
            Command::Append(id, tracks, bytes, offset, complete) => {
                let result = match self.decoders.get_mut(&id) {
                    Some(Backend::Local(decoder)) => decoder.append(tracks, bytes, offset),
                    Some(Backend::Remote { .. }) => {
                        let request = MediaRequest::Append {
                            id,
                            tracks: tracks_code(tracks),
                            bytes: IpcBytes(bytes.to_vec()),
                            offset,
                        };
                        self.exchange(&request).and_then(|reply| match reply {
                            MediaReply::Appended { metadata, ranges, audio_ranges }
                                if check_ranges(&ranges) && audio_ranges.as_deref().is_none_or(check_ranges) =>
                            {
                                Ok(FragmentAppend { metadata: metadata.map(|metadata| metadata.0), ranges, audio_ranges })
                            }
                            _ => Err(anyhow!("media helper sent an unexpected reply")),
                        })
                    }
                    None => Err(anyhow!("fragmented media decoder was closed")),
                };
                complete(result);
            }
            Command::Control(id, control) => match self.decoders.get_mut(&id) {
                Some(Backend::Local(decoder)) => decoder.control(control),
                Some(Backend::Remote { .. }) => {
                    let (kind, tracks, start, end) = match control {
                        crate::worker::BufferControl::Window { tracks, start, end } => (0, tracks, start, end),
                        crate::worker::BufferControl::ResetParser { tracks } => (1, tracks, 0.0, 0.0),
                    };
                    let _ = self.exchange(&MediaRequest::Control { id, kind, tracks, start, end });
                }
                None => {}
            },
            Command::Remove(id, tracks, start, end, complete) => {
                let result = match self.decoders.get_mut(&id) {
                    Some(Backend::Local(decoder)) => decoder.remove(tracks, start, end),
                    Some(Backend::Remote { .. }) => {
                        let request = MediaRequest::Remove { id, tracks: tracks_code(tracks), start, end };
                        self.exchange(&request).and_then(|reply| match reply {
                            MediaReply::Appended { metadata, ranges, audio_ranges }
                                if check_ranges(&ranges) && audio_ranges.as_deref().is_none_or(check_ranges) =>
                            {
                                Ok(FragmentAppend { metadata: metadata.map(|metadata| metadata.0), ranges, audio_ranges })
                            }
                            _ => Err(anyhow!("media helper sent an unexpected reply")),
                        })
                    }
                    None => Err(anyhow!("fragmented media decoder was closed")),
                };
                complete(result);
            }
            Command::End(id) => match self.decoders.get_mut(&id) {
                Some(Backend::Local(decoder)) => {
                    if let Some(fragments) = decoder.fragments() {
                        fragments.end();
                    }
                }
                Some(Backend::Remote { .. }) => {
                    let _ = self.exchange(&MediaRequest::End { id });
                }
                None => {}
            },
            Command::Decode(id, request, complete) => {
                let result = match self.decoders.get_mut(&id) {
                    Some(Backend::Local(decoder)) => decoder.decode(request),
                    Some(Backend::Remote { limit, .. }) => {
                        let seek = match request {
                            DecodeRequest::NextFrame => None,
                            DecodeRequest::Seek(time) => Some(time),
                        };
                        let request = MediaRequest::Decode {
                            id,
                            seek,
                            limit: limit.get().unwrap_or((0, 0)),
                            range: limit.range_limit() as u8,
                        };
                        self.exchange(&request).and_then(|reply| match reply {
                            MediaReply::Opened { metadata, first } => Ok(DecodeResult::Opened {
                                metadata: metadata.0,
                                first_frame: first.into_frame()?,
                            }),
                            MediaReply::Frame(frame) => Ok(DecodeResult::Frame(frame.map(FrameWire::into_frame).transpose()?)),
                            MediaReply::Waiting => Ok(DecodeResult::Waiting),
                            _ => Err(anyhow!("media helper sent an unexpected reply")),
                        })
                    }
                    None => Err(anyhow!("software video decoder was closed")),
                };
                complete(result);
            }
            Command::Close(id) => {
                if let Some(Backend::Remote { .. }) = self.decoders.remove(&id) {
                    let _ = self.exchange(&MediaRequest::Close { id });
                }
                if let Some(resource) = self.ranged.remove(&id) {
                    resource.close();
                }
            }
        }
    }
}

// ---- Helper side ----------------------------------------------------------------------

/// Entry point of `aries --aries-helper=media`. The caller has already taken
/// the socket at descriptor 3 and applied the sandbox.
pub fn run_media_helper(channel: Channel) -> Result<()> {
    let channel = Arc::new(Mutex::new(channel));
    let reader = channel.lock().map_err(|_| anyhow!("poisoned"))?.try_clone()?;
    let mut reader = reader;
    reader.set_max_frame(MAX_REMOTE_FILE + 1024 * 1024);
    let mut decoders: HashMap<u64, (WorkerDecoder, OutputLimit)> = HashMap::new();
    // Audio is forwarded as it is decoded, before the reply of the request
    // that decoded it; all sends go through the one locked channel.
    let forward_for = |id: u64| -> Arc<dyn Fn(AudioEvent) + Send + Sync> {
        let channel = channel.clone();
        Arc::new(move |event: AudioEvent| {
            let message = match event {
                AudioEvent::Insert { rate, channels, blocks } => {
                    FromHelper::Insert { id, rate, channels: channels as u32, blocks }
                }
                AudioEvent::Clear => FromHelper::Reply(MediaReply::AudioClear { id }),
                AudioEvent::PruneBefore(seconds) => FromHelper::Reply(MediaReply::AudioPrune { id, seconds }),
                AudioEvent::RemoveRange(start, end) => {
                    FromHelper::Reply(MediaReply::AudioRemove { id, start, end })
                }
            };
            if let Ok(mut channel) = channel.lock() {
                let _ = channel.send(&message);
            }
        })
    };
    let send = |reply: MediaReply| -> Result<()> {
        let mut channel = channel.lock().map_err(|_| anyhow!("poisoned"))?;
        channel.send(&FromHelper::Reply(reply)).map_err(|error| anyhow!("{error}"))
    };
    let failed = |error: anyhow::Error| MediaReply::Failed(format!("{error:#}"));
    // Ranged files open in this helper. A decode that waits for bytes blocks
    // this loop, so a reader thread receives everything: range answers go
    // straight to their file, every other request to this loop.
    let ranged: Arc<Mutex<HashMap<u64, Arc<crate::RangedResource>>>> = Arc::default();
    let (requests, queue) = mpsc::channel::<Result<MediaRequest, IpcError>>();
    {
        let ranged = ranged.clone();
        std::thread::Builder::new()
            .name("aries-media-reader".into())
            .spawn(move || {
                loop {
                    match reader.recv::<MediaRequest>() {
                        Ok(MediaRequest::RangeData { id, start, bytes }) => {
                            let resource = ranged.lock().ok().and_then(|map| map.get(&id).cloned());
                            if let Some(resource) = resource {
                                resource.deliver(start, Bytes::from(bytes.0));
                            }
                        }
                        Ok(MediaRequest::RangeFailed { id, start, message }) => {
                            let resource = ranged.lock().ok().and_then(|map| map.get(&id).cloned());
                            if let Some(resource) = resource {
                                resource.fail(start, message);
                            }
                        }
                        Ok(request) => {
                            if requests.send(Ok(request)).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            // Wake decoders waiting for bytes, then stop.
                            if let Ok(map) = ranged.lock() {
                                for resource in map.values() {
                                    resource.close();
                                }
                            }
                            let _ = requests.send(Err(error));
                            return;
                        }
                    }
                }
            })?;
    }
    loop {
        let request = match queue.recv() {
            Ok(Ok(request)) => request,
            Ok(Err(IpcError::Closed)) | Err(_) => return Ok(()),
            Ok(Err(error)) => return Err(anyhow!("{error}")),
        };
        let reply = match request {
            MediaRequest::OpenRanged { id, len, audio, limit } => {
                let output = OutputLimit::default();
                output.set(limit.0, limit.1);
                let playback = audio.then(|| AudioPlayback::forwarding(forward_for(id)));
                let asks = channel.clone();
                let fetcher = move |start: u64, len: u64| {
                    let ask = FromHelper::Reply(MediaReply::ReadRange { id, start, len });
                    if let Ok(mut channel) = asks.lock() {
                        let _ = channel.send(&ask);
                    }
                };
                let resource = crate::RangedResource::new(len, Bytes::new(), Box::new(fetcher));
                if let Ok(mut map) = ranged.lock() {
                    map.insert(id, resource.clone());
                }
                match WorkerDecoder::open_ranged(resource, playback, output.clone()) {
                    Ok((decoder, DecodeResult::Opened { metadata, first_frame })) => {
                        decoders.insert(id, (decoder, output));
                        MediaReply::Opened { metadata: MetadataWire(metadata), first: FrameWire::from_frame(&first_frame) }
                    }
                    Ok(_) => failed(anyhow!("media file did not open")),
                    Err(error) => {
                        if let Ok(mut map) = ranged.lock() {
                            map.remove(&id);
                        }
                        failed(error)
                    }
                }
            }
            // Answered by the reader thread; never queued.
            MediaRequest::RangeData { .. } | MediaRequest::RangeFailed { .. } => continue,
            MediaRequest::Open { id, bytes, audio, limit } => {
                let output = OutputLimit::default();
                output.set(limit.0, limit.1);
                let playback = audio.then(|| AudioPlayback::forwarding(forward_for(id)));
                match WorkerDecoder::open(Bytes::from(bytes.0), playback, output.clone()) {
                    Ok((decoder, DecodeResult::Opened { metadata, first_frame })) => {
                        decoders.insert(id, (decoder, output));
                        MediaReply::Opened { metadata: MetadataWire(metadata), first: FrameWire::from_frame(&first_frame) }
                    }
                    Ok(_) => failed(anyhow!("media file did not open")),
                    Err(error) => failed(error),
                }
            }
            MediaRequest::OpenFragmented { id, limit } => {
                let output = OutputLimit::default();
                output.set(limit.0, limit.1);
                decoders.insert(id, (WorkerDecoder::fragmented(output.clone()), output));
                MediaReply::Done
            }
            MediaRequest::EnableAudio { id } => match decoders.get_mut(&id) {
                Some((decoder, _)) => {
                    decoder.enable_audio(AudioPlayback::forwarding(forward_for(id)));
                    MediaReply::Done
                }
                None => failed(anyhow!("fragmented media decoder was closed")),
            },
            MediaRequest::Append { id, tracks, bytes, offset } => {
                match (decoders.get_mut(&id), tracks_from_code(tracks)) {
                    (Some((decoder, _)), Some(tracks)) => match decoder.append(tracks, Bytes::from(bytes.0), offset) {
                        Ok(appended) => MediaReply::Appended {
                            metadata: appended.metadata.map(MetadataWire),
                            ranges: appended.ranges,
                            audio_ranges: appended.audio_ranges,
                        },
                        Err(error) => failed(error),
                    },
                    _ => failed(anyhow!("fragmented media decoder was closed")),
                }
            }
            MediaRequest::Control { id, kind, tracks, start, end } => {
                if let Some((decoder, _)) = decoders.get_mut(&id) {
                    decoder.control(if kind == 0 {
                        crate::worker::BufferControl::Window { tracks, start, end }
                    } else {
                        crate::worker::BufferControl::ResetParser { tracks }
                    });
                }
                MediaReply::Done
            }
            MediaRequest::Remove { id, tracks, start, end } => {
                match (decoders.get_mut(&id), tracks_from_code(tracks)) {
                    (Some((decoder, _)), Some(tracks)) => match decoder.remove(tracks, start, end) {
                        Ok(left) => MediaReply::Appended {
                            metadata: left.metadata.map(MetadataWire),
                            ranges: left.ranges,
                            audio_ranges: left.audio_ranges,
                        },
                        Err(error) => failed(error),
                    },
                    _ => failed(anyhow!("fragmented media decoder was closed")),
                }
            }
            MediaRequest::End { id } => {
                if let Some(fragments) = decoders.get_mut(&id).and_then(|(decoder, _)| decoder.fragments()) {
                    fragments.end();
                }
                MediaReply::Done
            }
            MediaRequest::Decode { id, seek, limit, range } => match decoders.get_mut(&id) {
                Some((decoder, output)) => {
                    output.set(limit.0, limit.1);
                    output.set_range_limit(match range {
                        0 => aries_gpu_layer::DynamicRangeLimit::Standard,
                        1 => aries_gpu_layer::DynamicRangeLimit::ConstrainedHigh,
                        _ => aries_gpu_layer::DynamicRangeLimit::NoLimit,
                    });
                    let request = seek.map_or(DecodeRequest::NextFrame, DecodeRequest::Seek);
                    match decoder.decode(request) {
                        Ok(DecodeResult::Opened { metadata, first_frame }) => MediaReply::Opened {
                            metadata: MetadataWire(metadata),
                            first: FrameWire::from_frame(&first_frame),
                        },
                        Ok(DecodeResult::Frame(frame)) => MediaReply::Frame(frame.as_ref().map(FrameWire::from_frame)),
                        Ok(DecodeResult::Waiting) => MediaReply::Waiting,
                        Err(error) => failed(error),
                    }
                }
                None => failed(anyhow!("software video decoder was closed")),
            },
            MediaRequest::Close { id } => {
                decoders.remove(&id);
                if let Some(resource) = ranged.lock().ok().and_then(|mut map| map.remove(&id)) {
                    resource.close();
                }
                MediaReply::Done
            }
        };
        send(reply)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_inserts_round_trip_through_the_reply_stream() {
        let message = FromHelper::Insert { id: 4, rate: 48_000, channels: 2, blocks: vec![(10, vec![1, -2, 3, -4])] };
        let decoded = FromHelper::from_bytes(&message.to_bytes()).unwrap();
        match decoded {
            FromHelper::Insert { id, rate, channels, blocks } => {
                assert_eq!((id, rate, channels), (4, 48_000, 2));
                assert_eq!(blocks, vec![(10, vec![1, -2, 3, -4])]);
            }
            FromHelper::Reply(_) => panic!("expected an insert"),
        }
        let reply = FromHelper::Reply(MediaReply::Waiting);
        assert!(matches!(FromHelper::from_bytes(&reply.to_bytes()).unwrap(), FromHelper::Reply(MediaReply::Waiting)));
    }

    #[test]
    fn requests_round_trip() {
        let request = MediaRequest::Decode { id: 3, seek: Some(1.5), limit: (640, 360), range: 1 };
        assert!(matches!(
            MediaRequest::from_bytes(&request.to_bytes()).unwrap(),
            MediaRequest::Decode { id: 3, seek: Some(_), limit: (640, 360), range: 1 }
        ));
        assert_eq!(tracks_from_code(tracks_code(MediaSourceTracks::VideoAndAudio)), Some(MediaSourceTracks::VideoAndAudio));
    }
}

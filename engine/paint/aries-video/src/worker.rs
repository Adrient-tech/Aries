use anyhow::{Result, anyhow};
use bytes::Bytes;
use aries_web_mime::MediaSourceTracks;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use crate::audio::FragmentedAudio;
use crate::fragmented::{FragmentedVideo, ReadFragment};
use crate::video_decoder::OutputLimit;
use crate::{AudioPlayback, FragmentAppend, MediaFile, VideoFrame, VideoMetadata};

static NEXT_DECODER_ID: AtomicU64 = AtomicU64::new(1);
static DECODER_THREADS: OnceLock<Vec<Sender<Command>>> = OnceLock::new();

pub enum DecodeRequest {
    NextFrame,
    Seek(f64),
}

pub enum DecodeResult {
    Opened {
        metadata: VideoMetadata,
        first_frame: VideoFrame,
    },
    Frame(Option<VideoFrame>),
    Waiting,
}

/// Settings of a Media Source buffer that apply to later appends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BufferControl {
    /// `appendWindowStart` / `appendWindowEnd` for these tracks.
    Window { tracks: u8, start: f64, end: f64 },
    /// `SourceBuffer.abort()`: drop half-received segments of these tracks.
    ResetParser { tracks: u8 },
}

pub(crate) type Completion = Box<dyn FnOnce(Result<DecodeResult>) + Send>;
pub(crate) type AppendCompletion = Box<dyn FnOnce(Result<FragmentAppend>) + Send>;

pub(crate) enum Command {
    Open(u64, Bytes, Option<AudioPlayback>, OutputLimit, Completion),
    OpenRanged(u64, std::sync::Arc<crate::RangedResource>, Option<AudioPlayback>, OutputLimit, Completion),
    OpenFragmented(u64, OutputLimit),
    EnableAudio(u64, AudioPlayback),
    Append(u64, MediaSourceTracks, Bytes, f64, AppendCompletion),
    End(u64),
    Control(u64, BufferControl),
    Remove(u64, MediaSourceTracks, f64, f64, AppendCompletion),
    Decode(u64, DecodeRequest, Completion),
    Close(u64),
}

/// A handle to a decoder resident on one of the software video threads.
pub struct VideoWorker {
    id: u64,
    sender: Sender<Command>,
    limit: OutputLimit,
}

impl VideoWorker {
    /// Opens a whole file. With `audio`, its sound plays through that
    /// playback state; audio-only files work too.
    pub fn open(
        bytes: Bytes,
        audio: Option<AudioPlayback>,
        complete: impl FnOnce(Result<DecodeResult>) + Send + 'static,
    ) -> Result<Self> {
        let worker = Self::new()?;
        worker.send(Command::Open(
            worker.id,
            bytes,
            audio,
            worker.limit.clone(),
            Box::new(complete),
        ))?;
        Ok(worker)
    }

    /// Opens a file read over HTTP byte ranges. It gets a decoder thread of
    /// its own: its reads wait for the network, which must not hold up the
    /// other streams of a shared thread.
    pub fn open_ranged(
        resource: std::sync::Arc<crate::RangedResource>,
        audio: Option<AudioPlayback>,
        complete: impl FnOnce(Result<DecodeResult>) + Send + 'static,
    ) -> Result<Self> {
        // Out-of-process decoding: a dispatcher and helper of its own, whose
        // range reads are fetched by this process. Otherwise a local thread.
        let sender = match crate::remote_media::spawn_dedicated() {
            Some(sender) => sender,
            None => {
                let (sender, receiver) = mpsc::channel();
                std::thread::Builder::new()
                    .name("aries-video-ranged".into())
                    .spawn(move || run_worker(receiver))
                    .map_err(|_| anyhow!("could not start a video thread"))?;
                sender
            }
        };
        let worker = Self {
            id: NEXT_DECODER_ID.fetch_add(1, Ordering::Relaxed),
            sender,
            limit: OutputLimit::default(),
        };
        worker.send(Command::OpenRanged(
            worker.id,
            resource,
            audio,
            worker.limit.clone(),
            Box::new(complete),
        ))?;
        Ok(worker)
    }

    pub fn open_fragmented() -> Result<Self> {
        let worker = Self::new()?;
        worker.send(Command::OpenFragmented(worker.id, worker.limit.clone()))?;
        Ok(worker)
    }

    pub fn append(
        &self,
        tracks: MediaSourceTracks,
        bytes: Bytes,
        offset: f64,
        complete: impl FnOnce(Result<FragmentAppend>) + Send + 'static,
    ) -> Result<()> {
        self.send(Command::Append(
            self.id,
            tracks,
            bytes,
            offset,
            Box::new(complete),
        ))
    }

    pub fn enable_audio(&self, playback: AudioPlayback) -> Result<()> {
        self.send(Command::EnableAudio(self.id, playback))
    }

    /// Tells the decoder how large the video box is, in device pixels. Frames
    /// decoded afterwards are converted down to that size when the stream is
    /// much larger; `videoWidth`/`videoHeight` still report the stream size
    /// through `VideoFrame::width`/`height`. `(0, 0)` restores full size.
    pub fn set_output_size(&self, width: u32, height: u32) {
        self.limit.set(width, height);
    }

    /// The element's CSS `dynamic-range-limit`: how much of an HDR video's
    /// headroom the converted pictures keep.
    pub fn set_range_limit(&self, limit: aries_gpu_layer::DynamicRangeLimit) {
        self.limit.set_range_limit(limit);
    }

    /// `SourceBuffer.remove(start, end)` / quota eviction.
    pub fn remove(
        &self,
        tracks: MediaSourceTracks,
        start: f64,
        end: f64,
        complete: impl FnOnce(Result<FragmentAppend>) + Send + 'static,
    ) -> Result<()> {
        self.send(Command::Remove(self.id, tracks, start, end, Box::new(complete)))
    }

    /// Sets the append window of a source buffer (`tracks`: 1 video, 2
    /// audio, 3 both).
    pub fn set_append_window(&self, tracks: MediaSourceTracks, start: f64, end: f64) -> Result<()> {
        self.send(Command::Control(
            self.id,
            BufferControl::Window { tracks: tracks_code(tracks), start, end },
        ))
    }

    /// `SourceBuffer.abort()`: the next append starts a new segment.
    pub fn reset_parser(&self, tracks: MediaSourceTracks) -> Result<()> {
        self.send(Command::Control(
            self.id,
            BufferControl::ResetParser { tracks: tracks_code(tracks) },
        ))
    }

    pub fn end(&self) -> Result<()> {
        self.send(Command::End(self.id))
    }

    fn new() -> Result<Self> {
        // Out-of-process decoding (the media helper), when the browser enabled it.
        if let Some(sender) = crate::remote_media::remote_sender() {
            let id = NEXT_DECODER_ID.fetch_add(1, Ordering::Relaxed);
            return Ok(Self {
                id,
                sender,
                limit: OutputLimit::default(),
            });
        }
        let threads = DECODER_THREADS.get_or_init(|| {
            let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
            // Appends (demuxing) and frame decodes of one stream share a thread, so
            // keep several threads: two playing tabs must not queue behind each other.
            (0..cores.clamp(2, 8))
                .filter_map(|index| {
                    let (sender, receiver) = mpsc::channel();
                    std::thread::Builder::new()
                        .name(format!("aries-video-{index}"))
                        .spawn(move || run_worker(receiver))
                        .ok()?;
                    Some(sender)
                })
                .collect()
        });
        if threads.is_empty() {
            return Err(anyhow!("could not start a software video thread"));
        }
        let id = NEXT_DECODER_ID.fetch_add(1, Ordering::Relaxed);
        let sender = threads[(id as usize) % threads.len()].clone();
        Ok(Self {
            id,
            sender,
            limit: OutputLimit::default(),
        })
    }

    pub fn request(
        &self,
        request: DecodeRequest,
        complete: impl FnOnce(Result<DecodeResult>) + Send + 'static,
    ) -> Result<()> {
        self.send(Command::Decode(self.id, request, Box::new(complete)))
    }

    fn send(&self, command: Command) -> Result<()> {
        self.sender
            .send(command)
            .map_err(|_| anyhow!("software video thread stopped"))
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Close(self.id));
    }
}

enum Input {
    File(MediaFile),
    Fragments(Box<FragmentedVideo>),
}

impl Input {
    fn next_frame(&mut self) -> Result<ReadFragment> {
        match self {
            Self::File(decoder) => decoder
                .next_frame()
                .map(|frame| frame.map_or(ReadFragment::End, ReadFragment::Frame)),
            Self::Fragments(decoder) => decoder.next_frame(),
        }
    }

    fn seek(&mut self, time: f64) -> Result<()> {
        match self {
            Self::File(decoder) => decoder.seek(time),
            Self::Fragments(decoder) => decoder.seek(time),
        }
    }
}

pub(crate) struct WorkerDecoder {
    decoder: Input,
    audio: Option<Box<FragmentedAudio>>,
    reported_open: bool,
    following: Option<VideoFrame>,
}

impl WorkerDecoder {
    pub(crate) fn open(
        bytes: Bytes,
        audio: Option<AudioPlayback>,
        limit: OutputLimit,
    ) -> Result<(Self, DecodeResult)> {
        let mut decoder = MediaFile::open_with_limit(bytes, audio, limit)?;
        let first_frame = decoder
            .next_frame()?
            .ok_or_else(|| anyhow!("media file has no frames"))?;
        let metadata = decoder.metadata();
        Ok((
            Self {
                decoder: Input::File(decoder),
                audio: None,
                following: None,
                reported_open: true,
            },
            DecodeResult::Opened {
                metadata,
                first_frame,
            },
        ))
    }

    pub(crate) fn open_ranged(
        resource: std::sync::Arc<crate::RangedResource>,
        audio: Option<AudioPlayback>,
        limit: OutputLimit,
    ) -> Result<(Self, DecodeResult)> {
        let mut decoder = MediaFile::open_ranged(resource, audio, limit)?;
        let first_frame = decoder
            .next_frame()?
            .ok_or_else(|| anyhow!("media file has no frames"))?;
        let metadata = decoder.metadata();
        Ok((
            Self {
                decoder: Input::File(decoder),
                audio: None,
                following: None,
                reported_open: true,
            },
            DecodeResult::Opened {
                metadata,
                first_frame,
            },
        ))
    }

    pub(crate) fn fragmented(limit: OutputLimit) -> Self {
        let mut video = FragmentedVideo::default();
        video.set_output_limit(limit);
        Self {
            decoder: Input::Fragments(Box::new(video)),
            audio: None,
            following: None,
            reported_open: false,
        }
    }

    pub(crate) fn decode(&mut self, request: DecodeRequest) -> Result<DecodeResult> {
        let frame = match request {
            DecodeRequest::NextFrame => match self.following.take() {
                Some(frame) => ReadFragment::Frame(frame),
                None => self.decoder.next_frame()?,
            },
            DecodeRequest::Seek(time) => self.seek(time)?,
        };
        match frame {
            ReadFragment::Frame(first_frame)
                if !self.reported_open
                    && let Input::Fragments(decoder) = &self.decoder =>
            {
                let metadata = decoder
                    .metadata()
                    .ok_or_else(|| anyhow!("missing video track metadata"))?;
                self.reported_open = true;
                Ok(DecodeResult::Opened {
                    metadata,
                    first_frame,
                })
            }
            ReadFragment::Frame(frame) => Ok(DecodeResult::Frame(Some(frame))),
            ReadFragment::Waiting => Ok(DecodeResult::Waiting),
            ReadFragment::End => Ok(DecodeResult::Frame(None)),
        }
    }

    fn seek(&mut self, time: f64) -> Result<ReadFragment> {
        self.following = None;
        self.decoder.seek(time)?;
        let mut before = None;
        loop {
            match self.decoder.next_frame()? {
                ReadFragment::Frame(frame) if frame.timestamp > time => {
                    if let Some(before) = before {
                        self.following = Some(frame);
                        return Ok(ReadFragment::Frame(before));
                    }
                    return Ok(ReadFragment::Frame(frame));
                }
                ReadFragment::Frame(frame) => before = Some(frame),
                stopped => return Ok(before.map_or(stopped, ReadFragment::Frame)),
            }
        }
    }

    pub(crate) fn enable_audio(&mut self, playback: AudioPlayback) {
        self.audio = Some(Box::new(FragmentedAudio::new(playback)));
    }

    pub(crate) fn fragments(&mut self) -> Option<&mut FragmentedVideo> {
        match &mut self.decoder {
            Input::Fragments(decoder) => Some(decoder),
            Input::File(_) => None,
        }
    }

    pub(crate) fn control(&mut self, control: BufferControl) {
        let (code, window) = match control {
            BufferControl::Window { tracks, start, end } => (tracks, Some((start, end))),
            BufferControl::ResetParser { tracks } => (tracks, None),
        };
        if code & 1 != 0
            && let Some(video) = self.fragments()
        {
            match window {
                Some((start, end)) => video.set_append_window(start, end),
                None => video.reset_parser(),
            }
        }
        if code & 2 != 0
            && let Some(audio) = self.audio.as_mut()
        {
            match window {
                Some((start, end)) => audio.set_append_window(start, end),
                None => audio.reset_parser(),
            }
        }
    }

    pub(crate) fn remove(
        &mut self,
        tracks: MediaSourceTracks,
        start: f64,
        end: f64,
    ) -> Result<FragmentAppend> {
        let mut result = if tracks.has_video() {
            let video = self
                .fragments()
                .ok_or_else(|| anyhow!("fragmented video decoder was closed"))?;
            video.remove(start, end);
            video.snapshot()
        } else {
            FragmentAppend::default()
        };
        if tracks.has_audio()
            && let Some(audio) = self.audio.as_mut()
        {
            result.audio_ranges = Some(audio.remove(start, end));
        }
        Ok(result)
    }

    pub(crate) fn append(
        &mut self,
        tracks: MediaSourceTracks,
        bytes: Bytes,
        offset: f64,
    ) -> Result<FragmentAppend> {
        let mut result = if tracks.has_video() {
            self.fragments()
                .ok_or_else(|| anyhow!("fragmented video decoder was closed"))?
                .append(bytes.clone(), offset)?
        } else {
            FragmentAppend::default()
        };
        if tracks.has_audio() {
            result.audio_ranges = Some(
                self.audio
                    .as_mut()
                    .ok_or_else(|| anyhow!("source buffer audio decoder was closed"))?
                    .append(bytes, offset)?,
            );
        }
        Ok(result)
    }
}

pub(crate) fn run_worker(receiver: Receiver<Command>) {
    let mut decoders = HashMap::new();
    while let Ok(command) = receiver.recv() {
        match command {
            Command::Open(id, bytes, audio, limit, complete) => {
                complete(WorkerDecoder::open(bytes, audio, limit).map(|(decoder, result)| {
                    decoders.insert(id, decoder);
                    result
                }));
            }
            Command::OpenRanged(id, resource, audio, limit, complete) => {
                complete(WorkerDecoder::open_ranged(resource, audio, limit).map(|(decoder, result)| {
                    decoders.insert(id, decoder);
                    result
                }));
            }
            Command::OpenFragmented(id, limit) => {
                decoders.insert(id, WorkerDecoder::fragmented(limit));
            }
            Command::EnableAudio(id, playback) => {
                if let Some(decoder) = decoders.get_mut(&id) {
                    decoder.enable_audio(playback);
                }
            }
            Command::Append(id, tracks, bytes, offset, complete) => {
                let result = decoders
                    .get_mut(&id)
                    .ok_or_else(|| anyhow!("fragmented media decoder was closed"))
                    .and_then(|decoder| decoder.append(tracks, bytes, offset));
                if let Err(error) = &result
                    && std::env::var_os("ARIES_DEBUG_MEDIA").is_some()
                {
                    eprintln!("[media] append failed: {error:#}");
                }
                complete(result);
            }
            Command::Control(id, control) => {
                if let Some(decoder) = decoders.get_mut(&id) {
                    decoder.control(control);
                }
            }
            Command::Remove(id, tracks, start, end, complete) => {
                complete(
                    decoders
                        .get_mut(&id)
                        .ok_or_else(|| anyhow!("fragmented media decoder was closed"))
                        .and_then(|decoder| decoder.remove(tracks, start, end)),
                );
            }
            Command::End(id) => {
                if let Some(decoder) = decoders.get_mut(&id).and_then(WorkerDecoder::fragments) {
                    decoder.end();
                }
            }
            Command::Decode(id, request, complete) => {
                let result = decoders
                    .get_mut(&id)
                    .ok_or_else(|| anyhow!("software video decoder was closed"))
                    .and_then(|decoder| decoder.decode(request));
                if let Err(error) = &result
                    && std::env::var_os("ARIES_DEBUG_MEDIA").is_some()
                {
                    eprintln!("[media] decode failed: {error:#}");
                }
                complete(result);
            }
            Command::Close(id) => {
                decoders.remove(&id);
                // A ranged file's own thread ends with its decoder.
                if decoders.is_empty() && std::thread::current().name() == Some("aries-video-ranged") {
                    break;
                }
            }
        }
    }
}

pub(crate) fn tracks_code(tracks: MediaSourceTracks) -> u8 {
    match tracks {
        MediaSourceTracks::Video => 1,
        MediaSourceTracks::Audio => 2,
        MediaSourceTracks::VideoAndAudio => 3,
    }
}

//! Track registry and frame/sample distribution.

use crate::manager::{CaptureError, VideoConstraints};
use aries_image::RgbaImage;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock, Weak};

pub type TrackId = u64;
pub type VideoFrame = Arc<RgbaImage>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Audio,
    Video,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }
}

/// Interleaved f32 PCM.
#[derive(Clone, Debug)]
pub struct AudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Arc<Vec<f32>>,
}

type Stopper = Box<dyn FnOnce() + Send>;
type Reconfigurer = Box<dyn Fn(&VideoConstraints) -> Result<(u32, u32, f32), CaptureError> + Send + Sync>;

/// Capture source shared by a track and its clones; released with the last one.
struct Source {
    stopper: Mutex<Option<Stopper>>,
    reconfigure: Mutex<Option<Reconfigurer>>,
    live: AtomicUsize,
}

pub struct Track {
    id: TrackId,
    kind: MediaKind,
    label: String,
    device_id: String,
    remote: bool,
    ended: AtomicBool,
    enabled: AtomicBool,
    latest: Mutex<Option<VideoFrame>>,
    black: Mutex<Option<VideoFrame>>,
    frame_seq: AtomicU64,
    video_subs: Mutex<Vec<SyncSender<VideoFrame>>>,
    audio_subs: Mutex<Vec<SyncSender<AudioChunk>>>,
    children: Mutex<Vec<Weak<Track>>>,
    source: Mutex<Option<Arc<Source>>>,
    /// (width, height, frame rate) of the source when known.
    settings: Mutex<(u32, u32, f32)>,
}

struct Registry {
    next: AtomicU64,
    tracks: Mutex<HashMap<TrackId, Arc<Track>>>,
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Registry {
        next: AtomicU64::new(1),
        tracks: Mutex::new(HashMap::new()),
    })
}

fn create(kind: MediaKind, label: &str, device_id: &str, remote: bool) -> Arc<Track> {
    let reg = registry();
    let id = reg.next.fetch_add(1, Ordering::Relaxed);
    let track = Arc::new(Track {
        id,
        kind,
        label: label.to_owned(),
        device_id: device_id.to_owned(),
        remote,
        ended: AtomicBool::new(false),
        enabled: AtomicBool::new(true),
        latest: Mutex::new(None),
        black: Mutex::new(None),
        frame_seq: AtomicU64::new(0),
        video_subs: Mutex::new(Vec::new()),
        audio_subs: Mutex::new(Vec::new()),
        children: Mutex::new(Vec::new()),
        source: Mutex::new(None),
        settings: Mutex::new((0, 0, 0.0)),
    });
    reg.tracks.lock().insert(id, Arc::clone(&track));
    track
}

/// Creates a track fed by a local capture source. `stopper` runs once when
/// the last track using the source is stopped and must end the capture thread.
pub(crate) fn register_local_track(
    kind: MediaKind,
    label: &str,
    device_id: &str,
    stopper: impl FnOnce() + Send + 'static,
) -> Arc<Track> {
    let track = create(kind, label, device_id, false);
    *track.source.lock() = Some(Arc::new(Source {
        stopper: Mutex::new(Some(Box::new(stopper))),
        reconfigure: Mutex::new(None),
        live: AtomicUsize::new(1),
    }));
    track
}

/// Creates a track fed by a remote WebRTC peer. The caller pushes frames with
/// [`Track::push_video`] / [`Track::push_audio`].
pub fn register_remote_track(kind: MediaKind, label: &str) -> Arc<Track> {
    create(kind, label, "", true)
}

pub fn lookup_track(id: TrackId) -> Option<Arc<Track>> {
    registry().tracks.lock().get(&id).cloned()
}

/// A running local source for `device_id` (a camera or microphone another page
/// or track already opened). New requests clone it instead of failing with "busy".
pub(crate) fn find_live_local(kind: MediaKind, device_id: &str) -> Option<Arc<Track>> {
    registry()
        .tracks
        .lock()
        .values()
        .find(|track| {
            !track.remote && track.kind == kind && track.device_id == device_id && !track.is_ended()
        })
        .cloned()
}

impl Track {
    pub fn id(&self) -> TrackId {
        self.id
    }
    pub fn kind(&self) -> MediaKind {
        self.kind
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn device_id(&self) -> &str {
        &self.device_id
    }
    pub fn is_remote(&self) -> bool {
        self.remote
    }
    pub fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// `MediaStreamTrack.enabled`. A disabled video track yields black frames
    /// and a disabled audio track yields silence to every consumer.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        self.frame_seq.fetch_add(1, Ordering::AcqRel);
    }

    /// (width, height, fps) of the source, zero when unknown.
    pub fn settings(&self) -> (u32, u32, f32) {
        *self.settings.lock()
    }
    pub fn set_settings(&self, width: u32, height: u32, fps: f32) {
        *self.settings.lock() = (width, height, fps);
    }

    /// Newest video frame, for painting `<video srcObject>`. Returns the frame
    /// and a sequence number that changes with every new frame (and when
    /// `enabled` flips), so the paint path can skip uploads when nothing changed.
    /// A disabled track returns a black frame of the same size.
    pub fn latest_video_frame(&self) -> Option<(VideoFrame, u64)> {
        let frame = self.latest.lock().clone()?;
        let seq = self.frame_seq.load(Ordering::Acquire);
        if self.is_enabled() {
            return Some((frame, seq));
        }
        Some((self.black_like(&frame), seq))
    }

    fn black_like(&self, frame: &VideoFrame) -> VideoFrame {
        let mut cached = self.black.lock();
        if let Some(existing) = cached.as_ref()
            && existing.width == frame.width
            && existing.height == frame.height
        {
            return Arc::clone(existing);
        }
        let mut rgba = vec![0u8; frame.width as usize * frame.height as usize * 4];
        for pixel in rgba.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        let black = Arc::new(RgbaImage { width: frame.width, height: frame.height, rgba });
        *cached = Some(Arc::clone(&black));
        black
    }

    /// Bounded queue of new frames; slow consumers lose frames, never block capture.
    /// Frames are delivered as captured: encoders apply [`Track::is_enabled`]
    /// themselves through [`Track::frame_for_sender`].
    pub fn subscribe_video(&self) -> Receiver<VideoFrame> {
        let (sender, receiver) = sync_channel(2);
        self.video_subs.lock().push(sender);
        receiver
    }

    pub fn subscribe_audio(&self) -> Receiver<AudioChunk> {
        let (sender, receiver) = sync_channel(64);
        self.audio_subs.lock().push(sender);
        receiver
    }

    /// The frame an encoder should send: black when the track is disabled.
    pub fn frame_for_sender(&self, frame: VideoFrame) -> VideoFrame {
        if self.is_enabled() { frame } else { self.black_like(&frame) }
    }

    /// The samples a sender or speaker should use: silence when the track is disabled.
    pub fn chunk_for_sender(&self, chunk: AudioChunk) -> AudioChunk {
        if self.is_enabled() {
            return chunk;
        }
        AudioChunk {
            sample_rate: chunk.sample_rate,
            channels: chunk.channels,
            samples: Arc::new(vec![0.0; chunk.samples.len()]),
        }
    }

    pub fn push_video(&self, frame: VideoFrame) {
        if self.is_ended() {
            return;
        }
        *self.latest.lock() = Some(Arc::clone(&frame));
        self.frame_seq.fetch_add(1, Ordering::AcqRel);
        self.video_subs.lock().retain(|sub| {
            use std::sync::mpsc::TrySendError;
            !matches!(sub.try_send(Arc::clone(&frame)), Err(TrySendError::Disconnected(_)))
        });
        for child in self.live_children() {
            child.push_video(Arc::clone(&frame));
        }
    }

    pub fn push_audio(&self, chunk: AudioChunk) {
        if self.is_ended() {
            return;
        }
        self.audio_subs.lock().retain(|sub| {
            use std::sync::mpsc::TrySendError;
            !matches!(sub.try_send(chunk.clone()), Err(TrySendError::Disconnected(_)))
        });
        for child in self.live_children() {
            child.push_audio(chunk.clone());
        }
    }

    fn live_children(&self) -> Vec<Arc<Track>> {
        let mut children = self.children.lock();
        children.retain(|child| child.strong_count() > 0);
        children.iter().filter_map(Weak::upgrade).collect()
    }

    /// `MediaStreamTrack.clone()`: a new track fed by this one's samples.
    pub fn clone_track(self: &Arc<Self>) -> Arc<Track> {
        let clone = create(self.kind, &self.label, &self.device_id, self.remote);
        *clone.settings.lock() = self.settings();
        clone.enabled.store(self.is_enabled(), Ordering::Release);
        if let Some(frame) = self.latest.lock().clone() {
            *clone.latest.lock() = Some(frame);
        }
        if let Some(source) = self.source.lock().clone() {
            source.live.fetch_add(1, Ordering::AcqRel);
            *clone.source.lock() = Some(source);
        }
        self.children.lock().push(Arc::downgrade(&clone));
        clone
    }

    /// Installs the function that re-opens the capture source with new
    /// constraints (`applyConstraints`). Camera sources only.
    pub(crate) fn set_reconfigurer(
        &self,
        reconfigure: impl Fn(&VideoConstraints) -> Result<(u32, u32, f32), CaptureError> + Send + Sync + 'static,
    ) {
        if let Some(source) = self.source.lock().as_ref() {
            *source.reconfigure.lock() = Some(Box::new(reconfigure));
        }
    }

    /// `MediaStreamTrack.applyConstraints()` for video. Blocking (re-opens the
    /// camera); call from a worker thread. Updates the settings of this track.
    pub fn apply_video_constraints(&self, constraints: &VideoConstraints) -> Result<(), CaptureError> {
        if self.is_ended() {
            return Err(CaptureError::NotReadable("The track has ended".into()));
        }
        let source = self.source.lock().clone();
        let Some(source) = source else {
            return Err(CaptureError::NotSupported("This track cannot be reconfigured".into()));
        };
        let guard = source.reconfigure.lock();
        let Some(reconfigure) = guard.as_ref() else {
            return Err(CaptureError::NotSupported("This track cannot be reconfigured".into()));
        };
        let (width, height, fps) = reconfigure(constraints)?;
        drop(guard);
        self.set_settings(width, height, fps);
        for child in self.live_children() {
            child.set_settings(width, height, fps);
        }
        Ok(())
    }

    /// `MediaStreamTrack.stop()`. The capture source is released when its last
    /// track (this one plus clones) is gone.
    pub fn stop(&self) {
        if self.ended.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(source) = self.source.lock().take()
            && source.live.fetch_sub(1, Ordering::AcqRel) == 1
            && let Some(stopper) = source.stopper.lock().take()
        {
            stopper();
        }
        self.video_subs.lock().clear();
        self.audio_subs.lock().clear();
        *self.latest.lock() = None;
        registry().tracks.lock().remove(&self.id);
    }

    /// The source ended by itself (device unplugged, remote track closed, share
    /// stopped). Stops the track and queues a `trackended` event so the page
    /// sees `ended`. Does nothing when the track already ended.
    pub fn end_from_source(&self) {
        if self.is_ended() {
            return;
        }
        let children: Vec<TrackId> = self.live_children().iter().map(|child| child.id).collect();
        self.stop();
        crate::events::push_event(json!({ "type": "trackended", "trackId": self.id }));
        for child in children {
            if let Some(child) = lookup_track(child) {
                child.end_from_source();
            }
        }
    }
}

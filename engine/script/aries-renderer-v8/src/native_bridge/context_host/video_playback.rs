use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use aries_video::{
    AudioPlayback, DecodeRequest, DecodeResult, VideoFrame, VideoMetadata, VideoWorker,
};
use parking_lot::Mutex;

use super::media_element_events::PendingMediaElementEventPayload;
use super::{MediaLoadSequenceId, PageScriptHost, WindowDocumentTaskTarget};
use crate::document_runtime::DomHandle;
use crate::dom::native::Node;
use crate::native_bridge::element::{
    dispatch_text_control_event, queue_media_load_network_terminal_followup,
    refresh_media_active_text_track_cues,
};
use crate::page_task_queue::{
    RendererPageMediaElementEventSender, RendererPageMediaElementEventTaskId,
    RendererPageMediaElementEventTaskKind,
};

pub(super) const MAX_VIDEO_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy)]
struct PlaybackClock {
    anchor: Instant,
    position: f64,
    rate: f64,
}

pub(super) struct VideoPlayback {
    document: DomHandle,
    pub(super) sequence: MediaLoadSequenceId,
    pub(super) worker: Option<VideoWorker>,
    pub(super) fragment: Option<FragmentPlayback>,
    /// Sound of a whole file (`<audio src>` / `<video src>`).
    file_audio: Option<AudioPlayback>,
    network_request: Option<u64>,
    /// How later byte ranges of this load are fetched (first request sent
    /// with `Range`), until a `206` answer turns it into `ranged`.
    range_context: Option<crate::network_host::MediaRangeContext>,
    /// The file when it plays over HTTP byte ranges.
    ranged: Option<Arc<aries_video::RangedResource>>,
    /// Finished range requests of `ranged`, for DevTools' Network panel.
    range_log: Option<crate::network_host::MediaRangeLog>,
    last_progress: Option<Instant>,
    metadata: Option<VideoMetadata>,
    shown: Option<VideoFrame>,
    /// Decoded pictures waiting for their presentation time, oldest first.
    /// The decoder runs ahead of the clock and fills this queue, so a slow
    /// frame does not delay the ones behind it.
    queue: VecDeque<VideoFrame>,
    /// Playback is held because no picture is ready (decoder or network is
    /// behind). The clock and the sound stop together and restart together.
    stalled: bool,
    /// Counters for `getVideoPlaybackQuality()`.
    presented: u64,
    dropped: u64,
    last_evict: Option<Instant>,
    present_task: Option<RendererPageMediaElementEventTaskId>,
    clock: Option<PlaybackClock>,
    position: f64,
    at_end: bool,
    drained: bool,
    seek: Option<(f64, u64)>,
    task: Option<RendererPageMediaElementEventTaskId>,
    timer: Option<tokio::task::AbortHandle>,
    play_promises: Vec<v8::Global<v8::PromiseResolver>>,
    last_timeupdate: Option<Instant>,
}

/// A live `MediaStream` shown by an element through `element.srcObject`.
/// The frames come straight from `aries-capture` (camera, screen share, remote
/// WebRTC video), not from the file decoder.
pub(super) struct StreamBinding {
    track: aries_capture::TrackId,
    /// Sequence number of the last frame that was reported to the painter.
    last_seq: std::cell::Cell<u64>,
    /// Whether the element already reports `HAVE_ENOUGH_DATA`.
    ready: std::cell::Cell<bool>,
    /// Picture size last reported to layout.
    size: std::cell::Cell<(u32, u32)>,
}

pub(super) struct FragmentPlayback {
    pub(super) source: v8::Global<v8::Object>,
    pub(super) ranges: Vec<(f64, f64)>,
    pub(super) video_ranges: Vec<(f64, f64)>,
    pub(super) audio_ranges: Vec<(f64, f64)>,
    pub(super) has_video: bool,
    pub(super) audio: Option<AudioPlayback>,
    pub(super) duration: Option<f64>,
    pub(super) waiting: bool,
}

impl FragmentPlayback {
    pub(super) fn update_ranges(&mut self, end_of_stream: bool) {
        self.ranges.clear();
        if self.audio.is_none() {
            self.ranges.extend_from_slice(&self.video_ranges);
        } else if !self.has_video {
            self.ranges.extend_from_slice(&self.audio_ranges);
        } else {
            let end = end_of_stream.then(|| self.end_time());
            let mut video = self.video_ranges.iter().peekable();
            let mut audio = self.audio_ranges.iter().peekable();
            let mut left = video.next();
            let mut right = audio.next();
            while let (Some(&(vs, ve)), Some(&(as_, ae))) = (left, right) {
                let ve = if video.peek().is_none() {
                    end.unwrap_or(ve)
                } else {
                    ve
                };
                let ae = if audio.peek().is_none() {
                    end.unwrap_or(ae)
                } else {
                    ae
                };
                let start = vs.max(as_);
                let end = ve.min(ae);
                if start < end {
                    self.ranges.push((start, end));
                }
                if ve <= ae {
                    left = video.next();
                } else {
                    right = audio.next();
                }
            }
        }
    }

    pub(super) fn end_time(&self) -> f64 {
        self.video_ranges
            .last()
            .map_or(0.0, |(_, end)| *end)
            .max(self.audio_ranges.last().map_or(0.0, |(_, end)| *end))
    }
}

impl VideoPlayback {
    fn new(document: DomHandle, sequence: MediaLoadSequenceId) -> Self {
        Self {
            document,
            sequence,
            worker: None,
            fragment: None,
            file_audio: None,
            network_request: None,
            range_context: None,
            ranged: None,
            range_log: None,
            last_progress: None,
            metadata: None,
            shown: None,
            queue: VecDeque::new(),
            stalled: false,
            presented: 0,
            dropped: 0,
            last_evict: None,
            present_task: None,
            clock: None,
            position: 0.0,
            at_end: false,
            drained: false,
            seek: None,
            task: None,
            timer: None,
            play_promises: Vec::new(),
            last_timeupdate: None,
        }
    }

    /// How many pictures the decoder may run ahead of the clock: a few for
    /// small pictures, fewer for big ones (a 4K RGBA picture is 33 MB) and
    /// for GPU surfaces (the decoder's surface pool is limited).
    fn queue_depth(&self) -> usize {
        let Some(shown) = self.shown.as_ref() else {
            return 3;
        };
        if shown.surface.is_some() {
            // The decoder's surface pool was grown for this many.
            return aries_video::GPU_QUEUE_FRAMES;
        }
        let bytes = (shown.image.width as usize * shown.image.height as usize * 4).max(1);
        (64 * 1024 * 1024 / bytes).clamp(2, 8)
    }

    /// Pictures needed before playback restarts after a stall.
    fn resume_depth(&self) -> usize {
        self.queue_depth().min(3)
    }

    fn duration(&self) -> Option<f64> {
        if let Some(fragment) = &self.fragment {
            return fragment.duration;
        }
        self.metadata.and_then(|metadata| metadata.duration)
    }

    fn current_time(&self) -> f64 {
        let position = self.clock.map_or(self.position, |clock| {
            clock.position + clock.anchor.elapsed().as_secs_f64() * clock.rate
        });
        let mut end = self.duration().unwrap_or(f64::INFINITY);
        if let Some((_, buffered_end)) = self
            .fragment
            .as_ref()
            .and_then(|fragment| fragment.ranges.last())
        {
            end = end.min((*buffered_end).max(self.position));
        }
        position.min(end)
    }

    fn update_clock(&mut self, playing: bool, rate: f64) {
        self.position = self.current_time();
        self.clock = (playing && rate > 0.0).then(|| PlaybackClock {
            anchor: Instant::now(),
            position: self.position,
            rate,
        });
        if let Some(audio) = self.audio() {
            audio.set_clock(
                self.clock
                    .map(|clock| (clock.anchor, clock.position, clock.rate)),
            );
        }
    }

    /// The sound of this element, from a Media Source or from a file.
    pub(super) fn audio(&self) -> Option<&AudioPlayback> {
        self.fragment
            .as_ref()
            .and_then(|fragment| fragment.audio.as_ref())
            .or(self.file_audio.as_ref())
    }
}

impl Drop for VideoPlayback {
    fn drop(&mut self) {
        // Wakes a decoder thread waiting for bytes; later fetches are dropped.
        if let Some(ranged) = &self.ranged {
            ranged.close();
        }
        if let Some(audio) = self.audio() {
            audio.set_clock(None);
        }
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
    }
}

type VideoUpdateSlot = Arc<Mutex<Option<VideoUpdate>>>;
/// How long a picture may be overdue before playback is held.
const STALL_GRACE: f64 = 0.25;
/// How often already-played data is evicted from a Media Source.
const EVICT_INTERVAL: Duration = Duration::from_secs(10);
const UPDATE_KIND: RendererPageMediaElementEventTaskKind =
    RendererPageMediaElementEventTaskKind::VideoUpdate;

pub(super) struct PendingVideoUpdate {
    media: DomHandle,
    sequence: MediaLoadSequenceId,
    slot: VideoUpdateSlot,
}

#[derive(Clone)]
struct VideoUpdateTask {
    target: WindowDocumentTaskTarget,
    id: RendererPageMediaElementEventTaskId,
    sender: RendererPageMediaElementEventSender,
    slot: VideoUpdateSlot,
}

enum VideoUpdate {
    Decode {
        result: anyhow::Result<DecodeResult>,
        seek: Option<u64>,
    },
    Present,
}

impl VideoUpdateTask {
    fn complete(self, update: VideoUpdate) {
        *self.slot.lock() = Some(update);
        let _ = self.sender.send(self.target, self.id, UPDATE_KIND);
    }
}

impl PageScriptHost {
    pub(crate) fn register_video_load(&mut self, media: DomHandle, sequence: MediaLoadSequenceId) {
        let Some(document) = self
            .dom_host()
            .node(media)
            .filter(|node| {
                // <audio> plays through the same decoder; it just never
                // paints its (empty) frames.
                node.as_element().is_some_and(|el| {
                    el.is_html_element("video") || el.is_html_element("audio")
                })
            })
            .and_then(Node::owner_document)
        else {
            return;
        };
        self.video_playbacks
            .insert(media, VideoPlayback::new(document, sequence));
    }

    pub(crate) fn reset_video_playback(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
    ) {
        if let Some(mut video) = self.remove_video_playback(media) {
            video.update_clock(false, 0.0);
            if let Some(fragment) = video.fragment.take() {
                self.detach_media_source(scope, media, fragment.source);
            }
            settle_play_promises(
                scope,
                std::mem::take(&mut video.play_promises),
                Some("AbortError"),
            );
            self.set_media_paused(media, true);
            self.set_media_seeking(media, false);
            self.set_media_current_time(media, 0.0);
            if video.shown.is_some() {
                self.note_video_frame(video.document, true);
            }
        }
    }

    pub(crate) fn reset_adopted_video(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
    ) -> bool {
        if self.video_playbacks.contains_key(&media) && !self.manages_video(media) {
            self.reset_video_playback(scope, media);
            return true;
        }
        false
    }

    pub(crate) fn discard_video_playbacks_for_document(&mut self, document: DomHandle) {
        let media: Vec<_> = self
            .video_playbacks
            .iter()
            .filter_map(|(&media, video)| (video.document == document).then_some(media))
            .collect();
        for media in media {
            self.remove_video_playback(media);
        }
        let streams: Vec<_> = self
            .element_stream_tracks
            .keys()
            .copied()
            .filter(|&media| self.dom_host().node(media).and_then(Node::owner_document) == Some(document))
            .collect();
        for media in streams {
            self.element_stream_tracks.remove(&media);
        }
        self.retire_media_source_urls(document);
    }

    pub(super) fn discard_video_playbacks_for_teardown(&mut self) {
        // Retained document wrappers can keep the host alive past page teardown.
        self.video_playbacks.clear();
        self.media_source_urls.clear();
        self.media_element_events.retain(|pending| {
            !matches!(
                pending.payload(),
                PendingMediaElementEventPayload::VideoUpdate(_)
                    | PendingMediaElementEventPayload::MediaSource(_)
            )
        });
    }

    fn remove_video_playback(&mut self, media: DomHandle) -> Option<VideoPlayback> {
        let mut video = self.video_playbacks.remove(&media)?;
        if let Some(task) = video.task.take() {
            self.media_element_events.remove(task);
        }
        if let Some(task) = video.present_task.take() {
            self.media_element_events.remove(task);
        }
        Some(video)
    }

    pub(super) fn discard_video_update(&mut self, update: PendingVideoUpdate) {
        if self
            .video_playbacks
            .get(&update.media)
            .is_some_and(|video| video.sequence == update.sequence)
        {
            self.remove_video_playback(update.media);
            self.cancel_pending_media_load_sequence_if_matches(update.media, update.sequence);
        }
    }

    fn prepare_video_update(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
        present: bool,
    ) -> Option<VideoUpdateTask> {
        let video = self.video_playbacks.get(&media)?;
        debug_assert!(if present { video.present_task.is_none() } else { video.task.is_none() });
        let slot = VideoUpdateSlot::default();
        let payload = PendingMediaElementEventPayload::VideoUpdate(PendingVideoUpdate {
            media,
            sequence: video.sequence,
            slot: slot.clone(),
        });
        let sender = self.page_media_element_event_sender()?.clone();
        let (target, id) = self.prepare_media_element_event(scope, media, UPDATE_KIND, payload)?;
        let video = self.video_playbacks.get_mut(&media)?;
        if present {
            video.present_task = Some(id);
        } else {
            video.task = Some(id);
        }
        Some(VideoUpdateTask {
            target,
            id,
            sender,
            slot,
        })
    }

    pub(crate) fn start_buffered_video(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
        sequence: MediaLoadSequenceId,
        request: Option<u64>,
        len: usize,
        take_bytes: impl FnOnce() -> Bytes,
    ) -> bool {
        if !self.pending_media_load_sequence_is_current(media, sequence)
            || !self.video_playbacks.get(&media).is_some_and(|video| {
                video.sequence == sequence && video.worker.is_none() && video.task.is_none()
            })
        {
            return false;
        }
        let at_limit = self.video_decoder_limit_reached();
        let Some(task) = self.prepare_video_update(scope, media, false) else {
            return false;
        };
        let video = self.video_playbacks.get_mut(&media).expect("video target");
        video.network_request = request;
        let open = if len > MAX_VIDEO_BYTES || at_limit {
            Err(anyhow::anyhow!("video decode resource limit exceeded"))
        } else {
            let completion = task.clone();
            let audio = AudioPlayback::default();
            video.file_audio = Some(audio.clone());
            VideoWorker::open(take_bytes(), Some(audio), move |result| {
                completion.complete(VideoUpdate::Decode { result, seek: None });
            })
        };
        match open {
            Ok(worker) => video.worker = Some(worker),
            Err(error) => task.complete(VideoUpdate::Decode {
                result: Err(error),
                seek: None,
            }),
        }
        true
    }

    /// The first request of this load asked for a byte range; later ranges
    /// are fetched the same way (see `network_host::media_range`).
    pub(crate) fn set_media_range_context(
        &mut self,
        media: DomHandle,
        sequence: MediaLoadSequenceId,
        context: crate::network_host::MediaRangeContext,
    ) {
        if let Some(video) = self
            .video_playbacks
            .get_mut(&media)
            .filter(|video| video.sequence == sequence)
        {
            video.range_context = Some(context);
        }
    }

    /// Plays a file over HTTP byte ranges: `initial` is the first range,
    /// `len` the file size from `Content-Range`. Returns false when the load
    /// is no longer current or no range context was kept.
    pub(crate) fn start_ranged_video(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
        sequence: MediaLoadSequenceId,
        request: u64,
        len: u64,
        initial: Bytes,
    ) -> bool {
        if !self.pending_media_load_sequence_is_current(media, sequence)
            || !self.video_playbacks.get(&media).is_some_and(|video| {
                video.sequence == sequence
                    && video.worker.is_none()
                    && video.task.is_none()
                    && video.range_context.is_some()
            })
        {
            return false;
        }
        let at_limit = self.video_decoder_limit_reached();
        let Some(task) = self.prepare_video_update(scope, media, false) else {
            return false;
        };
        let video = self.video_playbacks.get_mut(&media).expect("video target");
        video.network_request = Some(request);
        let context = video.range_context.take().expect("range context");
        video.range_log = Some(context.log());
        let open = if at_limit {
            Err(anyhow::anyhow!("video decode resource limit exceeded"))
        } else {
            let resource = context.resource(len, initial);
            video.ranged = Some(resource.clone());
            let completion = task.clone();
            let audio = AudioPlayback::default();
            video.file_audio = Some(audio.clone());
            VideoWorker::open_ranged(resource, Some(audio), move |result| {
                completion.complete(VideoUpdate::Decode { result, seek: None });
            })
        };
        match open {
            Ok(worker) => video.worker = Some(worker),
            Err(error) => task.complete(VideoUpdate::Decode {
                result: Err(error),
                seek: None,
            }),
        }
        true
    }

    pub(super) fn video_decoder_limit_reached(&self) -> bool {
        self.video_playbacks
            .values()
            .filter(|video| video.worker.is_some())
            .count()
            >= 8
    }

    /// The newest picture of the stream bound to `media`, if any.
    fn stream_frame(&self, media: DomHandle) -> Option<Arc<aries_image::RgbaImage>> {
        let binding = self.element_stream_tracks.get(&media)?;
        let track = aries_capture::lookup_track(binding.track)?;
        track.latest_video_frame().map(|(frame, _)| frame)
    }

    /// `element.srcObject = stream` (video track id) or `= null` (`None`).
    /// Painting then shows the capture frames; the audio side is played by the script layer.
    pub(crate) fn set_element_stream_track(&mut self, media: DomHandle, track: Option<aries_capture::TrackId>) {
        let document = self.dom_host().node(media).and_then(Node::owner_document);
        match track {
            Some(track) => {
                self.element_stream_tracks.insert(
                    media,
                    StreamBinding {
                        track,
                        last_seq: std::cell::Cell::new(0),
                        ready: std::cell::Cell::new(false),
                        size: std::cell::Cell::new((0, 0)),
                    },
                );
                let _ = self.set_media_network_state(media, 2);
            }
            None => {
                self.element_stream_tracks.remove(&media);
            }
        }
        if let Some(document) = document {
            self.note_video_frame(document, true);
        }
    }

    /// Called about 30 times a second while an element shows a stream. Reports a
    /// repaint when a new frame arrived and marks the element ready (and playing
    /// when it has `autoplay`) on the first frame. Returns false once the
    /// element no longer shows a stream, which stops the caller's timer.
    pub(crate) fn tick_element_stream(&mut self, media: DomHandle) -> bool {
        // A removed element stops the caller's timer and drops its binding.
        let Some(document) = self.dom_host().node(media).and_then(Node::owner_document) else {
            self.element_stream_tracks.remove(&media);
            return false;
        };
        let Some(binding) = self.element_stream_tracks.get(&media) else {
            return false;
        };
        let Some(track) = aries_capture::lookup_track(binding.track) else {
            return true; // the track ended; the picture stays at the last frame
        };
        let Some((frame, seq)) = track.latest_video_frame() else {
            return true;
        };
        // Upload only when a new frame arrived (or `enabled` flipped).
        if binding.last_seq.get() == seq {
            return true;
        }
        binding.last_seq.set(seq);
        let first = !binding.ready.replace(true);
        let dimensions = (frame.width, frame.height);
        let size_changed = binding.size.replace(dimensions) != dimensions;
        if first {
            let _ = self.set_media_network_state(media, 1);
            let _ = self.set_media_ready_state(media, 4);
            let autoplay = self
                .dom_host()
                .node(media)
                .and_then(Node::as_element)
                .is_some_and(|element| element.attribute("autoplay").is_some());
            if autoplay {
                self.set_media_paused(media, false);
            }
        }
        self.note_video_frame(document, first || size_changed);
        true
    }

    pub(crate) fn video_image(&self, media: DomHandle) -> Option<Arc<aries_image::RgbaImage>> {
        if let Some(frame) = self.stream_frame(media) {
            return Some(frame);
        }
        self.current_video(media)?
            .shown
            .as_ref()
            // A picture that stays on the GPU has only a 1x1 stand-in image;
            // a read-back gives the pixels when the video is not drawn as a layer.
            .map(|frame| {
                if frame.surface.is_some() {
                    frame.cpu_image()
                } else {
                    frame.image.clone()
                }
            })
    }

    /// The shown frame at the stream's own size. Use for script reads
    /// (drawImage, capture); painting uses `video_image`, which may be
    /// converted down to the displayed size.
    pub(crate) fn video_full_image(&self, media: DomHandle) -> Option<Arc<aries_image::RgbaImage>> {
        if let Some(frame) = self.stream_frame(media) {
            return Some(frame);
        }
        self.current_video(media)?
            .shown
            .as_ref()
            .map(|frame| frame.cpu_image())
    }

    /// Reports the video box size in device pixels so a software decoder can
    /// convert frames at that size instead of the stream size. Call after
    /// layout when the box size changes; `(0, 0)` restores full size.
    pub(crate) fn set_video_display_size(&self, media: DomHandle, width: u32, height: u32) {
        if let Some(worker) = self
            .video_playbacks
            .get(&media)
            .and_then(|video| video.worker.as_ref())
        {
            worker.set_output_size(width, height);
        }
    }

    /// After a layout: tells each software video decoder the size its box
    /// shows (device pixels), so frames are converted at that size instead of
    /// the stream size. A video without a box gets its full size back.
    pub(crate) fn sync_video_display_sizes(&self) {
        for (media, video) in &self.video_playbacks {
            let Some(worker) = video.worker.as_ref() else { continue };
            let size = self
                .with_latest_layout_tree_for_document(video.document, |tree| {
                    tree.resize_observer_metrics_for_source(*media)
                })
                .flatten()
                .map(|metrics| metrics.device_pixel_content_box_size)
                .filter(|(width, height)| width.is_finite() && height.is_finite() && *width >= 1.0 && *height >= 1.0)
                .map(|(width, height)| (width.min(16_384.0) as u32, height.min(16_384.0) as u32))
                .unwrap_or((0, 0));
            worker.set_output_size(size.0, size.1);
            // CSS `dynamic-range-limit` of the element (HDR video headroom).
            let limit = self
                .document_layout_state
                .try_borrow()
                .ok()
                .and_then(|layout| layout.element_dynamic_range_limit(video.document, *media))
                .and_then(aries_gpu_layer::DynamicRangeLimit::parse)
                .unwrap_or_default();
            worker.set_range_limit(limit);
        }
    }

    pub(crate) fn video_dimensions(&self, media: DomHandle) -> Option<(u32, u32)> {
        if let Some(frame) = self.stream_frame(media) {
            return Some((frame.width, frame.height));
        }
        let video = self.current_video(media)?;
        if let Some(frame) = &video.shown {
            Some((frame.width, frame.height))
        } else {
            video
                .metadata
                .map(|metadata| (metadata.width, metadata.height))
        }
    }

    pub(crate) fn video_duration(&self, media: DomHandle) -> Option<f64> {
        self.current_video(media)?.duration()
    }

    pub(crate) fn video_buffered(&self, media: DomHandle) -> Vec<(f64, f64)> {
        let Some(video) = self.current_video(media) else {
            return Vec::new();
        };
        if let Some(fragment) = &video.fragment {
            return fragment.ranges.clone();
        }
        // A ranged file: the byte ranges held, mapped to time by position.
        if let Some(ranged) = &video.ranged
            && let Some(duration) = video.duration().filter(|duration| duration.is_finite())
            && !ranged.is_empty()
        {
            let len = ranged.len() as f64;
            return ranged
                .byte_ranges()
                .into_iter()
                .map(|(start, end)| (start as f64 / len * duration, end as f64 / len * duration))
                .collect();
        }
        video
            .duration()
            .map(|duration| vec![(0.0, duration)])
            .unwrap_or_default()
    }

    /// `(total, dropped)` pictures for `getVideoPlaybackQuality()`.
    pub(crate) fn video_frame_counts(&self, media: DomHandle) -> Option<(u64, u64)> {
        let video = self.current_video(media)?;
        Some((video.presented + video.dropped, video.dropped))
    }

    /// Frees Media Source data that played more than 30 s ago, at most once
    /// every `EVICT_INTERVAL`, so long streams never fill the buffer.
    pub(super) fn evict_played_media_source(&mut self, media: DomHandle) {
        let Some(video) = self.video_playbacks.get_mut(&media) else {
            return;
        };
        if video.fragment.is_none()
            || video
                .last_evict
                .is_some_and(|last| last.elapsed() < EVICT_INTERVAL)
        {
            return;
        }
        video.last_evict = Some(Instant::now());
        let before = video.current_time() - 30.0;
        if before > 0.0
            && let Some(worker) = &video.worker
        {
            let tracks = aries_web_mime::MediaSourceTracks::VideoAndAudio;
            if worker
                .remove(tracks, f64::NEG_INFINITY, before, |_| {})
                .is_ok()
                && let Some(fragment) = &mut video.fragment
            {
                // `buffered` must stop reporting what was freed.
                for ranges in [&mut fragment.video_ranges, &mut fragment.audio_ranges] {
                    ranges.retain(|&(_, end)| end > before);
                    for range in ranges.iter_mut() {
                        range.0 = range.0.max(before);
                    }
                }
                fragment.update_ranges(false);
            }
        }
    }

    pub(crate) fn video_current_time(&self, media: DomHandle) -> Option<f64> {
        self.current_video(media).map(VideoPlayback::current_time)
    }

    pub(crate) fn video_ended(&self, media: DomHandle) -> bool {
        self.current_video(media).is_some_and(|video| video.at_end)
    }

    pub(crate) fn manages_video(&self, media: DomHandle) -> bool {
        self.current_video(media).is_some()
    }

    pub(super) fn current_video(&self, media: DomHandle) -> Option<&VideoPlayback> {
        let video = self.video_playbacks.get(&media)?;
        (self.dom_host().node(media).and_then(Node::owner_document) == Some(video.document))
            .then_some(video)
    }

    fn note_video_frame(&self, document: DomHandle, intrinsic_changed: bool) {
        self.image_resources.bump_visual_generation();
        if intrinsic_changed {
            self.note_realtime_document_layout_input_change(document);
        } else {
            self.request_realtime_rendering_opportunity();
        }
    }

    pub(crate) fn wait_for_video_play(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
        resolver: v8::Local<'_, v8::PromiseResolver>,
    ) {
        if let Some(video) = self.video_playbacks.get_mut(&media) {
            video.play_promises.push(v8::Global::new(scope, resolver));
        }
    }

    pub(crate) fn stop_video_clock(&mut self, scope: &mut v8::PinScope<'_, '_>, media: DomHandle) {
        self.cancel_video_timer(media);
        let Some(video) = self.video_playbacks.get_mut(&media) else {
            return;
        };
        video.update_clock(false, 0.0);
        settle_play_promises(
            scope,
            std::mem::take(&mut video.play_promises),
            Some("AbortError"),
        );
    }

    pub(crate) fn fail_video_load(&mut self, scope: &mut v8::PinScope<'_, '_>, media: DomHandle) {
        self.cancel_video_timer(media);
        if let Some(video) = self.video_playbacks.get_mut(&media) {
            video.update_clock(false, 0.0);
            video.worker = None;
            settle_play_promises(
                scope,
                std::mem::take(&mut video.play_promises),
                Some("NotSupportedError"),
            );
            self.set_media_paused(media, true);
        }
    }

    pub(crate) fn update_video_clock(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
    ) {
        if !self.manages_video(media) {
            return;
        }
        self.cancel_video_timer(media);
        let Some(element) = self.dom_host().node(media).and_then(Node::as_element) else {
            return;
        };
        let playing =
            !element.media_paused() && !element.media_seeking() && element.media_ready_state() >= 2;
        let rate = element.media_playback_rate();
        self.update_video_audio_gain(media);
        let Some(video) = self.video_playbacks.get_mut(&media) else {
            return;
        };
        // Out of data only matters once the pictures already decoded are used up.
        let awaiting_data = video
            .fragment
            .as_ref()
            .is_some_and(|fragment| fragment.waiting)
            && video.queue.is_empty();
        video.update_clock(
            playing && video.metadata.is_some() && !awaiting_data && !video.stalled,
            rate,
        );
        self.pump_video(scope, media);
    }

    /// Sends the element's sound to the Web Audio source node fed under
    /// `key` (`createMediaElementSource`) instead of the speakers.
    pub(crate) fn capture_media_audio(&mut self, media: DomHandle, key: String) {
        self.media_audio_capture.insert(media, key);
        self.update_video_audio_gain(media);
    }

    pub(crate) fn update_video_audio_gain(&self, media: DomHandle) {
        let Some(audio) = self.current_video(media).and_then(VideoPlayback::audio) else {
            return;
        };
        // Captured by Web Audio: the sound feeds the graph, not the speakers.
        if let Some(key) = self.media_audio_capture.get(&media) {
            if !audio.is_captured() {
                let key = key.clone();
                audio.set_capture(Some(std::sync::Arc::new(move |rate, channels, samples: &[f32]| {
                    aries_webaudio::feed_pcm(&key, rate, channels, samples);
                })));
            }
        }
        if let Some(element) = self.dom_host().node(media).and_then(Node::as_element) {
            audio.set_gain(if element.media_muted() {
                0.0
            } else {
                element.media_volume() as f32
            });
        }
    }

    pub(crate) fn seek_video(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
        time: f64,
        token: u64,
    ) -> bool {
        if !self.manages_video(media) {
            return false;
        }
        self.cancel_video_timer(media);
        if self
            .dom_host()
            .node(media)
            .and_then(Node::as_element)
            .and_then(|element| element.media_error_code())
            .is_some()
        {
            return false;
        }
        let video = self.video_playbacks.get_mut(&media).expect("video target");
        video.update_clock(false, 0.0);
        video.position = time;
        video.at_end = false;
        video.drained = false;
        video.stalled = false;
        video.queue.clear();
        video.seek = Some((time, token));
        self.pump_video(scope, media);
        true
    }

    fn cancel_video_timer(&mut self, media: DomHandle) {
        if let Some(video) = self.video_playbacks.get_mut(&media)
            && let Some(timer) = video.timer.take()
        {
            timer.abort();
            if let Some(task) = video.present_task.take() {
                self.media_element_events.remove(task);
            }
        }
    }

    /// Keeps the decoder busy and schedules the next presentation. The decoder
    /// runs up to `queue_depth` pictures ahead of the clock; presenting a
    /// picture never waits for the next decode.
    /// Lists the range requests a ranged file finished since the last call in
    /// DevTools' Network panel (one entry per request, with its `206` head).
    fn record_media_range_requests(&mut self, media: DomHandle) {
        let Some(log) = self
            .video_playbacks
            .get(&media)
            .and_then(|video| video.range_log.clone())
        else {
            return;
        };
        for (url, result) in log.take() {
            self.record_get_subresource_network_result_with_initiator(
                log.frame_id.clone(),
                log.document_url.clone(),
                url,
                log.resource_type,
                crate::types::SubresourceRequestInitiatorType::Other,
                &result,
            );
        }
    }

    pub(super) fn pump_video(&mut self, scope: &mut v8::PinScope<'_, '_>, media: DomHandle) {
        self.record_media_range_requests(media);
        let Some(video) = self.video_playbacks.get_mut(&media) else {
            return;
        };
        if video.worker.is_none() {
            return;
        }
        if video.task.is_none() {
            if video.metadata.is_some()
                && let Some((position, token)) = video.seek.take()
            {
                self.request_video_decode(scope, media, DecodeRequest::Seek(position), Some(token));
                return;
            }
            let video = self.video_playbacks.get(&media).expect("video target");
            let mut decode = false;
            if let Some(fragment) = &video.fragment {
                if !fragment.waiting {
                    if video.metadata.is_none() {
                        self.request_video_decode(scope, media, DecodeRequest::NextFrame, None);
                        return;
                    }
                    decode = true;
                }
            } else if video.metadata.is_some() {
                decode = true;
            }
            if decode
                && video.seek.is_none()
                && !video.drained
                && video.queue.len() < video.queue_depth()
            {
                self.request_video_decode(scope, media, DecodeRequest::NextFrame, None);
            }
        }
        let Some(video) = self.video_playbacks.get(&media) else {
            return;
        };
        let Some(clock) = video.clock else { return };
        if video.present_task.is_some() || video.seek.is_some() || video.metadata.is_none() {
            return;
        }
        let deadline = video
            .queue
            .front()
            .map(|frame| frame.timestamp)
            .or_else(|| {
                video.drained.then(|| {
                    video
                        .duration()
                        .or_else(|| {
                            video
                                .shown
                                .as_ref()
                                .map(|frame| frame.timestamp + frame.duration)
                        })
                        .unwrap_or(video.position)
                })
            })
            // Nothing queued: look again soon so a stall is noticed.
            .or_else(|| {
                video
                    .shown
                    .as_ref()
                    .map(|frame| frame.timestamp + frame.duration.max(0.04) + STALL_GRACE)
            });
        if let Some(deadline) = deadline {
            let delay = ((deadline - video.current_time()) / clock.rate).clamp(0.0, 60.0);
            let Some(task) = self.prepare_video_update(scope, media, true) else {
                return;
            };
            let timer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                task.complete(VideoUpdate::Present);
            });
            if let Some(video) = self.video_playbacks.get_mut(&media) {
                video.timer = Some(timer.abort_handle());
            }
        }
    }

    fn request_video_decode(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        media: DomHandle,
        request: DecodeRequest,
        seek: Option<u64>,
    ) {
        let Some(task) = self.prepare_video_update(scope, media, false) else {
            return;
        };
        let video = self.video_playbacks.get(&media).expect("video target");
        let completion = task.clone();
        let result =
            video
                .worker
                .as_ref()
                .expect("video decoder")
                .request(request, move |result| {
                    completion.complete(VideoUpdate::Decode { result, seek });
                });
        if let Err(error) = result {
            task.complete(VideoUpdate::Decode {
                result: Err(error),
                seek,
            });
        }
    }
}

pub(super) fn apply_video_update(
    scope: &mut v8::PinScope<'_, '_>,
    host_ptr: *mut PageScriptHost,
    PendingVideoUpdate {
        media,
        sequence,
        slot,
    }: PendingVideoUpdate,
) -> bool {
    let Some(update) = slot.lock().take() else {
        return false;
    };
    let host = unsafe { &mut *host_ptr };
    if !host
        .current_video(media)
        .is_some_and(|video| video.sequence == sequence)
    {
        host.discard_video_update(PendingVideoUpdate {
            media,
            sequence,
            slot,
        });
        return false;
    }
    let video = host.video_playbacks.get_mut(&media).expect("current video");
    match &update {
        VideoUpdate::Decode { .. } => video.task = None,
        VideoUpdate::Present => {
            video.present_task = None;
            video.timer = None;
        }
    }
    match update {
        VideoUpdate::Decode {
            result: Ok(DecodeResult::Waiting),
            seek,
        } => {
            let mut stalled_now = false;
            if let Some(fragment) = &mut video.fragment {
                fragment.waiting = true;
                // The pictures already decoded still play; hold the clock
                // only when none is left.
                if video.queue.is_empty() && video.seek.is_none() && seek.is_none() {
                    video.update_clock(false, 0.0);
                    stalled_now = !video.stalled && video.metadata.is_some();
                    video.stalled = video.metadata.is_some();
                }
            }
            if stalled_now {
                enter_stall(scope, host_ptr, media);
            }
            if let Some(token) = seek {
                let _ = host.queue_media_seek_completion(scope, media, token);
            }
        }
        VideoUpdate::Decode { result, seek } if video.metadata.is_none() => {
            let network_request = video.network_request;
            let success = match result {
                Ok(DecodeResult::Opened {
                    metadata,
                    first_frame,
                }) => {
                    video.metadata = Some(metadata);
                    let surface = first_frame.surface.clone();
                    video.shown = Some(first_frame);
                    let document = video.document;
                    host.note_video_frame(document, true);
                    host.set_video_layer_surface(media, surface);
                    true
                }
                Ok(DecodeResult::Frame(_) | DecodeResult::Waiting) => false,
                Err(error) => {
                    tracing::debug!(?error, "MP4 video decoder could not open the input");
                    false
                }
            };
            debug_assert!(seek.is_none());
            let followup = if let Some(request) = network_request {
                host.complete_pending_media_load_network_request_if_matches(
                    media, sequence, request, success,
                )
            } else {
                host.complete_pending_media_load_local_resource_if_matches(media, sequence, success)
            };
            queue_media_load_network_terminal_followup(scope, host_ptr, media, sequence, followup);
            if success {
                unsafe { &mut *host_ptr }.pump_video(scope, media);
            }
        }
        VideoUpdate::Decode {
            result: Ok(DecodeResult::Frame(frame)),
            seek,
        } => {
            if let Some(token) = seek {
                if host.dom_host().media_seek_token(media) == Some(token) {
                    if let Some(frame) = frame {
                        if let Some(fragment) = &mut host
                            .video_playbacks
                            .get_mut(&media)
                            .expect("current video")
                            .fragment
                        {
                            fragment.waiting = false;
                        }
                        present_frame(host, media, frame);
                    }
                    let _ = host.queue_media_seek_completion(scope, media, token);
                }
            } else if video.seek.is_none() {
                video.drained = frame.is_none();
                if let Some(frame) = frame {
                    video.queue.push_back(frame);
                }
            }
            let resume = host.video_playbacks.get(&media).is_some_and(|video| {
                video.stalled
                    && !video.queue.is_empty()
                    && (video.queue.len() >= video.resume_depth()
                        || video.drained
                        || video.fragment.as_ref().is_some_and(|fragment| fragment.waiting))
            });
            if resume {
                // Sound and picture restart together, from the held position.
                if let Some(video) = host.video_playbacks.get_mut(&media) {
                    video.stalled = false;
                }
                let _ = host.set_media_ready_state(media, 4);
                host.update_video_clock(scope, media);
                dispatch_text_control_event(scope, host_ptr, media, "canplay");
                dispatch_text_control_event(scope, host_ptr, media, "playing");
            } else {
                host.pump_video(scope, media);
            }
        }
        VideoUpdate::Decode { result, .. } => {
            if let Err(error) = result {
                tracing::debug!(?error, "H.264 video decode failed");
            }
            host.fail_video_load(scope, media);
            host.set_media_error_code(media, Some(3));
            host.set_media_seeking(media, false);
            dispatch_text_control_event(scope, host_ptr, media, "error");
        }
        VideoUpdate::Present => present_video(scope, host_ptr, media),
    }
    true
}

fn present_frame(host: &mut PageScriptHost, media: DomHandle, frame: VideoFrame) {
    let video = host.video_playbacks.get_mut(&media).expect("current video");
    let dimensions = (frame.width, frame.height);
    let resized = video
        .shown
        .as_ref()
        .is_none_or(|shown| (shown.width, shown.height) != dimensions);
    let surface = frame.surface.clone();
    video.shown = Some(frame);
    let document = video.document;
    host.note_video_frame(document, resized);
    host.set_video_layer_surface(media, surface);
}

/// Holds playback because no picture is ready: the clock and the sound
/// stop together, the element drops to `HAVE_CURRENT_DATA` and fires `waiting`.
fn enter_stall(scope: &mut v8::PinScope<'_, '_>, host_ptr: *mut PageScriptHost, media: DomHandle) {
    let host = unsafe { &mut *host_ptr };
    let position = host
        .video_playbacks
        .get(&media)
        .map_or(0.0, |video| video.position);
    host.set_media_current_time(media, position);
    let _ = host.set_media_ready_state(media, 2);
    host.pump_video(scope, media);
    dispatch_text_control_event(scope, host_ptr, media, "waiting");
}

fn present_video(
    scope: &mut v8::PinScope<'_, '_>,
    host_ptr: *mut PageScriptHost,
    media: DomHandle,
) {
    let host = unsafe { &mut *host_ptr };
    let video = host.video_playbacks.get_mut(&media).expect("current video");
    if video.clock.is_none() {
        return;
    }
    let position = video.current_time();
    // Late pictures are dropped, not shown: only the newest one that is
    // already due is presented, so the picture catches up with the sound
    // instead of trailing it.
    let mut due = None;
    while video
        .queue
        .front()
        .is_some_and(|frame| frame.timestamp <= position + 0.001)
    {
        if let Some(late) = due.replace(video.queue.pop_front().expect("queued picture")) {
            drop::<VideoFrame>(late);
            video.dropped += 1;
        }
    }
    // Nothing due, nothing queued and the decoder cannot supply one: hold
    // the clock (and with it the sound) until pictures are ready again.
    if due.is_none() && video.queue.is_empty() && !video.drained {
        let covered = video
            .shown
            .as_ref()
            .map_or(0.0, |frame| frame.timestamp + frame.duration.max(0.04));
        if position > covered + STALL_GRACE && video.metadata.is_some() {
            video.update_clock(false, 0.0);
            video.stalled = true;
            enter_stall(scope, host_ptr, media);
            return;
        }
    }
    if due.is_none()
        && video
            .queue
            .front()
            .is_some_and(|frame| frame.timestamp > position + 0.001)
    {
        host.pump_video(scope, media);
        return;
    }
    let ended = video.drained
        && due.is_none()
        && video.queue.is_empty()
        && video
            .duration()
            .is_none_or(|duration| position + 0.001 >= duration);
    let now = Instant::now();
    let timeupdate = ended
        || video
            .last_timeupdate
            .is_none_or(|last| now - last >= Duration::from_millis(250));
    if timeupdate {
        video.last_timeupdate = Some(now);
    }
    if ended {
        video.update_clock(false, 0.0);
        video.position = video.duration().unwrap_or(position);
        video.at_end = true;
        host.set_media_paused(media, true);
    }
    if let Some(frame) = due {
        if let Some(video) = host.video_playbacks.get_mut(&media) {
            video.presented += 1;
        }
        present_frame(host, media, frame);
    }
    host.evict_played_media_source(media);
    let progress = host.video_playbacks.get_mut(&media).is_some_and(|video| {
        let due = video
            .last_progress
            .is_none_or(|last| last.elapsed() >= Duration::from_millis(350));
        let received = due && video.ranged.as_ref().is_some_and(|ranged| ranged.take_received() > 0);
        if received {
            video.last_progress = Some(Instant::now());
        }
        received
    });
    host.set_media_current_time(media, position);
    host.pump_video(scope, media);
    if timeupdate {
        refresh_media_active_text_track_cues(scope, host_ptr, media);
        dispatch_text_control_event(scope, host_ptr, media, "timeupdate");
    }
    if progress {
        dispatch_text_control_event(scope, host_ptr, media, "progress");
    }
    if ended && unsafe { &*host_ptr }.video_ended(media) {
        dispatch_text_control_event(scope, host_ptr, media, "ended");
    }
}

pub(crate) fn start_video_if_playing(
    scope: &mut v8::PinScope<'_, '_>,
    host_ptr: *mut PageScriptHost,
    media: DomHandle,
) {
    let host = unsafe { &mut *host_ptr };
    let Some(element) = host.dom_host().node(media).and_then(Node::as_element) else {
        return;
    };
    if element.media_paused() || element.media_seeking() || element.media_ready_state() < 2 {
        return;
    }
    let Some(video) = host.video_playbacks.get_mut(&media) else {
        return;
    };
    if video.metadata.is_none() {
        return;
    }
    let already_playing = video.clock.is_some();
    settle_play_promises(scope, std::mem::take(&mut video.play_promises), None);
    host.update_video_clock(scope, media);
    if !already_playing {
        dispatch_text_control_event(scope, host_ptr, media, "playing");
    }
}

fn settle_play_promises(
    scope: &mut v8::PinScope<'_, '_>,
    promises: Vec<v8::Global<v8::PromiseResolver>>,
    error: Option<&str>,
) {
    if promises.is_empty() {
        return;
    }
    let value = if let Some(name) = error {
        crate::native_bridge::abort::dom_exception_value(
            scope,
            "Video playback was interrupted.",
            name,
        )
    } else {
        v8::undefined(scope).into()
    };
    for promise in promises {
        let promise = v8::Local::new(scope, promise);
        if error.is_some() {
            let _ = promise.reject(scope, value);
        } else {
            let _ = promise.resolve(scope, value);
        }
    }
}

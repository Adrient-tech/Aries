//! Media pipelines: sending capture tracks (encode + RTP) and receiving remote
//! tracks (RTP + decode into `aries-capture` tracks).

use crate::av1::Av1Depacketizer;
use crate::codec::{AudioCodec, AudioDecoder, AudioEncoder, VideoSendParameters};
#[cfg(feature = "h264")]
use crate::h264::VideoDecoder;
use crate::video_send::{VideoSendCodec, VideoSender, send_codecs};
use crate::ffmpeg_decode::{FfmpegDecoder, VideoFormat};
use aries_capture::{AudioChunk, MediaKind, Track};
use async_trait::async_trait;
use bytes::Bytes;
use parking_lot::Mutex;
use serde_json::json;
use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use webrtc::media::Sample;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp::codecs::h264::H264Packet;
use webrtc::rtp::codecs::opus::OpusPacket;
use webrtc::rtp::codecs::vp8::Vp8Packet;
use webrtc::rtp::codecs::vp9::Vp9Packet;
use webrtc::rtp::packetizer::Depacketizer;
use webrtc::rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType};
use webrtc::rtp_transceiver::rtp_sender::RTCRtpSender;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::{TrackLocal, TrackLocalContext};
use webrtc::track::track_remote::TrackRemote;

pub const MIME_H264: &str = "video/H264";
pub const MIME_VP8: &str = "video/VP8";
pub const MIME_VP9: &str = "video/VP9";
pub const MIME_AV1: &str = "video/AV1";
pub const MIME_OPUS: &str = "audio/opus";
pub const MIME_PCMU: &str = "audio/PCMU";
pub const MIME_PCMA: &str = "audio/PCMA";

/// Payload types registered with the media engine (`build_api` in lib.rs).
pub const PT_VP8: u8 = 96;
pub const PT_VP9: u8 = 98;
pub const PT_AV1: u8 = 45;
pub const PT_H264: [u8; 2] = [102, 106];

const NO_CODEC: usize = usize::MAX;

/// One outgoing track that can bind to any codec of its kind that the peer
/// accepts (Opus, then PCMU, then PCMA for audio). The first inner track that
/// binds becomes the active one, and the pump encodes for that codec.
pub struct MultiTrack {
    id: String,
    stream_id: String,
    kind: RTPCodecType,
    inners: Vec<(Option<AudioCodec>, Arc<TrackLocalStaticSample>)>,
    /// For video tracks: the codec of each inner track, in the same order.
    video_codecs: Vec<VideoSendCodec>,
    active: AtomicUsize,
}

impl MultiTrack {
    pub fn new(kind: MediaKind, id: String, stream_id: String) -> Arc<Self> {
        let make = |mime: &str| {
            Arc::new(TrackLocalStaticSample::new(
                RTCRtpCodecCapability { mime_type: mime.to_owned(), ..Default::default() },
                id.clone(),
                stream_id.clone(),
            ))
        };
        let video_codecs = if kind == MediaKind::Video { send_codecs() } else { Vec::new() };
        let (rtp_kind, inners) = match kind {
            MediaKind::Video => (
                RTPCodecType::Video,
                video_codecs.iter().map(|codec| (None, make(codec.mime()))).collect(),
            ),
            MediaKind::Audio => (
                RTPCodecType::Audio,
                vec![
                    (Some(AudioCodec::Opus), make(MIME_OPUS)),
                    (Some(AudioCodec::Pcmu), make(MIME_PCMU)),
                    (Some(AudioCodec::Pcma), make(MIME_PCMA)),
                ],
            ),
        };
        Arc::new(Self { id, stream_id, kind: rtp_kind, inners, video_codecs, active: AtomicUsize::new(NO_CODEC) })
    }

    /// The audio codec the peer negotiated, once the track is bound.
    pub fn active_audio_codec(&self) -> Option<AudioCodec> {
        self.inners.get(self.active.load(Ordering::Acquire)).and_then(|(codec, _)| *codec)
    }

    /// The video codec the peer negotiated, once the track is bound.
    pub fn active_video_codec(&self) -> Option<VideoSendCodec> {
        self.video_codecs.get(self.active.load(Ordering::Acquire)).copied()
    }

    pub fn is_bound(&self) -> bool {
        self.active.load(Ordering::Acquire) != NO_CODEC
    }

    async fn write(&self, sample: &Sample) {
        if let Some((_, inner)) = self.inners.get(self.active.load(Ordering::Acquire)) {
            let _ = inner.write_sample(sample).await;
        }
    }
}

#[async_trait]
impl TrackLocal for MultiTrack {
    async fn bind(&self, context: &TrackLocalContext) -> webrtc::error::Result<RTCRtpCodecParameters> {
        for (index, (_, inner)) in self.inners.iter().enumerate() {
            if let Ok(parameters) = inner.bind(context).await {
                self.active.store(index, Ordering::Release);
                return Ok(parameters);
            }
        }
        Err(webrtc::Error::ErrUnsupportedCodec)
    }

    async fn unbind(&self, context: &TrackLocalContext) -> webrtc::error::Result<()> {
        let index = self.active.swap(NO_CODEC, Ordering::AcqRel);
        match self.inners.get(index) {
            Some((_, inner)) => inner.unbind(context).await,
            None => Ok(()),
        }
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn rid(&self) -> Option<&str> {
        None
    }

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn kind(&self) -> RTPCodecType {
        self.kind
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Control block shared by a sender entry and its pump thread.
pub struct SenderControl {
    pub stop: AtomicBool,
    /// Bumped to retire the running pump (`replaceTrack`); a pump runs while it holds the current value.
    pub generation: AtomicU64,
    /// `RTCRtpEncodingParameters.active`.
    pub active: AtomicBool,
    pub keyframe: AtomicBool,
    pub parameters: Mutex<VideoSendParameters>,
}

impl SenderControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            active: AtomicBool::new(true),
            keyframe: AtomicBool::new(false),
            parameters: Mutex::new(VideoSendParameters::default()),
        })
    }
}

/// Reads RTCP for a sender: interceptors need it (NACK, reports), and a
/// picture-loss or full-intra request asks the encoder for a keyframe.
pub async fn read_sender_rtcp(sender: Arc<RTCRtpSender>, control: Arc<SenderControl>) {
    while let Ok((packets, _)) = sender.read_rtcp().await {
        for packet in packets {
            let any = packet.as_any();
            if any.is::<PictureLossIndication>() || any.is::<FullIntraRequest>() {
                control.keyframe.store(true, Ordering::Release);
            }
        }
    }
}

pub fn spawn_pump(
    track: &Arc<Track>,
    local: Arc<MultiTrack>,
    control: Arc<SenderControl>,
    handle: tokio::runtime::Handle,
) {
    let source = Arc::clone(track);
    let generation = control.generation.fetch_add(1, Ordering::AcqRel) + 1;
    let name = format!("aries-rtc-send-{}", source.id());
    let _ = std::thread::Builder::new().name(name).spawn(move || match source.kind() {
        MediaKind::Video => pump_video(&source, &local, &control, generation, &handle),
        MediaKind::Audio => pump_audio(&source, &local, &control, generation, &handle),
    });
}

/// A pump keeps running while its sender is open, its track lives, and no newer pump replaced it.
fn pump_running(control: &SenderControl, generation: u64, track: &Track) -> bool {
    !control.stop.load(Ordering::Acquire)
        && control.generation.load(Ordering::Acquire) == generation
        && !track.is_ended()
}

fn pump_video(
    track: &Arc<Track>,
    local: &Arc<MultiTrack>,
    control: &SenderControl,
    generation: u64,
    handle: &tokio::runtime::Handle,
) {
    let mut applied = *control.parameters.lock();
    let frames = track.subscribe_video();
    let mut last_sent = Instant::now();
    // The sender is built once the peer has chosen a codec, and again if that changes.
    let mut sender: Option<(VideoSendCodec, VideoSender)> = None;
    while pump_running(control, generation, track) {
        let Ok(mut frame) = frames.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        // Encoding slower than capture: skip to the newest frame.
        while let Ok(newer) = frames.try_recv() {
            frame = newer;
        }
        if !control.active.load(Ordering::Acquire) {
            continue;
        }
        let Some(codec) = local.active_video_codec() else { continue };
        if sender.as_ref().is_none_or(|(current, _)| *current != codec) {
            match VideoSender::new(codec, applied) {
                Ok(new_sender) => sender = Some((codec, new_sender)),
                Err(_) => continue,
            }
        }
        let Some((_, encoder)) = sender.as_mut() else { continue };
        let wanted = *control.parameters.lock();
        if wanted.max_bitrate_bps != applied.max_bitrate_bps
            || wanted.max_framerate != applied.max_framerate
            || wanted.scale_down_by != applied.scale_down_by
        {
            encoder.set_parameters(wanted);
            applied = wanted;
        }
        if control.keyframe.swap(false, Ordering::AcqRel) {
            encoder.request_keyframe();
        }
        let since_last = last_sent.elapsed();
        if let Some(rate) = applied.max_framerate
            && rate > 0.0
            && since_last < Duration::from_secs_f32(1.0 / rate)
        {
            continue;
        }
        let frame = track.frame_for_sender(frame);
        let Some(data) = encoder.encode(&frame) else { continue };
        let duration = since_last.clamp(Duration::from_millis(1), Duration::from_millis(500));
        last_sent = Instant::now();
        let sample = Sample { data: Bytes::from(data), duration, ..Default::default() };
        handle.block_on(local.write(&sample));
    }
}

fn pump_audio(
    track: &Arc<Track>,
    local: &Arc<MultiTrack>,
    control: &SenderControl,
    generation: u64,
    handle: &tokio::runtime::Handle,
) {
    let Ok(mut encoder) = AudioEncoder::new() else { return };
    let chunks = track.subscribe_audio();
    while pump_running(control, generation, track) {
        let Ok(chunk) = chunks.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        let Some(codec) = local.active_audio_codec() else { continue };
        if !control.active.load(Ordering::Acquire) {
            continue;
        }
        let chunk = track.chunk_for_sender(chunk);
        for packet in encoder.push(codec, chunk.sample_rate, chunk.channels, &chunk.samples) {
            let sample = Sample { data: Bytes::from(packet), duration: Duration::from_millis(20), ..Default::default() };
            handle.block_on(local.write(&sample));
        }
    }
}

// ----------------------------------------------------------------- receiving

#[derive(PartialEq, Clone, Copy)]
enum Incoming {
    H264,
    Vp8,
    Vp9,
    Av1,
}

fn incoming_from_payload_type(payload_type: u8) -> Option<Incoming> {
    match payload_type {
        PT_VP8 => Some(Incoming::Vp8),
        PT_VP9 => Some(Incoming::Vp9),
        PT_AV1 => Some(Incoming::Av1),
        pt if PT_H264.contains(&pt) => Some(Incoming::H264),
        _ => None,
    }
}

/// Decoders are created when the first packet of a codec arrives.
#[derive(Default)]
struct VideoDecoders {
    #[cfg(feature = "h264")]
    h264: Option<VideoDecoder>,
    vp8: Option<FfmpegDecoder>,
    vp9: Option<FfmpegDecoder>,
    av1: Option<FfmpegDecoder>,
}

impl VideoDecoders {
    fn decode(&mut self, format: Incoming, data: &[u8]) -> Option<aries_image::RgbaImage> {
        match format {
            #[cfg(feature = "h264")]
            Incoming::H264 => {
                if self.h264.is_none() {
                    self.h264 = VideoDecoder::new().ok();
                }
                self.h264.as_mut()?.decode(data)
            }
            #[cfg(not(feature = "h264"))]
            Incoming::H264 => None,
            Incoming::Vp8 => lazy(&mut self.vp8, VideoFormat::Vp8)?.decode(data),
            Incoming::Vp9 => lazy(&mut self.vp9, VideoFormat::Vp9)?.decode(data),
            Incoming::Av1 => lazy(&mut self.av1, VideoFormat::Av1)?.decode(data),
        }
    }
}

fn lazy(slot: &mut Option<FfmpegDecoder>, format: VideoFormat) -> Option<&mut FfmpegDecoder> {
    if slot.is_none() {
        *slot = FfmpegDecoder::new(format).ok();
    }
    slot.as_mut()
}

pub async fn receive_video(pc: Arc<RTCPeerConnection>, remote: Arc<TrackRemote>, capture: Arc<Track>) {
    let mut decoders = VideoDecoders::default();
    let mut h264 = H264Packet::default();
    let mut vp8 = Vp8Packet::default();
    let mut vp9 = Vp9Packet::default();
    let mut av1 = Av1Depacketizer::default();
    let mut unit: Vec<u8> = Vec::new();
    let mut current: Option<Incoming> = None;
    let mut got_frame = false;
    let mut last_pli = Instant::now() - Duration::from_secs(5);

    while let Ok((packet, _)) = remote.read_rtp().await {
        if capture.is_ended() {
            break;
        }
        // Ask for a keyframe until the first picture decodes.
        if !got_frame && last_pli.elapsed() > Duration::from_secs(1) {
            last_pli = Instant::now();
            let pli: Box<dyn webrtc::rtcp::packet::Packet + Send + Sync> =
                Box::new(PictureLossIndication { sender_ssrc: 0, media_ssrc: remote.ssrc() });
            let _ = pc.write_rtcp(&[pli]).await;
        }
        let Some(format) = incoming_from_payload_type(packet.header.payload_type) else {
            continue;
        };
        if current != Some(format) {
            unit.clear();
            av1 = Av1Depacketizer::default();
            current = Some(format);
        }
        match format {
            Incoming::H264 => {
                if let Ok(bytes) = h264.depacketize(&packet.payload) {
                    unit.extend_from_slice(&bytes);
                }
            }
            Incoming::Vp8 => {
                if let Ok(bytes) = vp8.depacketize(&packet.payload) {
                    unit.extend_from_slice(&bytes);
                }
            }
            Incoming::Vp9 => {
                if let Ok(bytes) = vp9.depacketize(&packet.payload) {
                    unit.extend_from_slice(&bytes);
                }
            }
            Incoming::Av1 => av1.push(&packet.payload),
        }
        // The marker bit ends a frame (an access unit for H.264, a temporal unit for AV1).
        if !packet.header.marker {
            continue;
        }
        let frame = if format == Incoming::Av1 { av1.take_unit() } else { std::mem::take(&mut unit) };
        let decoded = tokio::task::block_in_place(|| decoders.decode(format, &frame));
        if let Some(image) = decoded {
            capture.set_settings(image.width, image.height, 0.0);
            capture.push_video(Arc::new(image));
            if !got_frame {
                got_frame = true;
                aries_capture::push_event(json!({ "type": "trackunmute", "trackId": capture.id() }));
            }
        }
    }
    capture.end_from_source();
}

pub async fn receive_audio(remote: Arc<TrackRemote>, capture: Arc<Track>) {
    let Ok(mut decoder) = AudioDecoder::new() else { return };
    let mut opus = OpusPacket::default();
    let mut got_audio = false;
    while let Ok((packet, _)) = remote.read_rtp().await {
        if capture.is_ended() {
            break;
        }
        let Some(codec) = AudioCodec::from_payload_type(packet.header.payload_type) else {
            continue;
        };
        let payload: Bytes = match codec {
            AudioCodec::Opus => match opus.depacketize(&packet.payload) {
                Ok(payload) => payload,
                Err(_) => continue,
            },
            _ => packet.payload.clone(),
        };
        if let Some((sample_rate, samples)) = decoder.decode(codec, &payload) {
            capture.push_audio(AudioChunk { sample_rate, channels: 1, samples: Arc::new(samples) });
            if !got_audio {
                got_audio = true;
                aries_capture::push_event(json!({ "type": "trackunmute", "trackId": capture.id() }));
            }
        }
    }
    capture.end_from_source();
}

//! The single native function behind the WebCodecs script: `native(op, ...args)`.
//! Sessions live in a per-thread table keyed by a small integer the script keeps.
//! Results with several values are packed little-endian into one ArrayBuffer
//! (layouts are documented at each `pack_*` function and read in webcodecs.js).

use aries_video::codecs_api::{
    AudioDecoderConfig, AudioDecoderSession, DecodedAudio, DecodedVideoFrame, EncodedChunk,
    ImageSession, VideoDecoderConfig, VideoDecoderSession, decode_image,
    is_audio_decoder_supported, is_image_type_supported, is_video_decoder_supported,
};
use aries_video::encoder::{
    AudioEncoderConfig, AudioEncoderSession, EncodedAudioOutput, EncodedVideoOutput,
    VideoEncoderConfig, VideoEncoderSession, is_audio_encoder_supported,
    is_video_encoder_supported,
};
use std::{cell::RefCell, collections::HashMap};

enum Session {
    VideoDecoder(VideoDecoderSession),
    AudioDecoder(AudioDecoderSession),
    VideoEncoder(VideoEncoderSession),
    AudioEncoder(AudioEncoderSession),
    /// An opened `ImageDecoder` source with every frame decoded.
    Image(ImageSession),
}

#[derive(Default)]
struct Table {
    next: u32,
    sessions: HashMap<u32, Session>,
}

thread_local! {
    static TABLE: RefCell<Table> = RefCell::new(Table::default());
}

enum Reply {
    Undefined,
    Bool(bool),
    Number(f64),
    Bytes(Vec<u8>),
}

#[derive(Default)]
struct Pack(Vec<u8>);

impl Pack {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }
    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    fn f64(&mut self, value: f64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    /// Length-prefixed bytes.
    fn blob(&mut self, bytes: &[u8]) {
        self.u32(bytes.len() as u32);
        self.0.extend_from_slice(bytes);
    }
}

fn insert(session: Session) -> u32 {
    TABLE.with(|table| {
        let mut table = table.borrow_mut();
        table.next += 1;
        let id = table.next;
        table.sessions.insert(id, session);
        id
    })
}

fn with_session<T>(id: u32, run: impl FnOnce(&mut Session) -> Result<T, String>) -> Result<T, String> {
    TABLE.with(|table| {
        let mut table = table.borrow_mut();
        let session = table
            .sessions
            .get_mut(&id)
            .ok_or_else(|| "codec session is closed".to_owned())?;
        run(session)
    })
}

fn error<E: std::fmt::Display>(error: E) -> String {
    format!("{error:#}")
}

/// Layout: u32 count, then per picture: u32 width, u32 height, f64 timestamp,
/// f64 duration (-1 when unknown), blob rgba.
fn pack_video_frames(frames: Vec<DecodedVideoFrame>) -> Reply {
    let mut pack = Pack::default();
    pack.u32(frames.len() as u32);
    for frame in frames {
        pack.u32(frame.width);
        pack.u32(frame.height);
        pack.f64(frame.timestamp_us as f64);
        pack.f64(frame.duration_us.map_or(-1.0, |value| value as f64));
        pack.blob(&frame.rgba);
    }
    Reply::Bytes(pack.0)
}

/// Layout: u32 count, then per buffer: u32 sampleRate, u32 channels, u32 frames,
/// f64 timestamp, blob of interleaved f32.
fn pack_audio(audio: Vec<DecodedAudio>) -> Reply {
    let mut pack = Pack::default();
    pack.u32(audio.len() as u32);
    for item in audio {
        pack.u32(item.sample_rate);
        pack.u32(item.channels);
        pack.u32(item.frames);
        pack.f64(item.timestamp_us as f64);
        let bytes: Vec<u8> = item.samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        pack.blob(&bytes);
    }
    Reply::Bytes(pack.0)
}

/// Layout: u32 count, then per chunk: f64 timestamp, f64 duration (-1 unknown),
/// u8 key, blob description (empty when none), blob data.
fn pack_video_chunks(chunks: Vec<EncodedVideoOutput>) -> Reply {
    let mut pack = Pack::default();
    pack.u32(chunks.len() as u32);
    for chunk in chunks {
        pack.f64(chunk.timestamp_us as f64);
        pack.f64(chunk.duration_us.map_or(-1.0, |value| value as f64));
        pack.u8(u8::from(chunk.key));
        pack.blob(chunk.description.as_deref().unwrap_or(&[]));
        pack.blob(&chunk.data);
    }
    Reply::Bytes(pack.0)
}

/// Layout: u32 count, then per chunk: f64 timestamp, f64 duration (-1 unknown),
/// blob description (empty when none), blob data.
fn pack_audio_chunks(chunks: Vec<EncodedAudioOutput>) -> Reply {
    let mut pack = Pack::default();
    pack.u32(chunks.len() as u32);
    for chunk in chunks {
        pack.f64(chunk.timestamp_us as f64);
        pack.f64(chunk.duration_us.map_or(-1.0, |value| value as f64));
        pack.blob(chunk.description.as_deref().unwrap_or(&[]));
        pack.blob(&chunk.data);
    }
    Reply::Bytes(pack.0)
}

struct Args<'a, 's, 'i> {
    scope: &'a mut v8::PinScope<'s, 'i>,
    args: &'a v8::FunctionCallbackArguments<'s>,
}

impl<'s> Args<'_, 's, '_> {
    fn value(&self, index: i32) -> v8::Local<'s, v8::Value> {
        self.args.get(index)
    }
    fn text(&mut self, index: i32) -> String {
        self.args.get(index).to_rust_string_lossy(self.scope)
    }
    fn number(&mut self, index: i32) -> f64 {
        self.args.get(index).number_value(self.scope).unwrap_or(0.0)
    }
    fn uint(&mut self, index: i32) -> u32 {
        let value = self.number(index);
        if value.is_finite() && value >= 0.0 { value.min(f64::from(u32::MAX)) as u32 } else { 0 }
    }
    fn flag(&mut self, index: i32) -> bool {
        self.args.get(index).boolean_value(self.scope)
    }
    fn bytes(&mut self, index: i32) -> Result<Vec<u8>, String> {
        aries_v8_util::buffer_source_bytes_from_value(self.scope, self.args.get(index))
            .ok_or_else(|| "expected a buffer".to_owned())
    }
    /// Empty for null/undefined (an absent `description`).
    fn optional_bytes(&mut self, index: i32) -> Vec<u8> {
        if self.value(index).is_null_or_undefined() {
            Vec::new()
        } else {
            self.bytes(index).unwrap_or_default()
        }
    }
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

fn run(args: &mut Args<'_, '_, '_>) -> Result<Reply, String> {
    let op = args.text(0);
    let id = args.uint(1);
    match op.as_str() {
        // ---- support queries (arguments start at index 1)
        "videoDecoderSupported" => Ok(Reply::Bool(is_video_decoder_supported(&args.text(2)))),
        "audioDecoderSupported" => {
            let (codec, rate, channels) = (args.text(2), args.uint(3), args.uint(4));
            Ok(Reply::Bool(is_audio_decoder_supported(&codec, rate, channels)))
        }
        "videoEncoderSupported" => {
            let (codec, width, height) = (args.text(2), args.uint(3), args.uint(4));
            Ok(Reply::Bool(is_video_encoder_supported(&codec, width, height)))
        }
        "audioEncoderSupported" => {
            let (codec, rate, channels) = (args.text(2), args.uint(3), args.uint(4));
            Ok(Reply::Bool(is_audio_encoder_supported(&codec, rate, channels)))
        }
        "imageTypeSupported" => Ok(Reply::Bool(is_image_type_supported(&args.text(2)))),

        // ---- open: (op, codec, ...)
        "videoDecoderOpen" => {
            let config = VideoDecoderConfig {
                codec: args.text(2),
                coded_width: args.uint(3),
                coded_height: args.uint(4),
                description: args.optional_bytes(5),
                optimize_for_latency: args.flag(6),
            };
            let session = VideoDecoderSession::new(&config).map_err(error)?;
            Ok(Reply::Number(f64::from(insert(Session::VideoDecoder(session)))))
        }
        "audioDecoderOpen" => {
            let config = AudioDecoderConfig {
                codec: args.text(2),
                sample_rate: args.uint(3),
                channels: args.uint(4),
                description: args.optional_bytes(5),
            };
            let session = AudioDecoderSession::new(&config).map_err(error)?;
            Ok(Reply::Number(f64::from(insert(Session::AudioDecoder(session)))))
        }
        "videoEncoderOpen" => {
            let bitrate = args.number(5);
            let framerate = args.number(6);
            let config = VideoEncoderConfig {
                codec: args.text(2),
                width: args.uint(3),
                height: args.uint(4),
                bitrate: (bitrate > 0.0).then_some(bitrate as u64),
                framerate: (framerate > 0.0).then_some(framerate),
                realtime: args.flag(7),
                avc_annex_b: args.flag(8),
            };
            let session = VideoEncoderSession::new(&config).map_err(error)?;
            Ok(Reply::Number(f64::from(insert(Session::VideoEncoder(session)))))
        }
        "audioEncoderOpen" => {
            let bitrate = args.number(5);
            let config = AudioEncoderConfig {
                codec: args.text(2),
                sample_rate: args.uint(3),
                channels: args.uint(4),
                bitrate: (bitrate > 0.0).then_some(bitrate as u64),
            };
            let session = AudioEncoderSession::new(&config).map_err(error)?;
            Ok(Reply::Number(f64::from(insert(Session::AudioEncoder(session)))))
        }

        // ---- work: (op, id, ...)
        "videoDecode" => {
            let chunk = EncodedChunk {
                data: args.bytes(2)?,
                timestamp_us: args.number(3) as i64,
                key: args.flag(4),
            };
            with_session(id, |session| match session {
                Session::VideoDecoder(decoder) => {
                    decoder.decode(&chunk).map(pack_video_frames).map_err(error)
                }
                _ => Err("not a video decoder".to_owned()),
            })
        }
        "audioDecode" => {
            let chunk = EncodedChunk {
                data: args.bytes(2)?,
                timestamp_us: args.number(3) as i64,
                key: true,
            };
            with_session(id, |session| match session {
                Session::AudioDecoder(decoder) => decoder.decode(&chunk).map(pack_audio).map_err(error),
                _ => Err("not an audio decoder".to_owned()),
            })
        }
        "videoEncode" => {
            let rgba = args.bytes(2)?;
            let (width, height) = (args.uint(3), args.uint(4));
            let timestamp = args.number(5) as i64;
            let duration = args.number(6);
            let key = args.flag(7);
            with_session(id, |session| match session {
                Session::VideoEncoder(encoder) => encoder
                    .encode(&rgba, width, height, timestamp, (duration >= 0.0).then_some(duration as i64), key)
                    .map(pack_video_chunks)
                    .map_err(error),
                _ => Err("not a video encoder".to_owned()),
            })
        }
        "audioEncode" => {
            let samples = floats(&args.bytes(2)?);
            let (rate, channels) = (args.uint(3), args.uint(4));
            let timestamp = args.number(5) as i64;
            with_session(id, |session| match session {
                Session::AudioEncoder(encoder) => encoder
                    .encode(&samples, rate, channels, timestamp)
                    .map(pack_audio_chunks)
                    .map_err(error),
                _ => Err("not an audio encoder".to_owned()),
            })
        }
        "flush" => with_session(id, |session| match session {
            Session::VideoDecoder(decoder) => decoder.flush().map(pack_video_frames).map_err(error),
            Session::AudioDecoder(decoder) => decoder.flush().map(pack_audio).map_err(error),
            Session::VideoEncoder(encoder) => encoder.flush().map(pack_video_chunks).map_err(error),
            Session::AudioEncoder(encoder) => encoder.flush().map(pack_audio_chunks).map_err(error),
            Session::Image(_) => Ok(Reply::Undefined),
        }),
        "reset" => with_session(id, |session| {
            match session {
                Session::VideoDecoder(decoder) => decoder.reset(),
                Session::AudioDecoder(decoder) => decoder.reset(),
                Session::VideoEncoder(encoder) => encoder.reset().map_err(error)?,
                Session::AudioEncoder(encoder) => encoder.reset().map_err(error)?,
                Session::Image(_) => {}
            }
            Ok(Reply::Undefined)
        }),
        "close" => {
            TABLE.with(|table| table.borrow_mut().sessions.remove(&id));
            Ok(Reply::Undefined)
        }

        // ---- ImageDecoder: (op, id unused, bytes)
        // Layout: u32 width, u32 height, blob mime, blob rgba.
        "imageDecode" => {
            let bytes = args.bytes(2)?;
            let image = decode_image(&bytes).map_err(error)?;
            let mut pack = Pack::default();
            pack.u32(image.width);
            pack.u32(image.height);
            pack.blob(image.mime.as_bytes());
            pack.blob(&image.rgba);
            Ok(Reply::Bytes(pack.0))
        }

        // ---- ImageDecoder with all frames: (op, 0, bytes)
        // Layout: u32 session id, u32 width, u32 height, u32 frameCount,
        // f64 repetitionCount (-1 = forever), u8 animated, blob mime, then per
        // frame f64 timestamp (us), f64 duration (us).
        "imageOpen" => {
            let bytes = args.bytes(2)?;
            let session = ImageSession::open(&bytes).map_err(error)?;
            let mut pack = Pack::default();
            let (width, height, frames) = (session.width(), session.height(), session.frame_count());
            let repetition = session.repetition_count().map_or(-1.0, f64::from);
            let animated = session.is_animated();
            let mime = session.mime();
            let timestamps = session.timestamps_us();
            let durations = session.durations_us();
            let id = insert(Session::Image(session));
            pack.u32(id);
            pack.u32(width);
            pack.u32(height);
            pack.u32(frames as u32);
            pack.f64(repetition);
            pack.u8(u8::from(animated));
            pack.blob(mime.as_bytes());
            for (timestamp, duration) in timestamps.iter().zip(&durations) {
                pack.f64(*timestamp as f64);
                pack.f64(*duration as f64);
            }
            Ok(Reply::Bytes(pack.0))
        }
        // (op, id, frameIndex) -> the frame's RGBA bytes
        "imageFrame" => {
            let index = args.uint(2) as usize;
            with_session(id, |session| match session {
                Session::Image(image) => image
                    .frame_rgba(index)
                    .map(|rgba| Reply::Bytes(rgba.to_vec()))
                    .ok_or_else(|| "frame index out of range".to_owned()),
                _ => Err("not an image decoder".to_owned()),
            })
        }
        other => Err(format!("unknown WebCodecs operation {other}")),
    }
}

pub(super) fn call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let reply = run(&mut Args { scope: &mut *scope, args: &args });
    match reply {
        Ok(Reply::Undefined) => rv.set_undefined(),
        Ok(Reply::Bool(value)) => rv.set_bool(value),
        Ok(Reply::Number(value)) => rv.set_double(value),
        Ok(Reply::Bytes(bytes)) => {
            if let Some(buffer) = aries_v8_util::array_buffer_from_bytes(scope, bytes) {
                rv.set(buffer.into());
            }
        }
        Err(message) => aries_v8_util::throw_error(scope, &message),
    }
}

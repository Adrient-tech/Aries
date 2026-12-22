//! Native side of MediaRecorder: `native(op, id, ...args)`.

use aries_video::recorder::{
    Recorder, RecorderAudio, RecorderConfig, RecorderVideo, is_type_supported,
};
use std::{cell::RefCell, collections::HashMap};

#[derive(Default)]
struct Table {
    next: u32,
    recorders: HashMap<u32, Recorder>,
}

thread_local! {
    static TABLE: RefCell<Table> = RefCell::new(Table::default());
}

enum Reply {
    Undefined,
    Bool(bool),
    Number(f64),
    Text(String),
    Bytes(Vec<u8>),
}

fn with_recorder<T>(
    id: u32,
    run: impl FnOnce(&mut Recorder) -> Result<T, String>,
) -> Result<T, String> {
    TABLE.with(|table| {
        let mut table = table.borrow_mut();
        let recorder = table
            .recorders
            .get_mut(&id)
            .ok_or_else(|| "recorder is closed".to_owned())?;
        run(recorder)
    })
}

fn message<E: std::fmt::Display>(error: E) -> String {
    format!("{error:#}")
}

fn number(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> f64 {
    args.get(index).number_value(scope).unwrap_or(0.0)
}

fn uint(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> u32 {
    let value = number(scope, args, index);
    if value.is_finite() && value > 0.0 { value.min(f64::from(u32::MAX)) as u32 } else { 0 }
}

fn bytes(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    index: i32,
) -> Result<Vec<u8>, String> {
    aries_v8_util::buffer_source_bytes_from_value(scope, args.get(index))
        .ok_or_else(|| "expected a buffer".to_owned())
}

fn run(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
) -> Result<Reply, String> {
    let op = args.get(0).to_rust_string_lossy(scope);
    let id = uint(scope, args, 1);
    match op.as_str() {
        // (op, 0, mimeType)
        "supported" => Ok(Reply::Bool(is_type_supported(&args.get(2).to_rust_string_lossy(scope)))),
        // (op, 0, mime, w, h, fps, videoBits, rate, channels, audioBits);
        // w/h or rate = 0 means that track is absent.
        "open" => {
            let mime_type = args.get(2).to_rust_string_lossy(scope);
            let (width, height) = (uint(scope, args, 3), uint(scope, args, 4));
            let framerate = number(scope, args, 5);
            let video_bits = number(scope, args, 6);
            let (rate, channels) = (uint(scope, args, 7), uint(scope, args, 8));
            let audio_bits = number(scope, args, 9);
            let config = RecorderConfig {
                mime_type,
                video: (width > 0 && height > 0).then_some(RecorderVideo {
                    width,
                    height,
                    framerate: if framerate > 0.0 { framerate } else { 30.0 },
                    bitrate: (video_bits > 0.0).then_some(video_bits as u64),
                }),
                audio: (rate > 0 && channels > 0).then_some(RecorderAudio {
                    sample_rate: rate,
                    channels,
                    bitrate: (audio_bits > 0.0).then_some(audio_bits as u64),
                }),
            };
            let recorder = Recorder::new(&config).map_err(message)?;
            Ok(Reply::Number(TABLE.with(|table| {
                let mut table = table.borrow_mut();
                table.next += 1;
                let id = table.next;
                table.recorders.insert(id, recorder);
                f64::from(id)
            })))
        }
        "mimeType" => with_recorder(id, |recorder| Ok(Reply::Text(recorder.mime_type().to_owned()))),
        // (op, id, rgba, w, h, timestampMicros)
        "pushVideo" => {
            let rgba = bytes(scope, args, 2)?;
            let (width, height) = (uint(scope, args, 3), uint(scope, args, 4));
            let timestamp = number(scope, args, 5) as i64;
            with_recorder(id, |recorder| {
                recorder.push_video(&rgba, width, height, timestamp).map_err(message)?;
                Ok(Reply::Undefined)
            })
        }
        // (op, id, f32 bytes, rate, channels, timestampMicros)
        "pushAudio" => {
            let raw = bytes(scope, args, 2)?;
            let samples: Vec<f32> = raw
                .chunks_exact(4)
                .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                .collect();
            let (rate, channels) = (uint(scope, args, 3), uint(scope, args, 4));
            let timestamp = number(scope, args, 5) as i64;
            with_recorder(id, |recorder| {
                recorder.push_audio(&samples, rate, channels, timestamp).map_err(message)?;
                Ok(Reply::Undefined)
            })
        }
        "take" => with_recorder(id, |recorder| Ok(Reply::Bytes(recorder.take_data()))),
        "finish" => with_recorder(id, |recorder| recorder.finish().map(Reply::Bytes).map_err(message)),
        "close" => {
            TABLE.with(|table| table.borrow_mut().recorders.remove(&id));
            Ok(Reply::Undefined)
        }
        other => Err(format!("unknown MediaRecorder operation {other}")),
    }
}

pub(super) fn call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    match run(scope, &args) {
        Ok(Reply::Undefined) => rv.set_undefined(),
        Ok(Reply::Bool(value)) => rv.set_bool(value),
        Ok(Reply::Number(value)) => rv.set_double(value),
        Ok(Reply::Text(text)) => {
            if let Some(string) = v8::String::new(scope, &text) {
                rv.set(string.into());
            }
        }
        Ok(Reply::Bytes(data)) => {
            if let Some(buffer) = aries_v8_util::array_buffer_from_bytes(scope, data) {
                rv.set(buffer.into());
            }
        }
        Err(message) => aries_v8_util::throw_error(scope, &message),
    }
}

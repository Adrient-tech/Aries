//! Native side of Media Session: `native(op, id, ...args)` over `aries_video::mpris`.

use aries_video::mpris::{
    MediaAction, Playback, SessionMetadata, SessionUpdate, register_session, take_actions,
    unregister_session, update_session,
};

enum Reply {
    Undefined,
    Number(f64),
    Text(String),
}

fn text(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> String {
    args.get(index).to_rust_string_lossy(scope)
}

fn number(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> f64 {
    args.get(index).number_value(scope).unwrap_or(0.0)
}

fn run(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
) -> Result<Reply, String> {
    let op = text(scope, args, 0);
    let id = number(scope, args, 1).max(0.0) as u64;
    match op.as_str() {
        "register" => Ok(Reply::Number(register_session() as f64)),
        "unregister" => {
            unregister_session(id);
            Ok(Reply::Undefined)
        }
        // (op, id, metaMode, title, artist, album, artworkUrl, duration, playback,
        //  position, rate, actionsCsv)
        // metaMode: 0 keep, 1 clear, 2 set. playback: "" keep, none|paused|playing.
        // duration/position < 0 mean unknown/keep, rate 0 keeps. actionsCsv undefined keeps.
        "update" => {
            let mode = number(scope, args, 2) as i32;
            let duration = number(scope, args, 7);
            let playback = text(scope, args, 8);
            let position = number(scope, args, 9);
            let rate = number(scope, args, 10);
            let mut update = SessionUpdate::default();
            match mode {
                1 => update.metadata = Some(None),
                2 => {
                    let artwork = text(scope, args, 6);
                    update.metadata = Some(Some(SessionMetadata {
                        title: text(scope, args, 3),
                        artist: text(scope, args, 4),
                        album: text(scope, args, 5),
                        artwork_url: (!artwork.is_empty()).then_some(artwork),
                        duration_secs: (duration > 0.0).then_some(duration),
                    }));
                }
                _ => {}
            }
            update.playback = match playback.as_str() {
                "none" => Some(Playback::None),
                "paused" => Some(Playback::Paused),
                "playing" => Some(Playback::Playing),
                _ => None,
            };
            update.position_secs = (position >= 0.0).then_some(position);
            update.rate = (rate > 0.0).then_some(rate);
            if !args.get(11).is_null_or_undefined() {
                let csv = text(scope, args, 11);
                update.actions = Some(csv.split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect());
            }
            update_session(id, update);
            Ok(Reply::Undefined)
        }
        // One action per line: "play", "seekby:5.5", "seekto:12".
        "take" => {
            let lines: Vec<String> = take_actions(id)
                .into_iter()
                .map(|action| match action {
                    MediaAction::SeekBy(seconds) => format!("seekby:{seconds}"),
                    MediaAction::SeekTo(seconds) => format!("seekto:{seconds}"),
                    other => other.name().to_owned(),
                })
                .collect();
            Ok(Reply::Text(lines.join("\n")))
        }
        other => Err(format!("unknown MediaSession operation {other}")),
    }
}

pub(super) fn call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    match run(scope, &args) {
        Ok(Reply::Undefined) => rv.set_undefined(),
        Ok(Reply::Number(value)) => rv.set_double(value),
        Ok(Reply::Text(value)) => {
            if let Some(string) = v8::String::new(scope, &value) {
                rv.set(string.into());
            }
        }
        Err(message) => aries_v8_util::throw_error(scope, &message),
    }
}

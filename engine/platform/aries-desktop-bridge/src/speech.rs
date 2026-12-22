//! Speech synthesis through speech-dispatcher, using its SSIP text protocol
//! over the unix socket (`$XDG_RUNTIME_DIR/speech-dispatcher/speechd.sock`, or
//! `$SPEECHD_ADDRESS` of the form `unix_socket:path=/...`).
//!
//! One connection serves all pages. A reader thread splits the stream into
//! command replies (2xx/3xx/4xx, handed to the waiting caller) and event
//! notifications (700-705), which become `speech-*` events for the owner of the
//! utterance. speech-dispatcher gives no word boundaries unless the text is
//! sent with index marks, so `boundary` events are not produced.

use crate::{
    error::{Error, Result},
    events,
    paths::runtime_dir,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{Receiver, Sender, channel},
    },
    time::Duration,
};

struct Connection {
    writer: Mutex<UnixStream>,
    replies: Mutex<Receiver<String>>,
    /// message id -> (owner, utterance ref)
    messages: Arc<Mutex<HashMap<u64, (u64, u64)>>>,
    alive: Arc<std::sync::atomic::AtomicBool>,
    /// Serializes command/reply exchanges.
    command: Mutex<()>,
}

static CONNECTION: Mutex<Option<Arc<Connection>>> = Mutex::new(None);

fn socket_path() -> PathBuf {
    if let Ok(address) = std::env::var("SPEECHD_ADDRESS")
        && let Some(path) = address.strip_prefix("unix_socket:path=")
    {
        return PathBuf::from(path);
    }
    runtime_dir().join("speech-dispatcher").join("speechd.sock")
}

fn connect() -> Result<Arc<Connection>> {
    let mut guard = CONNECTION.lock();
    if let Some(connection) = guard.as_ref()
        && connection.alive.load(std::sync::atomic::Ordering::Relaxed)
    {
        return Ok(connection.clone());
    }
    let path = socket_path();
    let stream = UnixStream::connect(&path).map_err(|error| {
        Error::unavailable(format!("speech-dispatcher is not running ({}: {error})", path.display()))
    })?;
    let reader_stream = stream.try_clone()?;
    let (sender, receiver) = channel::<String>();
    let messages: Arc<Mutex<HashMap<u64, (u64, u64)>>> = Arc::new(Mutex::new(HashMap::new()));
    let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
    {
        let messages = messages.clone();
        let alive = alive.clone();
        std::thread::Builder::new()
            .name("aries-speechd-reader".into())
            .spawn(move || {
                read_loop(reader_stream, sender, messages);
                alive.store(false, std::sync::atomic::Ordering::Relaxed);
            })
            .map_err(|error| Error::failed(error.to_string()))?;
    }
    let connection = Arc::new(Connection {
        writer: Mutex::new(stream),
        replies: Mutex::new(receiver),
        messages,
        alive,
        command: Mutex::new(()),
    });
    exchange(&connection, "SET SELF CLIENT_NAME aries:browser:main")?;
    exchange(&connection, "SET SELF NOTIFICATION ALL on")?;
    *guard = Some(connection.clone());
    Ok(connection)
}

fn is_event_code(code: &str) -> bool {
    matches!(code, "700" | "701" | "702" | "703" | "704" | "705")
}

fn read_loop(stream: UnixStream, replies: Sender<String>, messages: Arc<Mutex<HashMap<u64, (u64, u64)>>>) {
    let mut reader = BufReader::new(stream);
    let mut event_lines: Vec<String> = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let text = line.trim_end_matches(['\r', '\n']).to_owned();
        let code = text.get(0..3).unwrap_or("");
        if is_event_code(code) {
            event_lines.push(text.clone());
            // The last line of a block has a space after the code ("701 BEGIN").
            if text.as_bytes().get(3) == Some(&b' ') {
                handle_event(&event_lines, &messages);
                event_lines.clear();
            }
        } else if replies.send(text).is_err() {
            return;
        }
    }
}

fn handle_event(lines: &[String], messages: &Mutex<HashMap<u64, (u64, u64)>>) {
    let Some(first) = lines.first() else { return };
    let code = &first[0..3];
    let message_id = first.get(4..).and_then(|rest| rest.trim().parse::<u64>().ok());
    let Some(message_id) = message_id else { return };
    let kind = match code {
        "701" => "speech-start",
        "702" => "speech-end",
        "703" => "speech-cancel",
        "704" => "speech-pause",
        "705" => "speech-resume",
        _ => return,
    };
    let target = {
        let mut map = messages.lock();
        if matches!(code, "702" | "703") { map.remove(&message_id) } else { map.get(&message_id).copied() }
    };
    if let Some((owner, reference)) = target {
        events::push(owner, kind, json!({ "ref": reference }));
    }
}

/// Send one command and collect reply lines until the final one ("NNN text").
fn exchange(connection: &Connection, command: &str) -> Result<Vec<String>> {
    let _turn = connection.command.lock();
    let replies = connection.replies.lock();
    while replies.try_recv().is_ok() {}
    {
        let mut writer = connection.writer.lock();
        writer.write_all(command.as_bytes())?;
        writer.write_all(b"\r\n")?;
    }
    read_reply(&replies)
}

fn read_reply(replies: &Receiver<String>) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    loop {
        let line = replies
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::failed("speech-dispatcher did not answer"))?;
        let last = line.as_bytes().get(3) == Some(&b' ');
        lines.push(line.clone());
        if last {
            if line.starts_with('4') || line.starts_with('5') {
                return Err(Error::failed(format!("speech-dispatcher: {line}")));
            }
            return Ok(lines);
        }
    }
}

pub fn available() -> bool {
    socket_path().exists()
}

/// `{ voices: [{ name, lang, variant }] }`
pub fn voices() -> Result<Value> {
    let connection = connect()?;
    let lines = exchange(&connection, "LIST SYNTHESIS_VOICES")?;
    let mut voices = Vec::new();
    for line in lines {
        // "249-name language variant"
        let Some(rest) = line.strip_prefix("249-") else { continue };
        let mut parts = rest.rsplitn(3, ' ');
        let variant = parts.next().unwrap_or("none");
        let language = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        if name.is_empty() {
            continue;
        }
        voices.push(json!({ "name": name, "lang": language, "variant": variant }));
    }
    Ok(json!({ "voices": voices }))
}

/// Web rate 0.1..10 (1 = normal) -> SSIP -100..100.
fn ssip_rate(rate: f64) -> i32 {
    let rate = rate.clamp(0.1, 10.0);
    let value = if rate >= 1.0 { (rate - 1.0) / 9.0 * 100.0 } else { (rate - 1.0) / 0.9 * 100.0 };
    value.round() as i32
}

/// Web pitch 0..2 (1 = normal) -> SSIP -100..100.
fn ssip_pitch(pitch: f64) -> i32 {
    ((pitch.clamp(0.0, 2.0) - 1.0) * 100.0).round() as i32
}

/// Web volume 0..1 -> SSIP -100..100.
fn ssip_volume(volume: f64) -> i32 {
    ((volume.clamp(0.0, 1.0) * 200.0) - 100.0).round() as i32
}

/// `args`: ref, text, lang, voice (name), rate, pitch, volume.
pub fn speak(owner: u64, args: &Value) -> Result<Value> {
    let connection = connect()?;
    let reference = args.get("ref").and_then(Value::as_u64).unwrap_or(0);
    let text = args.get("text").and_then(Value::as_str).unwrap_or("");
    if text.is_empty() {
        return Err(Error::invalid("nothing to speak"));
    }
    let number = |key: &str, default: f64| args.get(key).and_then(Value::as_f64).unwrap_or(default);
    if let Some(lang) = args.get("lang").and_then(Value::as_str).filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        let short = lang.split(['-', '_']).next().unwrap_or(lang);
        exchange(&connection, &format!("SET SELF LANGUAGE {short}"))?;
    }
    if let Some(voice) = args.get("voice").and_then(Value::as_str).filter(|v| !v.is_empty() && !v.contains(['\r', '\n'])) {
        exchange(&connection, &format!("SET SELF SYNTHESIS_VOICE {voice}"))?;
    }
    exchange(&connection, &format!("SET SELF RATE {}", ssip_rate(number("rate", 1.0))))?;
    exchange(&connection, &format!("SET SELF PITCH {}", ssip_pitch(number("pitch", 1.0))))?;
    exchange(&connection, &format!("SET SELF VOLUME {}", ssip_volume(number("volume", 1.0))))?;

    // SPEAK, then the text with dot-stuffing, terminated by a line holding only ".".
    let _turn = connection.command.lock();
    let replies = connection.replies.lock();
    while replies.try_recv().is_ok() {}
    {
        let mut writer = connection.writer.lock();
        writer.write_all(b"SPEAK\r\n")?;
    }
    read_reply(&replies)?; // 230 OK RECEIVING DATA
    {
        let mut writer = connection.writer.lock();
        for line in text.replace("\r\n", "\n").split('\n') {
            if line.starts_with('.') {
                writer.write_all(b".")?;
            }
            writer.write_all(line.as_bytes())?;
            writer.write_all(b"\r\n")?;
        }
        writer.write_all(b".\r\n")?;
    }
    let reply = read_reply(&replies)?;
    // "225-<message id>" precedes "225 OK MESSAGE QUEUED".
    let message_id = reply.iter().find_map(|line| line.strip_prefix("225-").and_then(|id| id.trim().parse::<u64>().ok()));
    if let Some(message_id) = message_id {
        connection.messages.lock().insert(message_id, (owner, reference));
    }
    Ok(json!({ "queued": true }))
}

pub fn cancel() -> Result<Value> {
    let connection = connect()?;
    exchange(&connection, "CANCEL SELF")?;
    Ok(Value::Null)
}

pub fn pause() -> Result<Value> {
    let connection = connect()?;
    exchange(&connection, "PAUSE SELF")?;
    Ok(Value::Null)
}

pub fn resume() -> Result<Value> {
    let connection = connect()?;
    exchange(&connection, "RESUME SELF")?;
    Ok(Value::Null)
}

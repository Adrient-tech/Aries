//! Speech recognition, only when a local model and a recognizer are installed.
//!
//! Nothing is bundled and no audio leaves the machine. [`available`] is true when all of
//! these exist:
//!
//! * a recorder: `arecord` (ALSA) or `parecord` (PulseAudio/PipeWire);
//! * a recognizer and its model, one of
//!   - whisper.cpp: `whisper-cli` (or `whisper-cpp`) in `PATH` and a `ggml-*.bin`
//!     file in `~/.config/aries/models/speech/` (or `$ARIES_SPEECH_MODEL`);
//!   - Vosk: `vosk-transcriber` in `PATH` and a model directory in the same place.
//!
//! Recording runs until `stop` is called or `maxMs` passes (default 15 s), then the
//! whole recording is transcribed once. There are no interim results.
//! Result event: `speech-recognition-result { ref, transcript }`; end: `speech-recognition-end { ref, error? }`.

use crate::{
    error::{Error, Result},
    events,
    paths::{config_dir, runtime_dir, which},
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

enum Engine {
    Whisper { binary: PathBuf, model: PathBuf },
    Vosk { binary: PathBuf, model: PathBuf },
}

fn model_dir() -> PathBuf {
    std::env::var_os("ARIES_SPEECH_MODEL").map(PathBuf::from).unwrap_or_else(|| config_dir().join("models").join("speech"))
}

fn engine() -> Option<Engine> {
    let location = model_dir();
    if location.is_file() {
        let binary = which("whisper-cli").or_else(|| which("whisper-cpp"))?;
        return Some(Engine::Whisper { binary, model: location });
    }
    if location.is_dir() {
        let whisper_model = std::fs::read_dir(&location).ok()?.flatten().map(|e| e.path()).find(|p| {
            p.extension().is_some_and(|e| e == "bin") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("ggml-"))
        });
        if let Some(model) = whisper_model {
            if let Some(binary) = which("whisper-cli").or_else(|| which("whisper-cpp")) {
                return Some(Engine::Whisper { binary, model });
            }
        }
        // A Vosk model directory has an "am" folder inside.
        if location.join("am").is_dir()
            && let Some(binary) = which("vosk-transcriber")
        {
            return Some(Engine::Vosk { binary, model: location });
        }
    }
    None
}

fn recorder() -> Option<(PathBuf, &'static str)> {
    which("arecord").map(|p| (p, "arecord")).or_else(|| which("parecord").map(|p| (p, "parecord")))
}

pub fn available() -> bool {
    engine().is_some() && recorder().is_some()
}

struct Session {
    stop: Arc<AtomicBool>,
}

static SESSIONS: Mutex<Option<HashMap<(u64, u64), Session>>> = Mutex::new(None);

/// `args`: ref, lang, maxMs. Returns at once; the work runs on its own thread.
pub fn start(owner: u64, args: &Value) -> Result<Value> {
    let Some(engine) = engine() else {
        return Err(Error::unavailable(format!(
            "No speech recognition model installed. Put a whisper.cpp ggml model or a Vosk model in {}.",
            model_dir().display()
        )));
    };
    let (recorder, recorder_name) = recorder().ok_or_else(|| Error::unavailable("No audio recorder found (arecord or parecord)."))?;
    let reference = args.get("ref").and_then(Value::as_u64).unwrap_or(0);
    let lang = args.get("lang").and_then(Value::as_str).unwrap_or("en").split(['-', '_']).next().unwrap_or("en").to_owned();
    let max = Duration::from_millis(args.get("maxMs").and_then(Value::as_u64).unwrap_or(15_000).clamp(1_000, 60_000));
    let stop = Arc::new(AtomicBool::new(false));
    SESSIONS.lock().get_or_insert_with(HashMap::new).insert((owner, reference), Session { stop: stop.clone() });

    std::thread::Builder::new()
        .name("aries-speech-recognition".into())
        .spawn(move || {
            let outcome = run(&engine, &recorder, recorder_name, &lang, max, &stop, owner, reference);
            if let Some(sessions) = SESSIONS.lock().as_mut() {
                sessions.remove(&(owner, reference));
            }
            match outcome {
                Ok(transcript) => {
                    if !transcript.is_empty() {
                        events::push(owner, "speech-recognition-result", json!({ "ref": reference, "transcript": transcript }));
                    }
                    events::push(owner, "speech-recognition-end", json!({ "ref": reference }));
                }
                Err(error) => events::push(
                    owner,
                    "speech-recognition-end",
                    json!({ "ref": reference, "error": error.kind.as_str(), "message": error.message }),
                ),
            }
        })
        .map_err(|error| Error::failed(error.to_string()))?;
    Ok(Value::Null)
}

/// Stop recording; the transcript is produced from what was heard so far.
pub fn stop(owner: u64, args: &Value) -> Result<Value> {
    let reference = args.get("ref").and_then(Value::as_u64).unwrap_or(0);
    if let Some(session) = SESSIONS.lock().as_ref().and_then(|s| s.get(&(owner, reference))) {
        session.stop.store(true, Ordering::Relaxed);
    }
    Ok(Value::Null)
}

fn run(engine: &Engine, recorder: &PathBuf, recorder_name: &str, lang: &str, max: Duration, stop: &AtomicBool, owner: u64, reference: u64) -> Result<String> {
    let wav = runtime_dir().join(format!("aries-sr-{}-{owner}-{reference}.wav", std::process::id()));
    let mut command = Command::new(recorder);
    if recorder_name == "arecord" {
        command.args(["-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "wav"]).arg(&wav);
    } else {
        command.args(["--rate=16000", "--channels=1", "--format=s16le", "--file-format=wav"]).arg(&wav);
    }
    let mut child: Child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    events::push(owner, "speech-recognition-start", json!({ "ref": reference }));
    let started = Instant::now();
    while !stop.load(Ordering::Relaxed) && started.elapsed() < max {
        if let Ok(Some(_)) = child.try_wait() {
            break; // the recorder died (no microphone)
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // SIGKILL leaves a WAV header with a wrong length; both recognizers read to EOF.
    let _ = child.kill();
    let _ = child.wait();
    let result = transcribe(engine, &wav, lang);
    let _ = std::fs::remove_file(&wav);
    result
}

fn transcribe(engine: &Engine, wav: &PathBuf, lang: &str) -> Result<String> {
    if !wav.exists() || std::fs::metadata(wav).map(|m| m.len()).unwrap_or(0) < 1024 {
        return Err(Error::failed("No audio was recorded. Check the microphone."));
    }
    let output = match engine {
        Engine::Whisper { binary, model } => Command::new(binary)
            .arg("-m")
            .arg(model)
            .arg("-f")
            .arg(wav)
            .args(["-l", lang, "-nt", "-np"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?,
        Engine::Vosk { binary, model } => Command::new(binary)
            .arg("-m")
            .arg(model)
            .arg("-i")
            .arg(wav)
            .arg("-t")
            .arg("txt")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?,
    };
    if !output.status.success() {
        return Err(Error::failed("The speech recognizer failed"));
    }
    let text = String::from_utf8_lossy(&output.stdout).split_whitespace().collect::<Vec<_>>().join(" ");
    // whisper.cpp prints markers like [BLANK_AUDIO] when it heard nothing.
    if text.starts_with('[') && text.ends_with(']') { Ok(String::new()) } else { Ok(text) }
}

// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Voice dictation, on this device only.
//!
//! Pages and events follow the upstream UI's `voice_*` commands (`voice`,
//! MPL-2.0: take ids, phases, faults, the status shape). the upstream UI's engines are
//! the OS recognizer and hosted models. Aries has neither, so it records
//! with whatever the system has (`arecord`, `parecord` or `pw-record`) and
//! transcribes with a local whisper.cpp when one is installed:
//!
//! * a program named `whisper-cli` or `whisper-cpp` on `PATH`
//!   (or the file in `ARIES_WHISPER_BIN`), and
//! * a `ggml-*.bin` model in the voice folder (or `ARIES_WHISPER_MODEL`).
//!
//! Without both, status lists no engine and a take fails with `no_engine`.
//! Hosted engines (`aries`, `open_ai`, `groq`) are never offered.
//! Live input levels and partial text are not produced.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};

const MAX_TAKE: Duration = Duration::from_secs(120);
const TRANSCRIBE_LIMIT: Duration = Duration::from_secs(180);
const RECORDERS: [&str; 3] = ["arecord", "parecord", "pw-record"];
const WHISPER: [&str; 2] = ["whisper-cli", "whisper-cpp"];

/// Delivers an event (name, payload) to the pages.
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

struct Active {
    take: u64,
    request: String,
    child: Child,
    wav: PathBuf,
}

#[derive(Default)]
struct State {
    take: u64,
    active: Option<Active>,
    transcribing: bool,
    chosen: Option<String>,
    language: Option<String>,
}

/// The dictation engine.
pub struct Voice {
    dir: PathBuf,
    state: Arc<Mutex<State>>,
    emit: Emit,
}

fn on_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).map(|d| d.join(program)).find(|p| p.is_file())
}

fn recorder() -> Option<(&'static str, PathBuf)> {
    RECORDERS.iter().find_map(|name| on_path(name).map(|p| (*name, p)))
}

fn whisper_binary() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("ARIES_WHISPER_BIN") {
        let path = PathBuf::from(custom);
        return path.is_file().then_some(path);
    }
    WHISPER.iter().find_map(|n| on_path(n))
}

fn whisper_model(dir: &Path) -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("ARIES_WHISPER_MODEL") {
        let path = PathBuf::from(custom);
        return path.is_file().then_some(path);
    }
    let mut models: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "bin")
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("ggml-"))
        })
        .collect();
    models.sort();
    models.into_iter().next()
}

/// The system language as `en-US`, from the locale variables.
fn system_language() -> Option<String> {
    let raw = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))?;
    let base = raw.split(['.', '@']).next()?.replace('_', "-");
    (base != "C" && base != "POSIX" && !base.is_empty()).then_some(base)
}

fn fault_text(fault: &str) -> Value {
    json!(fault)
}

impl Voice {
    /// `dir` holds the whisper model, the saved choices and take files.
    pub fn new(dir: PathBuf, emit: Emit) -> Self {
        let mut state = State::default();
        if let Some(prefs) = std::fs::read_to_string(dir.join("prefs.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            state.chosen = prefs["engine"].as_str().map(str::to_owned);
            state.language = prefs["language"].as_str().map(str::to_owned);
        }
        // Takes left by a crash are not wanted.
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with("take-") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        Self { dir, state: Arc::new(Mutex::new(state)), emit }
    }

    fn available(&self) -> bool {
        whisper_binary().is_some() && whisper_model(&self.dir).is_some()
    }

    fn save_prefs(&self, state: &State) {
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.dir.join("prefs.json"), json!({ "engine": state.chosen, "language": state.language }).to_string());
    }

    /// `voice_status`.
    pub fn status(&self) -> Value {
        let state = self.state.lock();
        let ready = self.available();
        let system = system_language();
        let language = state.language.clone();
        let effective_language = language.clone().or_else(|| system.clone());
        json!({
            "version": 1,
            "engines": if ready { json!(["on_device"]) } else { json!([]) },
            "chosen": state.chosen.as_deref().filter(|c| *c == "on_device"),
            "effective": if ready { json!("on_device") } else { Value::Null },
            "language": language,
            "languages": system.into_iter().collect::<Vec<_>>(),
            // Whisper reads most languages; the model decides, so any chosen one is reported as usable.
            "on_device": if ready { json!(effective_language.unwrap_or_else(|| "en".to_owned())) } else { Value::Null },
            "microphone": if recorder().is_some() { "granted" } else { "denied" },
        })
    }

    /// `voice_choose_engine`.
    pub fn choose_engine(&self, engine: Option<&str>) -> Value {
        {
            let mut state = self.state.lock();
            state.chosen = engine.filter(|e| *e == "on_device").map(str::to_owned);
            self.save_prefs(&state);
        }
        self.status()
    }

    /// `voice_choose_language`.
    pub fn choose_language(&self, language: Option<&str>) -> Value {
        {
            let mut state = self.state.lock();
            state.language = language.filter(|l| !l.is_empty() && l.len() <= 35 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).map(str::to_owned);
            self.save_prefs(&state);
        }
        self.status()
    }

    fn changed(&self, take: u64, request: &str, phase: &str, text: Option<&str>, fault: Option<&str>) {
        (self.emit)(
            "aries:voice-changed",
            json!({ "take": take, "request": request, "phase": phase, "engine": "on_device",
                    "partial": null, "text": text, "fault": fault.map(fault_text) }),
        );
    }

    /// `voice_start`.
    pub fn start(&self, request: &str) -> Value {
        let refuse = |fault: &str| json!({ "take": null, "engine": null, "fault": fault });
        if request.is_empty() || request.len() > 128 {
            return refuse("unavailable");
        }
        let mut state = self.state.lock();
        if state.active.is_some() || state.transcribing {
            return refuse("busy");
        }
        if !self.available() {
            return refuse("no_engine");
        }
        let Some((name, path)) = recorder() else { return refuse("no_microphone") };
        if std::fs::create_dir_all(&self.dir).is_err() {
            return refuse("unavailable");
        }
        state.take += 1;
        let take = state.take;
        let wav = self.dir.join(format!("take-{take}.wav"));
        let mut command = Command::new(path);
        match name {
            "arecord" => command.args(["-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "wav"]).arg(&wav),
            "parecord" => command.args(["--file-format=wav", "--rate=16000", "--channels=1"]).arg(&wav),
            _ => command.args(["--rate", "16000", "--channels", "1"]).arg(&wav),
        };
        let Ok(child) = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
            return refuse("no_microphone");
        };
        state.active = Some(Active { take, request: request.to_owned(), child, wav });
        drop(state);
        self.changed(take, request, "listening", None, None);
        // A take ends by itself after the time limit.
        let (shared, emit, dir) = (self.state.clone(), self.emit.clone(), self.dir.clone());
        std::thread::spawn(move || {
            std::thread::sleep(MAX_TAKE);
            let still = shared.lock().active.as_ref().is_some_and(|a| a.take == take);
            if still {
                let voice = Voice { dir, state: shared, emit };
                voice.stop(take);
            }
        });
        json!({ "take": take, "engine": "on_device", "fault": null })
    }

    /// `voice_stop`: ends the recording and transcribes it in the background.
    pub fn stop(&self, take: u64) -> bool {
        let active = {
            let mut state = self.state.lock();
            if state.active.as_ref().is_none_or(|a| a.take != take) {
                return false;
            }
            state.transcribing = true;
            state.active.take()
        };
        let Some(mut active) = active else { return false };
        // SIGINT lets the recorder finish the WAV header.
        let _ = Command::new("kill").args(["-INT", &active.child.id().to_string()]).status();
        let (state, emit, dir) = (self.state.clone(), self.emit.clone(), self.dir.clone());
        let language = {
            let s = state.lock();
            s.language.clone().or_else(system_language)
        };
        self.changed(take, &active.request, "transcribing", None, None);
        std::thread::spawn(move || {
            let waited = Instant::now();
            while active.child.try_wait().ok().flatten().is_none() {
                if waited.elapsed() > Duration::from_secs(3) {
                    let _ = active.child.kill();
                    let _ = active.child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let voice = Voice { dir: dir.clone(), state: state.clone(), emit };
            let outcome = voice.transcribe(&active.wav, language.as_deref());
            let _ = std::fs::remove_file(&active.wav);
            state.lock().transcribing = false;
            match outcome {
                Ok(text) => voice.changed(take, &active.request, "done", Some(&text), None),
                Err(fault) => voice.changed(take, &active.request, "failed", None, Some(fault)),
            }
        });
        true
    }

    fn transcribe(&self, wav: &Path, language: Option<&str>) -> Result<String, &'static str> {
        let (Some(binary), Some(model)) = (whisper_binary(), whisper_model(&self.dir)) else { return Err("no_engine") };
        if std::fs::metadata(wav).map_or(true, |m| m.len() < 1000) {
            return Err("invalid_audio");
        }
        let lang = language.and_then(|l| l.split('-').next()).filter(|l| !l.is_empty()).unwrap_or("auto");
        let mut child = Command::new(binary)
            .args(["-m"])
            .arg(model)
            .arg("-f")
            .arg(wav)
            .args(["-nt", "-np", "-l", lang])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "unavailable")?;
        let mut stdout = child.stdout.take().ok_or("unavailable")?;
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
            text
        });
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let text = reader.join().unwrap_or_default();
                    if !status.success() {
                        return Err("unavailable");
                    }
                    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    return if text.is_empty() { Err("invalid_audio") } else { Ok(text) };
                }
                Ok(None) if started.elapsed() > TRANSCRIBE_LIMIT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("too_long");
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => return Err("unavailable"),
            }
        }
    }

    /// `voice_cancel`: drops the take for `request` (or `take`) without transcribing.
    pub fn cancel(&self, request: &str, take: Option<u64>) -> bool {
        let active = {
            let mut state = self.state.lock();
            let matches = state.active.as_ref().is_some_and(|a| a.request == request && take.is_none_or(|t| t == a.take));
            if !matches {
                return false;
            }
            state.active.take()
        };
        let Some(mut active) = active else { return false };
        let _ = active.child.kill();
        let _ = active.child.wait();
        let _ = std::fs::remove_file(&active.wav);
        self.changed(active.take, &active.request, "cancelled", None, None);
        true
    }
}

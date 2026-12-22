//! Crash reports and session logs.
//!
//! Every run writes `~/.cache/aries/logs/session-<time>.log` with stderr-style
//! messages. A panic writes `crash-<time>.log` with the message, the thread,
//! the source location and a backtrace, then lets the process exit. Only the
//! newest 20 files of each kind are kept.

use std::{
    backtrace::Backtrace,
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const KEEP: usize = 20;

static SESSION: OnceLock<Mutex<File>> = OnceLock::new();

pub fn log_dir() -> PathBuf {
    crate::settings::cache_dir().join("logs")
}

fn stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{secs}")
}

fn prune(prefix: &str) {
    let Ok(entries) = fs::read_dir(log_dir()) else {
        return;
    };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .collect();
    files.sort_by_key(|e| e.file_name());
    while files.len() > KEEP {
        let _ = fs::remove_file(files.remove(0).path());
    }
}

/// Writes one line to the session log and to stderr.
pub fn log(message: impl AsRef<str>) {
    let message = message.as_ref();
    eprintln!("{message}");
    if let Some(file) = SESSION.get()
        && let Ok(mut file) = file.lock()
    {
        let _ = writeln!(file, "[{}] {message}", stamp());
    }
}

pub fn install() {
    let dir = log_dir();
    let _ = fs::create_dir_all(&dir);
    prune("session-");
    prune("crash-");
    if let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("session-{}.log", stamp())))
    {
        let _ = SESSION.set(Mutex::new(file));
    }
    log(format!(
        "Aries {} started, pid {}, profile {}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        if cfg!(debug_assertions) { "dev" } else { "release" }
    ));

    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let location = info
            .location()
            .map_or_else(|| "unknown".to_owned(), |l| format!("{}:{}", l.file(), l.line()));
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-text panic".to_owned());
        let report = format!(
            "Aries crash\nversion: {}\nthread: {name}\nlocation: {location}\nmessage: {message}\n\nbacktrace:\n{}\n",
            env!("CARGO_PKG_VERSION"),
            Backtrace::force_capture()
        );
        let path = log_dir().join(format!("crash-{}.log", stamp()));
        let _ = fs::write(&path, &report);
        log(format!("CRASH in thread {name} at {location}: {message}"));
        log(format!("Crash report saved to {}", path.display()));
        previous(info);
    }));
}

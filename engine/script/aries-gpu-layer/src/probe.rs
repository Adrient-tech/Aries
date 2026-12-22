//! Start-up probe for the EGL dmabuf paths (zero-copy WebGL and video).
//!
//! The paths share GPU memory between a GL driver and the window's Vulkan
//! device. When that goes wrong, Mesa aborts the whole process from its own
//! thread (coredump of 2026-12-09 12:22), so the test cannot run in the
//! browser process. The probe runs in a child process
//! (`aries --aries-helper=gpu-probe`, which calls `aries_webgl::probe::run`):
//! it imports a dmabuf into EGL, renders into it, waits on the native fence
//! and checks the pixels through Vulkan. A child that exits 0 turns the paths
//! on; any other result (error, signal, timeout) leaves them off. The browser
//! keeps working on the copy path in every case.

use std::{
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    time::{Duration, Instant},
};

const PENDING: u8 = 0;
const PASSED: u8 = 1;
const FAILED: u8 = 2;

static STARTED: AtomicBool = AtomicBool::new(false);
static RESULT: AtomicU8 = AtomicU8::new(PENDING);

/// Longest the child may run before it is killed and counted as failed.
const TIMEOUT: Duration = Duration::from_secs(20);

/// True once a probe has passed in this run.
pub fn passed() -> bool {
    RESULT.load(Ordering::Acquire) == PASSED
}

/// True when the probe finished and failed (or was killed).
pub fn failed() -> bool {
    RESULT.load(Ordering::Acquire) == FAILED
}

/// Start the probe on a background thread. Does nothing when
/// `ARIES_GPU_LAYERS` already forces the paths on or off, when device sharing
/// is off, or when a probe was started before. Call once, early in `main`.
pub fn start() {
    if crate::layers_flag().is_some() || !crate::enabled() {
        return;
    }
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("gpu-probe".to_owned()).spawn(|| {
        let result = if run_child() { PASSED } else { FAILED };
        RESULT.store(result, Ordering::Release);
    });
    if spawned.is_err() {
        RESULT.store(FAILED, Ordering::Release);
    }
}

fn run_child() -> bool {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("Aries: GPU interop probe: no executable path, zero-copy WebGL/video stay off");
        return false;
    };
    let started = Instant::now();
    let child = Command::new(exe)
        .arg("--aries-helper=gpu-probe")
        // The child runs the real paths, which need the flag.
        .env("ARIES_GPU_LAYERS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        eprintln!("Aries: GPU interop probe could not start, zero-copy WebGL/video stay off");
        return false;
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break None,
        }
    };
    let mut message = String::new();
    if let Some(stderr) = child.stderr.as_mut() {
        let _ = stderr.take(4096).read_to_string(&mut message);
    }
    let message = message.trim();
    match status {
        Some(status) if status.success() => {
            eprintln!(
                "Aries: GPU interop probe passed in {} ms: zero-copy WebGL and video on",
                started.elapsed().as_millis()
            );
            true
        }
        Some(status) => {
            let how = match status.signal() {
                Some(signal) => format!("killed by signal {signal}"),
                None => format!("exit {}", status.code().unwrap_or(-1)),
            };
            eprintln!("Aries: GPU interop probe failed ({how}: {message}), WebGL/video keep the copy path");
            false
        }
        None => {
            eprintln!("Aries: GPU interop probe timed out, WebGL/video keep the copy path");
            false
        }
    }
}

//! Process-wide V8 initialization shared by Aries V8 users.
//!
//! V8 platform initialization is process-global. Keep the `Once` boundary
//! here so production and tests do not each grow their own init guards.

use std::sync::Once;

pub mod background_compile;
pub mod code_cache;
pub mod startup_snapshot;

/// Compile-time and start-up flags applied before the caller's own flags (so a
/// caller can still override them).
///
/// - `--lazy`: functions are compiled when first called, not when parsed.
/// - `--lazy-feedback-allocation`: type feedback memory is allocated after a
///   function has run a few times, which keeps cold code cheap.
/// - `--concurrent-sparkplug`: baseline compilation runs on V8 worker threads.
/// - `--parallel-compile-tasks-for-lazy` / `--parallel-compile-tasks-for-eager-toplevel`:
///   finalize and compile functions on background tasks.
///
/// `ARIES_V8_PERF_FLAGS=0` turns this set off. A flag name that this V8 build
/// does not know is reported by V8 on stderr and ignored; check the first
/// run's stderr after a V8 upgrade.
pub const COMPILE_PERFORMANCE_FLAGS: &str = "--lazy --lazy-feedback-allocation \
     --concurrent-sparkplug --parallel-compile-tasks-for-lazy \
     --parallel-compile-tasks-for-eager-toplevel";

static V8_INIT: Once = Once::new();
static EFFECTIVE_FLAGS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The V8 flag string applied at initialization (empty before it ran). A
/// startup snapshot is only valid for the same flags.
pub fn effective_flags() -> &'static str {
    EFFECTIVE_FLAGS.get().map(String::as_str).unwrap_or("")
}

pub fn ensure_v8_initialized(create_platform: impl FnOnce() -> v8::SharedRef<v8::Platform>) {
    ensure_v8_initialized_with_flags(None, create_platform);
}

/// Initialize V8 for the current process.
///
/// V8 process-global initialization can run only once. The first caller wins:
/// later calls with different flags or platform factories are ignored by the
/// `Once` guard.
pub fn ensure_v8_initialized_with_flags(
    flags: Option<&'static str>,
    create_platform: impl FnOnce() -> v8::SharedRef<v8::Platform>,
) {
    V8_INIT.call_once(|| {
        // Intl (number and date formats) must use the same language the page
        // sees in navigator.language ("en-US" by default in
        // aries-browser-profile). Without this V8 picks the system locale
        // (for example en_IN), and the two disagree, which bot checks use.
        v8::icu::set_default_locale("en-US");
        let mut applied = String::new();
        if !matches!(std::env::var("ARIES_V8_PERF_FLAGS").as_deref(), Ok("0")) {
            v8::V8::set_flags_from_string(COMPILE_PERFORMANCE_FLAGS);
            applied.push_str(COMPILE_PERFORMANCE_FLAGS);
        }
        if let Some(flags) = flags {
            applied.push(' ');
            applied.push_str(flags);
        }
        let _ = EFFECTIVE_FLAGS.set(applied);
        if let Some(flags) = flags {
            v8::V8::set_flags_from_string(flags);
        }
        // OHOS shell processes and iPhoneOS devices run Wasm through DrumBrake.
        #[cfg(any(
            target_env = "ohos",
            all(target_os = "ios", target_arch = "aarch64", target_abi = "")
        ))]
        v8::V8::set_flags_from_string("--jitless --wasm-jitless");
        let platform = create_platform();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

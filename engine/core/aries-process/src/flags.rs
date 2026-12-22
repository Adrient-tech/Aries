//! Switches for the process model. The helpers are ON by default, like in
//! other multi-process browsers: renderer per site, network service with the
//! fetch service, image and media decode helpers.
//!
//! - `ARIES_NO_PROCESSES=1` is the kill switch: every helper off, the
//!   single-process behaviour.
//! - Each helper has its own switch, `=0` turns it off:
//!   `ARIES_PROCESS_PER_SITE`, `ARIES_NET_PROCESS` (`1` = socket broker only,
//!   `2` or unset = broker plus fetch service), `ARIES_DECODE_PROCESS`.
//! - After repeated failures a helper turns itself off for the rest of the run
//!   (see `RpcHelper`, the fetch client and the renderer fallback in the browser).

fn on(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value == "1")
}

/// Value of a switch that is on unless set to `0`, `off`, `false` or `no`.
fn default_on(name: &str) -> bool {
    match std::env::var_os(name) {
        None => true,
        Some(value) => {
            let value = value.to_string_lossy().to_ascii_lowercase();
            !matches!(value.as_str(), "0" | "off" | "false" | "no")
        }
    }
}

/// Kill switch: no helper or renderer processes at all.
pub fn killed() -> bool {
    on("ARIES_NO_PROCESSES")
}

/// An X11 display or PulseAudio server reached over TCP needs direct TCP
/// access in the browser, which the network broker forbids.
fn display_over_tcp() -> bool {
    std::env::var("DISPLAY")
        .ok()
        .is_some_and(|display| !display.is_empty() && !display.starts_with(':') && !display.starts_with("unix:"))
        || std::env::var_os("PULSE_SERVER").is_some_and(|server| server.to_string_lossy().contains("tcp:"))
}

/// Network helper process: socket broker for every TCP connection. On unless
/// `ARIES_NET_PROCESS=0`; `1` and `2` (and unset) turn it on. Stays off when the
/// display or sound server is reached over TCP.
pub fn net_process() -> bool {
    !killed() && default_on("ARIES_NET_PROCESS") && !display_over_tcp()
}

/// The full fetch service: page processes send their requests to a network
/// helper instead of running HTTP themselves. On unless `ARIES_NET_PROCESS` is
/// `0` or `1` (broker only).
pub fn fetch_service() -> bool {
    net_process()
        && std::env::var_os("ARIES_NET_PROCESS").is_none_or(|value| value != "1")
        && !fetch_service_failed()
}

static FETCH_SERVICE_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called by the fetch client when its helper failed too often: later
/// requests run in process (the broker still carries the traffic).
pub fn mark_fetch_service_failed() {
    FETCH_SERVICE_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn fetch_service_failed() -> bool {
    FETCH_SERVICE_FAILED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Image and media decode helper processes. On unless `ARIES_DECODE_PROCESS=0`.
pub fn decode_process() -> bool {
    !killed() && default_on("ARIES_DECODE_PROCESS")
}

/// Audio and video decode helper. On unless `ARIES_MEDIA_PROCESS=0` or the
/// decode helpers are off. (A helper has no GPU, so hardware video decode is
/// off while it runs.)
pub fn media_process() -> bool {
    decode_process() && default_on("ARIES_MEDIA_PROCESS")
}

/// One renderer process per tab and site. On unless `ARIES_PROCESS_PER_SITE=0`.
pub fn process_per_site() -> bool {
    !killed() && default_on("ARIES_PROCESS_PER_SITE")
}

/// True when `ARIES_PROCESS_PER_SITE` is set at all, so the environment (not
/// the saved setting) decides.
pub fn process_per_site_forced() -> bool {
    std::env::var_os("ARIES_PROCESS_PER_SITE").is_some()
}

static RENDERER_FAILURES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Renderer start failures in a row before the browser runs pages in process.
pub const RENDERER_FAILURE_LIMIT: u32 = 3;

/// A renderer process failed to start or died before showing a page.
/// Returns true once the limit is reached.
pub fn note_renderer_failure() -> bool {
    RENDERER_FAILURES.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 >= RENDERER_FAILURE_LIMIT
}

/// A renderer showed a page: the failure count starts again.
pub fn note_renderer_healthy() {
    RENDERER_FAILURES.store(0, std::sync::atomic::Ordering::SeqCst);
}

/// Renderers failed too often: new tabs run pages in the browser process.
pub fn renderers_given_up() -> bool {
    RENDERER_FAILURES.load(std::sync::atomic::Ordering::SeqCst) >= RENDERER_FAILURE_LIMIT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_counter_gives_up_after_the_limit_and_resets() {
        note_renderer_healthy();
        assert!(!renderers_given_up());
        for _ in 0..RENDERER_FAILURE_LIMIT - 1 {
            assert!(!note_renderer_failure());
        }
        assert!(note_renderer_failure());
        assert!(renderers_given_up());
        note_renderer_healthy();
        assert!(!renderers_given_up());
    }
}

//! Network quality estimate for `navigator.connection` (`downlink`, `rtt`,
//! `effectiveType`), measured from this process's own transfers.
//!
//! Each finished HTTP response reports its body size, the time to its
//! first byte and the total time. Small responses (< 32 KiB) mostly measure
//! the round trip; large ones (>= 64 KiB) the throughput. Both are smoothed
//! (exponentially weighted, recent samples count more). Values are rounded
//! like other browsers (rtt to 25 ms, downlink to 25 kbit/s, capped at
//! 10 Mbit/s for `downlink`) so the numbers do not fingerprint a network.
//! Before any measurement the defaults stand (4g, 10 Mbit/s, 50 ms).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetworkQuality {
    /// Effective bandwidth in Mbit/s (rounded to 0.025, at most 10).
    pub downlink: f64,
    /// Effective round-trip time in milliseconds (rounded to 25).
    pub rtt: f64,
    /// "slow-2g", "2g", "3g" or "4g".
    pub effective_type: &'static str,
}

struct State {
    /// Smoothed throughput in bits per second.
    throughput: Option<f64>,
    /// Smoothed round trip in milliseconds.
    rtt: Option<f64>,
}

static STATE: Mutex<State> = Mutex::new(State { throughput: None, rtt: None });
/// Counts up whenever the rounded estimate changes (for `change` events).
static REVISION: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<Option<NetworkQuality>> = Mutex::new(None);

const SMALL: u64 = 32 * 1024;
const LARGE: u64 = 64 * 1024;
/// Weight of a new sample.
const ALPHA: f64 = 0.25;

/// Records one finished transfer. `first_byte` is the time from sending the
/// request to the response head; `total` until the last body byte.
pub fn record_transfer(bytes: u64, first_byte: Option<Duration>, total: Duration) {
    let mut state = STATE.lock();
    let rtt_sample = first_byte.filter(|_| bytes < SMALL).or_else(|| (bytes < SMALL).then_some(total));
    if let Some(rtt) = rtt_sample {
        let ms = rtt.as_secs_f64() * 1000.0;
        if ms.is_finite() && ms > 0.0 && ms < 60_000.0 {
            state.rtt = Some(state.rtt.map_or(ms, |old| old + ALPHA * (ms - old)));
        }
    }
    if bytes >= LARGE {
        let body_time = total.saturating_sub(first_byte.unwrap_or_default());
        let seconds = body_time.as_secs_f64().max(0.001);
        let bits = bytes as f64 * 8.0 / seconds;
        if bits.is_finite() && bits > 0.0 {
            state.throughput = Some(state.throughput.map_or(bits, |old| old + ALPHA * (bits - old)));
        }
    }
    let quality = estimate_locked(&state);
    drop(state);
    let mut last = LAST.lock();
    if last.as_ref() != Some(&quality) {
        *last = Some(quality);
        REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

fn estimate_locked(state: &State) -> NetworkQuality {
    let rtt = state.rtt.unwrap_or(50.0);
    let mbps = state.throughput.map_or(10.0, |bits| bits / 1_000_000.0);
    // The effective type follows the Network Information spec's table
    // (minimum RTT and maximum downlink of each type).
    let effective_type = if rtt >= 2000.0 || mbps <= 0.05 {
        "slow-2g"
    } else if rtt >= 1400.0 || mbps <= 0.07 {
        "2g"
    } else if rtt >= 270.0 || mbps <= 0.7 {
        "3g"
    } else {
        "4g"
    };
    NetworkQuality {
        downlink: ((mbps.min(10.0) / 0.025).round() * 0.025).max(0.025),
        rtt: (rtt / 25.0).round() * 25.0,
        effective_type,
    }
}

/// The current estimate.
pub fn current() -> NetworkQuality {
    estimate_locked(&STATE.lock())
}

/// Changes whenever the rounded estimate changes.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_transfers_lower_the_estimate() {
        for _ in 0..20 {
            record_transfer(1000, Some(Duration::from_millis(600)), Duration::from_millis(600));
            record_transfer(1_000_000, Some(Duration::from_millis(600)), Duration::from_secs(40));
        }
        let quality = current();
        assert_eq!(quality.effective_type, "3g");
        assert!(quality.downlink < 1.0);
        assert_eq!(quality.rtt % 25.0, 0.0);
    }
}

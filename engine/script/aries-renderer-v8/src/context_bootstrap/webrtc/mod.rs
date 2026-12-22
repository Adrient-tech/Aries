//! WebRTC script layer. Child of `media_streams` (see the `#[path]` line there).
//!
//! `rtc.js` implements `RTCPeerConnection`, `RTCDataChannel`, `RTCRtpSender`,
//! `RTCRtpReceiver`, `RTCRtpTransceiver`, `RTCTrackEvent` and `RTCStatsReport`
//! on top of the bridge in `../media_capture/mod.rs`. It replaces the earlier
//! signaling-only objects, which had no network transport.

/// Source of the private WebRTC layer; evaluated by `media_capture::install_rtc_capture`.
pub(in crate::context_bootstrap) const RTC_JS: &str = include_str!("rtc.js");

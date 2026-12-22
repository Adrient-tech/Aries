//! Native stubs for the WebRTC classes.
//!
//! The working `RTCPeerConnection`, `RTCDataChannel`, `RTCRtpSender`,
//! `RTCRtpReceiver` and friends are installed per window realm by the capture
//! and WebRTC layer in `aries-renderer-v8` (`media_capture` / `webrtc`), on top
//! of `aries-webrtc`. What stays here is only what that layer builds on: the
//! interface objects, and the codec capability statics of the sender/receiver.
//! Constructing a connection without that layer (for example in a realm where
//! it is not installed) fails instead of returning an object with no transport.
use aries_v8_util::throw_type_error;

mod rtp_capabilities;

pub(super) fn install_template_bindings<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    interface: &str,
) {
    if matches!(interface, "RTCRtpSender" | "RTCRtpReceiver") {
        rtp_capabilities::install(scope, template, interface);
    }
}

pub fn rtc_peer_connection_constructor_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'RTCPeerConnection': Please use the 'new' operator.",
        );
        return;
    }
    crate::embedding::throw_dom_exception_value(
        scope,
        "WebRTC is not available in this context.",
        "NotSupportedError",
    );
    rv.set_undefined();
}

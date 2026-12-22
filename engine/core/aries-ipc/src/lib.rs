//! Framed IPC between the Aries browser process and its helper processes.
//!
//! Layout of one message on the wire (little endian):
//! `u32 body_length | body`. The body is whatever the message type's
//! [`Wire`] implementation writes. File descriptors (for example a memfd)
//! travel next to a message as `SCM_RIGHTS` ancillary data.
//!
//! Design: a socketpair per helper, length-prefixed messages and fd passing
//! (credit in THIRD_PARTY_NOTICES.md). The codec is Aries's own and tiny.
//!
//! Everything read from a peer is untrusted: lengths are bounded by the
//! channel's frame limit and by the bytes actually present.

mod codec;
pub use codec::{Bytes, DecodeError, Decoder, Encoder, Wire};

#[cfg(unix)]
mod channel;
#[cfg(unix)]
pub use channel::{Channel, DEFAULT_MAX_FRAME, IpcError};

#[cfg(target_os = "linux")]
mod shm;
#[cfg(target_os = "linux")]
pub use shm::SharedBuffer;

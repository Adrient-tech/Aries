//! Stand-in used when the `quic` feature is off: nothing can connect.

use crate::{Client, CommandError, ConnectParams, DatagramOutcome, OPEN_SESSIONS, Stats};
use std::sync::{Arc, atomic::Ordering};

pub(crate) const AVAILABLE: bool = false;

pub(crate) struct Session;

impl Session {
    pub(crate) fn new(_id: u32, _client: Arc<Client>) -> Self {
        Self
    }
    pub(crate) fn open_stream(&self, _bidi: bool, _request: u32, _order: i32) -> Result<(), CommandError> {
        Err(CommandError::Closed)
    }
    pub(crate) fn write(&self, _stream: u32, _request: u32, _bytes: Vec<u8>) -> Result<(), CommandError> {
        Err(CommandError::Closed)
    }
    pub(crate) fn finish(&self, _stream: u32) -> Result<(), CommandError> {
        Err(CommandError::Closed)
    }
    pub(crate) fn reset_send(&self, _stream: u32, _code: u8) -> Result<(), CommandError> {
        Err(CommandError::Closed)
    }
    pub(crate) fn stop_receiving(&self, _stream: u32, _code: u8) -> Result<(), CommandError> {
        Err(CommandError::Closed)
    }
    pub(crate) fn set_send_order(&self, _stream: u32, _order: i32) -> Result<(), CommandError> {
        Err(CommandError::Closed)
    }
    pub(crate) fn send_datagram(&self, _bytes: &[u8]) -> Result<DatagramOutcome, CommandError> {
        Err(CommandError::Closed)
    }
    pub(crate) fn close(&self, _code: u32, _reason: &str) {}
    pub(crate) fn stats(&self) -> Stats {
        Stats::default()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        OPEN_SESSIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn start(_session: Arc<Session>, _params: ConnectParams) {}

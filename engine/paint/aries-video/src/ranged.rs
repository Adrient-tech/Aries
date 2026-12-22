//! A media file read over HTTP byte ranges (`<video src>` / `<audio src>`).
//!
//! The page fetches the first bytes; when the server answers `206 Partial
//! Content` the file plays from a `RangedResource` instead of waiting for the
//! whole body. The demuxer reads through `read_at`: bytes already here are
//! returned at once, missing ones are asked for (`Fetcher`) and the decoder
//! thread waits for them. A seek therefore costs one range request, and a
//! file starts playing after its header (`moov` / WebM cues) and first
//! samples arrived.
//!
//! The decoder waits on its own thread (`VideoWorker::open_ranged`), never on
//! the page thread.

use parking_lot::{Condvar, Mutex};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

/// Size of one range request.
pub const RANGE_CHUNK: u64 = 1024 * 1024;
/// How far past the read position chunks are fetched ahead.
const READ_AHEAD: u64 = 6 * RANGE_CHUNK;
/// Bytes kept in memory; chunks farthest from the read position go first
/// (they can be fetched again).
const MAX_RETAINED: u64 = 96 * 1024 * 1024;
/// How long a read waits for the network before failing.
const READ_TIMEOUT: Duration = Duration::from_secs(45);

/// Asks the page for `[start, start + len)`. It answers later with
/// `RangedResource::deliver` or `RangedResource::fail`.
pub type Fetcher = Box<dyn Fn(u64, u64) + Send + Sync>;

#[derive(Default)]
struct State {
    /// Chunk start -> bytes (each chunk is `RANGE_CHUNK` long except the last).
    chunks: BTreeMap<u64, Bytes>,
    retained: u64,
    requested: BTreeSet<u64>,
    /// Last read position, for eviction and read-ahead.
    position: u64,
    failed: Option<String>,
    closed: bool,
    /// Bytes received since the page last asked (`progress` events).
    received: u64,
}

pub struct RangedResource {
    len: u64,
    state: Mutex<State>,
    arrived: Condvar,
    fetcher: Fetcher,
}

impl RangedResource {
    /// A file of `len` bytes whose first bytes (`initial`) are already here.
    pub fn new(len: u64, initial: Bytes, fetcher: Fetcher) -> Arc<Self> {
        let resource = Arc::new(Self {
            len,
            state: Mutex::new(State::default()),
            arrived: Condvar::new(),
            fetcher,
        });
        resource.deliver(0, initial);
        resource
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bytes from the network, starting at `start`. They are split into
    /// whole chunks; a short piece at the end of the file is kept as it is.
    pub fn deliver(&self, start: u64, bytes: Bytes) {
        let mut state = self.state.lock();
        state.received += bytes.len() as u64;
        let mut offset = 0usize;
        let mut position = start;
        while offset < bytes.len() {
            let chunk = position - position % RANGE_CHUNK;
            let within = (position - chunk) as usize;
            let want = (RANGE_CHUNK as usize - within).min(bytes.len() - offset);
            let piece = bytes.slice(offset..offset + want);
            let complete = within == 0
                && (want as u64 == RANGE_CHUNK || chunk + want as u64 >= self.len);
            if complete {
                if let Some(old) = state.chunks.insert(chunk, piece) {
                    state.retained -= old.len() as u64;
                }
                state.retained += want as u64;
                state.requested.remove(&chunk);
            } else if within == 0 || state.chunks.contains_key(&chunk) {
                // A partial chunk joins what is already there.
                let existing = state.chunks.get(&chunk).cloned().unwrap_or_default();
                if existing.len() == within {
                    let mut joined = Vec::with_capacity(within + want);
                    joined.extend_from_slice(&existing);
                    joined.extend_from_slice(&piece);
                    state.retained += want as u64;
                    let full = joined.len() as u64 == RANGE_CHUNK || chunk + joined.len() as u64 >= self.len;
                    state.chunks.insert(chunk, Bytes::from(joined));
                    if full {
                        state.requested.remove(&chunk);
                    }
                }
            }
            offset += want;
            position += want as u64;
        }
        self.evict(&mut state);
        drop(state);
        self.arrived.notify_all();
    }

    /// The request for the chunk at `start` failed.
    pub fn fail(&self, start: u64, message: String) {
        let mut state = self.state.lock();
        state.requested.remove(&start);
        state.failed = Some(message);
        drop(state);
        self.arrived.notify_all();
    }

    /// The page stopped (load aborted, element removed): readers give up.
    pub fn close(&self) {
        self.state.lock().closed = true;
        self.arrived.notify_all();
    }

    /// Reads exactly `[start, start + len)` (fewer bytes only at the end of
    /// the file), waiting for the network on the calling thread. Used by the
    /// dispatcher that serves the media helper's range reads.
    pub fn read_exact_range(&self, start: u64, len: u64) -> Result<Vec<u8>, String> {
        let end = start.saturating_add(len).min(self.len);
        let mut out = vec![0; end.saturating_sub(start) as usize];
        let mut filled = 0usize;
        while filled < out.len() {
            match self.read_at(start + filled as u64, &mut out[filled..])? {
                0 => break,
                n => filled += n,
            }
        }
        out.truncate(filled);
        Ok(out)
    }

    /// Bytes received since the last call (drives `progress` events).
    pub fn take_received(&self) -> u64 {
        std::mem::take(&mut self.state.lock().received)
    }

    /// Byte ranges held, merged (for `buffered`).
    pub fn byte_ranges(&self) -> Vec<(u64, u64)> {
        let state = self.state.lock();
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for (&start, chunk) in &state.chunks {
            let end = start + chunk.len() as u64;
            match ranges.last_mut() {
                Some(last) if last.1 >= start => last.1 = last.1.max(end),
                _ => ranges.push((start, end)),
            }
        }
        ranges
    }

    /// Reads up to `out.len()` bytes at `position`. Waits on the calling
    /// (decoder) thread for missing bytes. Returns 0 at the end of the file,
    /// `Err` when the network failed or the page stopped.
    pub fn read_at(&self, position: u64, out: &mut [u8]) -> Result<usize, String> {
        if position >= self.len || out.is_empty() {
            return Ok(0);
        }
        let chunk = position - position % RANGE_CHUNK;
        let mut state = self.state.lock();
        state.position = position;
        self.request_window(&mut state, chunk);
        loop {
            if state.closed {
                return Err("the media load stopped".to_owned());
            }
            if let Some(bytes) = state.chunks.get(&chunk) {
                let within = (position - chunk) as usize;
                if within < bytes.len() {
                    let n = (bytes.len() - within).min(out.len());
                    out[..n].copy_from_slice(&bytes[within..within + n]);
                    return Ok(n);
                }
            }
            if let Some(error) = state.failed.take() {
                return Err(error);
            }
            if !state.requested.contains(&chunk) {
                // A partial chunk that stopped short: ask for the rest.
                self.request(&mut state, chunk);
            }
            if self.arrived.wait_for(&mut state, READ_TIMEOUT).timed_out() {
                return Err("the media server stopped sending".to_owned());
            }
        }
    }

    fn request_window(&self, state: &mut State, chunk: u64) {
        let mut next = chunk;
        while next < self.len && next <= chunk + READ_AHEAD {
            if !state.chunks.get(&next).is_some_and(|bytes| {
                bytes.len() as u64 == RANGE_CHUNK || next + bytes.len() as u64 >= self.len
            }) {
                self.request(state, next);
            }
            next += RANGE_CHUNK;
        }
    }

    fn request(&self, state: &mut State, chunk: u64) {
        if state.requested.insert(chunk) {
            let held = state.chunks.get(&chunk).map_or(0, |bytes| bytes.len() as u64);
            let start = chunk + held;
            let len = (RANGE_CHUNK - held).min(self.len - start);
            (self.fetcher)(start, len);
        }
    }

    fn evict(&self, state: &mut State) {
        while state.retained > MAX_RETAINED {
            let position = state.position;
            let farthest = state
                .chunks
                .keys()
                .copied()
                .max_by_key(|start| start.abs_diff(position));
            let Some(farthest) = farthest else { break };
            if farthest.abs_diff(position) <= READ_AHEAD {
                break;
            }
            if let Some(bytes) = state.chunks.remove(&farthest) {
                state.retained -= bytes.len() as u64;
            }
        }
    }
}

/// Position and file of one demuxer over a ranged resource.
pub(crate) struct RangedInput {
    pub(crate) resource: Arc<RangedResource>,
    pub(crate) position: u64,
}

impl RangedInput {
    pub(crate) fn read(&mut self, out: &mut [u8]) -> i32 {
        match self.resource.read_at(self.position, out) {
            Ok(0) => rsmpeg::ffi::AVERROR_EOF,
            Ok(n) => {
                self.position += n as u64;
                n as i32
            }
            Err(_) => rsmpeg::ffi::AVERROR_EOF,
        }
    }

    pub(crate) fn seek(&mut self, offset: i64, whence: i32) -> i64 {
        use rsmpeg::ffi;
        let len = self.resource.len() as i64;
        let origin = match whence & !(ffi::AVSEEK_FORCE as i32) {
            0 => 0,
            1 => self.position as i64,
            2 => len,
            size if size == ffi::AVSEEK_SIZE as i32 => return len,
            _ => return -i64::from(ffi::EINVAL),
        };
        match origin.checked_add(offset).filter(|&position| (0..=len).contains(&position)) {
            Some(position) => {
                self.position = position as u64;
                position
            }
            None => -i64::from(ffi::EINVAL),
        }
    }
}

/// Parses `Content-Range: bytes START-END/TOTAL`.
pub fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let spec = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = spec.split_once('/')?;
    let (start, end) = range.trim().split_once('-')?;
    let start = start.trim().parse().ok()?;
    let end: u64 = end.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    (end >= start).then_some((start, end, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn reads_wait_for_requested_ranges() {
        let data: Vec<u8> = (0..(3 * RANGE_CHUNK as usize + 10)).map(|i| i as u8).collect();
        let data = Bytes::from(data);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let recorder = asked.clone();
        let resource = RangedResource::new(
            data.len() as u64,
            data.slice(..1000),
            Box::new(move |start, len| recorder.lock().push((start, len))),
        );
        let mut out = vec![0; 100];
        assert_eq!(resource.read_at(10, &mut out).unwrap(), 100);
        assert_eq!(out[0], 10);
        // The rest of chunk 0 and the read-ahead chunks were asked for.
        assert!(asked.lock().iter().any(|&(start, _)| start == 1000));
        let reader = resource.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let thread = std::thread::spawn(move || {
            let mut out = vec![0; 4];
            let n = reader.read_at(2 * RANGE_CHUNK + 1, &mut out).unwrap();
            seen.store(n, Ordering::SeqCst);
            out[0]
        });
        std::thread::sleep(Duration::from_millis(50));
        let start = 2 * RANGE_CHUNK;
        resource.deliver(start, data.slice(start as usize..(start + RANGE_CHUNK) as usize));
        assert_eq!(thread.join().unwrap(), (start + 1) as u8);
        assert_eq!(count.load(Ordering::SeqCst), 4);
        assert_eq!(parse_content_range("bytes 0-99/1234"), Some((0, 99, Some(1234))));
    }
}

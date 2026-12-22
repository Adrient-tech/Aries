//! PulseAudio "simple" playback for Web Audio, loaded with dlopen. PipeWire
//! desktops serve the same API through pipewire-pulse. This mirrors the media
//! output in aries-video so Web Audio and media elements use the same sound
//! server path.

use std::ffi::{c_char, c_int, c_void};

const PA_SAMPLE_FLOAT32LE: c_int = 5;
const PA_STREAM_PLAYBACK: c_int = 1;
const CHANNELS: usize = 2;

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type New = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const SampleSpec,
    *const c_void,
    *const BufferAttr,
    *mut c_int,
) -> *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type Free = unsafe extern "C" fn(*mut c_void);

/// One open stereo f32 playback stream. Owned by a single pump thread.
pub(crate) struct PulseStream {
    _library: libloading::Library,
    handle: *mut c_void,
    write: Write,
    free: Free,
}

// The stream is only used by the pump thread that created it.
unsafe impl Send for PulseStream {}

impl Drop for PulseStream {
    fn drop(&mut self) {
        // The handle came from pa_simple_new and is freed once.
        unsafe { (self.free)(self.handle) };
    }
}

impl PulseStream {
    pub(crate) fn open(rate: u32) -> Result<Self, String> {
        // Loading the client library only runs its initializers; the symbols
        // below match its C API.
        unsafe {
            let library = libloading::Library::new("libpulse-simple.so.0")
                .map_err(|error| format!("libpulse-simple is unavailable: {error}"))?;
            let new: New = *library
                .get::<New>(b"pa_simple_new\0")
                .map_err(|error| error.to_string())?;
            let write: Write = *library
                .get::<Write>(b"pa_simple_write\0")
                .map_err(|error| error.to_string())?;
            let free: Free = *library
                .get::<Free>(b"pa_simple_free\0")
                .map_err(|error| error.to_string())?;
            let spec = SampleSpec {
                format: PA_SAMPLE_FLOAT32LE,
                rate,
                channels: CHANNELS as u8,
            };
            // About 40 ms of buffering keeps latency low without underruns.
            let bytes_per_ms = (rate / 1000).max(1) * CHANNELS as u32 * 4;
            let attr = BufferAttr {
                maxlength: u32::MAX,
                tlength: bytes_per_ms * 40,
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: u32::MAX,
            };
            let mut error = 0;
            let handle = new(
                std::ptr::null(),
                c"Aries".as_ptr(),
                PA_STREAM_PLAYBACK,
                std::ptr::null(),
                c"Web Audio".as_ptr(),
                &spec,
                std::ptr::null(),
                &attr,
                &mut error,
            );
            if handle.is_null() {
                return Err(format!("pa_simple_new failed ({error})"));
            }
            Ok(Self {
                _library: library,
                handle,
                write,
                free,
            })
        }
    }

    /// Writes interleaved stereo samples. Blocks until the server accepts them.
    pub(crate) fn write(&mut self, samples: &[f32]) -> Result<(), String> {
        let mut error = 0;
        let result = unsafe {
            (self.write)(
                self.handle,
                samples.as_ptr().cast(),
                std::mem::size_of_val(samples),
                &mut error,
            )
        };
        if result < 0 {
            Err(format!("pa_simple_write failed ({error})"))
        } else {
            Ok(())
        }
    }
}

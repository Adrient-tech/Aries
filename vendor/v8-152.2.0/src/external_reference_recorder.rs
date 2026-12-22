// Copyright 2026 the Aries authors. MIT license.

//! Records every native address handed to V8 on the current thread.
//!
//! A startup snapshot can only serialize templates and functions whose native
//! callbacks are listed in the isolate's external reference table, in the same
//! order when the snapshot is made and when it is loaded. Listing hundreds of
//! callbacks by hand does not scale, so every place in this crate that passes
//! a callback, a fast-call function or a `v8::External` pointer to V8 calls
//! [`record`]. While a recording is active on the thread, the address is kept.
//!
//! Addresses differ between runs (address space randomization) but the
//! distance between two functions of the same executable does not. Use
//! [`anchor_address`] as the base: store `address - anchor` with the snapshot
//! and rebuild `anchor + offset` when the snapshot is loaded by the same
//! executable.
//!
//! The recorder is thread local and costs one thread-local read when no
//! recording is active.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

thread_local! {
  static ACTIVE: Cell<bool> = const { Cell::new(false) };
  static STATE: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Recording {
  order: Vec<usize>,
  seen: HashSet<usize>,
  externals: Vec<usize>,
}

/// Addresses captured between [`start`] and [`finish`].
#[derive(Debug, Default, Clone)]
pub struct RecordedReferences {
  /// Callback and fast-call addresses, in first-use order, without duplicates.
  pub functions: Vec<usize>,
  /// Pointer values passed to `v8::External::new`. These usually point at
  /// heap data that does not exist in another process.
  pub externals: Vec<usize>,
}

/// Begin recording on the current thread. A recording that is already active
/// is discarded.
pub fn start() {
  STATE.with(|state| *state.borrow_mut() = Some(Recording::default()));
  ACTIVE.with(|active| active.set(true));
}

/// Stop recording and return what was captured.
pub fn finish() -> RecordedReferences {
  ACTIVE.with(|active| active.set(false));
  let recording = STATE.with(|state| state.borrow_mut().take()).unwrap_or_default();
  RecordedReferences {
    functions: recording.order,
    externals: recording.externals,
  }
}

/// Whether a recording is active on this thread.
#[inline(always)]
pub fn is_recording() -> bool {
  ACTIVE.with(|active| active.get())
}

#[inline(always)]
pub(crate) fn record(address: usize) {
  if address != 0 && is_recording() {
    record_slow(address);
  }
}

#[cold]
fn record_slow(address: usize) {
  STATE.with(|state| {
    if let Some(recording) = state.borrow_mut().as_mut()
      && recording.seen.insert(address)
    {
      recording.order.push(address);
    }
  });
}

/// Record a callback value of pointer size (a function pointer or an
/// `Option` of one). Other sizes are ignored.
#[inline(always)]
pub(crate) fn record_value<T>(value: &T) {
  if std::mem::size_of::<T>() == std::mem::size_of::<usize>() && is_recording()
  {
    // SAFETY: same size, and callback types are plain addresses.
    let address: usize = unsafe { std::mem::transmute_copy(value) };
    record_slow_if_nonzero(address);
  }
}

#[cold]
fn record_slow_if_nonzero(address: usize) {
  if address != 0 {
    record_slow(address);
  }
}

#[inline(always)]
pub(crate) fn record_external(pointer: *mut std::ffi::c_void) {
  if is_recording() {
    record_external_slow(pointer as usize);
  }
}

#[cold]
fn record_external_slow(pointer: usize) {
  STATE.with(|state| {
    if let Some(recording) = state.borrow_mut().as_mut() {
      recording.externals.push(pointer);
    }
  });
}

#[inline(never)]
extern "C" fn anchor() {}

/// A fixed function inside this executable used as the base for offsets.
pub fn anchor_address() -> usize {
  anchor as extern "C" fn() as usize
}

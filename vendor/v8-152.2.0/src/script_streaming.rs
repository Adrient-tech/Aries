// Copyright 2026 the Aries authors. MIT license.

//! Off-thread script compilation.
//!
//! - [`StreamedSource`] + [`ScriptStreamingTask`]: V8 parses and compiles a
//!   script on a background thread while the bytes arrive (or after they
//!   arrived). The main thread then calls [`compile_streamed`] or
//!   [`compile_module_streamed`] with the full text to get the script.
//! - [`ConsumeCodeCacheTask`]: V8 deserializes a code cache on a background
//!   thread; the main thread compiles with
//!   [`crate::script_compiler::Source::new_with_consume_task`].
//!
//! Thread rules (V8's): `start_*` and the final compile run on the isolate's
//! thread with the isolate entered. `run` runs on any one other thread. The
//! source and task must not be dropped while `run` executes.

use std::ffi::c_void;
use std::mem::MaybeUninit;

use crate::isolate::{Isolate, RealIsolate};
use crate::scope::PinScope;
use crate::script_compiler::Source;
use crate::{Context, Local, Module, Script, ScriptOrigin, String};

#[repr(C)]
pub struct RawStreamedSource {
  _private: [u8; 0],
}
#[repr(C)]
pub struct RawScriptStreamingTask {
  _private: [u8; 0],
}
#[repr(C)]
pub struct RawConsumeCodeCacheTask {
  _private: [u8; 0],
}

type ReadFn =
  unsafe extern "C" fn(data: *mut c_void, buffer: *mut u8, capacity: usize) -> usize;
type DropFn = unsafe extern "C" fn(data: *mut c_void);

unsafe extern "C" {
  fn v8__aries__StreamedSource__NEW(
    data: *mut c_void,
    read: ReadFn,
    drop: DropFn,
    encoding: i32,
  ) -> *mut RawStreamedSource;
  fn v8__aries__StreamedSource__DELETE(this: *mut RawStreamedSource);
  fn v8__aries__StartStreaming(
    isolate: *mut RealIsolate,
    source: *mut RawStreamedSource,
    module: bool,
  ) -> *mut RawScriptStreamingTask;
  fn v8__aries__ScriptStreamingTask__Run(this: *mut RawScriptStreamingTask);
  fn v8__aries__ScriptStreamingTask__DELETE(this: *mut RawScriptStreamingTask);
  fn v8__aries__CompileStreamed(
    context: *const Context,
    source: *mut RawStreamedSource,
    full_source: *const String,
    origin: *const ScriptOrigin,
  ) -> *const Script;
  fn v8__aries__CompileModuleStreamed(
    context: *const Context,
    source: *mut RawStreamedSource,
    full_source: *const String,
    origin: *const ScriptOrigin,
  ) -> *const Module;
  fn v8__aries__StartConsumingCodeCache(
    isolate: *mut RealIsolate,
    data: *const u8,
    length: i32,
  ) -> *mut RawConsumeCodeCacheTask;
  fn v8__aries__ConsumeCodeCacheTask__Run(this: *mut RawConsumeCodeCacheTask);
  fn v8__aries__ConsumeCodeCacheTask__SourceTextAvailable(
    this: *mut RawConsumeCodeCacheTask,
    isolate: *mut RealIsolate,
    source: *const String,
    origin: *const ScriptOrigin,
  );
  fn v8__aries__ConsumeCodeCacheTask__ShouldMergeWithExistingScript(
    this: *const RawConsumeCodeCacheTask,
  ) -> bool;
  fn v8__aries__ConsumeCodeCacheTask__MergeWithExistingScript(
    this: *mut RawConsumeCodeCacheTask,
  );
  fn v8__aries__ConsumeCodeCacheTask__DELETE(this: *mut RawConsumeCodeCacheTask);
  fn v8__aries__Source__CONSTRUCT_WITH_CONSUME_TASK(
    buf: *mut MaybeUninit<Source>,
    source_string: *const String,
    origin: *const ScriptOrigin,
    data: *const u8,
    length: i32,
    task: *mut RawConsumeCodeCacheTask,
  );
}

/// Text encoding of the streamed bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum StreamedSourceEncoding {
  OneByte = 0,
  TwoByte = 1,
  Utf8 = 2,
  Windows1252 = 3,
}

/// Supplies script bytes to V8. Called on the thread that runs the task. It
/// may block until more bytes arrive. Returning 0 ends the stream.
pub trait SourceChunks: Send + 'static {
  /// Fill `buffer` with the next bytes; return how many were written
  /// (0 = end of the stream).
  fn read(&mut self, buffer: &mut [u8]) -> usize;
}

/// Streams a fully available byte buffer.
pub struct BytesSource {
  bytes: std::sync::Arc<[u8]>,
  position: usize,
}

impl BytesSource {
  pub fn new(bytes: std::sync::Arc<[u8]>) -> Self {
    Self { bytes, position: 0 }
  }
}

impl SourceChunks for BytesSource {
  fn read(&mut self, buffer: &mut [u8]) -> usize {
    let rest = &self.bytes[self.position..];
    let mut count = rest.len().min(buffer.len());
    // Keep UTF-8 sequences whole: V8 handles a sequence split across two
    // chunks but asks embedders to avoid longer splits.
    if count < rest.len() {
      while count > 0 && (rest[count] & 0xC0) == 0x80 {
        count -= 1;
      }
      if count == 0 {
        count = rest.len().min(buffer.len());
      }
    }
    buffer[..count].copy_from_slice(&rest[..count]);
    self.position += count;
    count
  }
}

unsafe extern "C" fn read_trampoline(
  data: *mut c_void,
  buffer: *mut u8,
  capacity: usize,
) -> usize {
  let chunks = unsafe { &mut *(data as *mut Box<dyn SourceChunks>) };
  let buffer = unsafe { std::slice::from_raw_parts_mut(buffer, capacity) };
  let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    chunks.read(buffer)
  }));
  result.unwrap_or(0).min(capacity)
}

unsafe extern "C" fn drop_trampoline(data: *mut c_void) {
  drop(unsafe { Box::from_raw(data as *mut Box<dyn SourceChunks>) });
}

/// Source text streamed into V8. Must outlive its [`ScriptStreamingTask`].
pub struct StreamedSource(*mut RawStreamedSource);

// SAFETY: V8 allows handing the source to the background thread that runs the
// task; the embedder guarantees exclusive use per the thread rules above.
unsafe impl Send for StreamedSource {}

impl StreamedSource {
  pub fn new(
    chunks: impl SourceChunks,
    encoding: StreamedSourceEncoding,
  ) -> Self {
    let boxed: Box<Box<dyn SourceChunks>> = Box::new(Box::new(chunks));
    let data = Box::into_raw(boxed) as *mut c_void;
    let raw = unsafe {
      v8__aries__StreamedSource__NEW(
        data,
        read_trampoline,
        drop_trampoline,
        encoding as i32,
      )
    };
    Self(raw)
  }

  /// Start streaming. Returns `None` when V8 cannot stream this source.
  pub fn start(
    &mut self,
    isolate: &mut Isolate,
    module: bool,
  ) -> Option<ScriptStreamingTask> {
    let task =
      unsafe { v8__aries__StartStreaming(isolate.as_real_ptr(), self.0, module) };
    (!task.is_null()).then_some(ScriptStreamingTask(task))
  }
}

impl Drop for StreamedSource {
  fn drop(&mut self) {
    unsafe { v8__aries__StreamedSource__DELETE(self.0) }
  }
}

/// Background parse/compile work for a [`StreamedSource`].
pub struct ScriptStreamingTask(*mut RawScriptStreamingTask);

// SAFETY: the task exists to be run on another thread.
unsafe impl Send for ScriptStreamingTask {}

impl ScriptStreamingTask {
  /// Parse and compile. Run once, off the isolate's thread.
  pub fn run(&mut self) {
    unsafe { v8__aries__ScriptStreamingTask__Run(self.0) }
  }
}

impl Drop for ScriptStreamingTask {
  fn drop(&mut self) {
    unsafe { v8__aries__ScriptStreamingTask__DELETE(self.0) }
  }
}

/// Finish a streamed classic script. `full_source` must be exactly the
/// streamed text. Call after the task's `run` returned.
pub fn compile_streamed<'s>(
  scope: &PinScope<'s, '_>,
  source: &mut StreamedSource,
  full_source: Local<String>,
  origin: &ScriptOrigin,
) -> Option<Local<'s, Script>> {
  unsafe {
    scope.cast_local(|sd| {
      v8__aries__CompileStreamed(
        &*sd.get_current_context(),
        source.0,
        &*full_source,
        origin,
      )
    })
  }
}

/// Finish a streamed module. Same rules as [`compile_streamed`].
pub fn compile_module_streamed<'s>(
  scope: &PinScope<'s, '_>,
  source: &mut StreamedSource,
  full_source: Local<String>,
  origin: &ScriptOrigin,
) -> Option<Local<'s, Module>> {
  unsafe {
    scope.cast_local(|sd| {
      v8__aries__CompileModuleStreamed(
        &*sd.get_current_context(),
        source.0,
        &*full_source,
        origin,
      )
    })
  }
}

/// Deserializes a code cache off the isolate's thread.
pub struct ConsumeCodeCacheTask(*mut RawConsumeCodeCacheTask);

// SAFETY: V8 documents `Run` and `MergeWithExistingScript` as callable on any thread.
unsafe impl Send for ConsumeCodeCacheTask {}

impl ConsumeCodeCacheTask {
  /// Start on the isolate's thread. The bytes are copied.
  pub fn start(isolate: &mut Isolate, data: &[u8]) -> Option<Self> {
    let length = i32::try_from(data.len()).ok()?;
    let task = unsafe {
      v8__aries__StartConsumingCodeCache(
        isolate.as_real_ptr(),
        data.as_ptr(),
        length,
      )
    };
    (!task.is_null()).then_some(Self(task))
  }

  /// Deserialize. Run once, on any thread.
  pub fn run(&mut self) {
    unsafe { v8__aries__ConsumeCodeCacheTask__Run(self.0) }
  }

  /// Give V8 the source so it can look for an existing compiled script
  /// (isolate thread, isolate entered).
  pub fn source_text_available(
    &mut self,
    isolate: &mut Isolate,
    source: Local<String>,
    origin: &ScriptOrigin,
  ) {
    unsafe {
      v8__aries__ConsumeCodeCacheTask__SourceTextAvailable(
        self.0,
        isolate.as_real_ptr(),
        &*source,
        origin,
      )
    }
  }

  pub fn should_merge_with_existing_script(&self) -> bool {
    unsafe {
      v8__aries__ConsumeCodeCacheTask__ShouldMergeWithExistingScript(self.0)
    }
  }

  /// Merge into the script found by `source_text_available` (after `run`).
  pub fn merge_with_existing_script(&mut self) {
    unsafe { v8__aries__ConsumeCodeCacheTask__MergeWithExistingScript(self.0) }
  }

  fn into_raw(self) -> *mut RawConsumeCodeCacheTask {
    let raw = self.0;
    std::mem::forget(self);
    raw
  }
}

impl Drop for ConsumeCodeCacheTask {
  fn drop(&mut self) {
    unsafe { v8__aries__ConsumeCodeCacheTask__DELETE(self.0) }
  }
}

impl Source {
  /// A source that finishes a [`ConsumeCodeCacheTask`]. Compile it with
  /// `CompileOptions::ConsumeCodeCache`. `data` must be the bytes the task
  /// was started with; the source keeps its own copy so
  /// [`Source::get_cached_data`] reports whether V8 rejected them.
  pub fn new_with_consume_task(
    source_string: Local<String>,
    origin: &ScriptOrigin,
    data: &[u8],
    task: ConsumeCodeCacheTask,
  ) -> Option<Self> {
    let length = i32::try_from(data.len()).ok()?;
    let mut buf = MaybeUninit::<Self>::uninit();
    unsafe {
      v8__aries__Source__CONSTRUCT_WITH_CONSUME_TASK(
        &mut buf,
        &*source_string,
        origin,
        data.as_ptr(),
        length,
        task.into_raw(),
      );
      Some(buf.assume_init())
    }
  }
}

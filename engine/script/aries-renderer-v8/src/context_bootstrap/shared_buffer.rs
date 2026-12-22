//! Bytes that borrow an ArrayBuffer's backing store instead of copying it.
//!
//! `SourceBuffer.appendBuffer` and EME decryption hand multi-megabyte
//! segments to other threads. Copying them on the page thread costs a
//! memcpy per segment; instead the `bytes::Bytes` owns a reference to V8's
//! backing store (reference counted, released on any thread), so the bytes
//! stay valid even if the page drops or detaches its buffer.
//!
//! The page can still write into a buffer it already appended; the reader
//! then sees those writes (the bytes are plain `u8`, so the result is only
//! wrong media data, never an invalid memory access). Players allocate a new
//! buffer per segment.

use std::ptr::NonNull;

struct BackingSlice {
    store: v8::SharedRef<v8::BackingStore>,
    offset: usize,
    len: usize,
}

// SAFETY: the backing store's reference count is atomic (std::shared_ptr)
// and its memory does not move while a reference is held. Readers only read.
unsafe impl Send for BackingSlice {}
unsafe impl Sync for BackingSlice {}

impl AsRef<[u8]> for BackingSlice {
    fn as_ref(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        let base = self
            .store
            .data()
            .map_or(NonNull::<u8>::dangling(), NonNull::cast::<u8>);
        // SAFETY: `offset + len <= byte_length` was checked when the slice
        // was made, and fixed-length stores never shrink while referenced.
        unsafe { std::slice::from_raw_parts(base.as_ptr().add(self.offset), self.len) }
    }
}

/// The bytes of `source` without a copy.
pub(crate) fn bytes_of(
    scope: &mut v8::PinScope<'_, '_>,
    source: &crate::webidl::NonSharedBufferSource<'_>,
) -> Option<bytes::Bytes> {
    let (store, offset, len) = source.backing_range(scope)?;
    if len == 0 {
        return Some(bytes::Bytes::new());
    }
    Some(bytes::Bytes::from_owner(BackingSlice { store, offset, len }))
}

/// Like `bytes_of` for any ArrayBuffer or ArrayBufferView value.
pub(crate) fn bytes_of_value(
    scope: &mut v8::PinScope<'_, '_>,
    value: v8::Local<'_, v8::Value>,
) -> Option<bytes::Bytes> {
    let (store, offset, len) = if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
        (buffer.get_backing_store(), 0, buffer.byte_length())
    } else {
        let view = v8::Local::<v8::ArrayBufferView>::try_from(value).ok()?;
        (view.buffer(scope)?.get_backing_store(), view.byte_offset(), view.byte_length())
    };
    if store.is_shared() || offset.checked_add(len).is_none_or(|end| end > store.byte_length()) {
        return None;
    }
    if len == 0 {
        return Some(bytes::Bytes::new());
    }
    Some(bytes::Bytes::from_owner(BackingSlice { store, offset, len }))
}

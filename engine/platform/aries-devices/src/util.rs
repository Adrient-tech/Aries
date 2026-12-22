//! Small argument helpers shared by the backends.

use crate::error::{DeviceError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::sync::{Mutex, MutexGuard};

/// Lock a mutex and keep going if a worker thread panicked while holding it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn b64(data: &[u8]) -> String {
    STANDARD.encode(data)
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| DeviceError::type_error(format!("missing string argument `{key}`")))
}

pub(crate) fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

pub(crate) fn arg_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

/// Bytes arrive from the page as a base64 string.
pub(crate) fn arg_bytes(args: &Value, key: &str) -> Result<Vec<u8>> {
    let text = arg_str(args, key)?;
    STANDARD
        .decode(text)
        .map_err(|_| DeviceError::type_error(format!("argument `{key}` is not valid base64")))
}

pub(crate) fn hex4(value: u16) -> String {
    format!("{value:04x}")
}

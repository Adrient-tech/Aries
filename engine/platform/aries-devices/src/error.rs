//! Errors that map one to one onto DOMException names in the page.

use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct DeviceError {
    /// DOMException name, for example `NotAllowedError`.
    pub name: &'static str,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, DeviceError>;

impl DeviceError {
    pub fn new(name: &'static str, message: impl Into<String>) -> Self {
        Self { name, message: message.into() }
    }
    pub fn not_allowed(message: impl Into<String>) -> Self {
        Self::new("NotAllowedError", message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NotFoundError", message)
    }
    pub fn not_supported(message: impl Into<String>) -> Self {
        Self::new("NotSupportedError", message)
    }
    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::new("InvalidStateError", message)
    }
    pub fn network(message: impl Into<String>) -> Self {
        Self::new("NetworkError", message)
    }
    pub fn security(message: impl Into<String>) -> Self {
        Self::new("SecurityError", message)
    }
    pub fn invalid_access(message: impl Into<String>) -> Self {
        Self::new("InvalidAccessError", message)
    }
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::new("TypeError", message)
    }
    pub fn to_json(&self) -> Value {
        json!({ "error": { "name": self.name, "message": self.message } })
    }
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

impl std::error::Error for DeviceError {}

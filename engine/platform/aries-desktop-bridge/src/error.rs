//! One error type for every bridge call. `kind` is stable and is mapped by the
//! renderer to a DOMException name; `message` is for the developer console.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The desktop service or tool needed for this API is missing on this machine.
    Unavailable,
    /// The user or the system refused (permission, portal denied, GeoClue agent denied).
    Denied,
    /// The user dismissed a picker or the call was cancelled.
    Cancelled,
    Timeout,
    /// A file or directory does not exist.
    NotFound,
    /// A file was asked for where a directory is, or the reverse.
    TypeMismatch,
    /// The caller passed bad arguments.
    Invalid,
    /// Anything else (I/O error, D-Bus error, server error).
    Failed,
}

impl ErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Unavailable => "unavailable",
            ErrorKind::Denied => "denied",
            ErrorKind::Cancelled => "cancelled",
            ErrorKind::Timeout => "timeout",
            ErrorKind::NotFound => "not-found",
            ErrorKind::TypeMismatch => "type-mismatch",
            ErrorKind::Invalid => "invalid",
            ErrorKind::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unavailable, message)
    }
    pub fn denied(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Denied, message)
    }
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Cancelled, message)
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message)
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Failed, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        let kind = match error.kind() {
            std::io::ErrorKind::PermissionDenied => ErrorKind::Denied,
            std::io::ErrorKind::NotFound => ErrorKind::NotFound,
            std::io::ErrorKind::TimedOut => ErrorKind::Timeout,
            _ => ErrorKind::Failed,
        };
        Self::new(kind, error.to_string())
    }
}

impl From<zbus::Error> for Error {
    fn from(error: zbus::Error) -> Self {
        let text = error.to_string();
        // A missing service or an access-control refusal is not a plain failure.
        let kind = if text.contains("ServiceUnknown") || text.contains("NameHasNoOwner") || text.contains("No such file") || text.contains("Connection refused") {
            ErrorKind::Unavailable
        } else if text.contains("AccessDenied") || text.contains("NotAuthorized") {
            ErrorKind::Denied
        } else {
            ErrorKind::Failed
        };
        Self::new(kind, text)
    }
}

impl From<zbus::fdo::Error> for Error {
    fn from(error: zbus::fdo::Error) -> Self {
        Self::from(zbus::Error::from(error))
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::invalid(error.to_string())
    }
}

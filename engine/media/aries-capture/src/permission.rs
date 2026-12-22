//! Permission gate for capture.
//!
//! The browser installs its permission bubble at start-up (browser/aries/src/main.rs): call [`set_permission_handler`] once at
//! start-up with a closure that shows the prompt and blocks until the user
//! answers. It is called on a capture worker thread, never on the script
//! thread, so blocking is fine. Without a handler, access is DENIED unless
//! the environment variable `ARIES_MEDIA_PERMISSION=allow` is set (for
//! development only).

use parking_lot::RwLock;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionKind {
    Camera,
    Microphone,
    /// Screen share. The desktop portal shows its own picker as well.
    Screen,
}

type Handler = Arc<dyn Fn(&str, &[PermissionKind]) -> bool + Send + Sync>;

static HANDLER: RwLock<Option<Handler>> = RwLock::new(None);

/// Installs the permission UI. `origin` is the serialized web origin; `kinds`
/// are asked together (camera and microphone of one `getUserMedia` call are one question).
pub fn set_permission_handler(handler: impl Fn(&str, &[PermissionKind]) -> bool + Send + Sync + 'static) {
    *HANDLER.write() = Some(Arc::new(handler));
}

/// Asks the user whether `origin` may use `kind`. Returns true when allowed.
pub fn request_permission(origin: &str, kind: PermissionKind) -> bool {
    request_permissions(origin, &[kind])
}

/// Asks once for several kinds together. Returns true when all are allowed.
pub fn request_permissions(origin: &str, kinds: &[PermissionKind]) -> bool {
    if kinds.is_empty() {
        return true;
    }
    let handler = HANDLER.read().clone();
    match handler {
        Some(handler) => handler(origin, kinds),
        None => std::env::var("ARIES_MEDIA_PERMISSION").is_ok_and(|value| value == "allow"),
    }
}

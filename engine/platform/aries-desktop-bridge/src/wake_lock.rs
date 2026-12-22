//! Screen Wake Lock. Takes a systemd-logind "idle" inhibitor (the same lock
//! `systemd-inhibit --what=idle` takes) and, when the desktop provides it,
//! an `org.freedesktop.ScreenSaver` inhibit so GNOME/KDE do not blank the
//! screen. Dropping the lock closes the logind file descriptor.

use crate::error::{Error, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::atomic::{AtomicU64, Ordering}};
use zbus::{blocking::Connection, zvariant::OwnedFd};

struct Held {
    owner: u64,
    _logind: OwnedFd,
    screensaver: Option<(Connection, u32)>,
}

static HELD: Mutex<Option<HashMap<u64, Held>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// `args`: reason (optional text). Returns `{ id }`.
pub fn acquire(owner: u64, args: &Value) -> Result<Value> {
    let reason = args.get("reason").and_then(Value::as_str).unwrap_or("A page is keeping the screen on");
    let system = Connection::system()?;
    let reply = system.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Inhibit",
        &("idle", "Aries", reason, "block"),
    )?;
    let fd: OwnedFd = reply.body().deserialize()?;

    // Best effort: the desktop screensaver service (not present everywhere).
    let screensaver = Connection::session().ok().and_then(|session| {
        let cookie: u32 = session
            .call_method(
                Some("org.freedesktop.ScreenSaver"),
                "/org/freedesktop/ScreenSaver",
                Some("org.freedesktop.ScreenSaver"),
                "Inhibit",
                &("Aries", reason),
            )
            .ok()?
            .body()
            .deserialize()
            .ok()?;
        Some((session, cookie))
    });

    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    HELD.lock().get_or_insert_with(HashMap::new).insert(id, Held { owner, _logind: fd, screensaver });
    Ok(json!({ "id": id }))
}

fn release_held(held: Held) {
    if let Some((session, cookie)) = held.screensaver {
        let _ = session.call_method(
            Some("org.freedesktop.ScreenSaver"),
            "/org/freedesktop/ScreenSaver",
            Some("org.freedesktop.ScreenSaver"),
            "UnInhibit",
            &(cookie,),
        );
    }
    // `_logind` drops here and the inhibitor ends.
}

pub fn release(args: &Value) -> Result<Value> {
    let id = args.get("id").and_then(Value::as_u64).ok_or_else(|| Error::invalid("wake.release needs an id"))?;
    let held = HELD.lock().as_mut().and_then(|map| map.remove(&id));
    if let Some(held) = held {
        release_held(held);
    }
    Ok(Value::Null)
}

/// Release every lock an owner still holds (page closed or navigated).
pub fn release_owner(owner: u64) {
    let mut taken = Vec::new();
    if let Some(map) = HELD.lock().as_mut() {
        let ids: Vec<u64> = map.iter().filter(|(_, held)| held.owner == owner).map(|(id, _)| *id).collect();
        for id in ids {
            if let Some(held) = map.remove(&id) {
                taken.push(held);
            }
        }
    }
    for held in taken {
        release_held(held);
    }
}

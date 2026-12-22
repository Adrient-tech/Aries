//! One cookie jar for every renderer process of the browser.
//!
//! Each renderer process has its own copy of the profile jar (the engine
//! reads and writes cookies in process). This module connects those copies to
//! a hub in the browser process, which is the single owner of the cookies
//! (and writes them to disk): every change a process makes goes out through
//! the sink installed with [`set_process_cookie_sink`], and changes from the
//! hub are applied here with [`apply_process_cookie_bytes`]. The result is
//! one jar that all tabs see, within a few milliseconds: a login or logout in
//! one tab is visible in every other tab of the same profile.
//!
//! Only the process's profile jar takes part (the one made by
//! `BrowserCookieStoreHandle::deferred`). Jars made some other way (the
//! network helper's copy, which has its own mirror) are not touched. Changes
//! that arrive before the jar exists are kept (at most [`MAX_BACKLOG`]) and
//! replayed when the jar is first used.

use super::{BrowserCookieObserver, BrowserCookieStore, BrowserCookieStoreHandle, StoredCookieMutation};
use crate::StoredCookie;
use aries_ipc::Wire;
use parking_lot::{Mutex, RwLock};
use std::{
    cell::Cell,
    sync::{Arc, Weak, atomic::Ordering},
};

/// Receives the encoded form of every local change of the profile jar.
type Sink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

/// Changes kept for a jar that is not created yet.
pub const MAX_BACKLOG: usize = 200_000;

static SINK: RwLock<Option<Sink>> = RwLock::new(None);
static REGISTRY: Mutex<Vec<Weak<BrowserCookieStoreHandle>>> = Mutex::new(Vec::new());
static BACKLOG: Mutex<Vec<StoredCookieMutation>> = Mutex::new(Vec::new());

thread_local! {
    /// Set while a change from the hub is applied, so it is not sent back.
    static APPLYING: Cell<bool> = const { Cell::new(false) };
}

/// Installs the sink for local changes. Call once, before the jar is first
/// used. The sink runs with the jar locked: it must only queue the bytes.
pub fn set_process_cookie_sink(sink: impl Fn(Vec<u8>) + Send + Sync + 'static) {
    *SINK.write() = Some(Arc::new(sink));
}

/// Whether a sink is installed (this process shares its jar).
pub fn process_cookie_sink_installed() -> bool {
    SINK.read().is_some()
}

/// One cookie change as bytes (the form that travels between processes).
pub fn mutation_to_bytes(mutation: &StoredCookieMutation) -> Vec<u8> {
    mutation.to_bytes()
}

/// Reads one cookie change; `None` for anything that is not exactly one.
pub fn mutation_from_bytes(bytes: &[u8]) -> Option<StoredCookieMutation> {
    StoredCookieMutation::from_bytes(bytes).ok()
}

/// A list of cookies as bytes (a snapshot for a new process).
pub fn cookies_to_bytes(cookies: &[StoredCookie]) -> Vec<u8> {
    cookies.to_vec().to_bytes()
}

/// Reads a list of cookies; `None` for malformed bytes.
pub fn cookies_from_bytes(bytes: &[u8]) -> Option<Vec<StoredCookie>> {
    Vec::<StoredCookie>::from_bytes(bytes).ok()
}

/// Applies one change from the hub to this process's profile jar.
/// Returns false for malformed bytes.
pub fn apply_process_cookie_bytes(bytes: &[u8]) -> bool {
    let Some(mutation) = mutation_from_bytes(bytes) else { return false };
    apply_many(vec![mutation]);
    true
}

/// Applies a snapshot of cookies from the hub (as upserts).
/// Returns false for malformed bytes.
pub fn apply_process_cookie_snapshot(bytes: &[u8]) -> bool {
    let Some(cookies) = cookies_from_bytes(bytes) else { return false };
    apply_many(cookies.into_iter().map(|cookie| StoredCookieMutation::Upsert { cookie }).collect());
    true
}

fn apply_many(mutations: Vec<StoredCookieMutation>) {
    let handles: Vec<Arc<BrowserCookieStoreHandle>> =
        REGISTRY.lock().iter().filter_map(Weak::upgrade).collect();
    let mut applied = false;
    for handle in handles {
        if !handle.hub_attached.load(Ordering::SeqCst) {
            continue;
        }
        if let Some(Ok(mut jar)) = handle.lock_if_initialized() {
            APPLYING.with(|flag| flag.set(true));
            for mutation in &mutations {
                jar.apply_mirrored_mutation(mutation.clone());
            }
            APPLYING.with(|flag| flag.set(false));
            applied = true;
        }
    }
    if !applied {
        let mut backlog = BACKLOG.lock();
        let room = MAX_BACKLOG.saturating_sub(backlog.len());
        backlog.extend(mutations.into_iter().take(room));
    }
}

pub(super) fn register(handle: &Arc<BrowserCookieStoreHandle>) {
    let mut registry = REGISTRY.lock();
    registry.retain(|known| known.strong_count() > 0);
    registry.push(Arc::downgrade(handle));
}

/// Called whenever the jar behind `handle` is locked: the first time, it
/// replays the changes that arrived early and starts reporting local changes.
pub(super) fn attach(handle: &BrowserCookieStoreHandle, store: &mut BrowserCookieStore) {
    if !handle.profile_jar || !process_cookie_sink_installed() {
        return;
    }
    if handle.hub_attached.swap(true, Ordering::SeqCst) {
        return;
    }
    let backlog = std::mem::take(&mut *BACKLOG.lock());
    for mutation in backlog {
        store.apply_mirrored_mutation(mutation);
    }
    store.add_mirror_observer(Arc::new(HubObserver));
}

#[derive(Debug)]
struct HubObserver;

impl BrowserCookieObserver for HubObserver {
    fn changed(&self, change: StoredCookieMutation) {
        if APPLYING.with(Cell::get) {
            return;
        }
        let sink = SINK.read().clone();
        if let Some(sink) = sink {
            sink(mutation_to_bytes(&change));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_from_the_hub_is_not_sent_back_and_reaches_the_jar() {
        let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let record = sent.clone();
        set_process_cookie_sink(move |bytes| record.lock().push(bytes));
        let handle = BrowserCookieStoreHandle::deferred(|| Ok(BrowserCookieStore::default()));
        drop(handle.lock().unwrap());
        assert!(handle.hub_attached.load(Ordering::SeqCst));
        assert!(apply_process_cookie_bytes(&StoredCookieMutation::Clear.to_bytes()));
        assert!(sent.lock().is_empty());
        assert!(!apply_process_cookie_bytes(&[250]));
    }
}

//! Periodic Background Sync scheduler and tag persistence.
//!
//! Registrations used to live only in memory and nothing ever fired the
//! `periodicsync` event on its own. This file adds:
//!   * a background thread that fires each registered tag once
//!     `max(minInterval, floor)` has passed, while the browser is open;
//!   * a small JSON sidecar next to the Service Worker resource store
//!     (`<store>.periodic-sync.json`) so tags survive a restart.
//!
//! The floor stops pages from asking for very frequent wake-ups. It is one
//! hour by default; `ARIES_PERIODIC_SYNC_MIN_INTERVAL_MS` overrides it (used
//! for testing). Timers restart on launch: a restored tag first fires one
//! interval after the browser starts.
//!
//! The same scheduler is reusable by extension service workers: any
//! registration in this runtime with an active version is covered.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use super::*;

/// How often the scheduler thread checks for due tags.
const PERIODIC_SYNC_TICK: Duration = Duration::from_secs(30);
/// Default minimum gap between two firings of one tag.
const PERIODIC_SYNC_DEFAULT_FLOOR_MS: u64 = 60 * 60 * 1000;
const PERIODIC_SYNC_FLOOR_ENV: &str = "ARIES_PERIODIC_SYNC_MIN_INTERVAL_MS";

fn periodic_sync_floor() -> Duration {
    let ms = std::env::var(PERIODIC_SYNC_FLOOR_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(PERIODIC_SYNC_DEFAULT_FLOOR_MS);
    Duration::from_millis(ms)
}

fn load_periodic_sync_sidecar(path: &std::path::Path) -> BTreeMap<String, BTreeMap<String, u64>> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

impl ServiceWorkerRuntimeService {
    fn periodic_sync_sidecar_path(&self) -> Option<PathBuf> {
        let store_path = self.inner.resource_store.lock().json_path()?;
        let file_name = store_path.file_name()?.to_string_lossy().into_owned();
        Some(store_path.with_file_name(format!("{file_name}.periodic-sync.json")))
    }

    /// Starts the scheduler at runtime creation when tags were saved earlier.
    pub(super) fn start_periodic_sync_scheduler_if_persisted(&self) {
        let has_tags = self
            .periodic_sync_sidecar_path()
            .is_some_and(|path| !load_periodic_sync_sidecar(&path).is_empty());
        if has_tags {
            let mut state = self.inner.state.lock();
            self.start_periodic_sync_scheduler_locked(&mut state);
        }
    }

    /// Starts the scheduler thread once. The thread holds only a weak
    /// reference and exits when the runtime is dropped.
    pub(super) fn start_periodic_sync_scheduler_locked(
        &self,
        state: &mut ServiceWorkerRuntimeState,
    ) {
        if state.periodic_sync_scheduler_started {
            return;
        }
        state.periodic_sync_scheduler_started = true;
        let weak = self.downgrade();
        let _ = std::thread::Builder::new()
            .name("service-worker-periodic-sync".to_owned())
            .spawn(move || {
                loop {
                    std::thread::sleep(PERIODIC_SYNC_TICK);
                    let Some(service) = weak.upgrade() else {
                        return;
                    };
                    service.run_periodic_sync_tick(Instant::now());
                }
            });
    }

    /// Loads saved tags into the in-memory records for every registration
    /// that now has an active version. Call before changing any tag so a
    /// saved-but-not-yet-loaded tag is neither lost nor revived.
    pub(super) fn restore_periodic_sync_persisted_locked(
        &self,
        state: &mut ServiceWorkerRuntimeState,
    ) {
        if state.periodic_sync_persisted.is_none() {
            let loaded = self
                .periodic_sync_sidecar_path()
                .map(|path| load_periodic_sync_sidecar(&path))
                .unwrap_or_default();
            state.periodic_sync_persisted = Some(loaded);
        }
        let persisted = state.periodic_sync_persisted.clone().unwrap_or_default();
        let mut restore = Vec::new();
        let mut seen = Vec::new();
        for registration in state.registrations.values() {
            if registration.pending_unregistration
                || registration.active_version_id.is_none()
                || state.periodic_sync_restored.contains(&registration.id)
            {
                continue;
            }
            seen.push(registration.id);
            let key = format!(
                "{} {}",
                registration.storage_key,
                registration.scope_url.as_str()
            );
            if let Some(tags) = persisted.get(&key) {
                restore.push((registration.id, tags.clone()));
            }
        }
        for (registration_id, tags) in restore {
            for (tag, min_interval_ms) in tags {
                state
                    .periodic_sync_registrations
                    .entry((registration_id, tag))
                    .or_insert_with(|| {
                        ServiceWorkerPeriodicSyncRegistrationRecord::new(min_interval_ms)
                    });
            }
        }
        state.periodic_sync_restored.extend(seen);
    }

    /// Writes the current tags to the sidecar and makes sure the scheduler
    /// runs. Call after every register or unregister.
    pub(super) fn note_periodic_sync_changed_locked(&self, state: &mut ServiceWorkerRuntimeState) {
        self.start_periodic_sync_scheduler_locked(state);
        let Some(path) = self.periodic_sync_sidecar_path() else {
            return;
        };
        let mut next = state.periodic_sync_persisted.clone().unwrap_or_default();
        for registration in state.registrations.values() {
            // Only registrations whose tags were loaded are authoritative.
            if !state.periodic_sync_restored.contains(&registration.id) {
                continue;
            }
            let key = format!(
                "{} {}",
                registration.storage_key,
                registration.scope_url.as_str()
            );
            let tags: BTreeMap<String, u64> = state
                .periodic_sync_registrations
                .iter()
                .filter(|((id, _), _)| *id == registration.id)
                .map(|((_, tag), record)| (tag.clone(), record.min_interval_ms))
                .collect();
            if tags.is_empty() {
                next.remove(&key);
            } else {
                next.insert(key, tags);
            }
        }
        if state.periodic_sync_persisted.as_ref() != Some(&next) {
            if let Ok(bytes) = serde_json::to_vec_pretty(&next) {
                let _ = aries_browser_profile::write_profile_file(
                    &path,
                    &bytes,
                    "Service Worker periodic sync tags",
                );
            }
            state.periodic_sync_persisted = Some(next);
        }
    }

    /// Fires every idle tag whose interval has passed. Returns how many
    /// events were accepted. Called by the scheduler thread; also usable
    /// directly by a host that owns its own clock.
    pub(crate) fn run_periodic_sync_tick(&self, now: Instant) -> usize {
        let due = {
            let mut guard = self.inner.state.lock();
            let state = &mut *guard;
            self.restore_periodic_sync_persisted_locked(state);
            let floor = periodic_sync_floor();
            let due_keys: Vec<(ServiceWorkerRegistrationId, String)> = state
                .periodic_sync_registrations
                .iter()
                .filter(|(_, record)| {
                    let interval = Duration::from_millis(record.min_interval_ms).max(floor);
                    record.is_idle()
                        && record
                            .last_fired
                            .map_or(true, |last| now.saturating_duration_since(last) >= interval)
                })
                .map(|(key, _)| key.clone())
                .collect();
            let mut due = Vec::new();
            for (registration_id, tag) in due_keys {
                let Some(registration) = state.registrations.get(&registration_id) else {
                    continue;
                };
                if registration.pending_unregistration {
                    continue;
                }
                due.push((registration.scope_url.clone(), tag.clone()));
                // Reset the timer even if dispatch is refused, so a worker that
                // cannot start is retried one interval later, not every tick.
                if let Some(record) = state
                    .periodic_sync_registrations
                    .get_mut(&(registration_id, tag))
                {
                    record.last_fired = Some(now);
                }
            }
            due
        };
        due.into_iter()
            .filter(|(scope_url, tag)| self.dispatch_periodic_sync_for_scope(scope_url, tag))
            .count()
    }
}

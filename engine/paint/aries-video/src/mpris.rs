//! Media Session -> desktop media controls.
//!
//! Pages describe what they play through `navigator.mediaSession` (metadata,
//! playback state, position, action handlers). The renderer forwards that here
//! with `update()`. On Linux (feature `mpris`) the active page is exported on
//! the session bus as an MPRIS player, `org.mpris.MediaPlayer2.aries.instance<pid>`,
//! so the desktop's media keys, lock screen and `playerctl` can show and control
//! it. Key presses and remote commands come back as `MediaAction`s that the
//! renderer takes with `take_actions()` and runs through the page's handlers.
//!
//! One player is exported for the whole browser: the session that most recently
//! started playing (or changed) is the active one, like Chrome.
//!
//! Without the `mpris` feature, or off Linux, or without a session bus, the hub
//! still tracks state and `take_actions` just stays empty.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

/// A command from the desktop, named like `MediaSessionAction`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaAction {
    Play,
    Pause,
    Stop,
    PreviousTrack,
    NextTrack,
    /// Jump by this many seconds (negative goes back). MPRIS `Seek`.
    SeekBy(f64),
    /// Jump to this many seconds. MPRIS `SetPosition`.
    SeekTo(f64),
}

impl MediaAction {
    /// The `MediaSessionAction` name a page registers a handler under.
    pub fn name(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Pause => "pause",
            Self::Stop => "stop",
            Self::PreviousTrack => "previoustrack",
            Self::NextTrack => "nexttrack",
            Self::SeekBy(offset) if offset < 0.0 => "seekbackward",
            Self::SeekBy(_) => "seekforward",
            Self::SeekTo(_) => "seekto",
        }
    }
}

/// `MediaMetadata`, flattened for the desktop.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// The best `artwork` entry as an absolute URL.
    pub artwork_url: Option<String>,
    /// From `setPositionState({ duration })`.
    pub duration_secs: Option<f64>,
}

/// `MediaSessionPlaybackState`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Playback {
    #[default]
    None,
    Paused,
    Playing,
}

/// A partial state change; `None` fields keep their value.
#[derive(Clone, Debug, Default)]
pub struct SessionUpdate {
    pub metadata: Option<Option<SessionMetadata>>,
    pub playback: Option<Playback>,
    /// Current time in seconds, from `setPositionState`.
    pub position_secs: Option<f64>,
    pub rate: Option<f64>,
    /// Names of the registered action handlers ("play", "seekto", ...).
    pub actions: Option<Vec<String>>,
}

#[derive(Default)]
struct SessionState {
    metadata: Option<SessionMetadata>,
    playback: Playback,
    position_us: i64,
    position_at: Option<Instant>,
    rate: f64,
    actions: Vec<String>,
    pending: VecDeque<MediaAction>,
    touched: u64,
}

impl SessionState {
    fn supports(&self, action: &str) -> bool {
        self.actions.iter().any(|name| name == action)
    }

    fn current_position_us(&self) -> i64 {
        let elapsed = match (self.playback, self.position_at) {
            (Playback::Playing, Some(at)) => at.elapsed().as_secs_f64() * self.rate.max(0.0),
            _ => 0.0,
        };
        self.position_us + (elapsed * 1_000_000.0) as i64
    }
}

#[derive(Default)]
struct Shared {
    sessions: HashMap<u64, SessionState>,
    clock: u64,
}

impl Shared {
    /// The session the desktop sees: playing ones first, newest change wins.
    fn active(&self) -> Option<(&u64, &SessionState)> {
        self.sessions
            .iter()
            .filter(|(_, session)| session.playback != Playback::None || session.metadata.is_some())
            .max_by_key(|(_, session)| (session.playback == Playback::Playing, session.touched))
    }

    fn push_action(&mut self, action: MediaAction) {
        let Some(id) = self.active().map(|(id, _)| *id) else {
            return;
        };
        if let Some(session) = self.sessions.get_mut(&id) {
            // A page that never reads its queue must not grow it forever.
            if session.pending.len() >= 32 {
                session.pending.pop_front();
            }
            session.pending.push_back(action);
        }
    }
}

struct Hub {
    shared: std::sync::Arc<Mutex<Shared>>,
    next_id: AtomicU64,
    #[cfg(all(target_os = "linux", feature = "mpris"))]
    service: dbus::Service,
}

fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    HUB.get_or_init(|| {
        let shared = std::sync::Arc::new(Mutex::new(Shared::default()));
        Hub {
            #[cfg(all(target_os = "linux", feature = "mpris"))]
            service: dbus::Service::new(shared.clone()),
            shared,
            next_id: AtomicU64::new(1),
        }
    })
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Registers a page's media session and returns its id for `update`,
/// `take_actions` and `unregister`.
pub fn register_session() -> u64 {
    let hub = hub();
    let id = hub.next_id.fetch_add(1, Ordering::Relaxed);
    let mut shared = lock(&hub.shared);
    shared.clock += 1;
    let touched = shared.clock;
    shared.sessions.insert(
        id,
        SessionState { rate: 1.0, touched, ..SessionState::default() },
    );
    id
}

/// Forgets a session (page closed or navigated). Hides the player if it was active.
pub fn unregister_session(id: u64) {
    let hub = hub();
    lock(&hub.shared).sessions.remove(&id);
    #[cfg(all(target_os = "linux", feature = "mpris"))]
    hub.service.changed(dbus::Change::all());
}

/// Applies a state change from the page.
pub fn update_session(id: u64, update: SessionUpdate) {
    let hub = hub();
    {
        let mut shared = lock(&hub.shared);
        shared.clock += 1;
        let touched = shared.clock;
        let Some(session) = shared.sessions.get_mut(&id) else {
            return;
        };
        if let Some(metadata) = update.metadata {
            session.metadata = metadata;
        }
        if let Some(playback) = update.playback {
            // Pausing or resuming must not lose the position that was running.
            session.position_us = session.current_position_us();
            session.position_at = Some(Instant::now());
            session.playback = playback;
        }
        if let Some(position) = update.position_secs.filter(|seconds| seconds.is_finite()) {
            session.position_us = (position.max(0.0) * 1_000_000.0) as i64;
            session.position_at = Some(Instant::now());
        }
        if let Some(rate) = update.rate.filter(|rate| rate.is_finite()) {
            session.position_us = session.current_position_us();
            session.position_at = Some(Instant::now());
            session.rate = rate;
        }
        if let Some(actions) = update.actions {
            session.actions = actions;
        }
        session.touched = touched;
    }
    #[cfg(all(target_os = "linux", feature = "mpris"))]
    hub.service.changed(dbus::Change::all());
}

/// Takes the commands the desktop sent to this session since the last call.
pub fn take_actions(id: u64) -> Vec<MediaAction> {
    let hub = hub();
    lock(&hub.shared)
        .sessions
        .get_mut(&id)
        .map(|session| session.pending.drain(..).collect())
        .unwrap_or_default()
}

/// True when the desktop integration is running (the session bus was reached).
pub fn desktop_integration_active() -> bool {
    #[cfg(all(target_os = "linux", feature = "mpris"))]
    {
        hub().service.is_running()
    }
    #[cfg(not(all(target_os = "linux", feature = "mpris")))]
    {
        false
    }
}

#[cfg(all(target_os = "linux", feature = "mpris"))]
mod dbus {
    use super::{MediaAction, Playback, Shared, lock};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex};
    use zbus::connection::Builder;
    use zbus::interface;
    use zbus::zvariant::{Array, ObjectPath, OwnedValue, Value};

    const PATH: &str = "/org/mpris/MediaPlayer2";
    const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

    /// Which property groups to announce as changed.
    #[derive(Clone, Copy)]
    pub(super) struct Change;

    impl Change {
        pub(super) fn all() -> Self {
            Self
        }
    }

    pub(super) struct Service {
        shared: Arc<Mutex<Shared>>,
        running: Arc<AtomicBool>,
        tx: Mutex<Option<Sender<Change>>>,
        started: AtomicBool,
    }

    impl Service {
        pub(super) fn new(shared: Arc<Mutex<Shared>>) -> Self {
            Self {
                shared,
                running: Arc::new(AtomicBool::new(false)),
                tx: Mutex::new(None),
                started: AtomicBool::new(false),
            }
        }

        pub(super) fn is_running(&self) -> bool {
            self.running.load(Ordering::Relaxed)
        }

        /// Starts the bus thread the first time a session has something to show.
        pub(super) fn changed(&self, change: Change) {
            let has_content = lock(&self.shared).active().is_some();
            if !self.started.load(Ordering::Acquire) {
                if !has_content || self.started.swap(true, Ordering::AcqRel) {
                    return;
                }
                let (tx, rx) = channel::<Change>();
                *self.tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
                let shared = self.shared.clone();
                let running = self.running.clone();
                let spawned = std::thread::Builder::new()
                    .name("aries-mpris".into())
                    .spawn(move || {
                        if let Err(error) = zbus::block_on(serve(shared, running.clone(), rx)) {
                            running.store(false, Ordering::Relaxed);
                            if std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
                                eprintln!("[media] MPRIS unavailable: {error}");
                            }
                        }
                    });
                if spawned.is_err() {
                    return;
                }
            }
            if let Some(tx) = self.tx.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                let _ = tx.send(change);
            }
        }
    }

    async fn serve(
        shared: Arc<Mutex<Shared>>,
        running: Arc<AtomicBool>,
        changes: std::sync::mpsc::Receiver<Change>,
    ) -> zbus::Result<()> {
        let name = format!("org.mpris.MediaPlayer2.aries.instance{}", std::process::id());
        let connection = Builder::session()?
            .name(name)?
            .serve_at(PATH, Root)?
            .serve_at(PATH, Player { shared })?
            .build()
            .await?;
        running.store(true, Ordering::Relaxed);
        let player = connection
            .object_server()
            .interface::<_, Player>(PATH)
            .await?;
        // `zbus` drives the connection on its own executor thread, so waiting
        // for the next change here does not stall D-Bus traffic.
        while let Ok(_change) = changes.recv() {
            // Drop queued duplicates; one announcement covers them all.
            while changes.try_recv().is_ok() {}
            let guard = player.get().await;
            let emitter = player.signal_emitter();
            guard.playback_status_changed(emitter).await?;
            guard.metadata_changed(emitter).await?;
            guard.can_go_next_changed(emitter).await?;
            guard.can_go_previous_changed(emitter).await?;
            guard.can_play_changed(emitter).await?;
            guard.can_pause_changed(emitter).await?;
            guard.can_seek_changed(emitter).await?;
            guard.rate_changed(emitter).await?;
        }
        Ok(())
    }

    fn owned<'a>(value: impl Into<Value<'a>>) -> OwnedValue {
        OwnedValue::try_from(value.into()).expect("D-Bus value without file descriptors")
    }

    struct Root;

    #[interface(name = "org.mpris.MediaPlayer2")]
    impl Root {
        fn raise(&self) {}

        fn quit(&self) {}

        #[zbus(property)]
        fn can_quit(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn can_raise(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn has_track_list(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn identity(&self) -> String {
            "Aries".to_owned()
        }

        #[zbus(property)]
        fn desktop_entry(&self) -> String {
            "aries".to_owned()
        }

        #[zbus(property)]
        fn supported_uri_schemes(&self) -> Vec<String> {
            Vec::new()
        }

        #[zbus(property)]
        fn supported_mime_types(&self) -> Vec<String> {
            Vec::new()
        }
    }

    struct Player {
        shared: Arc<Mutex<Shared>>,
    }

    impl Player {
        fn send(&self, action: MediaAction) {
            lock(&self.shared).push_action(action);
        }

        fn flag(&self, check: impl Fn(&super::SessionState) -> bool) -> bool {
            lock(&self.shared)
                .active()
                .is_some_and(|(_, session)| check(session))
        }
    }

    #[interface(name = "org.mpris.MediaPlayer2.Player")]
    impl Player {
        fn next(&self) {
            self.send(MediaAction::NextTrack);
        }

        fn previous(&self) {
            self.send(MediaAction::PreviousTrack);
        }

        fn pause(&self) {
            self.send(MediaAction::Pause);
        }

        fn play_pause(&self) {
            let playing = lock(&self.shared)
                .active()
                .is_some_and(|(_, session)| session.playback == Playback::Playing);
            self.send(if playing { MediaAction::Pause } else { MediaAction::Play });
        }

        fn stop(&self) {
            self.send(MediaAction::Stop);
        }

        fn play(&self) {
            self.send(MediaAction::Play);
        }

        /// Relative seek in microseconds.
        fn seek(&self, offset: i64) {
            self.send(MediaAction::SeekBy(offset as f64 / 1_000_000.0));
        }

        fn set_position(&self, _track_id: ObjectPath<'_>, position: i64) {
            self.send(MediaAction::SeekTo(position.max(0) as f64 / 1_000_000.0));
        }

        fn open_uri(&self, _uri: String) {}

        #[zbus(property)]
        fn playback_status(&self) -> String {
            match lock(&self.shared).active().map(|(_, session)| session.playback) {
                Some(Playback::Playing) => "Playing",
                Some(Playback::Paused) => "Paused",
                _ => "Stopped",
            }
            .to_owned()
        }

        #[zbus(property)]
        fn rate(&self) -> f64 {
            lock(&self.shared)
                .active()
                .map_or(1.0, |(_, session)| session.rate)
        }

        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, OwnedValue> {
            let shared = lock(&self.shared);
            let mut map = HashMap::new();
            let Some((id, session)) = shared.active() else {
                map.insert(
                    "mpris:trackid".to_owned(),
                    owned(ObjectPath::try_from(NO_TRACK).expect("valid object path")),
                );
                return map;
            };
            let track = format!("/org/aries/MediaPlayer2/Track/{id}");
            map.insert(
                "mpris:trackid".to_owned(),
                owned(ObjectPath::try_from(track).expect("valid object path")),
            );
            if let Some(metadata) = &session.metadata {
                if !metadata.title.is_empty() {
                    map.insert("xesam:title".to_owned(), owned(metadata.title.clone()));
                }
                if !metadata.artist.is_empty() {
                    map.insert(
                        "xesam:artist".to_owned(),
                        owned(Array::from(vec![metadata.artist.clone()])),
                    );
                }
                if !metadata.album.is_empty() {
                    map.insert("xesam:album".to_owned(), owned(metadata.album.clone()));
                }
                if let Some(url) = &metadata.artwork_url {
                    map.insert("mpris:artUrl".to_owned(), owned(url.clone()));
                }
                if let Some(duration) = metadata.duration_secs.filter(|d| d.is_finite() && *d > 0.0) {
                    map.insert("mpris:length".to_owned(), owned((duration * 1_000_000.0) as i64));
                }
            }
            map
        }

        #[zbus(property)]
        fn volume(&self) -> f64 {
            1.0
        }

        /// Clients poll the position; it is not announced on change (MPRIS rule).
        #[zbus(property(emits_changed_signal = "false"))]
        fn position(&self) -> i64 {
            lock(&self.shared)
                .active()
                .map_or(0, |(_, session)| session.current_position_us())
        }

        #[zbus(property)]
        fn minimum_rate(&self) -> f64 {
            0.25
        }

        #[zbus(property)]
        fn maximum_rate(&self) -> f64 {
            4.0
        }

        #[zbus(property)]
        fn can_go_next(&self) -> bool {
            self.flag(|session| session.supports("nexttrack"))
        }

        #[zbus(property)]
        fn can_go_previous(&self) -> bool {
            self.flag(|session| session.supports("previoustrack"))
        }

        #[zbus(property)]
        fn can_play(&self) -> bool {
            self.flag(|_| true)
        }

        #[zbus(property)]
        fn can_pause(&self) -> bool {
            self.flag(|_| true)
        }

        #[zbus(property)]
        fn can_seek(&self) -> bool {
            self.flag(|session| {
                session.supports("seekto")
                    || session.supports("seekforward")
                    || session.supports("seekbackward")
            })
        }

        #[zbus(property)]
        fn can_control(&self) -> bool {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_state_and_queues_actions_for_the_active_session() {
        let first = register_session();
        let second = register_session();
        update_session(
            first,
            SessionUpdate {
                playback: Some(Playback::Paused),
                actions: Some(vec!["play".into(), "seekto".into()]),
                ..SessionUpdate::default()
            },
        );
        update_session(
            second,
            SessionUpdate { playback: Some(Playback::Playing), ..SessionUpdate::default() },
        );
        {
            let shared = lock(&hub().shared);
            let (active, _) = shared.active().expect("active session");
            assert_eq!(*active, second);
        }
        lock(&hub().shared).push_action(MediaAction::NextTrack);
        assert!(take_actions(first).is_empty());
        assert_eq!(take_actions(second), vec![MediaAction::NextTrack]);
        assert!(take_actions(second).is_empty());
        unregister_session(first);
        unregister_session(second);
    }

    #[test]
    fn seek_actions_use_the_media_session_names() {
        assert_eq!(MediaAction::SeekBy(-5.0).name(), "seekbackward");
        assert_eq!(MediaAction::SeekBy(5.0).name(), "seekforward");
        assert_eq!(MediaAction::SeekTo(1.0).name(), "seekto");
    }
}

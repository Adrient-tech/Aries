//! Per-window routing for work that background threads send to "the
//! window" (AI panel page operations, MCP requests, events of the built-in
//! pages). Each browser window registers its own receiver. An item goes to the
//! window that is in front, or to every window (`broadcast`). Items sent
//! before the first window registers wait and are delivered to it.

// Aries' lint config prefers parking_lot, which this crate does not depend on.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};

use tokio::sync::mpsc;

pub struct WindowRouter<T> {
    windows: Mutex<Vec<(u64, mpsc::UnboundedSender<T>)>>,
    waiting: Mutex<Vec<T>>,
    active: AtomicU64,
}

fn lock<V>(mutex: &Mutex<V>) -> MutexGuard<'_, V> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl<T> WindowRouter<T> {
    pub const fn new() -> Self {
        Self {
            windows: Mutex::new(Vec::new()),
            waiting: Mutex::new(Vec::new()),
            active: AtomicU64::new(0),
        }
    }

    /// Adds a window and returns its receiver. Items that waited for a window
    /// are delivered to the first one.
    pub fn register(&self, window: u64) -> mpsc::UnboundedReceiver<T> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut windows = lock(&self.windows);
        windows.retain(|(id, _)| *id != window);
        for item in lock(&self.waiting).drain(..) {
            let _ = sender.send(item);
        }
        windows.push((window, sender));
        receiver
    }

    pub fn unregister(&self, window: u64) {
        lock(&self.windows).retain(|(id, _)| *id != window);
    }

    /// The window that gets `send_active` items.
    pub fn set_active(&self, window: u64) {
        self.active.store(window, Ordering::Release);
    }

    /// Sends to the window in front, or to any open window when that one is
    /// gone. With no window yet the item waits. Fails only when every window
    /// that was ever registered has closed.
    pub fn send_active(&self, item: T) -> Result<(), ()> {
        let active = self.active.load(Ordering::Acquire);
        let mut windows = lock(&self.windows);
        if windows.is_empty() {
            drop(windows);
            lock(&self.waiting).push(item);
            return Ok(());
        }
        let mut item = Some(item);
        // The active window first, then the others (oldest first).
        let mut order: Vec<usize> = (0..windows.len()).collect();
        order.sort_by_key(|&index| windows[index].0 != active);
        let mut dead = Vec::new();
        for index in order {
            let Some(pending) = item.take() else { break };
            if let Err(error) = windows[index].1.send(pending) {
                item = Some(error.0);
                dead.push(windows[index].0);
            }
        }
        windows.retain(|(id, _)| !dead.contains(id));
        if item.is_some() { Err(()) } else { Ok(()) }
    }
}

impl<T: Clone> WindowRouter<T> {
    /// Sends a copy to every window. With no window yet the item waits.
    pub fn broadcast(&self, item: &T) {
        let mut windows = lock(&self.windows);
        if windows.is_empty() {
            drop(windows);
            lock(&self.waiting).push(item.clone());
            return;
        }
        windows.retain(|(_, sender)| sender.send(item.clone()).is_ok());
    }
}

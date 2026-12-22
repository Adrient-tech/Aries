// Aries: thread-safe stand-ins for `RefCell` and `Cell`.
//
// The style side tables used to be `RefCell`/`Cell`, which made a parallel
// style traversal impossible: two threads reading the same `RefCell` race on
// its non-atomic borrow counter. These wrappers keep the `RefCell`/`Cell`
// method names the side tables already use, so call sites stay the same, and
// back them with a `parking_lot::RwLock`.
//
// Behaviour differences from `RefCell` that callers must know about:
// - `borrow()` takes a *recursive* read lock, so a thread that already holds a
//   read guard can take another one without deadlocking behind a waiting
//   writer. This matches `RefCell`, which also allowed nested shared borrows.
// - A conflicting borrow (a write while the same thread holds any guard of the
//   same cell) deadlocks instead of panicking. `RefCell` panicked in exactly
//   that case, so code that passed its tests never does this.

use std::fmt;

use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// A `RefCell` that can be shared between threads.
pub(crate) struct SyncRefCell<T>(RwLock<T>);

impl<T> SyncRefCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(RwLock::new(value))
    }

    pub(crate) fn borrow(&self) -> RwLockReadGuard<'_, T> {
        self.0.read_recursive()
    }

    pub(crate) fn borrow_mut(&self) -> RwLockWriteGuard<'_, T> {
        self.0.write()
    }

    pub(crate) fn replace(&self, value: T) -> T {
        std::mem::replace(&mut *self.0.write(), value)
    }

    pub(crate) fn take(&self) -> T
    where
        T: Default,
    {
        std::mem::take(&mut *self.0.write())
    }
}

impl<T: Default> Default for SyncRefCell<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: fmt::Debug> fmt::Debug for SyncRefCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.try_read_recursive() {
            Some(value) => f.debug_tuple("SyncRefCell").field(&*value).finish(),
            None => f.write_str("SyncRefCell(<locked>)"),
        }
    }
}

/// A `Cell` for `Copy` values that can be shared between threads.
pub(crate) struct SyncCell<T>(RwLock<T>);

impl<T: Copy> SyncCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(RwLock::new(value))
    }

    pub(crate) fn get(&self) -> T {
        *self.0.read_recursive()
    }

    pub(crate) fn set(&self, value: T) {
        *self.0.write() = value;
    }

    pub(crate) fn take(&self) -> T
    where
        T: Default,
    {
        std::mem::take(&mut *self.0.write())
    }
}

impl<T: Copy + Default> Default for SyncCell<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: Copy + fmt::Debug> fmt::Debug for SyncCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SyncCell").field(&self.get()).finish()
    }
}

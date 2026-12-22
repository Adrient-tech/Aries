//! Table of native WebGPU objects, addressed by the id a script wrapper holds.
//!
//! Script objects stay thin: each carries a numeric id in a private slot and
//! the real wgpu object lives here. The table is per thread (the V8 isolate
//! thread) and holds only Rust data.
//!
//! Entries are removed by `destroy()` calls. Releasing them when the script
//! wrapper is garbage collected is not wired up yet, so a page that drops
//! buffers without destroying them keeps the GPU memory until it navigates
//! away.

use std::{any::Any, cell::RefCell, collections::HashMap, rc::Rc};

struct Store {
    next: u32,
    items: HashMap<u32, Rc<dyn Any>>,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store { next: 1, items: HashMap::new() });
}

pub(crate) fn insert<T: Any>(value: T) -> u32 {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let id = store.next;
        store.next = store.next.wrapping_add(1).max(1);
        store.items.insert(id, Rc::new(value));
        id
    })
}

pub(crate) fn get<T: Any>(id: u32) -> Option<Rc<T>> {
    STORE.with(|store| {
        let item = store.borrow().items.get(&id).cloned()?;
        item.downcast::<T>().ok()
    })
}

pub(crate) fn remove(id: u32) {
    STORE.with(|store| {
        store.borrow_mut().items.remove(&id);
    });
}

//! Events produced off-thread (notification clicked, speech finished, ...).
//! Every event belongs to an `owner`, the id of the page realm that started the
//! call, so one page never reads another page's events. The renderer drains its
//! own queue with [`drain`] from a timer while it has live objects.

use parking_lot::Mutex;
use serde_json::Value;
use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct Event {
    pub owner: u64,
    pub kind: String,
    pub data: Value,
}

const MAX_QUEUED: usize = 4096;
static QUEUE: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

pub fn push(owner: u64, kind: &str, data: Value) {
    let mut queue = QUEUE.lock();
    if queue.len() >= MAX_QUEUED {
        queue.pop_front();
    }
    queue.push_back(Event { owner, kind: kind.to_owned(), data });
}

/// Remove and return the events of `owner`, oldest first.
pub fn drain(owner: u64) -> Vec<Event> {
    let mut queue = QUEUE.lock();
    let mut mine = Vec::new();
    queue.retain(|event| {
        if event.owner == owner {
            mine.push(event.clone());
            false
        } else {
            true
        }
    });
    mine
}

/// Drop everything an owner has queued (page closed).
pub fn discard(owner: u64) {
    QUEUE.lock().retain(|event| event.owner != owner);
}

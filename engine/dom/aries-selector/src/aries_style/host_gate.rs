// Aries: how style code reads the `DomHost` state that is not safe to read from
// several style threads at once.
//
// `DomHost` keeps lazily used indexes in `RefCell`s (shadow roots, hovered
// elements, focus). Even a read-only `RefCell::borrow()` updates a non-atomic
// borrow counter, so two threads reading the same `RefCell` can corrupt the
// counter and make a later `borrow_mut()` panic. Everything else the style code
// reads from the host (`node`, `parent_node`, `child_handles`, attributes,
// quirks mode, base URL, form control queries ...) goes through `NativeDom` and
// the node structs, which hold no `Cell`/`RefCell`, so those reads are shared
// freely.
//
// The `RefCell` backed queries are the ones below: shadow roots, slots, SVG
// `<use>` instances, and the hover, focus, focus-within and target states.
// A parallel style pass handles them like this:
//   - Before the workers start, one thread asks the host for the shadow root,
//     shadow host and slot answers of every element of the subtree and stores
//     them. A shadow host ends the pass for its branch (its light children
//     inherit from a slot and its shadow tree is not part of the subtree), so
//     the only slot and SVG `<use>` queries a worker can make have a fixed
//     answer (none).
//   - Before the workers start, one thread asks the host for the hover, focus,
//     focus-within and target state of every element of the subtree and stores
//     the elements that answered true in a `ParallelHostGate`. The host does
//     not change during the pass, so the stored answers stay exact.
//   - Each worker installs the gate on its thread (`GateScope`). The functions
//     below read the gate instead of the host.
// Outside a parallel pass no gate is installed and the functions forward to the
// host unchanged.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ptr,
};

use crate::dom::{NodeId, native::DomHost};

/// Host answers captured for one parallel style pass.
#[derive(Default)]
pub(super) struct ParallelHostGate {
    hover: HashSet<NodeId>,
    focus: HashSet<NodeId>,
    focus_within: HashSet<NodeId>,
    target: HashSet<NodeId>,
    /// Elements with an (any kind of) shadow root.
    shadow_hosts: HashSet<NodeId>,
    /// Every shadow root of those hosts.
    shadow_roots: HashSet<NodeId>,
    shadow_root_of: HashMap<NodeId, NodeId>,
    author_shadow_root_of: HashMap<NodeId, NodeId>,
    shadow_host_of: HashMap<NodeId, NodeId>,
    author_shadow_host_of: HashMap<NodeId, NodeId>,
    assigned_slot_of: HashMap<NodeId, NodeId>,
}

impl ParallelHostGate {
    /// Asks the host about one element. Call it from a single thread, before
    /// the workers start.
    pub(super) fn record(&mut self, host: &DomHost, handle: NodeId) {
        if host.element_matches_hover(handle) {
            self.hover.insert(handle);
        }
        if host.element_matches_focus(handle) {
            self.focus.insert(handle);
        }
        if host.element_matches_focus_within(handle) {
            self.focus_within.insert(handle);
        }
        if host.element_matches_target(handle) {
            self.target.insert(handle);
        }
        if let Some(slot) = host.assigned_slot_for_node(handle) {
            self.assigned_slot_of.insert(handle, slot);
        }
    }

    /// Records the shadow root answers of one element. Returns the shadow root
    /// and the author shadow root when the element is a shadow host, `None`
    /// otherwise. Call it from a single thread, before the workers start.
    pub(super) fn record_shadow(
        &mut self,
        host: &DomHost,
        handle: NodeId,
    ) -> Option<(Option<NodeId>, Option<NodeId>)> {
        let root = host.shadow_root_handle(handle);
        let author_root = host.author_shadow_root_handle(handle);
        if root.is_none() && author_root.is_none() {
            return None;
        }
        self.shadow_hosts.insert(handle);
        if let Some(root) = root {
            self.shadow_roots.insert(root);
            self.shadow_root_of.insert(handle, root);
            if let Some(shadow_host) = host.shadow_root_host(root) {
                self.shadow_host_of.insert(root, shadow_host);
            }
        }
        if let Some(root) = author_root {
            self.shadow_roots.insert(root);
            self.author_shadow_root_of.insert(handle, root);
            if let Some(shadow_host) = host.author_shadow_root_host(root) {
                self.author_shadow_host_of.insert(root, shadow_host);
            }
        }
        Some((root, author_root))
    }

    /// True for an element with a shadow root: the pass does not style below it.
    pub(super) fn is_shadow_host(&self, handle: NodeId) -> bool {
        self.shadow_hosts.contains(&handle)
    }
}

thread_local! {
    /// The gate of the parallel pass this thread is working for, if any.
    static ACTIVE_GATE: Cell<*const ParallelHostGate> = const { Cell::new(ptr::null()) };
}

/// Installs a gate on the current thread until dropped.
pub(super) struct GateScope {
    previous: *const ParallelHostGate,
}

impl GateScope {
    pub(super) fn enter(gate: &ParallelHostGate) -> Self {
        let previous = ACTIVE_GATE.with(|active| active.replace(gate as *const ParallelHostGate));
        Self { previous }
    }
}

impl Drop for GateScope {
    fn drop(&mut self) {
        ACTIVE_GATE.with(|active| active.set(self.previous));
    }
}

/// Returns the active gate of this thread, if any.
fn active_gate<'a>() -> Option<&'a ParallelHostGate> {
    let gate = ACTIVE_GATE.with(Cell::get);
    // SAFETY: A gate pointer is installed only by `GateScope::enter`. The caller
    // keeps the `ParallelHostGate` alive and unchanged until the scope is
    // dropped on the same thread: the gate lives on the stack frame that runs
    // the whole parallel traversal, which joins all workers before returning.
    // The returned lifetime is only used within one query function below.
    unsafe { gate.as_ref() }
}

pub(super) fn is_shadow_root(host: &DomHost, handle: NodeId) -> bool {
    match active_gate() {
        Some(gate) => gate.shadow_roots.contains(&handle),
        None => host.is_shadow_root(handle),
    }
}

pub(super) fn shadow_root_host(host: &DomHost, root: NodeId) -> Option<NodeId> {
    match active_gate() {
        Some(gate) => gate.shadow_host_of.get(&root).copied(),
        None => host.shadow_root_host(root),
    }
}

pub(super) fn shadow_root_handle(host: &DomHost, element: NodeId) -> Option<NodeId> {
    match active_gate() {
        Some(gate) => gate.shadow_root_of.get(&element).copied(),
        None => host.shadow_root_handle(element),
    }
}

pub(super) fn author_shadow_root_handle(host: &DomHost, element: NodeId) -> Option<NodeId> {
    match active_gate() {
        Some(gate) => gate.author_shadow_root_of.get(&element).copied(),
        None => host.author_shadow_root_handle(element),
    }
}

pub(super) fn author_shadow_root_host(host: &DomHost, root: NodeId) -> Option<NodeId> {
    match active_gate() {
        Some(gate) => gate.author_shadow_host_of.get(&root).copied(),
        None => host.author_shadow_root_host(root),
    }
}

pub(super) fn containing_shadow_root(host: &DomHost, handle: NodeId) -> Option<NodeId> {
    if active_gate().is_some() {
        return None;
    }
    host.containing_shadow_root(handle)
}

pub(super) fn assigned_slot_for_node(host: &DomHost, handle: NodeId) -> Option<NodeId> {
    match active_gate() {
        Some(gate) => gate.assigned_slot_of.get(&handle).copied(),
        None => host.assigned_slot_for_node(handle),
    }
}

pub(super) fn assigned_nodes_for_slot(host: &DomHost, slot: NodeId) -> Vec<NodeId> {
    if active_gate().is_some() {
        return Vec::new();
    }
    host.assigned_nodes_for_slot_with_options(slot, false)
}

pub(super) fn svg_use_source_for_node(host: &DomHost, handle: NodeId) -> Option<(NodeId, NodeId)> {
    if active_gate().is_some() {
        return None;
    }
    host.svg_use_source_for_node(handle)
}

pub(super) fn svg_use_resource_source_for_node(
    host: &DomHost,
    handle: NodeId,
) -> Option<(NodeId, NodeId)> {
    if active_gate().is_some() {
        return None;
    }
    host.svg_use_resource_source_for_node(handle)
}

pub(super) fn element_matches_hover(host: &DomHost, handle: NodeId) -> bool {
    match active_gate() {
        Some(gate) => gate.hover.contains(&handle),
        None => host.element_matches_hover(handle),
    }
}

pub(super) fn element_matches_focus(host: &DomHost, handle: NodeId) -> bool {
    match active_gate() {
        Some(gate) => gate.focus.contains(&handle),
        None => host.element_matches_focus(handle),
    }
}

pub(super) fn element_matches_focus_within(host: &DomHost, handle: NodeId) -> bool {
    match active_gate() {
        Some(gate) => gate.focus_within.contains(&handle),
        None => host.element_matches_focus_within(handle),
    }
}

pub(super) fn element_matches_target(host: &DomHost, handle: NodeId) -> bool {
    match active_gate() {
        Some(gate) => gate.target.contains(&handle),
        None => host.element_matches_target(handle),
    }
}

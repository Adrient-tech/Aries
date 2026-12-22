// Aries: parallel style traversal for full restyles of large documents.
//
// Aries resolves styles on demand, one element at a time, on the renderer
// thread. A *cold* document (no element has computed styles yet, which is the
// state after the first load and after every retained style system rebuild)
// has to resolve every element anyway, so for large cold documents this module
// runs the style crate's own `traverse_dom` over the whole document element subtree with
// the global style thread pool (`ARIES_STYLE_THREADS`, default cores - 1, at
// most 4, `0` = sequential).
//
// What makes it safe, in short (details at each `unsafe` and in `host_gate`):
// - The style side tables (`StyleDomState`) are built from `SyncRefCell` and
//   `SyncCell`, and a compile-time assertion proves the whole state is `Sync`.
// - Element data follows the style crate's rule: only the thread that processes an
//   element writes its data; readers (its descendants) run after it.
// - `DomHost` is read-only during the pass. Its `RefCell` backed queries are
//   answered from a snapshot taken before the pass (`ParallelHostGate`). That
//   snapshot also holds the shadow root answers for every element of the
//   subtree. A shadow host is a boundary: the pass styles the host, not its
//   light children (they inherit from a slot inside the shadow tree) nor the
//   shadow tree itself. The renderer styles those on demand afterwards.
// - A *warm* pass (documents that already have styles) is used when a whole
//   document restyle is pending, for example after a color-scheme or
//   stylesheet change. The renderer computes each element's restyle hint
//   before the pass (it owns the style path bookkeeping), the workers restyle
//   and propagate the child hints in the same way the demand-driven path does,
//   and the renderer replays the bookkeeping afterwards from the per element
//   results (`ParallelElementResult`).
// - Everything that is bookkeeping of the *renderer* (screen damage, branch
//   requirements, style paths, pseudo style cache) is not touched here. The
//   renderer replays it sequentially after the pass.

use std::{collections::HashMap, sync::Mutex, sync::atomic::Ordering};

use style::{
    context::{SharedStyleContext, StyleContext},
    data::{ElementDataFlags, ElementStyles},
    dom::{TElement, TNode},
    driver::traverse_dom,
    global_style_data::STYLE_THREAD_POOL,
    invalidation::element::restyle_hints::RestyleHint,
    servo::restyle_damage::ServoRestyleDamage,
    traversal::{DomTraversal, PreTraverseToken, restyle_element},
};

use super::{StyleDomHostBinding, StyleElement, StyleNode, host_gate};
use crate::dom::{
    NodeId,
    native::{DomHost, Node},
};

use host_gate::{GateScope, ParallelHostGate};

/// Documents with fewer elements than this are styled sequentially. Starting
/// worker threads and synchronizing them costs more than it saves below this.
pub const PARALLEL_STYLE_MIN_ELEMENTS: usize = 500;

/// A warm restyle runs in parallel only when at least this many elements need
/// resolution. Below it the demand-driven path is as fast.
pub const PARALLEL_WARM_RESTYLE_MIN_ELEMENTS: usize = 300;

/// What the parallel pass did for one element of a warm restyle. The renderer
/// replays its bookkeeping from this, in document order (see
/// `style_subtree_in_parallel`).
#[derive(Default)]
pub struct ParallelElementResult {
    /// The pass reached this element.
    pub visited: bool,
    /// The element had a pending hint or no styles when the pass reached it.
    pub needs_resolution: bool,
    /// The element's styles before the pass.
    pub previous: ElementStyles,
    /// Damage that was pending on the element before the pass.
    pub pending_damage: ServoRestyleDamage,
    /// Hint for the children after the restyle, scoped like the
    /// demand-driven path scopes it (`child_restyle_scope`).
    pub child_hint: RestyleHint,
}

/// The hint scope for the children of an element that was restyled and had
/// styles before. Direct recascade hints stay direct; anything else reaches
/// the whole subtree.
pub fn child_restyle_scope(hint: RestyleHint) -> RestyleHint {
    let direct_children =
        RestyleHint::RECASCADE_SELF | RestyleHint::RECASCADE_SELF_IF_INHERIT_RESET_STYLE;
    if hint.difference(direct_children).is_empty() {
        hint
    } else {
        RestyleHint::restyle_subtree()
    }
}

/// The hint a child receives from its parent's scoped child hint. Mirrors the
/// branch requirements of the demand-driven path: a subtree requirement
/// restyles the child, a children requirement recascades it.
fn hint_for_children(scoped: RestyleHint) -> RestyleHint {
    if scoped.is_empty() {
        RestyleHint::empty()
    } else if scoped.will_recascade_subtree() {
        RestyleHint::restyle_subtree()
    } else if scoped.contains(RestyleHint::RECASCADE_SELF) {
        RestyleHint::RECASCADE_SELF
    } else {
        RestyleHint::RECASCADE_SELF_IF_INHERIT_RESET_STYLE
    }
}

/// Number of style threads the global pool offers, `0` when styling is
/// sequential (`ARIES_STYLE_THREADS=0`, or fewer than 3 cores).
pub fn parallel_style_thread_count() -> usize {
    STYLE_THREAD_POOL.num_threads.unwrap_or(0)
}

/// A cold document subtree that is ready for a parallel style pass.
///
/// Creating it (see `StyleDomHostBinding::scan_cold_document_for_parallel_style`)
/// has already registered every node of the subtree with the style adapter and
/// recorded the host state the workers need.
pub struct ParallelStyleScan<'scope> {
    root: StyleElement<'scope>,
    /// All elements of the subtree in document order.
    elements: Vec<NodeId>,
    gate: ParallelHostGate,
    /// Per element results of a warm pass, indexed like `elements`.
    warm: Option<Vec<Mutex<ParallelElementResult>>>,
    /// Position of each element in `elements`.
    index: HashMap<NodeId, usize>,
}

impl ParallelStyleScan<'_> {
    /// All elements of the scanned subtree in document order, parents before
    /// children. Children of shadow hosts are not part of it.
    pub fn elements(&self) -> &[NodeId] {
        &self.elements
    }

    /// True for a scan made by `scan_document_for_parallel_restyle`.
    pub fn is_warm(&self) -> bool {
        self.warm.is_some()
    }

    /// Takes the per element results of a finished warm pass, in the order of
    /// `elements()`. Empty after a cold pass.
    pub fn take_results(&mut self) -> Vec<ParallelElementResult> {
        self.warm
            .take()
            .map(|slots| {
                slots
                    .into_iter()
                    .map(|slot| slot.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl<'binding> StyleDomHostBinding<'binding> {
    /// Checks whether `document` qualifies for a parallel full restyle and
    /// prepares it. Returns `None` (style sequentially) unless all hold:
    /// - style threads are enabled,
    /// - no element of the document element's subtree has computed styles or
    ///   pending damage yet,
    /// - the subtree has at least `min_elements` elements.
    ///
    /// Call it from the thread that owns the binding, before resolving any
    /// element of the document. It is O(1) for a document that already has
    /// styles, and for a small one it stops after `min_elements` elements.
    pub fn scan_cold_document_for_parallel_style<'scope>(
        &'scope self,
        host: &DomHost,
        document: NodeId,
        min_elements: usize,
    ) -> Option<ParallelStyleScan<'scope>> {
        self.scan_document_for_parallel_style(host, document, min_elements, false)
    }

    /// Like `scan_cold_document_for_parallel_style`, for a document that
    /// already has styles: every element is included whatever its state. The
    /// caller decides from the restyle hints whether a parallel pass pays off
    /// and calls `style_subtree_in_parallel`, or drops the scan.
    pub fn scan_document_for_parallel_restyle<'scope>(
        &'scope self,
        host: &DomHost,
        document: NodeId,
        min_elements: usize,
    ) -> Option<ParallelStyleScan<'scope>> {
        self.scan_document_for_parallel_style(host, document, min_elements, true)
    }

    fn scan_document_for_parallel_style<'scope>(
        &'scope self,
        host: &DomHost,
        document: NodeId,
        min_elements: usize,
        warm: bool,
    ) -> Option<ParallelStyleScan<'scope>> {
        if parallel_style_thread_count() < 2 {
            return None;
        }
        self.ensure_bound_host(host);
        let state = self.state;
        let root_handle = host.dom().document_element_handle_for_document(document)?;
        let root = self.element(host, root_handle)?;
        if host.owner_document_handle(root_handle) != Some(document) {
            return None;
        }
        if !warm && !element_is_cold(state, document, root_handle) {
            return None;
        }

        // First walk: count elements up to `min_elements` and stop there, so a
        // small document costs at most `min_elements` visits. It has no side
        // effects.
        let mut counted = 0usize;
        let mut stack = vec![root_handle];
        while let Some(handle) = stack.pop() {
            counted += 1;
            if counted >= min_elements {
                break;
            }
            stack.extend(
                host.child_handles(handle)
                    .filter(|&child| host.node(child).is_some_and(Node::is_element)),
            );
        }
        if counted < min_elements {
            return None;
        }

        // Second walk: verify, register nodes and record host state. Parents
        // are visited before children, in document order.
        let mut gate = ParallelHostGate::default();
        let mut elements = Vec::with_capacity(min_elements.max(counted));
        let mut stack = vec![root_handle];
        // The Document node is the parent of the root; the traversal reads it.
        state.node_data(document, document);
        while let Some(handle) = stack.pop() {
            if !warm && !element_is_cold(state, document, handle) {
                return None;
            }
            // Create the element data entry and the wrapper now, so the
            // workers only read the side tables (they need the write lock only
            // for entries that do not exist yet).
            drop(state.element_data.ensure_for_document(document, handle));
            state.node_data(handle, document);
            gate.record(host, handle);
            elements.push(handle);
            // A shadow host is a boundary of the pass: its shadow root nodes
            // are registered for the host's own queries, its light children
            // and the shadow tree are left to the demand-driven path.
            if let Some((root, author_root)) = gate.record_shadow(host, handle) {
                for shadow_root in [root, author_root].into_iter().flatten() {
                    state.node_data(shadow_root, document);
                }
                continue;
            }
            let mut children = Vec::new();
            for child in host.child_handles(handle) {
                // A child owned by another document (template contents, for
                // example) would be traversed with the wrong document.
                if host.owner_document_handle(child) != Some(document) {
                    return None;
                }
                state.node_data(child, document);
                if host.node(child).is_some_and(Node::is_element) {
                    children.push(child);
                }
            }
            stack.extend(children.into_iter().rev());
        }
        let index = elements
            .iter()
            .enumerate()
            .map(|(position, &handle)| (handle, position))
            .collect::<HashMap<_, _>>();
        let warm = warm.then(|| {
            elements
                .iter()
                .map(|_| Mutex::new(ParallelElementResult::default()))
                .collect::<Vec<_>>()
        });
        Some(ParallelStyleScan {
            root,
            elements,
            gate,
            warm,
            index,
        })
    }
}

/// True when the element has no computed styles and no pending damage, which
/// is what the cold parallel pass assumes about every element it visits.
fn element_is_cold(state: &super::StyleDomState, document: NodeId, handle: NodeId) -> bool {
    state
        .element_data
        .borrow_for_document(document, handle)
        .is_none_or(|data| !data.has_styles() && data.damage.is_empty())
}

/// Computes the styles of every element in `scan` on the global style thread
/// pool. Returns `false` without doing anything when there is no pool.
///
/// For a cold scan, each element is restyled with `restyle_element` and its own
/// restyle hints are cleared, as the demand-driven path does for a cold
/// element. For a warm scan (`scan_document_for_parallel_restyle`), the caller
/// must already have set the restyle hint of every element that needs one
/// (`ElementData::hint`) and published the inline style attributes. Each
/// worker then restyles the element, hands the child hint to the children, and
/// stores a `ParallelElementResult` for the replay (`take_results`).
///
/// Neither mode touches renderer bookkeeping (screen damage, style paths,
/// branch requirements, pseudo style cache); the caller must do that for every
/// visited element of `scan.elements()`, in document order.
///
/// Children of `display: none` elements and of shadow hosts are left alone,
/// like the demand-driven path leaves them until something asks for them.
///
/// The caller must hold the document's `SharedRwLock` read guard for the whole
/// call (it is part of `shared`), and must not use the binding, the adapter or
/// the host from another thread meanwhile. Inline style attributes must have
/// been installed for all elements already: workers never write side tables
/// other than selector flags.
pub fn style_subtree_in_parallel(
    scan: &ParallelStyleScan<'_>,
    shared: &SharedStyleContext<'_>,
) -> bool {
    let pool = STYLE_THREAD_POOL.pool();
    let Some(pool) = pool.as_ref() else {
        return false;
    };
    let state = scan.root.style_state();
    state.parallel_pass_active.store(true, Ordering::Release);
    let _reset = ParallelPassReset(state);
    let traversal = ParallelStyleTraversal {
        shared,
        gate: &scan.gate,
        warm: scan.warm.as_deref(),
        index: &scan.index,
    };
    traverse_dom(&traversal, PreTraverseToken::new(scan.root), Some(pool));
    true
}

/// Cold-document name of `style_subtree_in_parallel`.
pub fn style_cold_subtree_in_parallel(
    scan: &ParallelStyleScan<'_>,
    shared: &SharedStyleContext<'_>,
) -> bool {
    style_subtree_in_parallel(scan, shared)
}

struct ParallelPassReset<'a>(&'a super::StyleDomState);

impl Drop for ParallelPassReset<'_> {
    fn drop(&mut self) {
        self.0.parallel_pass_active.store(false, Ordering::Release);
    }
}

/// The per-element work of the parallel pass, run by the style crate's traversal driver.
struct ParallelStyleTraversal<'shared, 'context> {
    shared: &'shared SharedStyleContext<'context>,
    gate: &'shared ParallelHostGate,
    /// Per element results; `Some` for a warm pass.
    warm: Option<&'shared [Mutex<ParallelElementResult>]>,
    index: &'shared HashMap<NodeId, usize>,
}

impl<'dom> DomTraversal<StyleElement<'dom>> for ParallelStyleTraversal<'_, '_> {
    fn process_preorder<F>(
        &self,
        context: &mut StyleContext<StyleElement<'dom>>,
        node: StyleNode<'dom>,
        mut note_child: F,
    ) where
        F: FnMut(StyleNode<'dom>),
    {
        let Some(element) = node.as_element() else {
            return;
        };
        // Answer the host's RefCell backed queries from the pass snapshot while
        // this thread styles the element (see `host_gate`).
        let _gate = GateScope::enter(self.gate);
        let handle = element.handle();

        // SAFETY: `ensure_data` requires that nothing else borrows this
        // element's data. This thread is the only one that processes this
        // element (the style crate hands each node to exactly one thread), its ancestors
        // finished before it was queued, and no thread touches descendants
        // before this call returns and queues them.
        let mut data = unsafe { element.ensure_data() };
        let mut child_hint_for_children = RestyleHint::empty();
        if let Some(slots) = self.warm {
            // Warm pass: the same steps as the demand-driven path.
            let needs_resolution = !data.hint.is_empty() || !data.has_styles();
            let (previous, pending_damage) = if needs_resolution {
                (data.styles.clone(), std::mem::take(&mut data.damage))
            } else {
                (ElementStyles::default(), ServoRestyleDamage::empty())
            };
            let had_previous = previous.get_primary().is_some();
            let mut child_hint = data
                .restyle_kind(context.shared)
                .map_or(RestyleHint::empty(), |kind| {
                    restyle_element(context, element, &mut data, kind)
                });
            child_hint |= data.hint.propagate(&context.shared.traversal_flags);
            data.flags.remove(ElementDataFlags::WAS_RESTYLED);
            let scoped = if had_previous {
                child_restyle_scope(child_hint)
            } else {
                RestyleHint::recascade_subtree()
            };
            if had_previous {
                child_hint_for_children = hint_for_children(scoped);
            }
            if let Some(slot) = self.index.get(&handle).and_then(|&position| slots.get(position)) {
                let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                *slot = ParallelElementResult {
                    visited: true,
                    needs_resolution,
                    previous,
                    pending_damage,
                    child_hint: scoped,
                };
            }
        } else {
            if let Some(kind) = data.restyle_kind(context.shared) {
                restyle_element(context, element, &mut data, kind);
            }
            // Clears this element's own hints. The result is the hint for the
            // children, which a cold document does not need: every child is
            // restyled anyway because it has no styles.
            data.hint.propagate(&context.shared.traversal_flags);
            data.flags.remove(ElementDataFlags::WAS_RESTYLED);
        }
        let skip_children = data.styles.is_display_none() || self.gate.is_shadow_host(handle);
        drop(data);
        if skip_children {
            return;
        }
        for child in element.traversal_children() {
            if let Some(child_element) = child.as_element() {
                if !child_hint_for_children.is_empty() {
                    // SAFETY: The child is not queued yet, so no other thread
                    // touches its data. The style crate hands hints to children the same
                    // way.
                    let mut child_data = unsafe { child_element.ensure_data() };
                    child_data.hint.insert(child_hint_for_children);
                }
                note_child(child);
            }
        }
    }

    fn process_postorder(
        &self,
        _context: &mut StyleContext<StyleElement<'dom>>,
        _node: StyleNode<'dom>,
    ) {
    }

    fn needs_postorder_traversal() -> bool {
        false
    }

    fn shared_context(&self) -> &SharedStyleContext<'_> {
        self.shared
    }
}

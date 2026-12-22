use std::{marker::PhantomData, rc::Rc};

use style::{
    Atom,
    animation::DocumentAnimationSet,
    context::{
        RegisteredSpeculativePainter, RegisteredSpeculativePainters, SharedStyleContext,
        StyleSystemOptions,
    },
    selector_parser::SnapshotMap,
    shared_lock::StylesheetGuards,
    stylist::Stylist,
    thread_state::{self, ThreadState},
    traversal_flags::TraversalFlags,
};

/// Shared setup for demand-driven style resolution with host-owned snapshots.
/// Animations are not updated; use [`layout_style_context_with_animations`]
/// for the live document.
pub fn layout_style_context<'a>(
    stylist: &'a Stylist,
    guards: StylesheetGuards<'a>,
    snapshot_map: &'a SnapshotMap,
) -> SharedStyleContext<'a> {
    let mut context = layout_style_context_with_animations(
        stylist,
        guards,
        snapshot_map,
        DocumentAnimationSet::default(),
        0.0,
    );
    context.traversal_flags = TraversalFlags::SkipAnimationUpdates;
    context
}

/// Shared setup that starts, updates and samples CSS animations and
/// transitions in `animations` at `current_time` seconds.
pub fn layout_style_context_with_animations<'a>(
    stylist: &'a Stylist,
    guards: StylesheetGuards<'a>,
    snapshot_map: &'a SnapshotMap,
    animations: DocumentAnimationSet,
    current_time: f64,
) -> SharedStyleContext<'a> {
    SharedStyleContext {
        stylist,
        visited_styles_enabled: false,
        // Demand-driven resolution can skip ancestors that a full traversal
        // would have marked ineligible for cousin sharing.
        options: StyleSystemOptions {
            disable_style_sharing_cache: true,
            ..Default::default()
        },
        guards,
        current_time_for_animations: current_time,
        traversal_flags: TraversalFlags::empty(),
        snapshot_map,
        animations,
        registered_speculative_painters: &NoPainters,
    }
}

struct NoPainters;

impl RegisteredSpeculativePainters for NoPainters {
    fn get(&self, _name: &Atom) -> Option<&dyn RegisteredSpeculativePainter> {
        None
    }
}

/// Marks rendering work on the calling thread, including nested style passes.
pub struct AriesStyleLayoutThreadGuard {
    entered: bool,
    thread: PhantomData<Rc<()>>,
}

impl AriesStyleLayoutThreadGuard {
    pub fn enter() -> Self {
        let entered = !thread_state::get().contains(ThreadState::LAYOUT);
        if entered {
            thread_state::enter(ThreadState::LAYOUT);
        }
        Self {
            entered,
            thread: PhantomData,
        }
    }
}

impl Drop for AriesStyleLayoutThreadGuard {
    fn drop(&mut self) {
        if self.entered {
            thread_state::exit(ThreadState::LAYOUT);
        }
    }
}

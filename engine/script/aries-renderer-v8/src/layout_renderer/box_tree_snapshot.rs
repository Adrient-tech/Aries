//! An immutable snapshot of everything the box builder reads, so the box tree
//! can be built on the layout thread while the page thread runs scripts.
//!
//! The box builder (`prepare_layout_pass_reusing`) reads two things: the flat
//! tree through `LayoutSource` and computed styles through
//! `LayoutStyleResolver`. Both normally reach into live DOM and style state on
//! the page thread. This module copies what they would answer into owned
//! values on the page thread (one walk of the flat tree from the layout root)
//! and replays it on the layout thread:
//!
//! * per node: kind, flat parent, flat children, element semantics, text,
//!   label, listbox label, text selection, scroll offset, replaced metrics and
//!   (when paint resources are requested) the replaced image;
//! * per element: the raw computed values (`ServoArc<ComputedValues>`) of the
//!   primary style and the eager `::before` / `::after` styles, the
//!   `<noscript>` suppression bit, the `::marker` style of list items and the
//!   `::placeholder` style of text controls;
//! * anonymous-box styles: seeded from the anonymous boxes of the retained
//!   world (keyed by owner, parent computed values and box kind) and predicted
//!   for elements with mixed text and element children;
//! * SVG fragment lookups the retained inline SVG layouts depend on.
//!
//! Projecting computed values into layout styles (`from_aries_style`), box
//! construction, text collection, list and form fixups, and the retained-world
//! refresh then run on the layout thread.
//!
//! Correctness rule: the snapshot never guesses. Any question it has no
//! recorded answer for sets `missed`, and a pass that missed is discarded
//! (the demand lays out synchronously, as it always did). Selector matching
//! and the style cascade stay on the page thread: they read the live DOM and
//! the style system, which is single-threaded state owned by the page.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use aries_layout::{
    LayoutAnonymousStyleContext, LayoutDisplay, LayoutElementSemantics, LayoutError,
    LayoutImageResource, LayoutPoint, LayoutSource, LayoutSourceChange,
    LayoutSourceKind, LayoutStyleResolver, LayoutTextSelection, ReplacedMetrics,
    ResolvedLayoutElementStyles, ResolvedLayoutPseudoStyle, ResolvedLayoutStyle,
    RetainedLayoutWorld,
};
use style::{properties::ComputedValues, servo_arc::Arc as ServoArc};

use super::{
    source_view::NativeLayoutSourceView,
    style_resolver::{
        NativeLayoutStyleResolver, RawElementStyles, anonymous_box_kind, same_layout_style,
    },
};
use crate::{document_runtime::DomHandle, style_engine::AriesStyleAnonymousBoxKind};

/// Upper bound on recorded flat-parent hops for a changed node outside the
/// walked tree (a removed node). Matches the builder's own depth limit order.
const MAX_CHANGE_ANCESTORS: usize = 512;

#[derive(Default)]
struct NodeRecord {
    kind: Option<LayoutSourceKind>,
    parent: Option<DomHandle>,
    /// `None` for a node recorded only as the ancestor of a change.
    children: Option<Vec<DomHandle>>,
    semantics: Option<LayoutElementSemantics>,
    text: Option<Box<str>>,
    label: String,
    listbox_label: Option<Arc<str>>,
    selection: Option<LayoutTextSelection>,
    scroll: LayoutPoint,
    replaced_metrics: Option<ReplacedMetrics>,
    replaced_image: Option<LayoutImageResource>,
}

/// What `LayoutSource` would answer, frozen.
pub(crate) struct SourceSnapshot {
    root: DomHandle,
    root_is_document_element: bool,
    quirks_mode: style::context::QuirksMode,
    disables_viewport_user_scrolling: bool,
    paint_resources: bool,
    nodes: HashMap<DomHandle, NodeRecord>,
    changed_svg_id_bindings: Option<Vec<(DomHandle, Arc<str>)>>,
    svg_id_targets: HashMap<(DomHandle, Arc<str>), Option<DomHandle>>,
    missed: Cell<bool>,
}

impl SourceSnapshot {
    fn record(&self, node: DomHandle) -> Option<&NodeRecord> {
        let record = self.nodes.get(&node);
        if record.is_none() {
            self.missed.set(true);
        }
        record
    }

    pub(crate) fn missed(&self) -> bool {
        self.missed.get()
    }
}

impl LayoutSource for SourceSnapshot {
    type NodeId = DomHandle;
    type ChildIter<'a>
        = std::vec::IntoIter<DomHandle>
    where
        Self: 'a;

    fn root(&self) -> DomHandle {
        self.root
    }

    fn root_is_document_element(&self) -> bool {
        self.root_is_document_element
    }

    fn quirks_mode(&self) -> style::context::QuirksMode {
        self.quirks_mode
    }

    fn disables_viewport_user_scrolling(&self) -> bool {
        self.disables_viewport_user_scrolling
    }

    fn flat_parent(&self, node: DomHandle) -> Option<DomHandle> {
        self.record(node)?.parent
    }

    fn flat_children(&self, node: DomHandle) -> Self::ChildIter<'_> {
        match self.record(node).map(|record| record.children.as_ref()) {
            Some(Some(children)) => children.clone().into_iter(),
            Some(None) => {
                self.missed.set(true);
                Vec::new().into_iter()
            }
            None => Vec::new().into_iter(),
        }
    }

    fn node_kind(&self, node: DomHandle) -> LayoutSourceKind {
        match self.record(node).and_then(|record| record.kind) {
            Some(kind) => kind,
            None => {
                self.missed.set(true);
                LayoutSourceKind::Other
            }
        }
    }

    fn element_semantics(&self, node: DomHandle) -> Option<LayoutElementSemantics> {
        self.record(node)?.semantics.clone()
    }

    fn text(&self, node: DomHandle) -> Option<&str> {
        self.record(node)?.text.as_deref()
    }

    fn label(&self, node: DomHandle) -> String {
        self.record(node)
            .map_or_else(|| format!("snapshot-miss({})", node.index()), |record| {
                record.label.clone()
            })
    }

    fn listbox_item_label(&self, node: DomHandle) -> Arc<str> {
        match self.record(node).map(|record| record.listbox_label.clone()) {
            Some(Some(label)) => label,
            Some(None) => {
                self.missed.set(true);
                Arc::from("")
            }
            None => Arc::from(""),
        }
    }

    fn hyperlink(&self, _node: DomHandle) -> Option<aries_layout::LayoutHyperlink<DomHandle>> {
        // Read only by paint projection, which runs on the page thread.
        self.missed.set(true);
        None
    }

    fn text_selection(&self, node: DomHandle) -> Option<LayoutTextSelection> {
        self.record(node)?.selection
    }

    fn scroll_offset(&self, node: DomHandle) -> LayoutPoint {
        self.record(node).map_or(LayoutPoint::ZERO, |record| record.scroll)
    }

    fn replaced_metrics(&self, node: DomHandle) -> Option<ReplacedMetrics> {
        self.record(node)?.replaced_metrics
    }

    fn replaced_image(
        &self,
        node: DomHandle,
        _style: &ResolvedLayoutStyle,
    ) -> Option<LayoutImageResource> {
        if !self.paint_resources {
            return None;
        }
        self.record(node)?.replaced_image.clone()
    }

    fn css_image_state(&self, _resolved_url: &str) -> aries_layout::LayoutCssImageState {
        // Read only by paint projection, which runs on the page thread.
        self.missed.set(true);
        aries_layout::LayoutCssImageState::default()
    }

    fn changed_svg_id_bindings(&self) -> Option<Vec<(DomHandle, Arc<str>)>> {
        self.changed_svg_id_bindings.clone()
    }

    fn svg_id_target(&self, scope: DomHandle, id: &str) -> Option<DomHandle> {
        match self.svg_id_targets.get(&(scope, Arc::from(id))) {
            Some(target) => *target,
            None => {
                self.missed.set(true);
                None
            }
        }
    }
}

const fn kind_index(kind: AriesStyleAnonymousBoxKind) -> u8 {
    match kind {
        AriesStyleAnonymousBoxKind::Generic => 0,
        AriesStyleAnonymousBoxKind::Table => 1,
        AriesStyleAnonymousBoxKind::TableRow => 2,
        AriesStyleAnonymousBoxKind::TableCell => 3,
    }
}

fn computed_key(computed: &ComputedValues) -> usize {
    std::ptr::from_ref(computed) as usize
}

/// One anonymous style, keyed by owner, parent computed values (by identity)
/// and kind. The parent `Arc` is held so its address cannot be reused while
/// the key exists.
struct AnonymousEntry {
    _parent: ServoArc<ComputedValues>,
    style: ServoArc<ComputedValues>,
}

/// What `LayoutStyleResolver` would answer, frozen.
pub(crate) struct StyleSnapshot {
    elements: HashMap<DomHandle, Option<RawElementStyles>>,
    markers: HashMap<DomHandle, Option<ServoArc<ComputedValues>>>,
    placeholders: HashMap<DomHandle, Option<ServoArc<ComputedValues>>>,
    anonymous: HashMap<(DomHandle, usize, u8), AnonymousEntry>,
    /// Lazy pseudo owners the builder read (screen style coverage).
    lazy_owners: Vec<DomHandle>,
    missed: bool,
}

impl StyleSnapshot {
    pub(crate) fn missed(&self) -> bool {
        self.missed
    }

    pub(crate) fn take_lazy_owners(&mut self) -> Vec<DomHandle> {
        std::mem::take(&mut self.lazy_owners)
    }

    fn element(&mut self, node: DomHandle) -> Option<&RawElementStyles> {
        match self.elements.get(&node) {
            Some(styles) => styles.as_ref(),
            None => {
                self.missed = true;
                None
            }
        }
    }
}

impl LayoutStyleResolver<DomHandle> for StyleSnapshot {
    fn element_styles(
        &mut self,
        node: DomHandle,
    ) -> Result<Option<ResolvedLayoutElementStyles>, LayoutError> {
        // Same projection as `NativeLayoutStyleResolver::element_styles` on
        // the screen path (no embedded SVG root).
        let Some(raw) = self.element(node) else {
            return Ok(None);
        };
        let mut primary = ResolvedLayoutStyle::from_aries_style(raw.primary.clone());
        let before = raw.before.clone().map(ResolvedLayoutStyle::from_aries_style);
        let after = raw.after.clone().map(ResolvedLayoutStyle::from_aries_style);
        if raw.suppressed {
            primary.force_display_none();
        }
        Ok(Some(ResolvedLayoutElementStyles::new(primary, before, after)))
    }

    fn can_reuse_element_style(&mut self, node: DomHandle, previous: &ResolvedLayoutStyle) -> bool {
        let Some(raw) = self.element(node) else {
            return false;
        };
        raw.before.is_none()
            && raw.after.is_none()
            && previous
                .aries_style_computed_values()
                .is_some_and(|previous| same_layout_style(previous, &raw.primary))
            && !raw.suppressed
    }

    fn marker_style(
        &mut self,
        node: DomHandle,
    ) -> Result<Option<ResolvedLayoutPseudoStyle>, LayoutError> {
        self.lazy_owners.push(node);
        match self.markers.get(&node) {
            Some(marker) => Ok(marker.clone().map(|computed| {
                ResolvedLayoutPseudoStyle::new(ResolvedLayoutStyle::from_aries_style(computed))
            })),
            None => {
                self.missed = true;
                Ok(None)
            }
        }
    }

    fn can_reuse_marker_style(
        &self,
        previous: &ResolvedLayoutStyle,
        current: &ResolvedLayoutStyle,
    ) -> bool {
        previous
            .aries_style_computed_values()
            .zip(current.aries_style_computed_values())
            .is_some_and(|(previous, current)| same_layout_style(previous, current))
    }

    fn placeholder_style(
        &mut self,
        node: DomHandle,
    ) -> Result<Option<ResolvedLayoutPseudoStyle>, LayoutError> {
        self.lazy_owners.push(node);
        match self.placeholders.get(&node) {
            Some(style) => Ok(style.clone().map(|computed| {
                ResolvedLayoutPseudoStyle::new(ResolvedLayoutStyle::from_aries_style(computed))
            })),
            None => {
                self.missed = true;
                Ok(None)
            }
        }
    }

    fn anonymous_style(
        &mut self,
        context: LayoutAnonymousStyleContext<'_, DomHandle>,
        display: LayoutDisplay,
    ) -> Result<ResolvedLayoutStyle, LayoutError> {
        let owner = context.owner();
        let parent = context.parent_style().aries_style_computed_values().ok_or_else(|| {
            LayoutError::style_resolution(
                format!("{owner:?}"),
                "native anonymous box parent has no retained AriesStyle ComputedValues",
            )
        })?;
        let key = (
            owner,
            computed_key(parent),
            kind_index(anonymous_box_kind(display)),
        );
        let Some(entry) = self.anonymous.get(&key) else {
            self.missed = true;
            // Any value keeps the builder going; the pass is discarded.
            let mut style = ResolvedLayoutStyle::anonymous_from(context.parent_style(), display);
            style.force_layout_display(display);
            return Ok(style);
        };
        let mut resolved = ResolvedLayoutStyle::from_aries_style(entry.style.clone());
        resolved.force_layout_display(display);
        Ok(resolved)
    }
}

/// Both halves of a snapshot.
pub(crate) struct BoxTreeSnapshot {
    pub(crate) source: SourceSnapshot,
    pub(crate) styles: StyleSnapshot,
}

/// Records what the builder would read for the tree under `source.root()`.
///
/// Runs on the page thread inside the style read scope of `styles`. The
/// walk resolves every element's style (the cascade must happen here); the
/// box construction that follows on the layout thread reads only this record.
pub(super) fn capture(
    source: &NativeLayoutSourceView<'_>,
    styles: &mut NativeLayoutStyleResolver<'_, '_, '_>,
    paint_resources: bool,
    retained: Option<&RetainedLayoutWorld<DomHandle>>,
    changes: Option<&[LayoutSourceChange<DomHandle>]>,
) -> BoxTreeSnapshot {
    let root = source.root();
    let mut nodes = HashMap::<DomHandle, NodeRecord>::new();
    let mut elements = HashMap::new();
    let mut markers = HashMap::new();
    let mut placeholders = HashMap::new();
    let mut anonymous = HashMap::new();
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    while let Some(node) = pending.pop() {
        if !seen.insert(node) {
            continue;
        }
        let children: Vec<DomHandle> = source.flat_children(node).collect();
        let mut record = record_node(source, node, paint_resources);
        if record.kind == Some(LayoutSourceKind::Element) {
            let raw = styles.raw_element_styles(node);
            if let Some(raw) = &raw {
                if raw.primary.clone_display().is_list_item() {
                    markers.insert(node, styles.raw_marker_style(node));
                }
                if is_text_control(record.semantics.as_ref()) {
                    placeholders.insert(node, styles.raw_placeholder_style(node));
                }
                // Mixed text and element children make anonymous block
                // wrappers whose parent is this element's own style.
                let has_text = children
                    .iter()
                    .any(|child| source.node_kind(*child) == LayoutSourceKind::Text);
                let has_element = children
                    .iter()
                    .any(|child| source.node_kind(*child) == LayoutSourceKind::Element);
                if has_text && has_element {
                    let kind = AriesStyleAnonymousBoxKind::Generic;
                    if let Some(style) = styles.raw_anonymous_style(node, &raw.primary, kind) {
                        anonymous.insert(
                            (node, computed_key(&raw.primary), kind_index(kind)),
                            AnonymousEntry {
                                _parent: raw.primary.clone(),
                                style,
                            },
                        );
                    }
                }
            }
            elements.insert(node, raw);
        }
        pending.extend(children.iter().rev().copied());
        record.children = Some(children);
        nodes.insert(node, record);
    }
    // A changed node can be outside the walked tree (it was removed). The
    // builder still asks for its flat parent chain; record that chain.
    for change in changes.unwrap_or_default() {
        let mut node = Some(change.node());
        for _ in 0..MAX_CHANGE_ANCESTORS {
            let Some(current) = node else {
                break;
            };
            if nodes.contains_key(&current) {
                break;
            }
            let record = record_node(source, current, paint_resources);
            node = record.parent;
            nodes.insert(current, record);
        }
    }
    if let Some(retained) = retained {
        for (owner, parent, display, style) in retained.anonymous_style_seeds() {
            let key = (
                owner,
                computed_key(&parent),
                kind_index(anonymous_box_kind(display)),
            );
            anonymous.entry(key).or_insert(AnonymousEntry {
                _parent: parent,
                style,
            });
        }
    }
    let changed_svg_id_bindings = source.changed_svg_id_bindings();
    let mut svg_id_targets = HashMap::new();
    let lookups = retained
        .map(RetainedLayoutWorld::svg_id_lookup_keys)
        .unwrap_or_default()
        .into_iter()
        .chain(changed_svg_id_bindings.iter().flatten().cloned());
    for (scope, id) in lookups {
        let target = source.svg_id_target(scope, &id);
        svg_id_targets.insert((scope, id), target);
    }
    BoxTreeSnapshot {
        source: SourceSnapshot {
            root,
            root_is_document_element: source.root_is_document_element(),
            quirks_mode: source.quirks_mode(),
            disables_viewport_user_scrolling: source.disables_viewport_user_scrolling(),
            paint_resources,
            nodes,
            changed_svg_id_bindings,
            svg_id_targets,
            missed: Cell::new(false),
        },
        styles: StyleSnapshot {
            elements,
            markers,
            placeholders,
            anonymous,
            lazy_owners: Vec::new(),
            missed: false,
        },
    }
}

fn record_node(
    source: &NativeLayoutSourceView<'_>,
    node: DomHandle,
    paint_resources: bool,
) -> NodeRecord {
    let kind = source.node_kind(node);
    let semantics = source.element_semantics(node);
    let is_listbox_item = semantics.as_ref().is_some_and(|semantics| {
        matches!(&*semantics.local_name, "option" | "optgroup" | "hr")
    });
    let replaced = semantics.as_ref().and_then(|semantics| semantics.replaced);
    NodeRecord {
        kind: Some(kind),
        parent: source.flat_parent(node),
        children: None,
        text: source.text(node).map(Box::from),
        label: source.label(node),
        listbox_label: is_listbox_item.then(|| source.listbox_item_label(node)),
        selection: source.text_selection(node),
        scroll: source.scroll_offset(node),
        replaced_metrics: replaced.and_then(|_| source.replaced_metrics(node)),
        replaced_image: replaced
            .filter(|_| paint_resources)
            .and_then(|kind| source.live_replaced_image(node, kind)),
        semantics,
    }
}

fn is_text_control(semantics: Option<&LayoutElementSemantics>) -> bool {
    semantics.is_some_and(|semantics| {
        matches!(&*semantics.local_name, "input" | "textarea")
    })
}

/// Builds the box tree on the layout thread from `snapshot`, then checks that
/// nothing was read that the snapshot did not record.
pub(crate) fn prepare_from_snapshot(
    snapshot: BoxTreeSnapshot,
    request: aries_layout::LayoutPassRequest,
    retained: Option<Box<RetainedLayoutWorld<DomHandle>>>,
    changes: Option<Vec<LayoutSourceChange<DomHandle>>>,
    lazy_owners: &Mutex<Vec<DomHandle>>,
) -> Result<aries_layout::PreparedLayoutPass<DomHandle>, LayoutError> {
    let BoxTreeSnapshot { source, mut styles } = snapshot;
    let prepared = aries_layout::prepare_layout_pass_reusing(
        &source,
        &mut styles,
        request,
        retained,
        changes.as_deref(),
    )?;
    if source.missed() || styles.missed() {
        return Err(LayoutError::source_contract(
            "layout snapshot",
            "the box builder read a value the snapshot did not record",
        ));
    }
    if let Ok(mut owners) = lazy_owners.lock() {
        *owners = styles.take_lazy_owners();
    }
    Ok(prepared)
}

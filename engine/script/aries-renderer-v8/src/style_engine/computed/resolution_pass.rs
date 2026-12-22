use aries_selector::{
    AriesStyleDomHostBinding, AriesStyleElement, AriesStyleLayoutThreadGuard,
    layout_style_context_with_animations,
};
use style::{
    applicable_declarations::ApplicableDeclarationBlock,
    computed_value_flags::ComputedValueFlags,
    context::{
        QuirksMode, SharedStyleContext, StyleContext, ThreadLocalStyleContext, TreeCountingCaches,
    },
    data::{ElementDataFlags, ElementStyles},
    dom::{TElement, TNode},
    invalidation::element::restyle_hints::RestyleHint,
    properties::{
        ComputedValues, FirstLineReparenting, Importance, PropertyDeclaration,
        PropertyDeclarationBlock, cascade,
    },
    rule_cache::RuleCacheConditions,
    rule_tree::{CascadeLevel, CascadeOrigin, RuleCascadeFlags},
    selector_parser::{PseudoElement, SnapshotMap},
    servo::restyle_damage::ServoRestyleDamage,
    servo_arc::Arc as ServoArc,
    shared_lock::StylesheetGuards,
    style_resolver::{PseudoElementResolution, StyleResolverForElement},
    stylesheets::{PagePseudoClassFlags, layer_rule::LayerOrder},
    stylist::RuleInclusion,
    traversal::{resolve_style, restyle_element},
    values::specified::{Margin, NoCalcLength},
};

#[cfg(test)]
use super::STYLE_RESOLUTION_CONTEXTS;
use super::{
    DocumentStyleWorld, DomHandle, DomHost, MarkerStyleDecision, AriesStyleEngine,
    AriesStyleAnonymousBoxKind, AriesStyleComputedStyleSnapshot, child_restyle_scope, document_quirks_mode,
    marker_style_decision, populate_inline_style_attribute_for_resolution, record_screen_restyle,
    aries_style_pseudo_element_for_computed_style, with_cached_pseudo_style,
};

/// One binding and stylesheet read scope for a stable document world. Create
/// AriesStyle's thread-local state only when an element actually needs resolving.
pub(in crate::style_engine) struct ResolutionContext<'a, 'dom> {
    world: &'a DocumentStyleWorld,
    adapter: &'dom AriesStyleDomHostBinding<'dom>,
    shared: &'a SharedStyleContext<'a>,
    local: Option<ThreadLocalStyleContext<AriesStyleElement<'dom>>>,
    shadow_cascade_installed: bool,
}

impl<'dom> ResolutionContext<'_, 'dom> {
    pub(super) fn install_shadow_cascade(&mut self) {
        if !self.shadow_cascade_installed {
            install_shadow_cascade_data_for_resolution(self.world, self.adapter);
            self.shadow_cascade_installed = true;
        }
    }

    pub(in crate::style_engine) fn with_aries_style<R>(
        &mut self,
        resolve: impl FnOnce(&mut StyleContext<'_, AriesStyleElement<'dom>>) -> R,
    ) -> R {
        self.install_shadow_cascade();
        let local = self.local.get_or_insert_with(|| {
            #[cfg(test)]
            STYLE_RESOLUTION_CONTEXTS.with(|count| count.set(count.get() + 1));
            let mut local = ThreadLocalStyleContext::new();
            local.selector_caches = self.world.document_state.take_selector_caches();
            local
        });
        resolve(&mut StyleContext {
            shared: self.shared,
            thread_local: local,
        })
    }

    pub(super) fn lazy_pseudo_style(
        &mut self,
        element: AriesStyleElement<'dom>,
        pseudo: &PseudoElement,
        primary: &ComputedValues,
    ) -> Option<ServoArc<ComputedValues>> {
        self.install_shadow_cascade();
        self.shared.stylist.lazily_compute_pseudo_element_style(
            &self.shared.guards,
            element,
            pseudo,
            RuleInclusion::All,
            primary,
            false,
            None,
        )
    }
}

impl Drop for ResolutionContext<'_, '_> {
    fn drop(&mut self) {
        if let Some(local) = self.local.as_mut() {
            self.world
                .document_state
                .replace_selector_caches(std::mem::take(&mut local.selector_caches));
        }
    }
}

pub(super) fn with_resolution_context<'dom, R>(
    world: &DocumentStyleWorld,
    adapter: &'dom AriesStyleDomHostBinding<'dom>,
    resolve: impl FnOnce(ResolutionContext<'_, 'dom>) -> R,
) -> R {
    with_resolution_context_and_snapshots(world, adapter, &SnapshotMap::new(), resolve)
}

pub(in crate::style_engine) fn with_resolution_context_and_snapshots<'dom, R>(
    world: &DocumentStyleWorld,
    adapter: &'dom AriesStyleDomHostBinding<'dom>,
    snapshot_map: &SnapshotMap,
    resolve: impl FnOnce(ResolutionContext<'_, 'dom>) -> R,
) -> R {
    let guard = adapter.shared_lock().read();
    let _layout_thread_state = AriesStyleLayoutThreadGuard::enter();
    world.document_state.with_retained_style_system(|retained| {
        let shared = layout_style_context_with_animations(
            &retained.stylist,
            StylesheetGuards::same(&guard),
            snapshot_map,
            adapter.animations(),
            // Sample the timeline per style pass, so a transition started
            // while no animation frames run does not begin in the past.
            aries_selector::animation_clock_now().max(adapter.animation_time()),
        );
        resolve(ResolutionContext {
            world,
            adapter,
            shared: &shared,
            local: None,
            shadow_cascade_installed: false,
        })
    })
}

/// Demand-driven style resolution within one document's stable style world.
/// Element styles are published in the existing AriesStyle side table. The pass
/// holds only traversal metadata and the working state needed to resolve them.
pub(crate) struct StyleResolutionPass<'a, 'dom> {
    engine: &'a AriesStyleEngine,
    host: &'a DomHost,
    document_url: &'a url::Url,
    quirks_mode: QuirksMode,
    context: ResolutionContext<'a, 'dom>,
    pending: Vec<AriesStyleElement<'dom>>,
    validations: u64,
    resolutions: u64,
    /// Aries: the parallel cold restyle is tried once per pass, before the
    /// first element is resolved.
    parallel_attempted: bool,
}

pub(in crate::style_engine) fn with_style_resolution_pass<R>(
    engine: &AriesStyleEngine,
    host: &DomHost,
    document_url: &url::Url,
    document: DomHandle,
    resolve: impl FnOnce(&mut StyleResolutionPass<'_, '_>) -> R,
) -> R {
    let world = engine.world_for_document(document);
    let quirks_mode = document_quirks_mode(host, document);
    with_style_resolution_pass_in_world(engine, host, document_url, &world, quirks_mode, resolve)
}

pub(super) fn with_style_resolution_pass_in_world<R>(
    engine: &AriesStyleEngine,
    host: &DomHost,
    document_url: &url::Url,
    world: &DocumentStyleWorld,
    quirks_mode: QuirksMode,
    resolve: impl FnOnce(&mut StyleResolutionPass<'_, '_>) -> R,
) -> R {
    engine.dom_adapter.with_bound_host(host, |adapter| {
        with_resolution_context(world, adapter, |context| {
            let mut pass = StyleResolutionPass {
                engine,
                host,
                document_url,
                quirks_mode,
                context,
                pending: Vec::new(),
                validations: 0,
                resolutions: 0,
                parallel_attempted: false,
            };
            resolve(&mut pass)
        })
    })
}

impl<'dom> StyleResolutionPass<'_, 'dom> {
    pub(crate) const fn document(&self) -> DomHandle {
        self.context.world.document
    }

    pub(crate) fn print_page_style(
        &mut self,
        margins: [f32; 4],
    ) -> Option<ServoArc<ComputedValues>> {
        let shared = self.context.shared;
        let stylist = shared.stylist;
        let mut rules = Vec::new();
        for (extra, origin) in stylist.iter_extra_data_origins() {
            extra.pages.match_and_append_rules(
                &mut rules,
                origin,
                &shared.guards,
                stylist.cascade_data(),
                &None,
                PagePseudoClassFlags::empty(),
            );
        }
        if rules.is_empty() {
            return None;
        }
        // Printer margins are the fallback for sides without a CSS declaration.
        // Give them lower priority than page rules using the normal cascade.
        let [top, right, bottom, left] =
            margins.map(|px| Margin::LengthPercentage(NoCalcLength::from_px(px).into()));
        let mut defaults = PropertyDeclarationBlock::new();
        for declaration in [
            PropertyDeclaration::MarginTop(top),
            PropertyDeclaration::MarginRight(right),
            PropertyDeclaration::MarginBottom(bottom),
            PropertyDeclaration::MarginLeft(left),
        ] {
            defaults.push(declaration, Importance::Normal);
        }
        let defaults = ApplicableDeclarationBlock::from_declarations(
            ServoArc::new(self.context.adapter.shared_lock().wrap(defaults)),
            CascadeLevel::new(CascadeOrigin::UA),
            LayerOrder::root(),
        );
        let node = stylist.rule_tree().insert_ordered_rules_with_important(
            std::iter::once(defaults)
                .chain(rules)
                .map(ApplicableDeclarationBlock::for_rule_tree),
            &shared.guards,
        );
        let root = self
            .host
            .document_element_handle_for_document(self.document())
            .and_then(|root| self.prepare(root))
            .and_then(|element| element.borrow_data()?.styles.get_primary().cloned());
        Some(cascade::<AriesStyleElement>(
            stylist,
            None,
            &node,
            &shared.guards,
            root.as_deref(),
            root.as_deref(),
            FirstLineReparenting::No,
            &Default::default(),
            None,
            ComputedValueFlags::empty(),
            RuleCascadeFlags::empty(),
            None,
            &mut RuleCacheConditions::default(),
            None,
            &mut TreeCountingCaches::default(),
        ))
    }

    pub(crate) fn screen_style_coverage(&self) -> crate::style_engine::ScreenStyleCoverage {
        self.context.world.document_state.screen_style_coverage()
    }

    pub(crate) fn resolve_screen_target_for_reuse(
        &mut self,
        handle: DomHandle,
        after: u64,
        supported_damage: ServoRestyleDamage,
    ) -> Option<RestyleHint> {
        let state = &self.context.world.document_state;
        if !state.screen_style_dependencies_are_current() || state.screen_uses_lazy_pseudo(handle) {
            return None;
        }
        let element = self.prepare(handle)?;
        if !supported_damage.is_empty()
            && element
                .borrow_data()
                .is_some_and(|data| !supported_damage.contains(data.damage))
        {
            return None;
        }
        let invalidation = &state.style_paths;
        // Resolving the target can also restyle ancestors or retire old branch
        // observations. Either event can require a new screen layout.
        if state.screen_restyle_is_full()
            || (supported_damage.is_empty() && state.screen_needs_layout())
            || !invalidation.can_compare_after(after)
        {
            return None;
        }
        Some(
            invalidation
                .branch_requirements(handle)
                .child_hint_after(after),
        )
    }

    pub(crate) fn may_inherit_reset_style(&self, handle: DomHandle) -> bool {
        self.context
            .adapter
            .element(self.host, handle)
            .and_then(|element| {
                element.borrow_data()?.styles.get_primary().map(|style| {
                    style
                        .flags
                        .contains(ComputedValueFlags::INHERITS_RESET_STYLE)
                })
            })
            .unwrap_or(true)
    }

    pub(crate) fn svg_resource_instance_style(
        &mut self,
        handle: DomHandle,
        inheritance: &ComputedValues,
    ) -> Option<ServoArc<ComputedValues>> {
        let (source_document, source) = self.host.svg_use_resource_source_for_node(handle)?;
        if source_document != self.document() {
            return None;
        }
        populate_inline_style_attribute_for_resolution(
            self.engine,
            self.host,
            self.document_url,
            source,
            self.quirks_mode,
        );
        let element = self.context.adapter.element(self.host, handle)?;
        Some(self.context.with_aries_style(|context| {
            let depth = element.as_node().depth();
            context.thread_local.current_dom_depth = depth;
            context
                .thread_local
                .bloom_filter
                .insert_parents_recovering(element, depth);
            StyleResolverForElement::new(
                element,
                context,
                RuleInclusion::All,
                PseudoElementResolution::IfApplicable,
            )
            .resolve_primary_style(Some(inheritance), Some(inheritance))
            .style
            .0
        }))
    }

    pub(crate) fn element_styles(
        &mut self,
        handle: DomHandle,
    ) -> Option<AriesStyleComputedStyleSnapshot> {
        let element = self.prepare(handle)?;
        let data = element.borrow_data()?;
        Some(AriesStyleComputedStyleSnapshot::from_element_styles(
            &data.styles,
        ))
    }

    #[cfg(feature = "devtools")]
    pub(crate) fn primary_style(&mut self, handle: DomHandle) -> Option<ServoArc<ComputedValues>> {
        let element = self.prepare(handle)?;
        let data = element.borrow_data()?;
        Some(data.styles.primary().clone())
    }

    pub(crate) fn pseudo_style(
        &mut self,
        handle: DomHandle,
        pseudo: &str,
    ) -> Option<ServoArc<ComputedValues>> {
        let pseudo = aries_style_pseudo_element_for_computed_style(pseudo)?;
        let element = self.prepare(handle)?;
        let primary = element.borrow_data()?.styles.primary().clone();
        self.lazy_pseudo_style(handle, element, &pseudo, &primary)
    }

    /// Styles for each `position-try-fallbacks` entry of an absolutely
    /// positioned element, in list order. `None` marks an entry whose
    /// `@position-try` rule does not exist (that entry is skipped).
    pub(crate) fn position_try_styles(
        &mut self,
        handle: DomHandle,
        primary: &ComputedValues,
    ) -> Vec<Option<ServoArc<ComputedValues>>> {
        let fallbacks = &primary.get_position().position_try_fallbacks;
        if fallbacks.value.0.is_empty() {
            return Vec::new();
        }
        let Some(element) = self.prepare(handle) else {
            return Vec::new();
        };
        self.context.install_shadow_cascade();
        let scope = fallbacks.scope;
        fallbacks
            .value
            .0
            .iter()
            .map(|item| {
                self.context.shared.stylist.resolve_position_try(
                    primary,
                    &self.context.shared.guards,
                    scope,
                    element,
                    item,
                )
            })
            .collect()
    }

    pub(crate) fn marker_for_generation(
        &mut self,
        handle: DomHandle,
    ) -> Option<ServoArc<ComputedValues>> {
        let element = self.prepare(handle)?;
        let primary = element.borrow_data()?.styles.primary().clone();
        if !primary.clone_display().is_list_item() {
            return None;
        }
        let marker = self.lazy_pseudo_style(handle, element, &PseudoElement::Marker, &primary)?;
        (marker_style_decision(&primary, &marker) != MarkerStyleDecision::Suppressed)
            .then_some(marker)
    }

    fn lazy_pseudo_style(
        &mut self,
        handle: DomHandle,
        element: AriesStyleElement<'dom>,
        pseudo: &PseudoElement,
        primary: &ComputedValues,
    ) -> Option<ServoArc<ComputedValues>> {
        debug_assert!(pseudo.is_lazy());
        with_cached_pseudo_style(self.context.world, handle, pseudo, || {
            self.context.lazy_pseudo_style(element, pseudo, primary)
        })
    }

    pub(crate) fn anonymous_style(
        &self,
        owner: DomHandle,
        parent: &ComputedValues,
        kind: AriesStyleAnonymousBoxKind,
    ) -> Option<ServoArc<ComputedValues>> {
        if self.host.owner_document_handle(owner) != Some(self.document()) {
            return None;
        }
        Some(
            self.context
                .shared
                .stylist
                .style_for_anonymous::<AriesStyleElement<'_>>(
                    &self.context.shared.guards,
                    &kind.pseudo(),
                    parent,
                ),
        )
    }

    pub(crate) fn trace_profile(&self) {
        tracing::info!(
            target: "aries_cpu_profile",
            stage = "style_resolution_pass",
            document = self.document().index_u32(),
            adapter_bindings = 1,
            thread_local_contexts = u8::from(self.context.local.is_some()),
            node_wrappers = self.context.adapter.bound_node_count(),
            validated_elements = self.validations,
            resolved_elements = self.resolutions,
            cached_branch_requirements = self
                .context
                .world
                .document_state
                .style_paths
                .branch_requirement_count(),
        );
    }

    #[cfg(test)]
    pub(crate) const fn resolutions_for_test(&self) -> u64 {
        self.resolutions
    }

    pub(crate) fn prepare_targets(&mut self, handles: &[DomHandle]) {
        for &handle in handles {
            self.prepare(handle);
        }
    }

    pub(super) fn prepare(&mut self, handle: DomHandle) -> Option<AriesStyleElement<'dom>> {
        let document = self.document();
        if self.host.owner_document_handle(handle) != Some(document) {
            return None;
        }
        let element = self.context.adapter.element(self.host, handle)?;
        self.try_parallel_cold_restyle();

        let world = self.context.world;
        let invalidation = &world.document_state.style_paths;
        let dom_adapter = &self.engine.dom_adapter;

        let mut current = Some(element);
        let mut parent = None;
        while let Some(ancestor) = current {
            let handle = DomHandle::new(ancestor.as_node().debug_id());
            invalidation.note_path_node_visit();
            if let Some(path) = dom_adapter.style_path(document, handle)
                && path.observed_at == invalidation.generation()
                && ancestor
                    .borrow_data()
                    .is_some_and(|data| data.has_styles() && data.hint.is_empty())
            {
                parent = Some((handle, path));
                break;
            }
            self.pending.push(ancestor);
            current = ancestor.traversal_parent();
        }

        while let Some(element) = self.pending.pop() {
            let handle = DomHandle::new(element.as_node().debug_id());
            let (depth, inherited_subtree, child_restyles) =
                parent.map_or((0, 0, Default::default()), |(parent, path)| {
                    (
                        path.depth() + 1,
                        path.subtree_generation,
                        invalidation.branch_requirements(parent),
                    )
                });
            let mut subtree_generation =
                inherited_subtree.max(invalidation.subtree_generation(handle));
            // The style-parent chain skips the Document and ShadowRoot.
            // Their subtree invalidations still apply at that boundary.
            if let Some(dom_parent) = self.host.parent_node(handle)
                && parent.is_none_or(|(style_parent, _)| style_parent != dom_parent)
            {
                subtree_generation =
                    subtree_generation.max(invalidation.subtree_generation(dom_parent));
            }
            let data = element.borrow_data();
            let inherits_reset = data
                .as_ref()
                .and_then(|data| data.styles.get_primary())
                .is_some_and(|style| {
                    style
                        .flags
                        .contains(ComputedValueFlags::INHERITS_RESET_STYLE)
                });
            let last_observation = dom_adapter
                .style_path(document, handle)
                .map_or(0, |path| path.observed_at);
            let mut hint = data.as_ref().map_or(RestyleHint::empty(), |data| data.hint);
            if subtree_generation > last_observation {
                hint.insert(RestyleHint::RESTYLE_SELF);
            }
            if child_restyles.child_requirement(inherits_reset) > last_observation {
                hint.insert(RestyleHint::RECASCADE_SELF);
            }
            let has_styles = data.is_some_and(|data| data.has_styles());
            let needs_resolution = !hint.is_empty() || !has_styles;

            if needs_resolution {
                populate_inline_style_attribute_for_resolution(
                    self.engine,
                    self.host,
                    self.document_url,
                    handle,
                    self.quirks_mode,
                );
                let mut data = unsafe { element.ensure_data() };
                if hint.has_animation_hint() && std::env::var_os("ARIES_DEBUG_ANIM").is_some() {
                    eprintln!("[anim] restyle {handle:?} hint={hint:?}");
                }
                data.hint = hint;
                let previous = data.styles.clone();
                let pending_damage = std::mem::take(&mut data.damage);
                let child_hint = self.context.with_aries_style(|context| {
                    context.thread_local.current_dom_depth = depth;
                    let mut child_hint =
                        data.restyle_kind(context.shared)
                            .map_or(RestyleHint::empty(), |kind| {
                                world.pseudo_style_cache.invalidate_handles([handle]);
                                self.resolutions += 1;
                                restyle_element(context, element, &mut data, kind)
                            });
                    child_hint |= data.hint.propagate(&context.shared.traversal_flags);
                    child_hint
                });
                let child_hint = if previous.get_primary().is_some() {
                    child_restyle_scope(child_hint)
                } else {
                    RestyleHint::recascade_subtree()
                };
                if hint.has_animation_hint() && std::env::var_os("ARIES_DEBUG_ANIM").is_some() {
                    if let Some(style) = data.styles.get_primary() {
                        eprintln!(
                            "[anim] style {handle:?} transform={:?} damage={:?}",
                            style.get_box().clone_transform(),
                            data.damage
                        );
                    }
                }
                let damage = record_screen_restyle(world, element, &previous, &data, child_hint);
                data.flags.remove(ElementDataFlags::WAS_RESTYLED);
                data.damage = pending_damage | damage;
                if previous.get_primary().is_some() {
                    invalidation.record_child_requirements(handle, child_hint, subtree_generation);
                }
            }
            self.validations += 1;
            subtree_generation = subtree_generation.max(invalidation.subtree_generation(handle));
            let path = aries_selector::AriesStyleStylePath::new(
                invalidation.generation(),
                subtree_generation,
                depth,
            );
            dom_adapter.set_style_path(document, handle, path);
            parent = Some((handle, path));
        }
        Some(element)
    }

    /// Aries: styles a large document on the style thread pool, before the
    /// first element is resolved. Two cases qualify; in all others (and when
    /// `ARIES_STYLE_THREADS` is 0 or 1) the demand-driven path below runs as
    /// before:
    /// - a document that has no computed styles yet (cold), see
    ///   `AriesStyleDomHostBinding::scan_cold_document_for_parallel_style`;
    /// - a document that has styles and a pending whole-document restyle
    ///   (color scheme, stylesheet or device change) with many elements to
    ///   resolve (warm), see `try_parallel_warm_restyle`.
    ///
    /// The parallel pass only computes element styles. The bookkeeping that
    /// `prepare` does around each restyle runs here afterwards, in document
    /// order, so the result is what the sequential path would have produced.
    fn try_parallel_cold_restyle(&mut self) {
        if std::mem::replace(&mut self.parallel_attempted, true) {
            return;
        }
        let document = self.document();
        let adapter = self.context.adapter;
        let Some(scan) = adapter.scan_cold_document_for_parallel_style(
            self.host,
            document,
            aries_selector::PARALLEL_STYLE_MIN_ELEMENTS,
        ) else {
            self.try_parallel_warm_restyle();
            return;
        };

        // Inline `style` attributes are published to the side table before the
        // workers start, because workers must not write it.
        self.context.install_shadow_cascade();
        for &handle in scan.elements() {
            populate_inline_style_attribute_for_resolution(
                self.engine,
                self.host,
                self.document_url,
                handle,
                self.quirks_mode,
            );
        }
        if !aries_selector::style_cold_subtree_in_parallel(&scan, self.context.shared) {
            return;
        }
        self.replay_cold_restyle_bookkeeping(scan.elements());
    }

    /// Warm counterpart of the cold pass: restyles a document that already has
    /// styles in parallel when a whole-document restyle is pending.
    ///
    /// It qualifies only when the root element's style path is older than a
    /// subtree invalidation recorded on the document or the root (what a color
    /// scheme change, a removed stylesheet or a device pixel ratio change
    /// records), so a small restyle never pays for the scan. The restyle hint
    /// of every element is computed here from the same inputs `prepare` uses
    /// (its own hint, the style path generations, the parent's branch
    /// requirements), the workers restyle and hand child hints to their
    /// children, and `replay_warm_restyle_bookkeeping` then does what `prepare`
    /// does after each restyle. `ARIES_STYLE_WARM_PARALLEL=0` turns it off.
    fn try_parallel_warm_restyle(&mut self) {
        if std::env::var_os("ARIES_STYLE_WARM_PARALLEL").is_some_and(|value| value == "0") {
            return;
        }
        let document = self.document();
        let world = self.context.world;
        let invalidation = &world.document_state.style_paths;
        let dom_adapter = &self.engine.dom_adapter;
        let Some(root) = self.host.document_element_handle_for_document(document) else {
            return;
        };
        let pending_generation = invalidation
            .subtree_generation(document)
            .max(invalidation.subtree_generation(root));
        let observed = dom_adapter
            .style_path(document, root)
            .map_or(0, |path| path.observed_at);
        if pending_generation <= observed {
            return;
        }
        let adapter = self.context.adapter;
        let Some(mut scan) = adapter.scan_document_for_parallel_restyle(
            self.host,
            document,
            aries_selector::PARALLEL_WARM_RESTYLE_MIN_ELEMENTS,
        ) else {
            return;
        };

        // Read only: the hint of every element, from the inputs `prepare` uses.
        struct PlannedElement {
            handle: DomHandle,
            hint: RestyleHint,
            needs_resolution: bool,
        }
        let mut subtree_before: std::collections::HashMap<DomHandle, u64> =
            std::collections::HashMap::with_capacity(scan.elements().len());
        let mut plan = Vec::with_capacity(scan.elements().len());
        let mut needing = 0usize;
        for &handle in scan.elements() {
            let Some(element) = self.context.adapter.element(self.host, handle) else {
                continue;
            };
            let dom_parent = self.host.parent_node(handle);
            let parent_subtree = dom_parent.and_then(|parent| subtree_before.get(&parent).copied());
            let child_restyles = match (dom_parent, parent_subtree) {
                (Some(parent), Some(_)) => invalidation.branch_requirements(parent),
                _ => Default::default(),
            };
            let mut subtree_generation =
                parent_subtree.unwrap_or(0).max(invalidation.subtree_generation(handle));
            if let Some(dom_parent) = dom_parent
                && parent_subtree.is_none()
            {
                // The style-parent chain skips the Document. Its subtree
                // invalidations still apply at that boundary.
                subtree_generation =
                    subtree_generation.max(invalidation.subtree_generation(dom_parent));
            }
            subtree_before.insert(handle, subtree_generation);
            let data = element.borrow_data();
            let inherits_reset = data
                .as_ref()
                .and_then(|data| data.styles.get_primary())
                .is_some_and(|style| {
                    style
                        .flags
                        .contains(ComputedValueFlags::INHERITS_RESET_STYLE)
                });
            let last_observation = dom_adapter
                .style_path(document, handle)
                .map_or(0, |path| path.observed_at);
            let mut hint = data.as_ref().map_or(RestyleHint::empty(), |data| data.hint);
            if subtree_generation > last_observation {
                hint.insert(RestyleHint::RESTYLE_SELF);
            }
            if child_restyles.child_requirement(inherits_reset) > last_observation {
                hint.insert(RestyleHint::RECASCADE_SELF);
            }
            let has_styles = data.is_some_and(|data| data.has_styles());
            let needs_resolution = !hint.is_empty() || !has_styles;
            needing += usize::from(needs_resolution);
            plan.push(PlannedElement {
                handle,
                hint,
                needs_resolution,
            });
        }
        if needing < aries_selector::PARALLEL_WARM_RESTYLE_MIN_ELEMENTS {
            return;
        }

        // Inline `style` attributes are published to the side table before the
        // workers start, because workers must not write it. The hints are set
        // the way `prepare` sets them before it restyles.
        self.context.install_shadow_cascade();
        for planned in plan.iter().filter(|planned| planned.needs_resolution) {
            populate_inline_style_attribute_for_resolution(
                self.engine,
                self.host,
                self.document_url,
                planned.handle,
                self.quirks_mode,
            );
            if let Some(element) = self.context.adapter.element(self.host, planned.handle) {
                // SAFETY: Same contract as in `prepare`: no other borrow of
                // this element's data is alive on this thread, and no worker
                // has started yet.
                let mut data = unsafe { element.ensure_data() };
                data.hint = planned.hint;
            }
        }
        if !aries_selector::style_subtree_in_parallel(&scan, self.context.shared) {
            return;
        }
        let elements = scan.elements().to_vec();
        let results = scan.take_results();
        self.replay_warm_restyle_bookkeeping(&elements, results);
    }

    /// Does for every element the warm parallel pass visited what `prepare`
    /// does around each restyle: screen damage, child requirements, pseudo
    /// style cache invalidation and the style path, in document order.
    fn replay_warm_restyle_bookkeeping(
        &mut self,
        elements: &[DomHandle],
        results: Vec<aries_selector::ParallelElementResult>,
    ) {
        let document = self.document();
        let world = self.context.world;
        let invalidation = &world.document_state.style_paths;
        let dom_adapter = &self.engine.dom_adapter;
        let mut restyled = Vec::new();

        for (&handle, result) in elements.iter().zip(results) {
            if !result.visited {
                continue;
            }
            let Some(element) = self.context.adapter.element(self.host, handle) else {
                continue;
            };
            let dom_parent = self.host.parent_node(handle);
            let parent = dom_parent
                .and_then(|parent| dom_adapter.style_path(document, parent).map(|path| (parent, path)));
            let (depth, inherited_subtree) = parent.map_or((0, 0), |(_, path)| {
                (path.depth() + 1, path.subtree_generation)
            });
            let mut subtree_generation =
                inherited_subtree.max(invalidation.subtree_generation(handle));
            if let Some(dom_parent) = dom_parent
                && parent.is_none_or(|(style_parent, _)| style_parent != dom_parent)
            {
                subtree_generation =
                    subtree_generation.max(invalidation.subtree_generation(dom_parent));
            }

            if result.needs_resolution {
                {
                    // SAFETY: Same contract as in `prepare`: no other borrow of
                    // this element's data is alive on this thread, and the
                    // parallel pass has finished.
                    let mut data = unsafe { element.ensure_data() };
                    let damage = record_screen_restyle(
                        world,
                        element,
                        &result.previous,
                        &data,
                        result.child_hint,
                    );
                    data.damage = result.pending_damage | damage;
                }
                if result.previous.get_primary().is_some() {
                    invalidation.record_child_requirements(
                        handle,
                        result.child_hint,
                        subtree_generation,
                    );
                }
                restyled.push(handle);
                self.resolutions += 1;
            }
            self.validations += 1;
            subtree_generation = subtree_generation.max(invalidation.subtree_generation(handle));
            dom_adapter.set_style_path(
                document,
                handle,
                aries_selector::AriesStyleStylePath::new(
                    invalidation.generation(),
                    subtree_generation,
                    depth,
                ),
            );
        }
        world.pseudo_style_cache.invalidate_handles(restyled);
    }

    /// Does for every element the parallel pass styled what `prepare` does
    /// after `restyle_element` for an element that had no styles before:
    /// screen damage, pseudo style cache invalidation and the style path.
    /// Elements without styles (below `display: none`) are skipped; `prepare`
    /// resolves them later on demand.
    fn replay_cold_restyle_bookkeeping(&mut self, elements: &[DomHandle]) {
        let document = self.document();
        let world = self.context.world;
        let invalidation = &world.document_state.style_paths;
        let dom_adapter = &self.engine.dom_adapter;
        // A cold element has no previous styles, so the child hint of the
        // sequential path is always "recascade the subtree".
        let previous = ElementStyles::default();
        let child_hint = RestyleHint::recascade_subtree();
        let mut restyled = Vec::with_capacity(elements.len());

        for &handle in elements {
            let Some(element) = self.context.adapter.element(self.host, handle) else {
                continue;
            };
            if !element.borrow_data().is_some_and(|data| data.has_styles()) {
                continue;
            }
            let dom_parent = self.host.parent_node(handle);
            let parent = dom_parent
                .and_then(|parent| dom_adapter.style_path(document, parent).map(|path| (parent, path)));
            let (depth, inherited_subtree) = parent.map_or((0, 0), |(_, path)| {
                (path.depth() + 1, path.subtree_generation)
            });
            let mut subtree_generation =
                inherited_subtree.max(invalidation.subtree_generation(handle));
            // The style-parent chain skips the Document and ShadowRoot.
            // Their subtree invalidations still apply at that boundary.
            if let Some(dom_parent) = dom_parent
                && parent.is_none_or(|(style_parent, _)| style_parent != dom_parent)
            {
                subtree_generation =
                    subtree_generation.max(invalidation.subtree_generation(dom_parent));
            }

            {
                // SAFETY: Same contract as in `prepare`: no other borrow of
                // this element's data is alive on this thread, and the
                // parallel pass has finished.
                let mut data = unsafe { element.ensure_data() };
                let damage = record_screen_restyle(world, element, &previous, &data, child_hint);
                // The data had no pending damage (the scan checked), so the
                // sequential `pending_damage | damage` is just `damage`.
                data.damage = damage;
            }
            restyled.push(handle);
            self.resolutions += 1;
            self.validations += 1;
            subtree_generation = subtree_generation.max(invalidation.subtree_generation(handle));
            dom_adapter.set_style_path(
                document,
                handle,
                aries_selector::AriesStyleStylePath::new(
                    invalidation.generation(),
                    subtree_generation,
                    depth,
                ),
            );
        }
        world.pseudo_style_cache.invalidate_handles(restyled);
    }

    pub(super) fn eager_pseudo_styles_for_read(
        &mut self,
        element: AriesStyleElement<'dom>,
        pseudo: &PseudoElement,
    ) -> ElementStyles {
        // CSSOM can query a pseudo that didn't generate a box. Keep its
        // forced resolution separate from the canonical element styles.
        self.context.with_aries_style(|context| {
            resolve_style(context, element, RuleInclusion::All, Some(pseudo), None)
        })
    }
}

impl Drop for StyleResolutionPass<'_, '_> {
    fn drop(&mut self) {
        self.context
            .world
            .document_state
            .note_ancestor_style_validation_visits(self.validations);
        self.context
            .world
            .document_state
            .note_element_style_resolutions(self.resolutions);
    }
}

fn install_shadow_cascade_data_for_resolution(
    world: &DocumentStyleWorld,
    dom_adapter: &aries_selector::AriesStyleDomHostBinding<'_>,
) {
    world
        .document_state
        .with_shadow_cascade_data(|shadow_cascade_data| {
            for (root, cascade_data) in shadow_cascade_data {
                dom_adapter.set_shadow_cascade_data(*root, cascade_data.clone());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::native::NativeDom;
    use crate::style_engine::{
        FullStyleWorldSnapshot, StyleViewport, StyleWorldKey, AriesStyleStylesheetSource,
    };
    use style::context::ElementCascadeInputs;
    use style::invalidation::element::restyle_hints::RestyleHint;
    use style::matching::MatchMethods;
    use style_traits::ToCss;

    #[test]
    fn aries_style_incremental_restyle_keeps_wide_inheritance_demand_driven() {
        let url = url::Url::parse("https://example.test/").unwrap();
        let mut host = DomHost::from_dom(NativeDom::new_html(url.clone()));
        let document = host.document_handle();
        let html = host.create_element("html");
        let parent = host.create_element("section");
        assert!(host.append_child(document, html));
        assert!(host.append_child(html, parent));
        let children: Vec<_> = (0..10_000)
            .map(|_| {
                let child = host.create_element("span");
                assert!(host.append_child(parent, child));
                child
            })
            .collect();

        let mut engine = AriesStyleEngine::new();
        let inputs = FullStyleWorldSnapshot::default();
        let key = StyleWorldKey::new(&inputs, StyleViewport::default());
        engine.ensure_retained_style_system_for_document(&host, document, key, &inputs);
        with_style_resolution_pass(&engine, &host, &url, document, |pass| {
            pass.prepare_targets(&children);
        });

        assert!(host.set_attribute(parent, "style", "color: rgb(1, 2, 3)"));
        engine.invalidate_inline_style_subtree(&host, parent);
        with_style_resolution_pass(&engine, &host, &url, document, |pass| {
            let child = pass.element_styles(children[0]).unwrap();
            assert_eq!(
                child
                    .primary
                    .get_inherited_text()
                    .clone_color()
                    .to_css_string(),
                "rgb(1, 2, 3)"
            );
            let stats = &pass.context.local.as_ref().unwrap().statistics;
            assert_eq!(stats.elements_styled, 2);
            assert_eq!(stats.elements_matched, 0);
            assert!(pass.context.adapter.bound_node_count() < 16);
        });

        let leaf = children[1];
        engine.invalidate_style_subtree(&host, leaf);
        with_style_resolution_pass(&engine, &host, &url, document, |pass| {
            assert!(pass.prepare(leaf).is_some());
            assert_eq!(
                pass.context
                    .local
                    .as_ref()
                    .unwrap()
                    .statistics
                    .elements_matched,
                1
            );
        });
    }

    #[test]
    fn aries_style_parallel_cold_restyle_resolves_every_element() {
        let url = url::Url::parse("https://example.test/").unwrap();
        let mut host = DomHost::from_dom(NativeDom::new_html(url.clone()));
        let document = host.document_handle();
        let html = host.create_element("html");
        let parent = host.create_element("section");
        assert!(host.append_child(document, html));
        assert!(host.append_child(html, parent));
        let children: Vec<_> = (0..1_200)
            .map(|index| {
                let child = host.create_element("span");
                let class = if index % 2 == 0 { "even" } else { "odd" };
                assert!(host.set_attribute(child, "class", class));
                assert!(host.append_child(parent, child));
                child
            })
            .collect();

        let engine = AriesStyleEngine::new();
        let source = AriesStyleStylesheetSource::new(
            "span.even { color: rgb(1, 2, 3); } span.odd { color: rgb(4, 5, 6); }".into(),
            url.clone(),
        );
        let mut inputs = FullStyleWorldSnapshot::default();
        inputs.document_stylesheet_sources.push(source);
        let key = StyleWorldKey::new(&inputs, StyleViewport::default());
        engine.ensure_retained_style_system_for_document(&host, document, key, &inputs);
        with_style_resolution_pass(&engine, &host, &url, document, |pass| {
            for (index, &child) in children.iter().enumerate() {
                let styles = pass.element_styles(child).unwrap();
                let expected = if index % 2 == 0 {
                    "rgb(1, 2, 3)"
                } else {
                    "rgb(4, 5, 6)"
                };
                assert_eq!(
                    styles
                        .primary
                        .get_inherited_text()
                        .clone_color()
                        .to_css_string(),
                    expected
                );
            }
            if aries_selector::parallel_style_thread_count() >= 2 {
                // The cold document is large enough for the parallel pass, so
                // the demand-driven path had nothing left to resolve.
                assert_eq!(pass.resolutions_for_test(), 1_202);
                assert!(pass.context.local.is_none());
            }
        });
    }

    #[test]
    fn aries_style_restyle_after_stylesheet_change_matches_the_new_rules() {
        // Large enough for the warm parallel restyle when a whole-document
        // restyle is pending; the result must be the same on either path.
        let url = url::Url::parse("https://example.test/").unwrap();
        let mut host = DomHost::from_dom(NativeDom::new_html(url.clone()));
        let document = host.document_handle();
        let html = host.create_element("html");
        let parent = host.create_element("section");
        assert!(host.append_child(document, html));
        assert!(host.append_child(html, parent));
        let children: Vec<_> = (0..1_200)
            .map(|index| {
                let child = host.create_element("span");
                let class = if index % 2 == 0 { "even" } else { "odd" };
                assert!(host.set_attribute(child, "class", class));
                assert!(host.append_child(parent, child));
                child
            })
            .collect();

        let engine = AriesStyleEngine::new();
        let resolve_with = |css: &str, even: &str, odd: &str| {
            let mut inputs = FullStyleWorldSnapshot::default();
            inputs
                .document_stylesheet_sources
                .push(AriesStyleStylesheetSource::new(css.into(), url.clone()));
            let key = StyleWorldKey::new(&inputs, StyleViewport::default());
            engine.ensure_retained_style_system_for_document(&host, document, key, &inputs);
            with_style_resolution_pass(&engine, &host, &url, document, |pass| {
                for (index, &child) in children.iter().enumerate() {
                    let styles = pass.element_styles(child).unwrap();
                    let expected = if index % 2 == 0 { even } else { odd };
                    assert_eq!(
                        styles
                            .primary
                            .get_inherited_text()
                            .clone_color()
                            .to_css_string(),
                        expected
                    );
                }
            });
        };
        resolve_with(
            "span.even { color: rgb(1, 2, 3); } span.odd { color: rgb(4, 5, 6); }",
            "rgb(1, 2, 3)",
            "rgb(4, 5, 6)",
        );
        resolve_with(
            "span.even { color: rgb(7, 8, 9); } span.odd { color: rgb(10, 11, 12); }",
            "rgb(7, 8, 9)",
            "rgb(10, 11, 12)",
        );
    }

    #[test]
    fn aries_style_root_pseudos_use_current_font_bases_on_match_and_recascade() {
        let url = url::Url::parse("https://example.test/").unwrap();
        let mut host = DomHost::from_dom(NativeDom::new_html(url.clone()));
        let document = host.document_handle();
        let html = host.create_element("html");
        assert!(host.append_child(document, html));

        let engine = AriesStyleEngine::new();
        let source = AriesStyleStylesheetSource::new(
            r#"html { font: 20px/30px monospace; }
               html::before { content: ""; font: 7px/9px monospace; width: 2rch; height: 2rlh; }"#
                .into(),
            url.clone(),
        );
        let mut inputs = FullStyleWorldSnapshot::default();
        inputs.document_stylesheet_sources.push(source);
        let key = StyleWorldKey::new(&inputs, StyleViewport::default());
        engine.ensure_retained_style_system_for_document(&host, document, key, &inputs);
        let world = engine.world_for_document(document);

        for (replacement, width) in [(None, "20px"), (Some("font-family: Ahem"), "40px")] {
            if let Some(replacement) = replacement {
                assert!(host.set_attribute(html, "style", replacement));
                populate_inline_style_attribute_for_resolution(
                    &engine,
                    &host,
                    &url,
                    html,
                    document_quirks_mode(&host, document),
                );
            }

            engine.dom_adapter.with_bound_host(&host, |adapter| {
                let root = adapter.element(&host, html).unwrap();
                with_resolution_context(&world, adapter, |mut scope| {
                    scope.with_aries_style(|context| {
                        let mut data = unsafe { root.ensure_data() };
                        let mut important_rules_changed = true;
                        let cascade_inputs = replacement.map(|_| {
                            let mut inputs = ElementCascadeInputs::new_from_element_data(&data);
                            important_rules_changed = root.replace_rules(
                                RestyleHint::RESTYLE_STYLE_ATTRIBUTE,
                                context,
                                &mut inputs,
                            );
                            inputs
                        });
                        let mut resolver = StyleResolverForElement::new(
                            root,
                            context,
                            RuleInclusion::All,
                            PseudoElementResolution::IfApplicable,
                        );
                        let styles = match cascade_inputs {
                            Some(inputs) => resolver.cascade_styles_with_default_parents(inputs),
                            None => resolver.resolve_style_with_default_parents(),
                        };
                        let before = styles.pseudos.get(&PseudoElement::Before).unwrap();
                        assert_eq!(before.get_position().width.to_css_string(), width);
                        assert_eq!(before.get_position().height.to_css_string(), "60px");

                        let child_hint = root.finish_restyle(
                            context,
                            &mut data,
                            styles,
                            important_rules_changed,
                        );
                        if replacement.is_some() {
                            assert!(
                                child_hint.contains(
                                    RestyleHint::RESTYLE_IF_AFFECTED_BY_WM_OR_ANCESTOR_FONT
                                )
                            );
                        }

                        let shared = context.shared;
                        let device = shared.stylist.device();
                        let published_font_size = device.root_font_size();
                        let published_ch = device.root_font_metrics_ch();
                        StyleResolverForElement::new(
                            root,
                            context,
                            RuleInclusion::DefaultOnly,
                            PseudoElementResolution::IfApplicable,
                        )
                        .resolve_style_with_default_parents();
                        assert_eq!(device.root_font_size(), published_font_size);
                        assert_eq!(device.root_font_metrics_ch(), published_ch);
                    });
                });
            });
        }
    }
}

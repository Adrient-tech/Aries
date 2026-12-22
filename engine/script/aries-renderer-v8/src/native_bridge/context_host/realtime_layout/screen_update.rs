use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use aries_layout::{
    LayoutCssImageReference, LayoutError, LayoutFlushReason, LayoutFrameCoverage,
    LayoutPassMetrics, LayoutPassRequest, LayoutPassResult, LayoutTreeRetentionMetrics,
    LayoutViewport, ScrollProjectionRefresh,
};
use smallvec::SmallVec;
use style::servo::restyle_damage::ServoRestyleDamage;

use super::super::{
    OwnerDispatchScope, layout::ActiveLayoutPass, layout_snapshot::LatestLayoutTreeCache,
    layout_state::DocumentLayoutState,
};
use super::layout_worker::{AheadFinished, AheadJob, layout_worker_enabled};
use aries_layout::fork::JobInput;
use super::{DocumentLayoutInputs, PageScriptHost, RealtimeLayoutState, ScreenLayoutContext};
use crate::{
    document_runtime::DomHandle,
    frame_owner_model::FrameDocumentTaskOwner,
    layout_renderer::{
        AheadMeasured, AheadPrepared, AheadSnapshot, DocumentLayoutRevisions, LayoutPassFeedback,
        PublishedDocumentLayout, ScreenLayoutEnvironment, build_screen_document_layout,
        prepare_screen_document_layout, prepare_screen_document_snapshot,
        screen_targets_allow_layout_reuse,
    },
    native_bridge::WindowDocumentOwner,
    style_engine::AriesStyleStyleEnvironment,
};

const MAX_FRAME_DEPTH: usize = 32;

/// Whether a screen layout pass finished, or must run again synchronously
/// because an ahead result could not take this frame's animation styles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PassOutcome {
    Done,
    Retry,
}

struct ScreenDocument {
    document: DomHandle,
    frame: Option<DomHandle>,
    viewport: LayoutViewport,
    depth: usize,
}

#[derive(Default)]
struct ScreenUpdate {
    inputs: SmallVec<[DocumentLayoutInputs; 4]>,
    documents: HashMap<DomHandle, PublishedDocumentLayout>,
    // Full traversals can retire every unvisited member. Scoped reads only
    // retire members that lost a placement or root on the updated path.
    visible: Option<HashSet<DomHandle>>,
    retired: HashSet<DomHandle>,
    images: Vec<LayoutCssImageReference<DomHandle>>,
    metrics: Option<LayoutPassMetrics>,
    frame_placements_changed: bool,
}

impl DocumentLayoutInputs {
    fn owner(self) -> Option<FrameDocumentTaskOwner> {
        match self.target?.owner() {
            WindowDocumentOwner::Frame(owner) => Some(owner),
            WindowDocumentOwner::LightweightPopup(_) => None,
        }
    }

    fn matches_member(
        self,
        member: &PublishedDocumentLayout,
        viewport: LayoutViewport,
        retain_paint: bool,
    ) -> bool {
        self.owner()
            .is_some_and(|owner| member.owner == Some(owner))
            && member.frame == self.frame
            && self.root == Some(member.tree.source_root())
            && member.tree.viewport == viewport
            && member.tree.has_scroll_projection()
            && (!retain_paint
                || viewport.css_width == 0
                || viewport.css_height == 0
                || member
                    .work
                    .as_ref()
                    .is_some_and(|work| work.has_full_paint()))
    }
}

impl PageScriptHost {
    pub(super) fn screen_layout_context(
        &self,
        state: &RealtimeLayoutState,
    ) -> Result<ScreenLayoutContext, LayoutError> {
        let revision = state.non_dom_revision.get().ok_or_else(|| {
            LayoutError::source_contract("screen layout", "source revision exhausted")
        })?;
        let document = self.document_handle();
        Ok(ScreenLayoutContext {
            document,
            viewport: self.layout_viewport_for_document(document),
            environment: ScreenLayoutEnvironment {
                revision,
                media: AriesStyleStyleEnvironment::from_emulated_media(self.emulated_media()),
                scrollbars_hidden: self.scrollbars_hidden,
            },
            source_dom_version: self.dom_host().dom_version(),
        })
    }

    fn screen_document_inputs(
        &self,
        document: DomHandle,
        frame: Option<DomHandle>,
        environment: ScreenLayoutEnvironment,
    ) -> DocumentLayoutInputs {
        let scope = frame.map_or(OwnerDispatchScope::Top, OwnerDispatchScope::Child);
        DocumentLayoutInputs {
            document,
            frame,
            root: self
                .dom_host()
                .dom()
                .document_element_handle_for_document(document),
            target: self.current_window_document_task_target_for_dispatch_scope(scope),
            revisions: DocumentLayoutRevisions {
                dom: self.dom_host().document_layout_version(document),
                stylesheets: self
                    .style_engine
                    .source_set_generation_for_document(document),
                resources: self
                    .document_layout_state
                    .borrow()
                    .layout_resource_revision(document, self.document_handle()),
                environment,
            },
        }
    }

    pub(super) fn screen_capture_inputs(
        &self,
        environment: ScreenLayoutEnvironment,
    ) -> Vec<DocumentLayoutInputs> {
        let mut documents =
            vec![self.screen_document_inputs(self.document_handle(), None, environment)];
        documents.extend(
            self.child_browsing_context_handles_in_document_order()
                .into_iter()
                .filter_map(|frame| {
                    let document = self.screen_child_document(frame)?;
                    Some(self.screen_document_inputs(document, Some(frame), environment))
                }),
        );
        documents
    }

    fn screen_child_document(&self, frame: DomHandle) -> Option<DomHandle> {
        self.child_browsing_context_host_is_active(frame)
            .then(|| self.child_browsing_context_document_handle(frame))
            .flatten()
    }

    fn screen_source_matches(
        &self,
        state: &RealtimeLayoutState,
        context: ScreenLayoutContext,
        inputs: &[DocumentLayoutInputs],
    ) -> bool {
        matches!(self.screen_layout_context(state), Ok(current) if current == context)
            && inputs.iter().all(|input| {
                input
                    .frame
                    .is_none_or(|frame| self.screen_child_document(frame) == Some(input.document))
                    && self.screen_document_inputs(input.document, input.frame, context.environment)
                        == *input
            })
    }

    pub(in crate::native_bridge::context_host) fn ensure_current_screen_layout(
        &self,
        reason: LayoutFlushReason,
    ) -> Result<(), LayoutError> {
        self.update_screen_layout(reason, None)
    }

    pub(super) fn ensure_document_screen_layout(
        &self,
        document: DomHandle,
        reason: LayoutFlushReason,
    ) -> Result<(), LayoutError> {
        if self.layout_pass_active.get() {
            return Err(LayoutError::ReentrantLayoutPass);
        }
        let Some(path) = self.screen_document_path(document) else {
            return Ok(());
        };
        // With no subframes, the root read also satisfies the page barrier.
        let path = (!self.child_browsing_contexts.is_empty()).then_some(path);
        self.update_screen_layout(reason, path)
    }

    fn screen_document_path(&self, mut document: DomHandle) -> Option<SmallVec<[DomHandle; 4]>> {
        let mut path = SmallVec::new();
        // Resolve the whole owner chain so traversal can distinguish a hidden
        // ancestor from a visible path exceeding the layout depth limit.
        while document != self.document_handle() {
            let frame = self.layout_frame_for_document(document)?;
            if !self.child_browsing_context_host_is_active(frame) || path.contains(&frame) {
                return None;
            }
            path.push(frame);
            document = self.dom_host().owner_document_handle(frame)?;
        }
        Some(path)
    }

    fn update_screen_layout(
        &self,
        reason: LayoutFlushReason,
        path: Option<SmallVec<[DomHandle; 4]>>,
    ) -> Result<(), LayoutError> {
        let _worklet_document = self
            .css_worklet_document
            .get()
            .map(crate::context_bootstrap::css_worklets::activate_document);
        // A result measured ahead of demand is used only after every check
        // passes. When applying the animation frames that ran meanwhile fails
        // after it was published, the pass runs again synchronously, so the
        // caller (a geometry read included) never sees a stale tree.
        if self.update_screen_layout_pass(reason, path.clone(), true)? == PassOutcome::Retry {
            let outcome = self.update_screen_layout_pass(reason, path, false)?;
            debug_assert_eq!(outcome, PassOutcome::Done);
        }
        // Software video decoders convert frames at the size their box shows.
        #[cfg(all(
            feature = "media-ext",
            any(target_os = "linux", target_os = "macos"),
            target_pointer_width = "64"
        ))]
        self.sync_video_display_sizes();
        Ok(())
    }

    fn update_screen_layout_pass(
        &self,
        reason: LayoutFlushReason,
        mut path: Option<SmallVec<[DomHandle; 4]>>,
        allow_ahead: bool,
    ) -> Result<PassOutcome, LayoutError> {
        let _active = ActiveLayoutPass::enter(&self.layout_pass_active)?;
        let Some(state) = self.realtime_layout_state.as_ref() else {
            // Not a realtime document (bootstrap or teardown): nothing to lay out.
            return Ok(PassOutcome::Done);
        };
        // Take back the world from a running paint job, and project animation
        // styles that were never handed to it, before anything reads either.
        #[cfg(feature = "devtools")]
        self.settle_paint_worker();
        let context = self.screen_layout_context(state)?;
        let main = self.screen_document_inputs(context.document, None, context.environment);
        // When the published layout of a frameless main Document still
        // describes the page (no DOM, style or input change), this pass needs
        // no layout, so it must not wait for a layout running ahead on the
        // layout thread. Collect it only if it already finished.
        let frame_unchanged = allow_ahead
            && main.root.is_some()
            && self.child_browsing_contexts.is_empty()
            && !self.style_engine.has_screen_style_invalidation(context.document)
            && self
                .document_layout_state
                .try_borrow()
                .is_ok_and(|layout| layout.ahead.is_in_flight())
            && self.reuse_screen_document_with_theme(
                main,
                context.viewport,
                state.has_screen_paint_consumers(),
                false,
                reason,
                crate::style_engine::ThemeChangeOutcome::None,
            );
        // Otherwise a layout measured ahead of this demand holds the font
        // services. Wait for it (a geometry read must not see a half-finished
        // layout), take the services back, and keep its result for the main
        // Document below.
        let mut ahead_done = if frame_unchanged {
            let mut layout = self.document_layout_state.borrow_mut();
            if let Some((document, services)) = layout.ahead.join(false) {
                layout.restore_services(document, services);
            }
            None
        } else {
            self.settle_ahead_layout()
        };
        if !allow_ahead && let Some(done) = ahead_done.take() {
            self.document_layout_state.borrow_mut().ahead.note_stale();
            self.style_engine.take_ahead_change_log(done.job.document());
        }
        // Animation targets whose current styles must be projected onto an
        // ahead result after it is published.
        let mut ahead_animation: Option<(DomHandle, Vec<DomHandle>)> = None;
        if main.root.is_none() {
            if !self.screen_source_matches(state, context, &[main]) {
                return Err(screen_source_changed());
            }
            if self
                .document_layout_state
                .borrow()
                .latest_layout
                .main()
                .is_some()
                || !state.has_complete_publication.get()
            {
                self.clear_layout_rect_cache();
                self.document_layout_state
                    .borrow_mut()
                    .clear_latest_layout();
                self.dom_host().track_layout_changes(None);
                state.clear_publication();
                self.did_complete_screen_layout(state);
            }
            if let Some(done) = ahead_done.take() {
                self.document_layout_state.borrow_mut().ahead.note_stale();
                self.style_engine.take_ahead_change_log(done.job.document());
            }
            return Ok(PassOutcome::Done);
        }
        let start = Instant::now();
        let retain_paint = state.has_screen_paint_consumers();
        let mut update = ScreenUpdate {
            visible: path.is_none().then(HashSet::new),
            ..ScreenUpdate::default()
        };
        let mut feedback = LayoutPassFeedback::screen_update(self);
        let mut retained_embedded_boxes = 0;
        let mut pending = SmallVec::<[ScreenDocument; 4]>::new();
        pending.push(ScreenDocument {
            document: context.document,
            frame: None,
            viewport: context.viewport,
            depth: 0,
        });
        while let Some(ScreenDocument {
            document,
            frame,
            viewport,
            depth,
        }) = pending.pop()
        {
            let input = if frame.is_none() {
                main
            } else {
                self.screen_document_inputs(document, frame, context.environment)
            };
            update.inputs.push(input);
            let Some(root) = input.root else {
                if update.visible.is_none() {
                    let layout = self.document_layout_state.borrow();
                    self.retire_screen_subtree(
                        &layout.latest_layout,
                        document,
                        &mut update.retired,
                    );
                }
                continue;
            };
            if depth >= MAX_FRAME_DEPTH
                || update
                    .visible
                    .as_mut()
                    .is_some_and(|visible| !visible.insert(document))
            {
                return Err(LayoutError::source_contract(
                    "embedded frame coverage",
                    "required Document exceeds the frame depth or repeats a visible Document",
                ));
            }
            let style_dirty = self.style_engine.has_screen_style_invalidation(document);
            if style_dirty {
                self.drain_pending_style_invalidations_for_computed_style_read_for_document(
                    document,
                );
            }
            let reusable =
                self.reuse_screen_document(input, viewport, retain_paint, style_dirty, reason);
            // A finished result belongs to exactly one Document.
            let ahead_candidate = if ahead_done
                .as_ref()
                .is_some_and(|done| done.job.document() == document)
            {
                ahead_done.take()
            } else {
                None
            };
            if reusable && ahead_candidate.is_some() {
                // The published layout was current after all; the work was wasted.
                self.document_layout_state.borrow_mut().ahead.note_stale();
                self.style_engine.take_ahead_change_log(document);
            }
            if !reusable {
                if !style_dirty {
                    self.drain_pending_style_invalidations_for_computed_style_read_for_document(
                        document,
                    );
                }
                let request = Self::screen_layout_request(
                    viewport,
                    reason,
                    retain_paint,
                    input.owner().is_some(),
                );
                let had_ahead = ahead_candidate.is_some();
                // A result measured ahead is used only when every input it
                // was cut from still holds; otherwise it is dropped and the
                // layout runs here, as it always did. Checked before the
                // layout state is borrowed: the check reads it and styles.
                let ahead = ahead_candidate.and_then(|done| {
                    let AheadFinished { job, measured } = done;
                    let currency = {
                        let layout = self.document_layout_state.borrow();
                        let epoch_matches = job.layout_epoch == layout.latest_layout.epoch();
                        drop(layout);
                        if epoch_matches {
                            self.ahead_job_currency(
                                &job,
                                state,
                                context,
                                input,
                                viewport,
                                retain_paint,
                            )
                        } else {
                            self.style_engine.take_ahead_change_log(document);
                            None
                        }
                    };
                    match (measured, currency) {
                        (Ok(measured), Some(animated)) => {
                            if !animated.is_empty() {
                                ahead_animation = Some((document, animated));
                            }
                            Some(AheadMeasured {
                                measured,
                                coverage: job.into_coverage(),
                            })
                        }
                        _ => None,
                    }
                });
                let ahead_used = ahead.is_some();
                let mut pass = {
                    let mut layout = self.document_layout_state.borrow_mut();
                    let work = self.take_screen_work(&mut layout, input, document, frame, root);
                    layout.with_services_for_document(
                        document,
                        context.document,
                        |services, _| {
                            build_screen_document_layout(
                                self,
                                root,
                                services,
                                request,
                                &mut feedback,
                                work,
                                ahead,
                            )
                        },
                    )?
                };
                if had_ahead {
                    let mut layout = self.document_layout_state.borrow_mut();
                    if ahead_used {
                        layout.ahead.note_used();
                    } else {
                        layout.ahead.note_stale();
                    }
                }
                update.metrics.get_or_insert(pass.metrics);
                if frame.is_some() {
                    retained_embedded_boxes += pass.metrics.retained_box_count;
                }
                update.images.extend(pass.take_css_image_references());
                let work = pass.take_retained_layout();
                let member = PublishedDocumentLayout::new(
                    frame,
                    input.owner(),
                    pass.into_tree(),
                    work,
                    Some(input.revisions),
                );
                let layout = self.document_layout_state.borrow();
                let old = layout.latest_layout.get(document);
                update.frame_placements_changed |= old.is_none()
                    || old.is_some_and(|old| old.embedded_frames().next().is_some())
                    || member.tree.embedded_frames().next().is_some();
                if update.visible.is_none()
                    && let Some(old) = old
                    && old.embedded_frames().next().is_some()
                {
                    let placed: HashSet<_> = member
                        .tree
                        .embedded_frames()
                        .map(|placement| placement.source)
                        .collect();
                    for lost in old
                        .embedded_frames()
                        .filter(|old| !placed.contains(&old.source))
                    {
                        if self.dom_host().owner_document_handle(lost.source) == Some(document)
                            && let Some(child) =
                                self.child_browsing_context_document_handle(lost.source)
                        {
                            self.retire_screen_subtree(
                                &layout.latest_layout,
                                child,
                                &mut update.retired,
                            );
                        }
                    }
                }
                update.documents.insert(document, member);
            }
            let layout = self.document_layout_state.borrow();
            let member = update
                .documents
                .get(&document)
                .or_else(|| layout.latest_layout.member(document));
            // A frame Document removed by script during this pass has no
            // layout: report a source change so the caller retries.
            let Some(member) = member else {
                return Err(screen_source_changed());
            };
            if reusable && frame.is_some() {
                retained_embedded_boxes += member.retention.box_count;
            }
            let child = |placement: &aries_layout::FrozenEmbeddedFrame<DomHandle>| {
                Some(ScreenDocument {
                    document: self.screen_child_document(placement.source)?,
                    frame: Some(placement.source),
                    viewport: placement.viewport,
                    depth: depth + 1,
                })
            };
            if let Some(path) = &mut path {
                if let Some(frame) = path.pop()
                    && let Some(placement) = member
                        .tree
                        .embedded_frames()
                        .find(|placement| placement.source == frame)
                {
                    pending.extend(child(placement));
                }
            } else {
                pending.extend(member.tree.embedded_frames().rev().filter_map(child));
            }
        }

        if let Some(done) = ahead_done.take() {
            // Its Document was not laid out by this demand.
            self.document_layout_state.borrow_mut().ahead.note_stale();
            self.style_engine.take_ahead_change_log(done.job.document());
        }
        if let Some(metrics) = &mut update.metrics {
            metrics.elapsed = start.elapsed();
            metrics.retained_embedded_box_count = retained_embedded_boxes;
        }
        #[cfg(test)]
        {
            *state.last_checked_documents.borrow_mut() =
                update.inputs.iter().map(|input| input.document).collect();
        }
        let metrics = update.metrics;
        self.publish_screen_update(state, context, update, feedback, retain_paint)?;
        if let Some(metrics) = metrics {
            self.record_layout_pass(metrics);
        }
        if let Some((document, targets)) = ahead_animation
            && !self.project_ahead_animation_frames(document, &targets)
        {
            return Ok(PassOutcome::Retry);
        }
        Ok(PassOutcome::Done)
    }

    /// The request for one screen layout of a Document. The synchronous path,
    /// the path that measures ahead of demand and the check that decides
    /// whether a measured result is still valid all build it here.
    fn screen_layout_request(
        viewport: LayoutViewport,
        reason: LayoutFlushReason,
        retain_paint: bool,
        retains_world: bool,
    ) -> LayoutPassRequest {
        let requires_paint = viewport.css_width > 0 && viewport.css_height > 0;
        let request = LayoutPassRequest::new(viewport, reason)
            .with_frame_coverage(LayoutFrameCoverage::AllLayoutBoxes)
            .with_scroll_projection(true)
            .with_published_paint(cfg!(feature = "devtools") && requires_paint)
            .with_screen_paint(retain_paint && requires_paint);
        if retains_world {
            request.with_retained_layout_world()
        } else {
            request
        }
    }

    /// Takes the retained world of a Document for its next pass, dropping the
    /// inline SVG layouts when their inputs changed.
    fn take_screen_work(
        &self,
        layout: &mut DocumentLayoutState,
        input: DocumentLayoutInputs,
        document: DomHandle,
        frame: Option<DomHandle>,
        root: DomHandle,
    ) -> Option<Box<aries_layout::RetainedLayoutWorld<DomHandle>>> {
        let reuse_svg = layout
            .latest_layout
            .member(document)
            .and_then(|member| member.revisions)
            .is_some_and(|old| {
                old.environment == input.revisions.environment
                    && old.stylesheets == input.revisions.stylesheets
                    && (old.resources == input.revisions.resources
                        || self.dom_host().tracked_layout_targets(document).is_some())
            });
        let mut work = input.owner().and_then(|owner| {
            layout
                .latest_layout
                .take_document_work(document, frame, owner, root)
        });
        if !reuse_svg && let Some(work) = &mut work {
            work.clear_inline_svg_layouts();
        }
        work
    }

    /// Waits for the layout thread's running job, takes the font services
    /// back, and returns the finished result when there is one.
    fn settle_ahead_layout(&self) -> Option<AheadFinished> {
        let mut layout = self.document_layout_state.borrow_mut();
        layout.join_ahead_layout();
        layout.ahead.take_done()
    }

    /// Takes the font services back from a running layout job. Call before
    /// anything that reads or registers fonts outside the layout path.
    pub(in crate::native_bridge::context_host) fn join_ahead_layout_services(&self) {
        if let Ok(mut layout) = self.document_layout_state.try_borrow_mut() {
            layout.join_ahead_layout();
        }
    }

    /// Whether a result measured ahead of demand still describes the page.
    ///
    /// `None`: discard it. `Some(targets)`: use it, then project the current
    /// styles of `targets` onto it (empty when no style changed since the
    /// snapshot). Every input the job was cut from must be unchanged. Style
    /// changes after the snapshot are allowed only when they all came from
    /// CSS animation and transition ticks and caused no relayout damage; the
    /// screen projection then applies them, as it does for an animation frame
    /// on a current layout.
    #[allow(clippy::too_many_arguments)]
    fn ahead_job_currency(
        &self,
        job: &AheadJob,
        state: &RealtimeLayoutState,
        context: ScreenLayoutContext,
        input: DocumentLayoutInputs,
        viewport: LayoutViewport,
        retain_paint: bool,
    ) -> Option<Vec<DomHandle>> {
        let document = input.document;
        let base = job.input == input
            && job.context == context
            && job.viewport == viewport
            && job.retain_paint == retain_paint
            && job.request
                == Self::screen_layout_request(
                    viewport,
                    job.request.reason,
                    retain_paint,
                    input.owner().is_some(),
                )
            && self.screen_source_matches(state, context, &[input]);
        if !base {
            self.style_engine.take_ahead_change_log(document);
            return None;
        }
        if job.style_epoch == self.style_engine.screen_change_epoch(document) {
            self.style_engine.take_ahead_change_log(document);
            return Some(Vec::new());
        }
        // Only the frameless main Document has a style projection path (the
        // synchronous path lays out in full in every other case, so would
        // this one: the result is no worse than the synchronous outcome).
        if document != self.document_handle() || !self.child_browsing_contexts.is_empty() {
            self.style_engine.take_ahead_change_log(document);
            return None;
        }
        // Run the pending animation restyles now, while the log records
        // their damage.
        let animated = self.style_engine.ahead_animated_targets(document);
        let _ = crate::layout_renderer::current_primary_styles(self, document, &animated);
        let log = self.style_engine.take_ahead_change_log(document)?;
        if log.layout_changed
            || !log
                .damage
                .values()
                .all(|damage| ServoRestyleDamage::RECALCULATE_OVERFLOW.contains(*damage))
        {
            return None;
        }
        let mut targets: Vec<DomHandle> = log.animated.iter().copied().collect();
        targets.extend(
            log.damage
                .iter()
                .filter(|(handle, damage)| !damage.is_empty() && !log.animated.contains(*handle))
                .map(|(handle, _)| *handle),
        );
        Some(targets)
    }

    /// Projects the current styles of elements that animation frames changed
    /// while an ahead layout was measured onto the result just published.
    /// On failure the published world is dropped and `false` asks for a
    /// synchronous pass, so no reader sees the stale styles.
    fn project_ahead_animation_frames(&self, document: DomHandle, targets: &[DomHandle]) -> bool {
        let styles = crate::layout_renderer::current_primary_styles(self, document, targets);
        let applied = self
            .document_layout_state
            .borrow_mut()
            .update_screen_style_projection(styles, Vec::new(), |source| {
                crate::layout_renderer::native_scroll_offset(self.dom_host(), source)
            });
        self.clear_layout_rect_cache();
        if !applied {
            {
                let mut layout = self.document_layout_state.borrow_mut();
                if let Some(member) = layout.latest_layout.main_mut() {
                    member.work = None;
                    member.revisions = None;
                }
            }
            self.dom_host().track_layout_changes(None);
        }
        applied
    }

    /// The Documents a layout may be measured for ahead of demand, in the
    /// order the synchronous pass visits them: the main Document, then the
    /// visible child frames of the published trees with the viewport their
    /// parent placed them in.
    fn ahead_layout_candidates(
        &self,
        context: ScreenLayoutContext,
    ) -> SmallVec<[(DomHandle, Option<DomHandle>, LayoutViewport); 4]> {
        let mut candidates = SmallVec::new();
        candidates.push((context.document, None, context.viewport));
        let Ok(layout) = self.document_layout_state.try_borrow() else {
            return candidates;
        };
        let mut pending = vec![(context.document, 0usize)];
        while let Some((document, depth)) = pending.pop() {
            if depth >= MAX_FRAME_DEPTH {
                continue;
            }
            let Some(member) = layout.latest_layout.member(document) else {
                continue;
            };
            for placement in member.tree.embedded_frames() {
                let Some(child) = self.screen_child_document(placement.source) else {
                    continue;
                };
                candidates.push((child, Some(placement.source), placement.viewport));
                pending.push((child, depth + 1));
            }
        }
        candidates
    }

    /// Whether the synchronous pass would lay this Document out in full (as
    /// opposed to reusing or projecting its published layout).
    fn ahead_needs_full_layout(&self, input: DocumentLayoutInputs) -> bool {
        let Ok(layout) = self.document_layout_state.try_borrow() else {
            return false;
        };
        let document = input.document;
        match layout
            .latest_layout
            .member(document)
            .and_then(|member| member.revisions)
        {
            Some(old) => {
                old != input.revisions
                    && !(document == self.document_handle()
                        && old.environment == input.revisions.environment
                        && old.stylesheets == input.revisions.stylesheets
                        && old.resources == input.revisions.resources
                        && self
                            .dom_host()
                            .tracked_layout_changes_are_inline_style_only(document))
            }
            None => true,
        }
    }

    /// Starts building and measuring the next layout of one Document on the
    /// layout thread, so the page thread can go on with scripts and input
    /// meanwhile. Called at the end of a task, when the DOM and styles are
    /// settled. The main Document is chosen when it needs a full layout,
    /// otherwise the first child frame Document that does. Does nothing unless
    /// a rendering opportunity is scheduled far enough ahead (see
    /// `layout_worker`). Never changes what is published.
    pub(in crate::native_bridge::context_host) fn maybe_start_ahead_screen_layout(&self) {
        if !layout_worker_enabled() || self.layout_pass_active.get() {
            return;
        }
        let Some(state) = self.realtime_layout_state.as_ref() else {
            return;
        };
        if !self.realtime_ahead_layout_window_is_open() {
            return;
        }
        {
            let Ok(mut layout) = self.document_layout_state.try_borrow_mut() else {
                return;
            };
            layout.ahead.expire_done();
            if layout.ahead.is_busy() {
                return;
            }
        }
        let Ok(context) = self.screen_layout_context(state) else {
            return;
        };
        let target = self
            .ahead_layout_candidates(context)
            .into_iter()
            .find_map(|(document, frame, viewport)| {
                if viewport.css_width == 0 || viewport.css_height == 0 {
                    return None;
                }
                let input = self.screen_document_inputs(document, frame, context.environment);
                let root = input.root?;
                (input.revisions.permits_reuse() && self.ahead_needs_full_layout(input))
                    .then_some((input, frame, viewport, root))
            });
        let Some((input, frame, viewport, root)) = target else {
            return;
        };
        let skip = self
            .document_layout_state
            .try_borrow_mut()
            .map_or(true, |mut layout| layout.ahead.should_skip());
        if skip {
            return;
        }
        self.start_ahead_screen_layout(state, context, input, frame, viewport, root);
    }

    fn start_ahead_screen_layout(
        &self,
        state: &RealtimeLayoutState,
        context: ScreenLayoutContext,
        input: DocumentLayoutInputs,
        frame: Option<DomHandle>,
        viewport: LayoutViewport,
        root: DomHandle,
    ) {
        /// A retained world with at most this many changed nodes is refreshed
        /// in place on the page thread (a scoped refresh reads only those
        /// nodes); larger changes build the tree from a snapshot on the
        /// layout thread.
        const SCOPED_CHANGE_LIMIT: usize = 64;

        let document = input.document;
        // Same preparation as the synchronous path.
        self.drain_pending_style_invalidations_for_computed_style_read_for_document(document);
        let retain_paint = state.has_screen_paint_consumers();
        let reason = LayoutFlushReason::RenderingOpportunity;
        let request =
            Self::screen_layout_request(viewport, reason, retain_paint, input.owner().is_some());
        let work = {
            let Ok(mut layout) = self.document_layout_state.try_borrow_mut() else {
                return;
            };
            self.take_screen_work(&mut layout, input, document, frame, root)
        };
        let scoped = work.is_some()
            && self
                .retained_box_tree_changes(document)
                .is_some_and(|changes| changes.len() <= SCOPED_CHANGE_LIMIT);
        // The document borrow is released here: preparing reads styles and
        // layout state through the host.
        let (job_input, coverage, lazy_owners) = if scoped {
            let Ok(AheadPrepared { prepared, coverage }) =
                prepare_screen_document_layout(self, root, request, work)
            else {
                return;
            };
            (JobInput::Prepared(prepared), coverage, None)
        } else {
            let Ok(AheadSnapshot {
                build,
                coverage,
                lazy_owners,
            }) = prepare_screen_document_snapshot(self, root, request, work)
            else {
                return;
            };
            (JobInput::Snapshot(build), coverage, Some(lazy_owners))
        };
        let style_epoch = self.style_engine.screen_change_epoch(document);
        self.style_engine.begin_ahead_change_log(document);
        let declarations = self.ahead_font_declarations(document);
        let Ok(mut layout) = self.document_layout_state.try_borrow_mut() else {
            self.style_engine.take_ahead_change_log(document);
            return;
        };
        let layout_epoch = layout.latest_layout.epoch();
        let services = layout.take_services(document, context.document);
        let declarations = if services.has_stylesheet_web_fonts() {
            let Some(declarations) = declarations else {
                layout.restore_services(document, Box::new(services));
                drop(layout);
                self.style_engine.take_ahead_change_log(document);
                return;
            };
            Some(declarations)
        } else {
            None
        };
        let job = AheadJob {
            context,
            input,
            viewport,
            request,
            retain_paint,
            layout_epoch,
            style_epoch,
            coverage,
            lazy_owners,
            started: Instant::now(),
        };
        if let Err(services) = layout
            .ahead
            .dispatch(job_input, Box::new(services), declarations, job)
        {
            layout.restore_services(document, services);
            drop(layout);
            self.style_engine.take_ahead_change_log(document);
        }
    }

    /// The stylesheet web font declarations of `document`, owned, for the
    /// layout thread. `None` when the manifest is missing.
    fn ahead_font_declarations(
        &self,
        document: DomHandle,
    ) -> Option<Vec<aries_layout::fork::OwnedWebFontDeclaration>> {
        let resources = self.stylesheet_resource_snapshot_for_document(document)?;
        Some(
            resources
                .web_fonts()
                .iter()
                .filter_map(|resource| {
                    let font = resource.web_font()?;
                    Some(aries_layout::fork::OwnedWebFontDeclaration {
                        slot: font.registration_slot().to_owned(),
                        source_key: font.resource_key().to_owned(),
                        face: (**font.face()).clone(),
                    })
                })
                .collect(),
        )
    }

    fn retire_screen_subtree(
        &self,
        layout: &LatestLayoutTreeCache,
        document: DomHandle,
        retired: &mut HashSet<DomHandle>,
    ) {
        if let Some(tree) = layout.get(document)
            && retired.insert(document)
        {
            for placement in tree.embedded_frames() {
                if let Some(child) = self.child_browsing_context_document_handle(placement.source) {
                    self.retire_screen_subtree(layout, child, retired);
                }
            }
        }
    }

    pub(super) fn finish_screen_capture(
        &self,
        context: ScreenLayoutContext,
        documents: Vec<DocumentLayoutInputs>,
        retain_paint: bool,
        mut pass: LayoutPassResult<DomHandle>,
        mut feedback: LayoutPassFeedback<'_>,
    ) -> Result<(), LayoutError> {
        let state = self.realtime_layout_state.as_ref().ok_or_else(|| {
            LayoutError::source_contract("screen layout", "layout policy changed during pass")
        })?;
        if pass.viewport != context.viewport
            || self.screen_capture_inputs(context.environment) != documents
        {
            return Err(screen_source_changed());
        }
        let main = documents[0];
        let mut update = ScreenUpdate {
            inputs: documents.into_iter().collect(),
            documents: std::mem::take(&mut feedback.embedded),
            images: pass.take_css_image_references(),
            metrics: Some(pass.metrics),
            frame_placements_changed: true,
            ..ScreenUpdate::default()
        };
        for input in &update.inputs {
            if let Some(member) = update.documents.get_mut(&input.document) {
                member.revisions = Some(input.revisions);
            }
        }
        let work = pass.take_retained_layout();
        update.documents.insert(
            main.document,
            PublishedDocumentLayout::new(
                None,
                main.owner(),
                pass.into_tree(),
                work,
                Some(main.revisions),
            ),
        );
        update.visible = Some(update.documents.keys().copied().collect());
        self.publish_screen_update(
            state,
            context,
            update,
            feedback,
            retain_paint && state.has_screen_paint_consumers(),
        )
    }

    fn publish_screen_update(
        &self,
        state: &RealtimeLayoutState,
        context: ScreenLayoutContext,
        mut update: ScreenUpdate,
        feedback: LayoutPassFeedback<'_>,
        retain_paint: bool,
    ) -> Result<(), LayoutError> {
        let complete = update.visible.is_some();
        let is_retired = |document| {
            update.visible.as_ref().map_or_else(
                || update.retired.contains(&document),
                |visible| !visible.contains(&document),
            )
        };
        let dirty = state.dirty_scroll_documents.borrow();
        let scrolled: SmallVec<[DomHandle; 4]> = update
            .inputs
            .iter()
            .filter(|input| {
                input.root.is_some()
                    && dirty.contains(&input.document)
                    && !update.documents.contains_key(&input.document)
            })
            .map(|input| input.document)
            .collect();
        drop(dirty);
        let changes_geometry = !update.documents.is_empty()
            || !update.retired.is_empty()
            || (complete
                && self
                    .document_layout_state
                    .borrow()
                    .latest_layout
                    .members()
                    .any(|(document, _)| is_retired(document)));
        if !changes_geometry && scrolled.is_empty() {
            if complete {
                state.dirty_scroll_documents.borrow_mut().clear();
                if !state.has_complete_publication.get() {
                    self.did_complete_screen_layout(state);
                }
            }
            return Ok(());
        }
        if !self.screen_source_matches(state, context, &update.inputs) {
            return Err(screen_source_changed());
        }
        let mut retired_geometry = false;
        if changes_geometry {
            let layout = self.document_layout_state.borrow();
            // The retention budget covers every retained tree, including
            // Documents whose inputs a scoped read does not inspect.
            let mut retention = update
                .documents
                .values()
                .fold(LayoutTreeRetentionMetrics::default(), |total, member| {
                    total.combined(member.retention)
                });
            for (document, member) in layout.latest_layout.members() {
                if is_retired(document) {
                    retired_geometry = true;
                } else if !update.documents.contains_key(&document) {
                    retention = retention.combined(member.retention);
                }
            }
            retention.validate()?;
            if state.css_images_need_preparation.get() {
                let mut pending = state
                    .css_images
                    .borrow()
                    .iter()
                    .filter(|image| {
                        self.layout_document_for_source(image.source)
                            .is_some_and(|document| {
                                !is_retired(document) && !update.documents.contains_key(&document)
                            })
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                pending.append(&mut update.images);
                update.images = pending;
            }
        }
        let mut scroll_changed = false;
        {
            let mut layout = self.document_layout_state.borrow_mut();
            for document in scrolled {
                if let Some(member) = layout.latest_layout.member_mut(document) {
                    scroll_changed |= std::sync::Arc::make_mut(&mut member.tree).refresh_scroll_projection(|source| {
                        crate::layout_renderer::native_scroll_offset(self.dom_host(), source)
                    })? == ScrollProjectionRefresh::Changed;
                }
            }
            // A frame the paint worker finished used the old scroll offsets.
            #[cfg(feature = "devtools")]
            if scroll_changed {
                layout.paint_worker.discard_done();
            }
            if changes_geometry {
                layout.latest_layout.apply_updates(
                    context.document,
                    update.documents,
                    update.visible.as_ref(),
                    &update.retired,
                );
                if !retain_paint {
                    layout.discard_full_screen_paint();
                }
            }
        }
        if complete {
            state.dirty_scroll_documents.borrow_mut().clear();
        } else {
            let mut dirty = state.dirty_scroll_documents.borrow_mut();
            for input in &update.inputs {
                dirty.remove(&input.document);
            }
            for document in &update.retired {
                dirty.remove(document);
            }
        }
        if changes_geometry {
            // Removing a rootless or hidden Document can also remove existing
            // cross-frame geometry, even when the parent did not need solving.
            self.finish_layout_geometry_publication(
                context.document,
                context.viewport,
                update.metrics,
                update.frame_placements_changed || retired_geometry || scroll_changed,
            );
            state
                .css_images_need_preparation
                .set(!update.images.is_empty());
            *state.css_images.borrow_mut() = update.images.into();
            self.did_publish_screen_layout(state, feedback.commit());
            state.has_complete_publication.set(false);
        } else {
            #[cfg(feature = "devtools")]
            if scroll_changed {
                self.publish_scroll_frame_geometry();
            }
        }
        if complete && !state.has_complete_publication.get() {
            self.did_complete_screen_layout(state);
        }
        Ok(())
    }

    fn reuse_screen_document(
        &self,
        input: DocumentLayoutInputs,
        viewport: LayoutViewport,
        retain_paint: bool,
        style_dirty: bool,
        reason: LayoutFlushReason,
    ) -> bool {
        // A color-scheme change restyles the document once. When every
        // restyled element changed only paint-level values, the geometry is
        // kept and only the paint is rebuilt. The caller has already resolved
        // the styles, so the outcome is known here (`Unresolved` keeps the
        // flag for the next pass).
        let theme = if style_dirty {
            self.style_engine.theme_change_outcome(input.document)
        } else {
            crate::style_engine::ThemeChangeOutcome::None
        };
        let reusable =
            self.reuse_screen_document_with_theme(input, viewport, retain_paint, style_dirty, reason, theme);
        if matches!(
            theme,
            crate::style_engine::ThemeChangeOutcome::PaintOnly
                | crate::style_engine::ThemeChangeOutcome::NeedsLayout
        ) {
            self.style_engine.finish_theme_change(input.document);
        }
        reusable
    }

    fn reuse_screen_document_with_theme(
        &self,
        input: DocumentLayoutInputs,
        viewport: LayoutViewport,
        retain_paint: bool,
        style_dirty: bool,
        reason: LayoutFlushReason,
        theme: crate::style_engine::ThemeChangeOutcome,
    ) -> bool {
        if !input.revisions.permits_reuse() {
            return false;
        }
        let document = input.document;
        let (old, can_project) = {
            let layout = self.document_layout_state.borrow();
            let Some(member) = layout
                .latest_layout
                .member(document)
                .filter(|member| input.matches_member(member, viewport, retain_paint))
            else {
                reuse_bail("no matching previous layout");
                return false;
            };
            let Some(old) = member.revisions else {
                reuse_bail("previous layout has no revisions");
                return false;
            };
            let can_project = style_dirty
                && document == self.document_handle()
                && self.child_browsing_contexts.is_empty()
                && layout.has_reusable_layout();
            (old, can_project)
        };
        let inline_update = can_project
            && old.environment == input.revisions.environment
            && old.stylesheets == input.revisions.stylesheets
            && old.resources == input.revisions.resources
            && self
                .dom_host()
                .tracked_layout_changes_are_inline_style_only(document);
        // Paint-only theme change: only the environment differs, scrollbars
        // are unchanged, and no restyled element changed geometry.
        let theme_paint_only = can_project
            && theme == crate::style_engine::ThemeChangeOutcome::PaintOnly
            && old.dom == input.revisions.dom
            && old.stylesheets == input.revisions.stylesheets
            && old.resources == input.revisions.resources
            && old.environment.scrollbars_hidden == input.revisions.environment.scrollbars_hidden;
        if old != input.revisions && !inline_update && !theme_paint_only {
            if std::env::var_os("ARIES_DEBUG_ANIM").is_some() {
                eprintln!(
                    "[anim] reuse rejected: style_dirty={style_dirty} can_project={can_project} \
                     inline_only={} dom={} sheets={} res={} env={}",
                    self.dom_host().tracked_layout_changes_are_inline_style_only(document),
                    old.dom != input.revisions.dom,
                    old.stylesheets != input.revisions.stylesheets,
                    old.resources != input.revisions.resources,
                    old.environment != input.revisions.environment,
                );
            }
            return false;
        }
        if style_dirty {
            // Only a rendering opportunity may leave the projection to the paint
            // worker. Any geometry read needs the new boxes right now.
            let defer = can_project
                && retain_paint
                && reason == LayoutFlushReason::RenderingOpportunity
                && self.can_defer_screen_projection();
            if !self.screen_styles_allow_document_reuse(document, can_project, defer) {
                reuse_bail(if can_project {
                    "style change not projectable"
                } else {
                    "style change on a page that cannot project (child frames or no reusable layout)"
                });
                return false;
            }
            if let Some(member) = self
                .document_layout_state
                .borrow_mut()
                .latest_layout
                .member_mut(document)
            {
                member.revisions = Some(input.revisions);
            }
            self.style_engine.consume_screen_style_work(document);
            if inline_update {
                self.dom_host().track_layout_changes(Some(document));
            }
        }
        true
    }

    /// True when the main Document's animation styles may be projected and
    /// painted by the paint worker instead of on this thread.
    #[cfg(feature = "devtools")]
    fn can_defer_screen_projection(&self) -> bool {
        super::super::paint_worker::paint_worker_enabled()
            && self
                .document_layout_state
                .borrow()
                .latest_layout
                .main()
                .is_some_and(|member| {
                    member.tree.embedded_frames().next().is_none()
                        && member
                            .work
                            .as_deref()
                            .is_some_and(|work| work.has_full_paint())
                })
    }

    #[cfg(not(feature = "devtools"))]
    fn can_defer_screen_projection(&self) -> bool {
        false
    }

    /// Keeps these styles for the paint worker (see `paint_worker`). The old
    /// tree stays published until the worker's result is installed.
    #[cfg(feature = "devtools")]
    fn defer_screen_projection(
        &self,
        styles: Vec<(
            DomHandle,
            style::servo_arc::Arc<style::properties::ComputedValues>,
        )>,
        pseudo_styles: Vec<(
            DomHandle,
            aries_layout::LayoutPseudo,
            style::servo_arc::Arc<style::properties::ComputedValues>,
        )>,
        project: bool,
    ) -> bool {
        let mut layout = self.document_layout_state.borrow_mut();
        layout
            .paint_worker
            .stash_projection(styles, pseudo_styles, project);
        if project {
            // The projection changes what the next paint shows.
            layout.mark_visual_state_dirty();
        }
        drop(layout);
        if project {
            self.clear_layout_rect_cache();
        }
        true
    }

    #[cfg(not(feature = "devtools"))]
    fn defer_screen_projection(
        &self,
        _styles: Vec<(
            DomHandle,
            style::servo_arc::Arc<style::properties::ComputedValues>,
        )>,
        _pseudo_styles: Vec<(
            DomHandle,
            aries_layout::LayoutPseudo,
            style::servo_arc::Arc<style::properties::ComputedValues>,
        )>,
        _project: bool,
    ) -> bool {
        false
    }

    fn screen_styles_allow_document_reuse(
        &self,
        document: DomHandle,
        can_project: bool,
        defer: bool,
    ) -> bool {
        let supported_damage = if can_project {
            ServoRestyleDamage::RECALCULATE_OVERFLOW
        } else {
            ServoRestyleDamage::empty()
        };
        let Some(restyles) =
            self.style_engine
                .screen_restyle_targets(self.dom_host(), document, supported_damage)
        else {
            reuse_bail("restyle targets unavailable");
            return false;
        };
        if !restyles.targets.is_empty() {
            let Some(svg_roots) = screen_targets_allow_layout_reuse(
                self,
                document,
                restyles.targets,
                restyles.after,
                supported_damage,
            ) else {
                reuse_bail("restyle targets need layout");
                return false;
            };
            // Changes inside inline SVGs: solve only those SVGs again.
            if !svg_roots.is_empty()
                && !self
                    .document_layout_state
                    .borrow_mut()
                    .refresh_inline_svgs(&svg_roots)
            {
                reuse_bail("inline SVG refresh failed");
                return false;
            }
        }
        if !can_project {
            return true;
        }

        let Some(updates) = self
            .style_engine
            .screen_projection_style_updates(document, supported_damage, |node| {
                let host = self.dom_host();
                std::iter::successors(Some(node), |&node| host.parent_node(node))
                    .skip(1)
                    .any(|node| host.svg_element(node).is_some())
            })
        else {
            reuse_bail("projection style updates unavailable");
            return false;
        };
        if std::env::var_os("ARIES_DEBUG_ANIM").is_some() {
            eprintln!(
                "[anim] projection styles={} damage={:?}",
                updates.styles.len(),
                updates.damage
            );
        }
        if updates.styles.is_empty() {
            return true;
        }
        if ServoRestyleDamage::REPAINT.contains(updates.damage) && updates.pseudo_styles.is_empty() {
            if defer {
                return self.defer_screen_projection(updates.styles, Vec::new(), false);
            }
            return self
                .document_layout_state
                .borrow_mut()
                .update_repaint_styles(updates.styles);
        }

        if defer {
            return self.defer_screen_projection(updates.styles, updates.pseudo_styles, true);
        }
        let reprojected = self
            .document_layout_state
            .borrow_mut()
            .update_screen_style_projection(updates.styles, updates.pseudo_styles, |source| {
                crate::layout_renderer::native_scroll_offset(self.dom_host(), source)
            });
        if reprojected {
            self.clear_layout_rect_cache();
        }
        reprojected
    }

    pub(crate) fn realtime_main_layout_is_current(&self) -> bool {
        let Some(state) = &self.realtime_layout_state else {
            return false;
        };
        let Ok(context) = self.screen_layout_context(state) else {
            return false;
        };
        let input = self.screen_document_inputs(context.document, None, context.environment);
        if input.root.is_none() {
            return state.has_complete_publication.get()
                && self
                    .document_layout_state
                    .borrow()
                    .latest_layout
                    .main()
                    .is_none();
        }
        self.screen_document_is_current(input, context.viewport)
    }

    fn screen_document_is_current(
        &self,
        input: DocumentLayoutInputs,
        viewport: LayoutViewport,
    ) -> bool {
        input.revisions.permits_reuse()
            && !self
                .style_engine
                .has_screen_style_invalidation(input.document)
            && self
                .document_layout_state
                .borrow()
                .latest_layout
                .member(input.document)
                .is_some_and(|member| {
                    input.matches_member(member, viewport, false)
                        && member.revisions == Some(input.revisions)
                })
    }

    #[cfg(test)]
    pub(crate) fn realtime_screen_layout_is_current(&self) -> bool {
        if !self.realtime_main_layout_is_current() {
            return false;
        }
        let state = self.realtime_layout_state.as_ref().unwrap();
        let context = self.screen_layout_context(state).unwrap();
        let layout = self.document_layout_state.borrow();
        let mut frames = Vec::new();
        if let Some(main) = layout.latest_layout.main() {
            frames.extend(main.tree.embedded_frames().copied());
        }
        while let Some(frame) = frames.pop() {
            let Some(document) = self.screen_child_document(frame.source) else {
                continue;
            };
            let input =
                self.screen_document_inputs(document, Some(frame.source), context.environment);
            if input.root.is_some() {
                if !self.screen_document_is_current(input, frame.viewport) {
                    return false;
                }
                let tree = layout.latest_layout.get(document).unwrap();
                frames.extend(tree.embedded_frames().copied());
            }
        }
        true
    }
}

fn screen_source_changed() -> LayoutError {
    LayoutError::source_contract(
        "screen layout",
        "source inputs or Document owners changed during layout",
    )
}

/// Prints why a retained screen layout could not be reused (ARIES_DEBUG_ANIM).
fn reuse_bail(reason: &str) {
    if std::env::var_os("ARIES_DEBUG_ANIM").is_some() {
        eprintln!("[anim] layout reuse refused: {reason}");
    }
}

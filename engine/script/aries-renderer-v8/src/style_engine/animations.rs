//! CSS animations and transitions driven once per rendering frame.
//!
//! The style engine (`aries_style`, from Servo's Stylo) starts animations and
//! transitions while it restyles an element and computes their values at the
//! shared timeline time. This module advances that timeline each frame, moves
//! each animation through its states, collects the DOM events to fire, and
//! marks animated elements for restyle so the frame shows the new values.

use std::collections::HashMap;

use style::{
    animation::{AnimationState, KeyframesIterationState},
    invalidation::element::restyle_hints::RestyleHint,
};

use super::AriesStyleEngine;
use crate::{document_runtime::DomHandle, dom::native::DomHost};

/// One CSS animation or transition event to dispatch on `target`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CssAnimationEvent {
    pub(crate) target: DomHandle,
    pub(crate) kind: CssAnimationEventKind,
    /// `animationName` for animations, `propertyName` for transitions.
    pub(crate) name: String,
    /// `elapsedTime` in seconds.
    pub(crate) elapsed: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CssAnimationEventKind {
    AnimationStart,
    AnimationIteration,
    AnimationEnd,
    AnimationCancel,
    TransitionRun,
    TransitionStart,
    TransitionEnd,
    TransitionCancel,
}

impl CssAnimationEventKind {
    pub(crate) fn event_type(self) -> &'static str {
        match self {
            Self::AnimationStart => "animationstart",
            Self::AnimationIteration => "animationiteration",
            Self::AnimationEnd => "animationend",
            Self::AnimationCancel => "animationcancel",
            Self::TransitionRun => "transitionrun",
            Self::TransitionStart => "transitionstart",
            Self::TransitionEnd => "transitionend",
            Self::TransitionCancel => "transitioncancel",
        }
    }

    pub(crate) fn is_transition(self) -> bool {
        matches!(
            self,
            Self::TransitionRun | Self::TransitionStart | Self::TransitionEnd | Self::TransitionCancel
        )
    }
}

/// Result of one animation tick.
#[derive(Default)]
pub(crate) struct CssAnimationTick {
    /// Events to dispatch, in order.
    pub(crate) events: Vec<CssAnimationEvent>,
    /// True while any animation or transition still needs frames.
    pub(crate) active: bool,
    /// Elements restyled by this tick.
    pub(crate) targets: Vec<DomHandle>,
}

impl AriesStyleEngine {
    /// Advances CSS animations and transitions to the current frame time and
    /// invalidates every element whose animated style changes this frame.
    pub(crate) fn tick_css_animations(&self, host: &DomHost) -> CssAnimationTick {
        let now = aries_selector::animation_clock_now();
        self.dom_adapter.set_animation_time(now);
        let animations = self.dom_adapter.animations();
        let mut tick = CssAnimationTick::default();
        let mut dirty: Vec<DomHandle> = Vec::new();
        // Pseudo-element animations restyle styles the screen projection does
        // not carry for a layout measured ahead; they count as layout changes.
        let mut pseudo_targets: Vec<DomHandle> = Vec::new();
        {
            let mut sets = animations.sets.write();
            sets.retain(|key, set| {
                let target = DomHandle::new(key.node.0);
                if host.node(target).is_none() {
                    // The element is gone. Its animations go with it.
                    return false;
                }
                let mut touched = false;
                for animation in set.animations.iter_mut() {
                    let name = animation.name.to_string();
                    match animation.state {
                        AnimationState::Pending if animation.started_at <= now => {
                            animation.state = AnimationState::Running;
                            tick.events.push(CssAnimationEvent {
                                target,
                                kind: CssAnimationEventKind::AnimationStart,
                                name: name.clone(),
                                elapsed: animation.active_duration_elapsed(now),
                            });
                            touched = true;
                        }
                        _ => {}
                    }
                    if animation.state == AnimationState::Running {
                        if animation.iterate_if_necessary(now) {
                            tick.events.push(CssAnimationEvent {
                                target,
                                kind: CssAnimationEventKind::AnimationIteration,
                                name: name.clone(),
                                elapsed: animation.active_duration_elapsed(now),
                            });
                        }
                        if animation.has_ended(now) {
                            animation.state = AnimationState::Finished;
                            tick.events.push(CssAnimationEvent {
                                target,
                                kind: CssAnimationEventKind::AnimationEnd,
                                name: name.clone(),
                                elapsed: animation.active_duration_elapsed(now),
                            });
                        }
                        touched = true;
                    }
                    if animation.state == AnimationState::Canceled {
                        tick.events.push(CssAnimationEvent {
                            target,
                            kind: CssAnimationEventKind::AnimationCancel,
                            name,
                            elapsed: animation.active_duration_elapsed(now),
                        });
                        touched = true;
                    }
                }
                for transition in set.transitions.iter_mut() {
                    let name = transition.property_animation.property_id().name().to_string();
                    if transition.state == AnimationState::Pending && transition.start_time <= now {
                        transition.state = AnimationState::Running;
                        for kind in [
                            CssAnimationEventKind::TransitionRun,
                            CssAnimationEventKind::TransitionStart,
                        ] {
                            tick.events.push(CssAnimationEvent {
                                target,
                                kind,
                                name: name.clone(),
                                elapsed: 0.0,
                            });
                        }
                    }
                    if transition.state == AnimationState::Running {
                        if transition.has_ended(now) {
                            transition.state = AnimationState::Finished;
                            tick.events.push(CssAnimationEvent {
                                target,
                                kind: CssAnimationEventKind::TransitionEnd,
                                name: name.clone(),
                                elapsed: transition.property_animation.duration,
                            });
                        }
                        touched = true;
                    }
                    if transition.state == AnimationState::Canceled {
                        tick.events.push(CssAnimationEvent {
                            target,
                            kind: CssAnimationEventKind::TransitionCancel,
                            name,
                            elapsed: 0.0,
                        });
                        touched = true;
                    }
                }
                set.clear_canceled_animations();
                if set.needs_animation_ticks() {
                    tick.active = true;
                    touched = true;
                }
                if touched {
                    dirty.push(target);
                    if key.pseudo_element.is_some() {
                        pseudo_targets.push(target);
                    }
                }
                !set.is_empty()
            });
        }
        // Pending animations (in their delay) also need frames.
        tick.active |= animations
            .sets
            .read()
            .values()
            .any(|set| set.animations.iter().any(|a| a.state == AnimationState::Pending)
                || set.transitions.iter().any(|t| t.state == AnimationState::Pending));
        if std::env::var_os("ARIES_DEBUG_ANIM").is_some() {
            let sets = animations.sets.read();
            eprintln!(
                "[anim] t={now:.3} sets={} dirty={} active={} events={} states={:?}",
                sets.len(),
                dirty.len(),
                tick.active,
                tick.events.len(),
                sets.values()
                    .flat_map(|s| {
                        s.animations
                            .iter()
                            .map(|a| (a.state.clone(), a.started_at))
                            .chain(s.transitions.iter().map(|t| (t.state.clone(), t.start_time)))
                    })
                    .take(3)
                    .collect::<Vec<_>>()
            );
        }
        tick.targets = dirty.clone();
        for target in pseudo_targets {
            if let Some(document) = host.owner_document_handle(target)
                && let Some(world) = self.document_worlds.active_world(document)
            {
                world.document_state.note_ahead_layout_change();
            }
        }
        self.invalidate_animated_elements(host, dirty);
        tick
    }

    /// True when any animation or transition, including one started by the
    /// last style pass, still needs frames.
    pub(crate) fn has_running_css_animations(&self) -> bool {
        self.dom_adapter.animations().sets.read().values().any(|set| {
            set.needs_animation_ticks()
                || set.animations.iter().any(|a| a.state == AnimationState::Pending)
                || set.transitions.iter().any(|t| t.state == AnimationState::Pending)
        })
    }

    pub(super) fn invalidate_animated_elements(&self, host: &DomHost, handles: Vec<DomHandle>) {
        if handles.is_empty() {
            return;
        }
        let hint = RestyleHint::RESTYLE_CSS_ANIMATIONS | RestyleHint::RESTYLE_CSS_TRANSITIONS;
        let mut by_document: HashMap<DomHandle, Vec<(DomHandle, RestyleHint)>> = HashMap::new();
        for handle in handles {
            let Some(document) = host.owner_document_handle(handle) else {
                continue;
            };
            self.dom_adapter.mark_element_style_dirty(handle, hint);
            by_document.entry(document).or_default().push((handle, hint));
        }
        for (document, targets) in by_document {
            let Some(world) = self.document_worlds.active_world(document) else {
                continue;
            };
            let handles: Vec<DomHandle> = targets.iter().map(|(handle, _)| *handle).collect();
            world.document_state.with_animation_invalidation(&handles, || {
                self.invalidation_cleanup_for_world(&world)
                    .retain_native_invalidation_targets(host, targets);
            });
        }
    }
}

/// Elapsed active time, which the events report as `elapsedTime`.
trait ActiveElapsed {
    fn active_duration_elapsed(&self, now: f64) -> f64;
}

impl ActiveElapsed for style::animation::Animation {
    fn active_duration_elapsed(&self, now: f64) -> f64 {
        let iterations = match self.iteration_state {
            KeyframesIterationState::Finite(current, _) => current,
            KeyframesIterationState::Infinite(current) => current,
        };
        let base = iterations.floor() * self.duration;
        (base + (now - self.started_at).max(0.0).min(self.duration)).max(0.0)
    }
}

/// Samples per second of animation when an animation is handed to the compositor.
#[cfg(feature = "aries")]
const COMPOSITOR_SAMPLES_PER_SECOND: f64 = 60.0;

#[cfg(feature = "aries")]
fn compositor_sample_count(duration: f64) -> usize {
    ((duration * COMPOSITOR_SAMPLES_PER_SECOND).ceil() as usize).clamp(8, 240)
}

#[cfg(feature = "aries")]
fn compositor_animation_id(target: DomHandle, name: &str, index: usize, transition: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    target.hash(&mut hasher);
    name.hash(&mut hasher);
    index.hash(&mut hasher);
    transition.hash(&mut hasher);
    hasher.finish()
}

/// The transform and opacity values of one animation value map, resolved the
/// way layout paints them.
#[cfg(feature = "aries")]
fn compositor_values(
    map: &style::properties::animated_properties::AnimationValueMap,
    primary: &style::properties::ComputedValues,
    size: (f32, f32),
) -> (Option<[f64; 6]>, Option<f32>, bool) {
    use style::properties::animated_properties::AnimationValue;
    use style::values::animated::ToAnimatedValue;
    let mut box_styles = primary.get_box().clone();
    let mut transformed = false;
    let mut opacity = None;
    for value in map.values() {
        match value {
            AnimationValue::Transform(value) => {
                box_styles.transform = ToAnimatedValue::from_animated_value(value.clone());
                transformed = true;
            }
            AnimationValue::Translate(value) => {
                box_styles.translate = ToAnimatedValue::from_animated_value(value.clone());
                transformed = true;
            }
            AnimationValue::Rotate(value) => {
                box_styles.rotate = ToAnimatedValue::from_animated_value(value.clone());
                transformed = true;
            }
            AnimationValue::Scale(value) => {
                box_styles.scale = ToAnimatedValue::from_animated_value(value.clone());
                transformed = true;
            }
            AnimationValue::Opacity(value) => {
                let value: f32 = ToAnimatedValue::from_animated_value(*value);
                opacity = Some(value.clamp(0.0, 1.0));
            }
            _ => {}
        }
    }
    let transform = if transformed {
        aries_layout::compositor_box_transform(&box_styles, size.0, size.1)
    } else {
        None
    };
    // A 3D transform cannot run on the compositor.
    (transform, opacity, transformed && transform.is_none())
}

#[cfg(feature = "aries")]
impl AriesStyleEngine {
    /// Box-local transforms layout would paint for `target` with each of
    /// these `transform` matrices (the element's own `translate`, `rotate`,
    /// `scale` and `transform-origin` kept). For Web Animations samples.
    pub(crate) fn compositor_matrix_transforms(
        &self,
        host: &DomHost,
        target: DomHandle,
        matrices: &[[f64; 6]],
        size: (f32, f32),
    ) -> Option<Vec<[f64; 6]>> {
        use style::values::generics::transform::{
            GenericMatrix, GenericTransform, GenericTransformOperation,
        };
        let document = host.owner_document_handle(target)?;
        let styles = self.dom_adapter.clone_clean_element_styles(document, target, 0)?;
        let mut box_styles = styles.primary().get_box().clone();
        matrices
            .iter()
            .map(|m| {
                box_styles.transform = GenericTransform(
                    vec![GenericTransformOperation::Matrix(GenericMatrix {
                        a: m[0] as f32,
                        b: m[1] as f32,
                        c: m[2] as f32,
                        d: m[3] as f32,
                        e: m[4] as f32,
                        f: m[5] as f32,
                    })]
                    .into(),
                );
                aries_layout::compositor_box_transform(&box_styles, size.0, size.1)
            })
            .collect()
    }

    /// Running CSS animations and transitions of `transform` and `opacity` on
    /// boxes that have a compositor layer (`sizes`, keyed by
    /// `aries_layout::paint_layer_key`), sampled over one iteration so the
    /// compositor can keep them moving while this thread is busy.
    pub(crate) fn compositor_animations(
        &self,
        host: &DomHost,
        sizes: &HashMap<u64, (f32, f32)>,
    ) -> Vec<crate::RendererCompositorAnimation> {
        use crate::{RendererCompositorAnimation, RendererCompositorProperty, RendererCompositorValue};
        use style::properties::longhands::animation_direction::computed_value::single_value::T as Direction;
        use style::properties::longhands::animation_fill_mode::computed_value::single_value::T as FillMode;
        let now = aries_selector::animation_clock_now();
        let animations = self.dom_adapter.animations();
        let sets = animations.sets.read();
        let mut out = Vec::new();
        let push = |out: &mut Vec<RendererCompositorAnimation>,
                        template: RendererCompositorAnimation,
                        transforms: Vec<(f32, [f64; 6])>,
                        opacities: Vec<(f32, f32)>| {
            if transforms.len() >= 2 {
                out.push(RendererCompositorAnimation {
                    id: template.id ^ 1,
                    property: RendererCompositorProperty::Transform,
                    samples: transforms
                        .into_iter()
                        .map(|(at, value)| (at, RendererCompositorValue::Transform(value)))
                        .collect(),
                    ..template.clone()
                });
            }
            if opacities.len() >= 2 {
                out.push(RendererCompositorAnimation {
                    id: template.id ^ 2,
                    property: RendererCompositorProperty::Opacity,
                    samples: opacities
                        .into_iter()
                        .map(|(at, value)| (at, RendererCompositorValue::Opacity(value)))
                        .collect(),
                    ..template
                });
            }
        };
        for (key, set) in sets.iter() {
            if key.pseudo_element.is_some() {
                continue;
            }
            let target = DomHandle::new(key.node.0);
            let layer_key = aries_layout::paint_layer_key(&target);
            let Some(&size) = sizes.get(&layer_key) else {
                continue;
            };
            let Some(document) = host.owner_document_handle(target) else {
                continue;
            };
            let Some(styles) = self.dom_adapter.clone_clean_element_styles(document, target, 0)
            else {
                continue;
            };
            let primary = styles.primary().clone();
            for (index, animation) in set.animations.iter().enumerate() {
                let paused: Option<f64> = match animation.state {
                    AnimationState::Running => None,
                    // A paused CSS animation shows its held value; scroll-driven
                    // ones (animation-timeline) are handed over by the script runtime.
                    AnimationState::Paused(_) => continue,
                    _ => continue,
                };
                if !(animation.duration > 0.0 && animation.duration.is_finite()) {
                    continue;
                }
                let mut single = style::animation::ElementAnimationSet::default();
                let mut sampled = animation.clone();
                sampled.state = AnimationState::Running;
                sampled.fill_mode = FillMode::Both;
                single.animations = vec![sampled];
                let reversed = animation.current_direction == Direction::Reverse;
                let count = compositor_sample_count(animation.duration);
                let mut transforms = Vec::with_capacity(count + 1);
                let mut opacities = Vec::with_capacity(count + 1);
                let mut three_d = false;
                for step in 0..=count {
                    // Samples run in normal direction; the direction is
                    // applied by the compositor.
                    let normal = step as f64 / count as f64;
                    let directed = if reversed { 1.0 - normal } else { normal };
                    let time = animation.started_at + directed * animation.duration;
                    let Some(map) = single.get_value_map_for_active_animations(time) else {
                        break;
                    };
                    let (transform, opacity, needs_3d) = compositor_values(&map, &primary, size);
                    three_d |= needs_3d;
                    if let Some(transform) = transform {
                        transforms.push((normal as f32, transform));
                    }
                    if let Some(opacity) = opacity {
                        opacities.push((normal as f32, opacity));
                    }
                }
                if three_d {
                    transforms.clear();
                }
                let (done, total) = match animation.iteration_state {
                    KeyframesIterationState::Finite(current, max) => (current, max),
                    KeyframesIterationState::Infinite(current) => (current, f64::INFINITY),
                };
                let within = match paused {
                    Some(progress) => progress * animation.duration,
                    None => (now - animation.started_at).max(0.0),
                };
                let template = RendererCompositorAnimation {
                    id: compositor_animation_id(target, &animation.name.to_string(), index, false),
                    layer_key,
                    property: RendererCompositorProperty::Transform,
                    samples: Vec::new(),
                    duration: animation.duration,
                    delay: 0.0,
                    end_delay: 0.0,
                    iterations: total,
                    iteration_start: 0.0,
                    direction: match animation.direction {
                        Direction::Normal => 0,
                        Direction::Reverse => 1,
                        Direction::Alternate => 2,
                        Direction::AlternateReverse => 3,
                    },
                    fill: match animation.fill_mode {
                        FillMode::None => 0,
                        FillMode::Forwards => 1,
                        FillMode::Backwards => 2,
                        FillMode::Both => 3,
                    },
                    playback_rate: 1.0,
                    current_time: done.floor() * animation.duration + within,
                    paused: paused.is_some(),
                    composite: 0,
                    order: 1 + index as u32,
                    timeline: None,
                };
                push(&mut out, template, transforms, opacities);
            }
            for (index, transition) in set.transitions.iter().enumerate() {
                if transition.state != AnimationState::Running {
                    continue;
                }
                let duration = transition.property_animation.duration;
                if !(duration > 0.0 && duration.is_finite()) {
                    continue;
                }
                let count = compositor_sample_count(duration);
                let mut transforms = Vec::with_capacity(count + 1);
                let mut opacities = Vec::with_capacity(count + 1);
                let mut three_d = false;
                for step in 0..=count {
                    let progress = step as f64 / count as f64;
                    let value = transition.calculate_value(transition.start_time + progress * duration);
                    let mut map = style::properties::animated_properties::AnimationValueMap::default();
                    map.insert(value.id().to_owned(), value);
                    let (transform, opacity, needs_3d) = compositor_values(&map, &primary, size);
                    three_d |= needs_3d;
                    if let Some(transform) = transform {
                        transforms.push((progress as f32, transform));
                    }
                    if let Some(opacity) = opacity {
                        opacities.push((progress as f32, opacity));
                    }
                }
                if three_d {
                    transforms.clear();
                }
                let name = transition.property_animation.property_id().name().to_string();
                let template = RendererCompositorAnimation {
                    id: compositor_animation_id(target, &name, index, true),
                    layer_key,
                    property: RendererCompositorProperty::Transform,
                    samples: Vec::new(),
                    duration,
                    delay: 0.0,
                    end_delay: 0.0,
                    iterations: 1.0,
                    iteration_start: 0.0,
                    direction: 0,
                    fill: 0,
                    playback_rate: 1.0,
                    current_time: (now - transition.start_time).max(0.0),
                    paused: false,
                    composite: 0,
                    order: 0,
                    timeline: None,
                };
                push(&mut out, template, transforms, opacities);
            }
        }
        out
    }
}

/// Longhands whose animation makes a box a stacking context and a compositor
/// layer for the animation's whole run (a running animation of these acts like
/// `will-change` on them).
fn is_compositor_property(name: &str) -> bool {
    matches!(
        name,
        "transform"
            | "translate"
            | "rotate"
            | "scale"
            | "opacity"
            | "filter"
            | "backdrop-filter"
            | "-webkit-backdrop-filter"
            | "clip-path"
            | "mask"
            | "mask-image"
            | "mask-size"
            | "mask-position"
            | "mask-repeat"
            | "mask-origin"
            | "mask-clip"
            | "mask-composite"
            | "mask-mode"
            | "offset-path"
            | "offset-distance"
            | "offset-rotate"
            | "offset-anchor"
            | "offset-position"
    )
}

impl AriesStyleEngine {
    /// Whether `target` has a running CSS animation or transition, or a
    /// sampled Web Animation, of a compositor property (see
    /// `is_compositor_property`). Color or size animations do not count.
    pub(crate) fn element_has_compositor_animation(&self, target: DomHandle) -> bool {
        if self
            .compositor_web_animation_targets
            .lock()
            .is_ok_and(|targets| targets.contains(&target))
        {
            return true;
        }
        let key = style::animation::AnimationSetKey::new_for_non_pseudo(style::dom::OpaqueNode(
            target.index(),
        ));
        let animations = self.dom_adapter.animations();
        let sets = animations.sets.read();
        let Some(set) = sets.get(&key) else { return false };
        let live = |state: &AnimationState| {
            !matches!(state, AnimationState::Finished | AnimationState::Canceled)
        };
        set.animations.iter().any(|animation| {
            live(&animation.state)
                && animation
                    .properties_changed()
                    .iter()
                    .any(|property| is_compositor_property(property.name().as_ref()))
        }) || set.transitions.iter().any(|transition| {
            live(&transition.state)
                && is_compositor_property(transition.property_animation.property_id().name().as_ref())
        })
    }

    /// Replaces the Web Animation targets that animate a compositor property.
    /// Returns the targets that entered or left the set (their layout styles
    /// must be read again); empty when nothing changed.
    pub(crate) fn set_compositor_web_animation_targets(
        &self,
        targets: std::collections::HashSet<DomHandle>,
    ) -> Vec<DomHandle> {
        let Ok(mut current) = self.compositor_web_animation_targets.lock() else { return Vec::new() };
        if *current == targets {
            return Vec::new();
        }
        let changed = current.symmetric_difference(&targets).copied().collect();
        *current = targets;
        changed
    }
}

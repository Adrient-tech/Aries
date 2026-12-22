//! Script access to the style engine's CSS animations and transitions, for the Web
//! Animations API: `getAnimations()` snapshots, play/pause/cancel/finish/seek on a CSS
//! animation, and driving an animation from a scroll or view timeline.

use style::animation::{Animation as StyleAnimation, AnimationState, KeyframesIterationState, Transition};
use style::properties::longhands::animation_direction::computed_value::single_value::T as StyleAnimationDirection;
use style::properties::longhands::animation_fill_mode::computed_value::single_value::T as StyleAnimationFillMode;

use super::AriesStyleEngine;
use crate::{document_runtime::DomHandle, dom::native::DomHost};

/// Read-only copy of one running CSS animation or transition on an element. Times are in
/// milliseconds on the animation's own clock (`current_ms` includes the delay phase).
#[derive(Clone, Debug)]
pub(crate) struct CssAnimationSnapshot {
    pub(crate) target: DomHandle,
    pub(crate) is_transition: bool,
    /// `animation-name`, or the transitioned property for transitions.
    pub(crate) name: String,
    /// One of `pending`, `running`, `paused`, `finished`, `canceled`.
    pub(crate) state: &'static str,
    pub(crate) current_ms: f64,
    pub(crate) duration_ms: f64,
    pub(crate) delay_ms: f64,
    /// `f64::INFINITY` for `infinite`.
    pub(crate) iterations: f64,
    pub(crate) direction: &'static str,
    pub(crate) fill: &'static str,
}

/// What script asks the style engine to do with one of its animations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CssAnimationControl {
    Pause,
    Play,
    Cancel,
    Finish,
    /// Seek to this time in milliseconds (including the delay phase).
    Seek(f64),
}

fn state_name(state: &AnimationState) -> &'static str {
    match state {
        AnimationState::Pending => "pending",
        AnimationState::Running => "running",
        AnimationState::Paused(_) => "paused",
        AnimationState::Finished => "finished",
        AnimationState::Canceled => "canceled",
    }
}

fn direction_name(direction: StyleAnimationDirection) -> &'static str {
    match direction {
        StyleAnimationDirection::Normal => "normal",
        StyleAnimationDirection::Reverse => "reverse",
        StyleAnimationDirection::Alternate => "alternate",
        StyleAnimationDirection::AlternateReverse => "alternate-reverse",
    }
}

fn fill_name(fill: StyleAnimationFillMode) -> &'static str {
    match fill {
        StyleAnimationFillMode::None => "none",
        StyleAnimationFillMode::Forwards => "forwards",
        StyleAnimationFillMode::Backwards => "backwards",
        StyleAnimationFillMode::Both => "both",
    }
}

fn iteration_value(state: &KeyframesIterationState) -> f64 {
    match state {
        KeyframesIterationState::Finite(current, _) => *current,
        KeyframesIterationState::Infinite(current) => *current,
    }
}

fn max_iterations(state: &KeyframesIterationState) -> f64 {
    match state {
        KeyframesIterationState::Finite(_, max) => *max,
        KeyframesIterationState::Infinite(_) => f64::INFINITY,
    }
}

fn set_iteration(state: &mut KeyframesIterationState, iteration: f64) {
    match state {
        KeyframesIterationState::Finite(current, _) => *current = iteration,
        KeyframesIterationState::Infinite(current) => *current = iteration,
    }
}

fn progress_of(state: &AnimationState) -> f64 {
    match state {
        AnimationState::Paused(progress) => *progress,
        _ => -1.0,
    }
}

fn animation_snapshot(target: DomHandle, animation: &StyleAnimation, now: f64) -> CssAnimationSnapshot {
    let current_iteration = iteration_value(&animation.iteration_state);
    let iterations = max_iterations(&animation.iteration_state);
    let in_iteration = match animation.state {
        AnimationState::Paused(progress) => progress * animation.duration,
        AnimationState::Canceled => 0.0,
        _ => now - animation.started_at,
    };
    let mut current = animation.delay + current_iteration * animation.duration + in_iteration;
    if animation.state == AnimationState::Finished && iterations.is_finite() {
        current = animation.delay + iterations * animation.duration;
    }
    CssAnimationSnapshot {
        target,
        is_transition: false,
        name: animation.name.to_string(),
        state: state_name(&animation.state),
        current_ms: current * 1000.0,
        duration_ms: animation.duration * 1000.0,
        delay_ms: animation.delay * 1000.0,
        iterations,
        direction: direction_name(animation.direction),
        fill: fill_name(animation.fill_mode),
    }
}

fn transition_snapshot(target: DomHandle, transition: &Transition, now: f64) -> CssAnimationSnapshot {
    let duration = transition.property_animation.duration;
    let mut current = now - transition.start_time + transition.delay;
    if transition.state == AnimationState::Finished {
        current = transition.delay + duration;
    }
    CssAnimationSnapshot {
        target,
        is_transition: true,
        name: transition.property_animation.property_id().name().to_string(),
        state: state_name(&transition.state),
        current_ms: current * 1000.0,
        duration_ms: duration * 1000.0,
        delay_ms: transition.delay * 1000.0,
        iterations: 1.0,
        direction: "normal",
        fill: "both",
    }
}

fn initial_direction(direction: StyleAnimationDirection) -> StyleAnimationDirection {
    match direction {
        StyleAnimationDirection::Normal | StyleAnimationDirection::Alternate => {
            StyleAnimationDirection::Normal
        }
        StyleAnimationDirection::Reverse | StyleAnimationDirection::AlternateReverse => {
            StyleAnimationDirection::Reverse
        }
    }
}

/// Direction of iteration `iteration` (0-based) for the declared `direction`.
fn direction_for_iteration(direction: StyleAnimationDirection, iteration: f64) -> StyleAnimationDirection {
    let start = initial_direction(direction);
    let alternates = matches!(
        direction,
        StyleAnimationDirection::Alternate | StyleAnimationDirection::AlternateReverse
    );
    if alternates && iteration % 2.0 >= 1.0 {
        match start {
            StyleAnimationDirection::Normal => StyleAnimationDirection::Reverse,
            _ => StyleAnimationDirection::Normal,
        }
    } else {
        start
    }
}

impl AriesStyleEngine {
    /// Every running CSS animation and transition of the document, grouped by element in a
    /// stable order (element id, then transitions, then animations in `animation-name` order).
    pub(crate) fn css_animation_snapshots(&self, host: &DomHost) -> Vec<CssAnimationSnapshot> {
        let now = aries_selector::animation_clock_now();
        let animations = self.dom_adapter.animations();
        let sets = animations.sets.read();
        let mut keyed: Vec<(usize, Vec<CssAnimationSnapshot>)> = Vec::new();
        for (key, set) in sets.iter() {
            if key.pseudo_element.is_some() {
                continue;
            }
            let target = DomHandle::new(key.node.0);
            if host.node(target).is_none() {
                continue;
            }
            let mut group: Vec<CssAnimationSnapshot> = Vec::new();
            for transition in &set.transitions {
                group.push(transition_snapshot(target, transition, now));
            }
            for animation in &set.animations {
                group.push(animation_snapshot(target, animation, now));
            }
            if !group.is_empty() {
                keyed.push((key.node.0, group));
            }
        }
        keyed.sort_by_key(|(node, _)| *node);
        keyed.into_iter().flat_map(|(_, group)| group).collect()
    }

    /// Applies a script request to one animation or transition. Returns true when the
    /// animation exists and the request applies to it.
    pub(crate) fn control_css_animation(
        &self,
        host: &DomHost,
        target: DomHandle,
        is_transition: bool,
        name: &str,
        control: CssAnimationControl,
    ) -> bool {
        let now = aries_selector::animation_clock_now();
        let animations = self.dom_adapter.animations();
        let mut applied = false;
        {
            let mut sets = animations.sets.write();
            for (key, set) in sets.iter_mut() {
                if key.pseudo_element.is_some() || DomHandle::new(key.node.0) != target {
                    continue;
                }
                if is_transition {
                    let found = set.transitions.iter_mut().find(|transition| {
                        transition.state != AnimationState::Canceled
                            && transition.property_animation.property_id().name() == name
                    });
                    if let Some(transition) = found {
                        match control {
                            CssAnimationControl::Cancel => {
                                transition.state = AnimationState::Canceled;
                                applied = true;
                            }
                            CssAnimationControl::Finish => {
                                transition.state = AnimationState::Finished;
                                applied = true;
                            }
                            // Transitions follow style changes; they cannot be paused or sought.
                            _ => {}
                        }
                    }
                } else if let Some(animation) = set
                    .animations
                    .iter_mut()
                    .find(|a| a.state != AnimationState::Canceled && a.name.to_string() == name)
                {
                    applied = apply_animation_control(animation, control, now);
                }
            }
        }
        if applied {
            self.invalidate_animated_elements(host, vec![target]);
        }
        applied
    }

    /// Positions a CSS animation at `total_iterations` (progress through all iterations) and
    /// holds it there. Used for animations bound to scroll and view timelines. Returns true
    /// when the displayed state changed.
    pub(crate) fn drive_css_animation(
        &self,
        host: &DomHost,
        target: DomHandle,
        name: &str,
        total_iterations: f64,
    ) -> bool {
        let now = aries_selector::animation_clock_now();
        let animations = self.dom_adapter.animations();
        let mut changed = false;
        {
            let mut sets = animations.sets.write();
            for (key, set) in sets.iter_mut() {
                if key.pseudo_element.is_some() || DomHandle::new(key.node.0) != target {
                    continue;
                }
                let Some(animation) = set
                    .animations
                    .iter_mut()
                    .find(|a| a.state != AnimationState::Canceled && a.name.to_string() == name)
                else {
                    continue;
                };
                if animation.duration <= 0.0 {
                    continue;
                }
                let max = max_iterations(&animation.iteration_state);
                let total = total_iterations.max(0.0).min(max);
                let mut iteration = total.floor();
                let mut progress = total - iteration;
                if max.is_finite() && total >= max {
                    iteration = (max - 1.0).max(0.0);
                    progress = (max - iteration).min(1.0);
                }
                let before = (progress_of(&animation.state), iteration_value(&animation.iteration_state));
                set_iteration(&mut animation.iteration_state, iteration);
                animation.current_direction = direction_for_iteration(animation.direction, iteration);
                animation.state = AnimationState::Paused(progress);
                animation.started_at = now - progress * animation.duration;
                if before != (progress, iteration) {
                    changed = true;
                }
            }
        }
        if changed {
            self.invalidate_animated_elements(host, vec![target]);
        }
        changed
    }
}

fn apply_animation_control(animation: &mut StyleAnimation, control: CssAnimationControl, now: f64) -> bool {
    let duration = animation.duration;
    match control {
        CssAnimationControl::Cancel => {
            animation.state = AnimationState::Canceled;
            true
        }
        CssAnimationControl::Pause => match animation.state {
            AnimationState::Running | AnimationState::Pending => {
                let progress = if duration > 0.0 {
                    ((now - animation.started_at) / duration).max(0.0)
                } else {
                    0.0
                };
                animation.state = AnimationState::Paused(progress);
                true
            }
            AnimationState::Paused(_) => true,
            _ => false,
        },
        CssAnimationControl::Play => match animation.state {
            AnimationState::Paused(progress) => {
                animation.started_at = now - progress * duration;
                animation.state = AnimationState::Running;
                true
            }
            AnimationState::Finished => {
                // Restart from the beginning, including the delay.
                set_iteration(&mut animation.iteration_state, 0.0);
                animation.current_direction = initial_direction(animation.direction);
                animation.started_at = now + animation.delay;
                animation.state = if animation.delay > 0.0 {
                    AnimationState::Pending
                } else {
                    AnimationState::Running
                };
                true
            }
            AnimationState::Running | AnimationState::Pending => true,
            AnimationState::Canceled => false,
        },
        CssAnimationControl::Finish => {
            let max = max_iterations(&animation.iteration_state);
            if !max.is_finite() {
                return false;
            }
            set_iteration(&mut animation.iteration_state, (max - 1.0).max(0.0));
            animation.state = AnimationState::Finished;
            true
        }
        CssAnimationControl::Seek(ms) => {
            if duration <= 0.0 {
                return false;
            }
            let relative = ms / 1000.0 - animation.delay;
            let was_paused = matches!(animation.state, AnimationState::Paused(_));
            let max = max_iterations(&animation.iteration_state);
            if relative < 0.0 {
                animation.started_at = now - relative;
                set_iteration(&mut animation.iteration_state, 0.0);
                animation.current_direction = initial_direction(animation.direction);
                animation.state = if was_paused {
                    AnimationState::Paused(0.0)
                } else {
                    AnimationState::Pending
                };
                return true;
            }
            let mut iteration = (relative / duration).floor();
            if max.is_finite() {
                iteration = iteration.min((max - 1.0).max(0.0));
            }
            let within = relative - iteration * duration;
            set_iteration(&mut animation.iteration_state, iteration);
            animation.current_direction = direction_for_iteration(animation.direction, iteration);
            animation.started_at = now - within;
            animation.state = if was_paused {
                AnimationState::Paused(within / duration)
            } else {
                AnimationState::Running
            };
            true
        }
    }
}

//! Visual half of same-document view transitions.
//!
//! `startViewTransition()` captures the last presented frame and the border
//! boxes of every element with a `view-transition-name` ("old" state). When
//! the update callback settles, the same data is read for the new DOM, the
//! `::view-transition-*` timing is read from computed style, and the viewport
//! frame publisher composes every frame from the two captures until the
//! longest animation ends. The transition's `finished` promise then settles.

use std::{sync::Arc, time::Instant};

use aries_layout::{
    LayoutRect, PaintSnapshot, PaintTransform2D, ViewTransitionEasing, ViewTransitionFrame,
    ViewTransitionGroupFrame, compose_view_transition_frame, parse_css_time_seconds,
};

use super::PageScriptHost;

/// Collects `[name, x, y, width, height]` for every rendered element with a
/// `view-transition-name`, in tree order, plus the root.
const CAPTURE_SCRIPT: &str = r#"(() => {
  const out = [];
  const seen = new Set();
  const rootElement = document.documentElement;
  const rootName = rootElement ? getComputedStyle(rootElement).viewTransitionName : 'none';
  const all = document.querySelectorAll('*');
  for (let i = 0; i < all.length; i++) {
    const el = all[i];
    const name = getComputedStyle(el).viewTransitionName;
    // The document element named `root` is the root group itself.
    if (el === rootElement && name === 'root') { seen.add(name); continue; }
    if (!name || name === 'none' || name === 'auto' || name === 'match-element') continue;
    if (seen.has(name)) return JSON.stringify({ duplicate: name });
    seen.add(name);
    const r = el.getBoundingClientRect();
    if (r.width <= 0 && r.height <= 0) continue;
    out.push([name, r.x, r.y, r.width, r.height]);
  }
  return JSON.stringify({ groups: out, root: rootName === 'root' });
})()"#;

/// Reads the timing of each group's pseudo-elements, and the opacity and
/// transform keyframes of author animations on them.
fn timing_script(names: &[String]) -> String {
    let list = serde_json::to_string(names).unwrap_or_else(|_| "[]".to_owned());
    format!(
        r#"(() => {{
  const root = document.documentElement;
  const keyframes = (name) => {{
    if (!name || name === 'none' || name.startsWith('-ua-')) return null;
    for (const sheet of Array.from(document.styleSheets)) {{
      let rules;
      try {{ rules = sheet.cssRules; }} catch (e) {{ continue; }}
      const stack = Array.from(rules || []);
      while (stack.length) {{
        const rule = stack.shift();
        if (rule.cssRules && rule.type !== 7) {{ stack.push(...Array.from(rule.cssRules)); continue; }}
        if (rule.type !== 7 || rule.name !== name) continue;
        const frames = [];
        for (const key of Array.from(rule.cssRules)) {{
          const offsets = key.keyText.split(',').map((t) => {{
            t = t.trim();
            return t === 'from' ? 0 : t === 'to' ? 1 : parseFloat(t) / 100;
          }});
          const opacity = key.style.opacity === '' ? null : parseFloat(key.style.opacity);
          let matrix = null;
          const t = key.style.transform;
          if (t && t !== 'none') {{
            try {{ const m = new DOMMatrix(t); matrix = [m.a, m.b, m.c, m.d, m.e, m.f]; }} catch (e) {{}}
          }}
          for (const offset of offsets) frames.push([offset, opacity, matrix]);
        }}
        frames.sort((a, b) => a[0] - b[0]);
        return frames;
      }}
    }}
    return null;
  }};
  const read = (pseudo) => {{
    const s = getComputedStyle(root, pseudo);
    const name = s.animationName;
    return [name, s.animationDuration, s.animationTimingFunction, s.animationDelay,
            keyframes(name.split(',')[0].trim()), s.animationDirection];
  }};
  const out = {{}};
  for (const name of ['root'].concat({list})) {{
    out[name] = {{
      group: read('::view-transition-group(' + name + ')'),
      old: read('::view-transition-old(' + name + ')'),
      new: read('::view-transition-new(' + name + ')'),
    }};
  }}
  return JSON.stringify(out);
}})()"#
    )
}

/// One author keyframe of a pseudo-element animation.
#[derive(Clone, Debug)]
struct Keyframe {
    offset: f32,
    opacity: Option<f32>,
    matrix: Option<[f64; 6]>,
}

fn parse_keyframes(value: Option<&serde_json::Value>) -> Vec<Keyframe> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|frames| {
            frames
                .iter()
                .filter_map(|frame| {
                    let frame = frame.as_array()?;
                    let offset = frame.first()?.as_f64()? as f32;
                    let opacity = frame.get(1).and_then(serde_json::Value::as_f64).map(|v| v as f32);
                    let matrix = frame.get(2).and_then(serde_json::Value::as_array).and_then(|m| {
                        let values: Vec<f64> = m.iter().filter_map(serde_json::Value::as_f64).collect();
                        (values.len() == 6).then(|| {
                            [values[0], values[1], values[2], values[3], values[4], values[5]]
                        })
                    });
                    offset.is_finite().then_some(Keyframe {
                        offset: offset.clamp(0.0, 1.0),
                        opacity,
                        matrix,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Samples one property track. Missing 0%/100% keyframes use `base`
/// (the underlying value), as CSS animations do.
fn sample_track<T: Copy>(
    frames: &[Keyframe],
    progress: f32,
    pick: impl Fn(&Keyframe) -> Option<T>,
    base: T,
    mix: impl Fn(T, T, f32) -> T,
) -> Option<T> {
    let mut points: Vec<(f32, T)> = frames
        .iter()
        .filter_map(|frame| pick(frame).map(|value| (frame.offset, value)))
        .collect();
    if points.is_empty() {
        return None;
    }
    if points.first().is_some_and(|(offset, _)| *offset > 0.0) {
        points.insert(0, (0.0, base));
    }
    if points.last().is_some_and(|(offset, _)| *offset < 1.0) {
        points.push((1.0, base));
    }
    for pair in points.windows(2) {
        let ((a_offset, a), (b_offset, b)) = (pair[0], pair[1]);
        if progress <= b_offset {
            let span = (b_offset - a_offset).max(f32::EPSILON);
            return Some(mix(a, b, ((progress - a_offset) / span).clamp(0.0, 1.0)));
        }
    }
    points.last().map(|(_, value)| *value)
}

/// UA default duration of the `::view-transition-*` animations.
const DEFAULT_DURATION_SECONDS: f64 = 0.25;

#[derive(Clone, Debug)]
struct PseudoTiming {
    animated: bool,
    duration: f64,
    delay: f64,
    reverse: bool,
    easing: ViewTransitionEasing,
    keyframes: Vec<Keyframe>,
}

/// Effect of an author animation at one instant.
#[derive(Clone, Copy, Debug)]
struct PseudoSample {
    progress: f32,
    opacity: Option<f32>,
    matrix: Option<[f64; 6]>,
}

impl PseudoTiming {
    fn from_json(value: Option<&serde_json::Value>) -> Self {
        let field = |index: usize| {
            value
                .and_then(|value| value.get(index))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
        };
        let name = field(0);
        let duration = parse_css_time_seconds(field(1)).unwrap_or(0.0);
        let duration = if duration > 0.0 {
            duration
        } else if name.is_empty() {
            DEFAULT_DURATION_SECONDS
        } else {
            duration
        };
        let direction = field(5);
        Self {
            animated: name != "none",
            duration,
            delay: parse_css_time_seconds(field(3)).unwrap_or(0.0).max(0.0),
            reverse: direction.starts_with("reverse") || direction.starts_with("alternate-reverse"),
            easing: if field(2).is_empty() {
                ViewTransitionEasing::EASE
            } else {
                ViewTransitionEasing::parse(field(2).split(',').next().unwrap_or(""))
            },
            keyframes: parse_keyframes(value.and_then(|value| value.get(4))),
        }
    }

    fn progress(&self, elapsed: f64) -> f32 {
        if !self.animated {
            return 1.0;
        }
        let raw = if self.duration <= 0.0 {
            if elapsed >= self.delay { 1.0 } else { 0.0 }
        } else {
            ((elapsed - self.delay) / self.duration).clamp(0.0, 1.0) as f32
        };
        let raw = if self.reverse { 1.0 - raw } else { raw };
        self.easing.apply(raw)
    }

    fn sample(&self, elapsed: f64) -> PseudoSample {
        let progress = self.progress(elapsed);
        let opacity = sample_track(
            &self.keyframes,
            progress,
            |frame| frame.opacity,
            1.0,
            |a, b, t| a + (b - a) * t,
        );
        let matrix = sample_track(
            &self.keyframes,
            progress,
            |frame| frame.matrix,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            |a, b, t| {
                let t = f64::from(t);
                std::array::from_fn(|index| a[index] + (b[index] - a[index]) * t)
            },
        );
        PseudoSample {
            progress,
            opacity,
            matrix,
        }
    }

    fn end(&self) -> f64 {
        if self.animated {
            self.delay + self.duration
        } else {
            0.0
        }
    }
}

#[derive(Clone, Debug)]
struct GroupTiming {
    group: PseudoTiming,
    old: PseudoTiming,
    new: PseudoTiming,
}

impl GroupTiming {
    fn from_json(value: Option<&serde_json::Value>) -> Self {
        Self {
            group: PseudoTiming::from_json(value.and_then(|v| v.get("group"))),
            old: PseudoTiming::from_json(value.and_then(|v| v.get("old"))),
            new: PseudoTiming::from_json(value.and_then(|v| v.get("new"))),
        }
    }

    fn end(&self) -> f64 {
        self.group.end().max(self.old.end()).max(self.new.end())
    }
}

struct CapturedOld {
    transition: v8::Global<v8::Object>,
    frame: Arc<PaintSnapshot>,
    groups: Vec<(String, LayoutRect)>,
    root_named: bool,
}

struct ActiveTransition {
    transition: v8::Global<v8::Object>,
    old_frame: Arc<PaintSnapshot>,
    old_groups: Vec<(String, LayoutRect)>,
    new_groups: Vec<(String, LayoutRect)>,
    root: GroupTiming,
    root_named: bool,
    timings: Vec<(String, GroupTiming)>,
    started: Option<Instant>,
    end: f64,
}

#[derive(Default)]
pub(crate) struct ViewTransitionVisualState {
    last_frame: Option<Arc<PaintSnapshot>>,
    captured: Option<CapturedOld>,
    active: Option<ActiveTransition>,
    finished: Vec<v8::Global<v8::Object>>,
}

fn run_json<'s>(scope: &mut v8::PinScope<'s, '_>, source: &str) -> Option<serde_json::Value> {
    let source = v8::String::new(scope, source)?;
    let script = v8::Script::compile(scope, source, None)?;
    let value = crate::script_execution::execute_compiled_script(scope, script)?;
    serde_json::from_str(&value.to_rust_string_lossy(scope)).ok()
}

enum CaptureResult {
    /// Named groups, and whether the document element is the `root` group.
    Groups(Vec<(String, LayoutRect)>, bool),
    /// Two elements share one `view-transition-name`; the transition skips.
    Duplicate,
}

fn capture_groups(scope: &mut v8::PinScope<'_, '_>) -> CaptureResult {
    let Some(value) = run_json(scope, CAPTURE_SCRIPT) else {
        return CaptureResult::Groups(Vec::new(), true);
    };
    if value.get("duplicate").is_some() {
        return CaptureResult::Duplicate;
    }
    let groups = value
        .get("groups")
        .and_then(serde_json::Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .filter_map(|entry| {
                    let entry = entry.as_array()?;
                    let name = entry.first()?.as_str()?.to_owned();
                    let number = |index: usize| entry.get(index)?.as_f64().map(|v| v as f32);
                    Some((
                        name,
                        LayoutRect::new(number(1)?, number(2)?, number(3)?, number(4)?),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let root = value
        .get("root")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    CaptureResult::Groups(groups, root)
}

impl PageScriptHost {
    /// Records the frame most recently handed to the window.
    pub(crate) fn note_presented_view_frame(&mut self, frame: Arc<PaintSnapshot>) {
        self.view_transition_visual.last_frame = Some(frame);
    }

    /// Captures the old state for `transition`. Returns `false` when the
    /// transition must be skipped (duplicate `view-transition-name`).
    pub(crate) fn capture_view_transition_old_state(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        transition: v8::Local<'_, v8::Object>,
    ) -> bool {
        let state = &mut self.view_transition_visual;
        // A new transition replaces any running one.
        if let Some(active) = state.active.take() {
            state.finished.push(active.transition);
        }
        state.captured = None;
        let (groups, root_named) = match capture_groups(scope) {
            CaptureResult::Groups(groups, root) => (groups, root),
            CaptureResult::Duplicate => return false,
        };
        let Some(frame) = self.view_transition_visual.last_frame.clone() else {
            // Nothing has been presented yet: there is no old image to show.
            return true;
        };
        self.view_transition_visual.captured = Some(CapturedOld {
            transition: v8::Global::new(scope, transition),
            frame,
            groups,
            root_named,
        });
        true
    }

    /// Captures the new state and starts the animation. Returns `true` when
    /// the transition now animates and will finish from the frame publisher.
    pub(crate) fn start_view_transition_animation(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        transition: v8::Local<'_, v8::Object>,
    ) -> bool {
        let Some(captured) = self.view_transition_visual.captured.take() else {
            return false;
        };
        if v8::Local::new(scope, &captured.transition) != transition {
            return false;
        }
        let (new_groups, new_root_named) = match capture_groups(scope) {
            CaptureResult::Groups(groups, root) => (groups, root),
            CaptureResult::Duplicate => return false,
        };
        let root_named = captured.root_named || new_root_named;
        let mut names: Vec<String> = captured.groups.iter().map(|(name, _)| name.clone()).collect();
        for (name, _) in &new_groups {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        let timing = run_json(scope, &timing_script(&names));
        let root = GroupTiming::from_json(timing.as_ref().and_then(|t| t.get("root")));
        let timings: Vec<(String, GroupTiming)> = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    GroupTiming::from_json(timing.as_ref().and_then(|t| t.get(name.as_str()))),
                )
            })
            .collect();
        let root_end = if root_named { root.end() } else { 0.0 };
        let end = timings
            .iter()
            .map(|(_, timing)| timing.end())
            .fold(root_end, f64::max);
        if end <= 0.0 {
            return false;
        }
        self.view_transition_visual.active = Some(ActiveTransition {
            transition: captured.transition,
            old_frame: captured.frame,
            old_groups: captured.groups,
            new_groups,
            root,
            root_named,
            timings,
            started: None,
            end,
        });
        self.request_realtime_rendering_opportunity();
        true
    }

    /// `skipTransition()` or a failed update: drop the visual immediately.
    pub(crate) fn cancel_view_transition_visual(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        transition: v8::Local<'_, v8::Object>,
    ) {
        let state = &mut self.view_transition_visual;
        if state
            .captured
            .as_ref()
            .is_some_and(|captured| v8::Local::new(scope, &captured.transition) == transition)
        {
            state.captured = None;
        }
        if state
            .active
            .as_ref()
            .is_some_and(|active| v8::Local::new(scope, &active.transition) == transition)
        {
            state.active = None;
        }
        self.request_realtime_rendering_opportunity();
    }

    pub(crate) fn view_transition_animating(&self) -> bool {
        self.view_transition_visual.active.is_some()
    }

    /// Composes the presented frame. Returns the frame to present.
    pub(crate) fn compose_view_transition_frame(
        &mut self,
        live: Arc<PaintSnapshot>,
        now: Instant,
    ) -> Arc<PaintSnapshot> {
        let Some(active) = self.view_transition_visual.active.as_mut() else {
            return live;
        };
        let started = *active.started.get_or_insert(now);
        let elapsed = now.saturating_duration_since(started).as_secs_f64();
        if elapsed >= active.end {
            let done = self
                .view_transition_visual
                .active
                .take()
                .expect("active transition");
            self.view_transition_visual.finished.push(done.transition);
            return live;
        }
        let to_transform = |matrix: Option<[f64; 6]>| {
            matrix.map_or(PaintTransform2D::IDENTITY, PaintTransform2D::new)
        };
        let groups = active
            .timings
            .iter()
            .map(|(name, timing)| {
                let lookup = |list: &[(String, LayoutRect)]| {
                    list.iter()
                        .find(|(candidate, _)| candidate == name)
                        .map(|(_, rect)| *rect)
                };
                let old_rect = lookup(&active.old_groups);
                let new_rect = lookup(&active.new_groups);
                let group = timing.group.sample(elapsed);
                let old = timing.old.sample(elapsed);
                let new = timing.new.sample(elapsed);
                let default_old = if timing.old.animated { 1.0 - old.progress } else { 0.0 };
                let default_new = if timing.new.animated { new.progress } else { 1.0 };
                ViewTransitionGroupFrame {
                    old_rect,
                    new_rect,
                    geometry_progress: if timing.group.animated { group.progress } else { 1.0 },
                    old_opacity: old.opacity.unwrap_or(default_old) * group.opacity.unwrap_or(1.0),
                    new_opacity: if new_rect.is_some() {
                        new.opacity.unwrap_or(default_new) * group.opacity.unwrap_or(1.0)
                    } else {
                        0.0
                    },
                    group_transform: to_transform(group.matrix),
                    old_transform: to_transform(old.matrix),
                    new_transform: to_transform(new.matrix),
                }
            })
            .collect();
        let root_old = active.root.old.sample(elapsed);
        let root_new = active.root.new.sample(elapsed);
        let root_group = active.root.group.sample(elapsed);
        let root_named = active.root_named;
        let frame = ViewTransitionFrame {
            root_old_opacity: if !root_named {
                0.0
            } else { root_old.opacity.unwrap_or(if active.root.old.animated {
                1.0 - root_old.progress
            } else {
                0.0
            }) * root_group.opacity.unwrap_or(1.0)
            },
            root_new_opacity: if !root_named {
                1.0
            } else {
                root_new.opacity.unwrap_or(if active.root.new.animated {
                root_new.progress
            } else {
                1.0
            }) * root_group.opacity.unwrap_or(1.0)
            },
            root_old_transform: to_transform(root_old.matrix)
                .concatenate(to_transform(root_group.matrix)),
            root_new_transform: to_transform(root_new.matrix)
                .concatenate(to_transform(root_group.matrix)),
            groups,
        };
        let composed = Arc::new(compose_view_transition_frame(&active.old_frame, &live, &frame));
        self.request_realtime_rendering_opportunity();
        composed
    }

    /// Transitions whose animations ended and whose `finished` must settle.
    pub(crate) fn take_finished_view_transitions(&mut self) -> Vec<v8::Global<v8::Object>> {
        std::mem::take(&mut self.view_transition_visual.finished)
    }
}

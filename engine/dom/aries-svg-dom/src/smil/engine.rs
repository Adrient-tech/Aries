//! The SMIL time container for one outermost `<svg>`: interval timing for
//! every animation element, syncbase and event based instance times, the
//! animation sandwich (what each target attribute is right now), and the
//! `SVGAnimationElement` / `SVGSVGElement` timing controls.
//!
//! The engine is plain data and has no DOM dependency. A host registers each
//! animation element (`upsert_animation`), advances the document time
//! (`set_time` / `advance`), feeds events (`fire_event`) and calls
//! `evaluate`. `evaluate` returns the attribute values that changed since the
//! last call, so the host only touches DOM nodes whose animated value moved.

use std::collections::HashMap;
use std::fmt::Debug;
use std::hash::Hash;

use super::clock::TimeSpec;
use super::function::transform_function_text;
use super::motion::{MotionModel, sample_motion};
use super::spec::{AnimationKind, AnimationSpec, Restart};
use super::timing::TimeSample;
use super::value::Value;

/// A time event of an animation element (`beginEvent`, `endEvent`,
/// `repeatEvent` in the DOM).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SmilEventKind {
    Begin,
    End,
    /// Detail is the repeat number (1 for the first repeat).
    Repeat(u32),
}

#[derive(Clone, Copy, Debug)]
pub struct SmilEvent<K> {
    pub animation: K,
    pub kind: SmilEventKind,
    /// Document time (seconds) at which the event happened.
    pub time: f64,
}

/// The animated value of one attribute of one target changed.
/// `value: None` means the animation no longer applies: use the base value.
#[derive(Clone, Debug, PartialEq)]
pub struct AttrChange<K> {
    pub target: K,
    /// `attributeName` as written on the animation (`xlink:href` keeps its prefix).
    pub attribute: String,
    pub value: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Evaluation<K> {
    pub changes: Vec<AttrChange<K>>,
    pub events: Vec<SmilEvent<K>>,
    /// Some animation is running now: the host needs a frame every tick.
    pub active: bool,
    /// Earliest future time at which a not yet started animation begins.
    pub next_begin: Option<f64>,
}

#[derive(Clone, Debug)]
struct Interval {
    begin: f64,
    end: f64,
    begin_reported: bool,
    repeats_reported: u64,
    end_reported: bool,
}

struct Entry<K> {
    key: K,
    target: Option<K>,
    id: Option<String>,
    spec: AnimationSpec,
    order: usize,
    intervals: Vec<Interval>,
    /// The last interval can still change (it has not ended yet).
    open: bool,
    /// Instance times added by events and `beginElement()` / `endElement()`.
    dyn_begin: Vec<f64>,
    dyn_end: Vec<f64>,
    motion: Option<MotionModel>,
}

/// Longest interval history kept per animation (syncbase dependents only
/// ever need the recent ones).
const MAX_INTERVALS: usize = 64;

pub struct SmilEngine<K> {
    entries: Vec<Entry<K>>,
    by_key: HashMap<K, usize>,
    by_id: HashMap<String, usize>,
    next_order: usize,
    now: f64,
    paused: bool,
    silent: bool,
    applied: HashMap<(K, String), String>,
    events: Vec<SmilEvent<K>>,
    /// Instance times or specs changed: the timelines must be settled again.
    dirty: bool,
    /// Earliest document time at which a settled timeline changes by itself
    /// (an interval begins, repeats or ends). `INFINITY` when none will.
    wake: f64,
    any_active: bool,
    next_begin: Option<f64>,
}

impl<K: Copy + Eq + Hash + Debug> Default for SmilEngine<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + Eq + Hash + Debug> SmilEngine<K> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            by_key: HashMap::new(),
            by_id: HashMap::new(),
            next_order: 0,
            now: 0.0,
            paused: false,
            silent: false,
            applied: HashMap::new(),
            events: Vec::new(),
            dirty: true,
            wake: f64::INFINITY,
            any_active: false,
            next_begin: None,
        }
    }

    /// Forces the next `evaluate` to settle and compose again (for example
    /// when a base value changed).
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    // ---- registration ----------------------------------------------------

    /// Adds an animation element, or replaces its attributes (which restarts
    /// its timing but keeps instance times from events and script calls).
    /// Register elements in document order: it breaks ties in the sandwich.
    pub fn upsert_animation(
        &mut self,
        key: K,
        target: Option<K>,
        id: Option<String>,
        spec: AnimationSpec,
    ) {
        let motion = (spec.kind == AnimationKind::AnimateMotion)
            .then(|| MotionModel::build(&spec))
            .flatten();
        if let Some(&index) = self.by_key.get(&key) {
            let entry = &mut self.entries[index];
            entry.target = target;
            entry.id = id;
            entry.spec = spec;
            entry.motion = motion;
            entry.intervals.clear();
            entry.open = false;
        } else {
            let order = self.next_order;
            self.next_order += 1;
            self.entries.push(Entry {
                key,
                target,
                id,
                spec,
                order,
                intervals: Vec::new(),
                open: false,
                dyn_begin: Vec::new(),
                dyn_end: Vec::new(),
                motion,
            });
        }
        self.reindex();
        self.dirty = true;
    }

    pub fn remove_animation(&mut self, key: K) {
        if let Some(&index) = self.by_key.get(&key) {
            self.entries.remove(index);
            self.reindex();
            self.dirty = true;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, key: K) -> bool {
        self.by_key.contains_key(&key)
    }

    fn reindex(&mut self) {
        self.by_key.clear();
        self.by_id.clear();
        for (index, entry) in self.entries.iter().enumerate() {
            self.by_key.insert(entry.key, index);
            if let Some(id) = &entry.id {
                self.by_id.entry(id.clone()).or_insert(index);
            }
        }
    }

    // ---- document time ---------------------------------------------------

    /// `SVGSVGElement.getCurrentTime()`.
    pub fn current_time(&self) -> f64 {
        self.now
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// `pauseAnimations()` / `unpauseAnimations()`.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Moves the clock forward by `seconds` unless paused.
    pub fn advance(&mut self, seconds: f64) {
        if !self.paused && seconds.is_finite() && seconds > 0.0 {
            self.now += seconds;
        }
    }

    /// `SVGSVGElement.setCurrentTime(t)`. Going backwards rebuilds the
    /// intervals from the stored instance times without firing events.
    pub fn set_current_time(&mut self, seconds: f64) {
        if !seconds.is_finite() {
            return;
        }
        if seconds < self.now {
            for entry in &mut self.entries {
                entry.intervals.clear();
                entry.open = false;
            }
            self.silent = true;
            self.now = seconds;
            self.dirty = true;
            self.settle();
            self.silent = false;
        } else {
            self.now = seconds;
        }
    }

    // ---- SVGAnimationElement timing API ------------------------------------

    /// `beginElement()` / `beginElementAt(offset)`. Returns false when the
    /// element's `restart` rule ignores the request.
    pub fn begin_element(&mut self, key: K, offset: f64) -> bool {
        let Some(&index) = self.by_key.get(&key) else {
            return false;
        };
        if !offset.is_finite() || !self.accepts_begin(index) {
            return false;
        }
        let at = self.now + offset;
        self.entries[index].dyn_begin.push(at);
        self.dirty = true;
        true
    }

    /// `endElement()` / `endElementAt(offset)`.
    pub fn end_element(&mut self, key: K, offset: f64) -> bool {
        let Some(&index) = self.by_key.get(&key) else {
            return false;
        };
        if !offset.is_finite() {
            return false;
        }
        let entry = &self.entries[index];
        let active = entry
            .intervals
            .last()
            .is_some_and(|iv| entry.open && iv.begin <= self.now && self.now < iv.end);
        if !active && offset <= 0.0 {
            return false;
        }
        let at = self.now + offset;
        self.entries[index].dyn_end.push(at);
        self.dirty = true;
        true
    }

    /// `getStartTime()`: begin of the current interval, or `None` (the DOM
    /// throws `InvalidStateError`) when there is none.
    pub fn start_time(&self, key: K) -> Option<f64> {
        let entry = &self.entries[*self.by_key.get(&key)?];
        entry
            .intervals
            .last()
            .filter(|_| entry.open)
            .map(|iv| iv.begin)
    }

    /// `getSimpleDuration()`: `None` when the simple duration is indefinite
    /// (the DOM throws `NotSupportedError`).
    pub fn simple_duration(&self, key: K) -> Option<f64> {
        let entry = &self.entries[*self.by_key.get(&key)?];
        entry.spec.timing.dur
    }

    /// True while the animation has a begun, not yet ended interval.
    pub fn is_active(&self, key: K) -> bool {
        self.by_key.get(&key).is_some_and(|&index| {
            let entry = &self.entries[index];
            entry
                .intervals
                .last()
                .is_some_and(|iv| entry.open && iv.begin <= self.now && self.now < iv.end)
        })
    }

    fn accepts_begin(&self, index: usize) -> bool {
        let entry = &self.entries[index];
        match entry.spec.timing.restart {
            Restart::Always => true,
            Restart::Never => entry.intervals.is_empty(),
            Restart::WhenNotActive => !entry
                .intervals
                .last()
                .is_some_and(|iv| entry.open && iv.begin <= self.now && self.now < iv.end),
        }
    }

    // ---- events --------------------------------------------------------------

    /// True when some `begin` / `end` list waits for `event_name` on this
    /// source. Hosts use it to skip the engine for unrelated DOM events.
    pub fn listens_for(&self, source: K, source_id: Option<&str>, event_name: &str) -> bool {
        self.entries.iter().any(|entry| {
            entry
                .spec
                .timing
                .begin
                .iter()
                .chain(&entry.spec.timing.end)
                .any(|spec| event_matches(spec, entry, source, source_id, event_name))
        })
    }

    /// A DOM event happened at the current document time on `source`.
    /// Adds instance times to every list waiting for it; returns true when
    /// any did.
    pub fn fire_event(&mut self, source: K, source_id: Option<&str>, event_name: &str) -> bool {
        let now = self.now;
        let mut any = false;
        for index in 0..self.entries.len() {
            let mut begins = Vec::new();
            let mut ends = Vec::new();
            {
                let entry = &self.entries[index];
                for spec in &entry.spec.timing.begin {
                    if event_matches(spec, entry, source, source_id, event_name) {
                        begins.push(now + spec_offset(spec));
                    }
                }
                for spec in &entry.spec.timing.end {
                    if event_matches(spec, entry, source, source_id, event_name) {
                        ends.push(now + spec_offset(spec));
                    }
                }
            }
            if !begins.is_empty() && self.accepts_begin(index) {
                self.entries[index].dyn_begin.extend(begins);
                any = true;
            }
            if !ends.is_empty() {
                self.entries[index].dyn_end.extend(ends);
                any = true;
            }
        }
        self.dirty |= any;
        any
    }

    /// An `accessKey(c)` begin/end was triggered.
    pub fn fire_access_key(&mut self, key: char) -> bool {
        let now = self.now;
        let mut any = false;
        for index in 0..self.entries.len() {
            let (begin_hits, end_hits): (Vec<f64>, Vec<f64>) = {
                let timing = &self.entries[index].spec.timing;
                let hit = |specs: &[TimeSpec]| {
                    specs
                        .iter()
                        .filter_map(|spec| match spec {
                            TimeSpec::AccessKey { key: k, offset } if *k == key => Some(now + offset),
                            _ => None,
                        })
                        .collect::<Vec<f64>>()
                };
                (hit(&timing.begin), hit(&timing.end))
            };
            if !begin_hits.is_empty() && self.accepts_begin(index) {
                self.entries[index].dyn_begin.extend(begin_hits);
                any = true;
            }
            if !end_hits.is_empty() {
                self.entries[index].dyn_end.extend(end_hits);
                any = true;
            }
        }
        self.dirty |= any;
        any
    }

    // ---- results -------------------------------------------------------------

    /// The animated value last produced for `(target, attribute)`: the
    /// `animVal` of the attribute. `None` when nothing animates it.
    pub fn animated_value(&self, target: K, attribute: &str) -> Option<&str> {
        self.applied
            .get(&(target, attribute.to_owned()))
            .map(String::as_str)
    }

    /// Settles every timeline at the current time and returns what changed.
    /// `base` reads the un-animated value of an attribute of a target.
    pub fn evaluate(&mut self, base: &dyn Fn(K, &str) -> Option<String>) -> Evaluation<K> {
        let settled = self.settle();
        if !settled && !self.any_active {
            // Nothing began, repeated or ended and nothing is running: the
            // applied values cannot have changed.
            return Evaluation {
                changes: Vec::new(),
                events: std::mem::take(&mut self.events),
                active: false,
                next_begin: self.next_begin,
            };
        }
        let now = self.now;

        // Sample every animation that currently has an effect.
        struct Sampled {
            entry: usize,
            begin: f64,
            sample: TimeSample,
        }
        let mut groups: HashMap<(K, String), Vec<Sampled>> = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let Some(target) = entry.target else { continue };
            let attribute = match entry.spec.kind {
                AnimationKind::AnimateMotion => Some("transform".to_owned()),
                _ => entry.spec.attribute_name.clone(),
            };
            let Some(attribute) = attribute else { continue };
            if entry.spec.error {
                continue;
            }
            // The latest interval that has already begun decides the effect.
            let Some(iv) = entry.intervals.iter().rev().find(|iv| iv.begin <= now) else {
                continue;
            };
            let Some(sample) = entry.spec.timing.sample(iv.begin, iv.end, now) else {
                continue;
            };
            groups.entry((target, attribute)).or_default().push(Sampled {
                entry: index,
                begin: iv.begin,
                sample,
            });
        }

        let mut next_applied: HashMap<(K, String), String> = HashMap::new();
        for ((target, attribute), mut members) in groups {
            // Sandwich order: later begin on top, document order breaks ties.
            members.sort_by(|a, b| {
                a.begin
                    .partial_cmp(&b.begin)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(self.entries[a.entry].order.cmp(&self.entries[b.entry].order))
            });
            let base_value = base(target, &attribute);
            let list: Vec<(usize, TimeSample)> =
                members.iter().map(|m| (m.entry, m.sample)).collect();
            let is_transform = list.iter().any(|(index, _)| {
                matches!(
                    self.entries[*index].spec.kind,
                    AnimationKind::AnimateTransform | AnimationKind::AnimateMotion
                )
            });
            let result = if is_transform {
                self.compose_transform(&list, base_value)
            } else {
                self.compose_value(&list, &attribute, base_value)
            };
            if let Some(text) = result {
                next_applied.insert((target, attribute), text);
            }
        }

        let mut changes = Vec::new();
        for slot in self.applied.keys() {
            if !next_applied.contains_key(slot) {
                changes.push(AttrChange {
                    target: slot.0,
                    attribute: slot.1.clone(),
                    value: None,
                });
            }
        }
        for (slot, value) in &next_applied {
            if self.applied.get(slot) != Some(value) {
                changes.push(AttrChange {
                    target: slot.0,
                    attribute: slot.1.clone(),
                    value: Some(value.clone()),
                });
            }
        }
        self.applied = next_applied;

        Evaluation {
            changes,
            events: std::mem::take(&mut self.events),
            active: self.any_active,
            next_begin: self.next_begin,
        }
    }

    // ---- composition -----------------------------------------------------------

    fn compose_value(
        &self,
        members: &[(usize, TimeSample)],
        attribute: &str,
        base: Option<String>,
    ) -> Option<String> {
        let is_path = attribute == "d";
        let mut current: Option<Value> = base.as_deref().map(|text| Value::parse(text, is_path));
        let mut touched = false;
        for (index, sample) in members {
            let spec = &self.entries[*index].spec;
            let Some(resolved) = spec.resolve_values(current.as_ref()) else {
                continue;
            };
            let Some(output) = spec.sample(&resolved, sample.progress, sample.iteration) else {
                continue;
            };
            current = Some(match (&current, output.additive) {
                (Some(under), true) => under.add(&output.value),
                _ => output.value,
            });
            touched = true;
        }
        touched.then(|| current.map(|value| value.serialize())).flatten()
    }

    fn compose_transform(
        &self,
        members: &[(usize, TimeSample)],
        base: Option<String>,
    ) -> Option<String> {
        let mut parts: Vec<String> = base
            .filter(|text| !text.trim().is_empty())
            .into_iter()
            .collect();
        let mut touched = false;
        // Transform animations first (sandwich order), motion last.
        for motion_pass in [false, true] {
            for (index, sample) in members {
                let entry = &self.entries[*index];
                let spec = &entry.spec;
                let is_motion = spec.kind == AnimationKind::AnimateMotion;
                if is_motion != motion_pass {
                    continue;
                }
                if is_motion {
                    let Some(model) = &entry.motion else { continue };
                    let Some(point) = sample_motion(spec, model, sample.progress, sample.iteration)
                    else {
                        continue;
                    };
                    parts.push(point.transform_text());
                    touched = true;
                    continue;
                }
                let Some(resolved) = spec.resolve_values(None) else {
                    continue;
                };
                let Some(output) = spec.sample(&resolved, sample.progress, sample.iteration) else {
                    continue;
                };
                let text = if spec.kind == AnimationKind::AnimateTransform {
                    match &output.value {
                        Value::List(args) => transform_function_text(&spec.transform_type, args),
                        _ => None,
                    }
                } else {
                    Some(output.value.serialize())
                };
                let Some(text) = text else { continue };
                if !output.additive {
                    parts.clear();
                }
                parts.push(text);
                touched = true;
            }
        }
        touched.then(|| parts.join(" "))
    }

    // ---- timing core -----------------------------------------------------------

    /// Brings every interval list and event report up to `self.now`.
    /// Returns false when nothing could have changed since the last call.
    fn settle(&mut self) -> bool {
        let now = self.now;
        if !self.dirty && now < self.wake {
            return false;
        }
        self.dirty = false;
        for _ in 0..32 {
            let mut changed = false;
            for index in 0..self.entries.len() {
                changed |= self.update_entry(index, now);
                changed |= self.collect_events(index, now);
            }
            if !changed {
                break;
            }
        }
        // When does a settled timeline change by itself next?
        let mut wake = f64::INFINITY;
        let mut any_active = false;
        let mut next_begin: Option<f64> = None;
        for entry in &self.entries {
            let Some(iv) = entry.intervals.last() else { continue };
            if !entry.open {
                continue;
            }
            if iv.begin > now {
                wake = wake.min(iv.begin);
                next_begin = Some(next_begin.map_or(iv.begin, |t| t.min(iv.begin)));
                continue;
            }
            if now < iv.end {
                any_active = true;
            }
            if iv.end.is_finite() {
                wake = wake.min(iv.end);
            }
            let simple = entry.spec.timing.simple_duration();
            if simple.is_finite() && simple > 0.0 {
                let next_repeat = iv.begin + (iv.repeats_reported + 1) as f64 * simple;
                if next_repeat < iv.end {
                    wake = wake.min(next_repeat);
                }
            }
        }
        self.wake = wake;
        self.any_active = any_active;
        self.next_begin = next_begin;
        true
    }

    /// All instance times of `begin` or `end` list of one entry, sorted.
    fn instances(&self, index: usize, begin: bool) -> Vec<f64> {
        let entry = &self.entries[index];
        let (specs, dynamic) = if begin {
            (&entry.spec.timing.begin, &entry.dyn_begin)
        } else {
            (&entry.spec.timing.end, &entry.dyn_end)
        };
        let mut out = dynamic.clone();
        for spec in specs {
            match spec {
                TimeSpec::Offset(offset) => out.push(*offset),
                TimeSpec::Syncbase { id, end, offset } => {
                    if let Some(&source) = self.by_id.get(id) {
                        for iv in &self.entries[source].intervals {
                            let time = if *end { iv.end } else { iv.begin };
                            if time.is_finite() {
                                out.push(time + offset);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        out.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    /// End of an interval that starts at `begin`. `None` when the `end`
    /// list can never produce an end for it (the interval is not created).
    fn compute_end(&self, index: usize, begin: f64) -> Option<f64> {
        let timing = &self.entries[index].spec.timing;
        let end_instance = if timing.end.is_empty() {
            f64::INFINITY
        } else {
            let ends = self.instances(index, false);
            match ends.iter().find(|end| **end >= begin) {
                Some(end) => *end,
                None => {
                    let can_arrive = timing
                        .end
                        .iter()
                        .any(|spec| !matches!(spec, TimeSpec::Offset(_)));
                    if can_arrive {
                        f64::INFINITY
                    } else {
                        return None;
                    }
                }
            }
        };
        let mut end = begin + timing.active_duration(begin, end_instance);
        if timing.restart == Restart::Always {
            let begins = self.instances(index, true);
            if let Some(next) = begins.iter().find(|time| **time > begin) {
                end = end.min(*next);
            }
        }
        Some(end)
    }

    /// Re-evaluates the current interval and creates the next one when the
    /// previous ended. Returns true when an interval changed.
    fn update_entry(&mut self, index: usize, now: f64) -> bool {
        let mut changed = false;
        for _ in 0..64 {
            if self.entries[index].open {
                let (begin, old_end) = match self.entries[index].intervals.last() {
                    Some(iv) => (iv.begin, iv.end),
                    None => {
                        self.entries[index].open = false;
                        continue;
                    }
                };
                let new_end = self.compute_end(index, begin).unwrap_or(old_end);
                if new_end != old_end {
                    if let Some(iv) = self.entries[index].intervals.last_mut() {
                        iv.end = new_end;
                    }
                    changed = true;
                }
                if new_end <= now {
                    self.entries[index].open = false;
                    changed = true;
                } else {
                    break;
                }
            }
            if !self.try_create_interval(index) {
                break;
            }
            changed = true;
        }
        changed
    }

    fn try_create_interval(&mut self, index: usize) -> bool {
        let restart = self.entries[index].spec.timing.restart;
        let last = self.entries[index]
            .intervals
            .last()
            .map(|iv| (iv.begin, iv.end));
        if restart == Restart::Never && last.is_some() {
            return false;
        }
        for begin in self.instances(index, true) {
            if let Some((last_begin, last_end)) = last {
                // The next interval starts at or after the previous end; a
                // zero length interval must be followed by a later begin.
                if begin < last_end || (begin == last_end && last_begin == last_end) {
                    continue;
                }
            }
            let Some(end) = self.compute_end(index, begin) else {
                continue;
            };
            if last.is_none() && (end < 0.0 || (end == 0.0 && begin < 0.0)) {
                // The very first interval already ended before the timeline began.
                continue;
            }
            let entry = &mut self.entries[index];
            if entry.intervals.len() >= MAX_INTERVALS {
                entry.intervals.remove(0);
            }
            entry.intervals.push(Interval {
                begin,
                end,
                begin_reported: false,
                repeats_reported: 0,
                end_reported: false,
            });
            entry.open = true;
            return true;
        }
        false
    }

    /// Queues begin / repeat / end events that happened up to `now`, and
    /// feeds `id.repeat(n)` instance times to the lists waiting for them.
    fn collect_events(&mut self, index: usize, now: f64) -> bool {
        let simple = self.entries[index].spec.timing.simple_duration();
        let key = self.entries[index].key;
        let mut repeats: Vec<(u32, f64)> = Vec::new();
        let mut emitted = Vec::new();
        for iv in &mut self.entries[index].intervals {
            if !iv.begin_reported && now >= iv.begin {
                iv.begin_reported = true;
                emitted.push((SmilEventKind::Begin, iv.begin));
            }
            if iv.begin_reported && simple.is_finite() && simple > 0.0 {
                let reached = ((now - iv.begin) / simple + 1e-9).floor();
                let before_end = if iv.end.is_finite() {
                    ((iv.end - iv.begin) / simple - 1e-9).ceil() - 1.0
                } else {
                    f64::INFINITY
                };
                let last = reached.min(before_end).max(0.0) as u64;
                if last > iv.repeats_reported {
                    // After a long jump report only the most recent repeats.
                    let first = (iv.repeats_reported + 1).max(last.saturating_sub(15));
                    for count in first..=last {
                        let time = iv.begin + count as f64 * simple;
                        emitted.push((SmilEventKind::Repeat(count as u32), time));
                        repeats.push((count as u32, time));
                    }
                    iv.repeats_reported = last;
                }
            }
            if !iv.end_reported && iv.begin_reported && iv.end.is_finite() && now >= iv.end {
                iv.end_reported = true;
                emitted.push((SmilEventKind::End, iv.end));
            }
        }
        if !self.silent {
            for (kind, time) in emitted {
                self.events.push(SmilEvent {
                    animation: key,
                    kind,
                    time,
                });
            }
        }
        let mut changed = false;
        let id = if repeats.is_empty() {
            None
        } else {
            self.entries[index].id.clone()
        };
        if let Some(id) = id {
            for other in 0..self.entries.len() {
                let mut begins = Vec::new();
                let mut ends = Vec::new();
                let timing = &self.entries[other].spec.timing;
                for (count, time) in &repeats {
                    for spec in &timing.begin {
                        if repeat_matches(spec, &id, *count) {
                            begins.push(time + spec_offset(spec));
                        }
                    }
                    for spec in &timing.end {
                        if repeat_matches(spec, &id, *count) {
                            ends.push(time + spec_offset(spec));
                        }
                    }
                }
                if !begins.is_empty() {
                    self.entries[other].dyn_begin.extend(begins);
                    changed = true;
                }
                if !ends.is_empty() {
                    self.entries[other].dyn_end.extend(ends);
                    changed = true;
                }
            }
        }
        changed
    }
}

fn spec_offset(spec: &TimeSpec) -> f64 {
    match spec {
        TimeSpec::Offset(offset)
        | TimeSpec::Syncbase { offset, .. }
        | TimeSpec::Event { offset, .. }
        | TimeSpec::Repeat { offset, .. }
        | TimeSpec::AccessKey { offset, .. } => *offset,
        TimeSpec::Indefinite => 0.0,
    }
}

fn repeat_matches(spec: &TimeSpec, id: &str, count: u32) -> bool {
    matches!(spec, TimeSpec::Repeat { id: Some(spec_id), count: n, .. } if spec_id == id && *n == count)
}

fn event_matches<K: Copy + Eq>(
    spec: &TimeSpec,
    entry: &Entry<K>,
    source: K,
    source_id: Option<&str>,
    event_name: &str,
) -> bool {
    match spec {
        TimeSpec::Event { target, name, .. } if name == event_name => match target {
            None => entry.target == Some(source),
            Some(id) => source_id == Some(id.as_str()),
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smil::spec::AnimationSpec;
    use std::collections::HashMap as Map;

    fn animation(kind: AnimationKind, attrs: &[(&str, &str)]) -> AnimationSpec {
        let map: Map<String, String> = attrs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        AnimationSpec::from_attributes(kind, &|name| map.get(name).cloned(), None)
    }

    fn base(_: u32, name: &str) -> Option<String> {
        (name == "r").then(|| "0".to_owned())
    }

    fn value_at(engine: &mut SmilEngine<u32>, time: f64) -> Option<String> {
        engine.set_current_time(time);
        engine.evaluate(&base);
        engine.animated_value(1, "r").map(str::to_owned)
    }

    #[test]
    fn linear_animation_and_freeze() {
        let mut engine = SmilEngine::new();
        engine.upsert_animation(
            10,
            Some(1),
            None,
            animation(
                AnimationKind::Animate,
                &[("attributeName", "r"), ("from", "0"), ("to", "10"), ("dur", "2s"), ("fill", "freeze")],
            ),
        );
        assert_eq!(value_at(&mut engine, 1.0).as_deref(), Some("5"));
        assert_eq!(value_at(&mut engine, 5.0).as_deref(), Some("10"));
    }

    #[test]
    fn removed_after_end_without_freeze() {
        let mut engine = SmilEngine::new();
        engine.upsert_animation(
            10,
            Some(1),
            None,
            animation(
                AnimationKind::Animate,
                &[("attributeName", "r"), ("from", "0"), ("to", "10"), ("dur", "1s")],
            ),
        );
        assert!(value_at(&mut engine, 0.5).is_some());
        assert!(value_at(&mut engine, 3.0).is_none());
    }

    #[test]
    fn syncbase_begin_follows_end() {
        let mut engine = SmilEngine::new();
        engine.upsert_animation(
            10,
            Some(1),
            Some("a".into()),
            animation(
                AnimationKind::Animate,
                &[("attributeName", "x"), ("from", "0"), ("to", "1"), ("dur", "2s")],
            ),
        );
        engine.upsert_animation(
            11,
            Some(1),
            None,
            animation(
                AnimationKind::Animate,
                &[("attributeName", "r"), ("from", "0"), ("to", "10"), ("dur", "2s"), ("begin", "a.end+1s")],
            ),
        );
        // b starts at 3s, so at 4s it is halfway.
        assert_eq!(value_at(&mut engine, 4.0).as_deref(), Some("5"));
        assert!(value_at(&mut engine, 2.5).is_none());
    }

    #[test]
    fn begin_element_starts_indefinite_animation() {
        let mut engine = SmilEngine::new();
        engine.upsert_animation(
            10,
            Some(1),
            None,
            animation(
                AnimationKind::Set,
                &[("attributeName", "r"), ("to", "7"), ("begin", "indefinite"), ("dur", "1s")],
            ),
        );
        assert!(value_at(&mut engine, 1.0).is_none());
        engine.set_current_time(2.0);
        assert!(engine.begin_element(10, 0.0));
        engine.evaluate(&base);
        assert_eq!(engine.animated_value(1, "r"), Some("7"));
    }
}

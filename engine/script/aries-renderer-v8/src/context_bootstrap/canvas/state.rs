//! Canvas contexts own their drawing state. Path2D objects own their paths.
//!
//! The isolate owns the table. Weak context handles remove entries on GC;
//! dropping the isolate also drops every remaining entry without needing GC.

use aries_canvas::{
    FilterFn, FontKerning, FontStretch, FontVariantCaps, TextAlign, TextBaseline, TextDirection,
    TextRendering,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use style::color::AbsoluteColor;

use super::color::CanvasColorStyle;
use super::path::Canvas2dPathState;
use crate::util::{get_private_value, set_private_value};

const CANVAS_STATE_SLOT: &str = "__ariesCanvasState";
type StateStore = Rc<RefCell<CanvasStates>>;

#[derive(Default)]
struct CanvasStates {
    next_id: u64,
    entries: HashMap<u64, CanvasStateEntry>,
}

struct CanvasStateEntry {
    _owner: v8::Weak<v8::Object>,
    path: Rc<RefCell<Canvas2dPathState>>,
    fill: AbsoluteColor,
    stroke: AbsoluteColor,
    text_baseline: TextBaseline,
    text: CanvasTextSettings,
    effects: CanvasEffectSettings,
    /// Active clipping regions; each `clip()` call intersects one more.
    clip: Vec<ClipRegion>,
    /// States pushed by `save()`.
    saved: Vec<SavedDrawingState>,
}

/// One `clip()` region, frozen with the transform current at `clip()` time.
pub(super) type ClipRegion = aries_canvas::ClipPath;

/// Everything `save()` keeps. Style attributes held in V8 private slots travel as globals.
pub(super) struct SavedDrawingState {
    pub transform: [f64; 6],
    fill: AbsoluteColor,
    stroke: AbsoluteColor,
    baseline: TextBaseline,
    text: CanvasTextSettings,
    effects: CanvasEffectSettings,
    clip: Vec<ClipRegion>,
    pub slots: Vec<(&'static str, v8::Global<v8::Value>)>,
}

/// Shadow and filter attributes (`shadowColor`, `shadowBlur`, `shadowOffsetX/Y`, `filter`).
#[derive(Clone, Debug)]
pub(super) struct CanvasEffectSettings {
    /// Straight RGBA8; the default is transparent black, which disables shadows.
    pub shadow_color: [u8; 4],
    pub shadow_blur: f32,
    pub shadow_offset_x: f32,
    pub shadow_offset_y: f32,
    /// The serialized `filter` value as last accepted.
    pub filter_text: String,
    pub filter: Vec<FilterFn>,
}

impl Default for CanvasEffectSettings {
    fn default() -> Self {
        Self {
            shadow_color: [0; 4],
            shadow_blur: 0.0,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            filter_text: "none".to_owned(),
            filter: Vec::new(),
        }
    }
}

/// Text attributes that live in native state (font itself stays in a V8 slot).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CanvasTextSettings {
    pub align: TextAlign,
    pub direction: TextDirection,
    /// `letterSpacing` in px.
    pub letter_spacing: f32,
    /// `wordSpacing` in px.
    pub word_spacing: f32,
    pub kerning: FontKerning,
    pub stretch: FontStretch,
    pub caps: FontVariantCaps,
    pub rendering: TextRendering,
}

impl CanvasStateEntry {
    fn color(&mut self, style: CanvasColorStyle) -> &mut AbsoluteColor {
        match style {
            CanvasColorStyle::Fill => &mut self.fill,
            CanvasColorStyle::Stroke => &mut self.stroke,
        }
    }
}

fn with_canvas_state<'s, T>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    update: impl FnOnce(&mut CanvasStateEntry) -> T,
) -> T {
    let store = if let Some(store) = scope.get_slot::<StateStore>() {
        store.clone()
    } else {
        let store = StateStore::default();
        scope.set_slot(store.clone());
        store
    };
    let id = if let Some(id) = get_private_value(scope, object, CANVAS_STATE_SLOT)
        .and_then(|value| v8::Local::<v8::BigInt>::try_from(value).ok())
        .map(|value| value.u64_value().0)
    {
        id
    } else {
        let id = {
            let mut store = store.borrow_mut();
            store.next_id = store
                .next_id
                .checked_add(1)
                .expect("canvas state identity exhausted");
            store.next_id
        };
        let weak_store = Rc::downgrade(&store);
        let owner = v8::Weak::with_finalizer(
            scope,
            object,
            Box::new(move |_| {
                if let Some(store) = weak_store.upgrade() {
                    store.borrow_mut().entries.remove(&id);
                }
            }),
        );
        store.borrow_mut().entries.insert(
            id,
            CanvasStateEntry {
                _owner: owner,
                path: Rc::new(RefCell::new(Canvas2dPathState::default())),
                fill: AbsoluteColor::BLACK,
                stroke: AbsoluteColor::BLACK,
                text_baseline: TextBaseline::default(),
                text: CanvasTextSettings::default(),
                effects: CanvasEffectSettings::default(),
                clip: Vec::new(),
                saved: Vec::new(),
            },
        );
        let identity = v8::BigInt::new_from_u64(scope, id);
        set_private_value(scope, object, CANVAS_STATE_SLOT, identity.into());
        id
    };
    let mut store = store.borrow_mut();
    update(
        store
            .entries
            .get_mut(&id)
            .expect("a live object must retain its native drawing state"),
    )
}

pub(super) fn canvas_path_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> Rc<RefCell<Canvas2dPathState>> {
    with_canvas_state(scope, object, |state| state.path.clone())
}

pub(super) fn canvas_color<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    style: CanvasColorStyle,
) -> AbsoluteColor {
    with_canvas_state(scope, context, |state| *state.color(style))
}

pub(super) fn set_canvas_color<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    style: CanvasColorStyle,
    color: AbsoluteColor,
) {
    with_canvas_state(scope, context, |state| *state.color(style) = color);
}

pub(super) fn canvas_text_baseline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
) -> TextBaseline {
    with_canvas_state(scope, context, |state| state.text_baseline)
}

pub(super) fn set_canvas_text_baseline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    baseline: TextBaseline,
) {
    with_canvas_state(scope, context, |state| state.text_baseline = baseline);
}

pub(super) fn canvas_text_settings<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
) -> CanvasTextSettings {
    with_canvas_state(scope, context, |state| state.text)
}

pub(super) fn update_canvas_text_settings<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    update: impl FnOnce(&mut CanvasTextSettings),
) {
    with_canvas_state(scope, context, |state| update(&mut state.text));
}

pub(super) fn canvas_effects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
) -> CanvasEffectSettings {
    with_canvas_state(scope, context, |state| state.effects.clone())
}

pub(super) fn update_canvas_effects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    update: impl FnOnce(&mut CanvasEffectSettings),
) {
    with_canvas_state(scope, context, |state| update(&mut state.effects));
}

pub(super) fn canvas_clip_regions<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
) -> Vec<ClipRegion> {
    with_canvas_state(scope, context, |state| state.clip.clone())
}

pub(super) fn push_canvas_clip<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    region: ClipRegion,
) {
    with_canvas_state(scope, context, |state| state.clip.push(region));
}

/// Pushes the native part of the drawing state; `slots` and `transform` come from the caller.
pub(super) fn push_saved_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    transform: [f64; 6],
    slots: Vec<(&'static str, v8::Global<v8::Value>)>,
) {
    with_canvas_state(scope, context, |state| {
        let saved = SavedDrawingState {
            transform,
            fill: state.fill,
            stroke: state.stroke,
            baseline: state.text_baseline,
            text: state.text,
            effects: state.effects.clone(),
            clip: state.clip.clone(),
            slots,
        };
        // Bound memory against scripts that call save() in a loop.
        if state.saved.len() < 4096 {
            state.saved.push(saved);
        }
    });
}

/// Pops the last saved state and reinstates the native part; returns it for the caller to
/// restore the transform and V8 slots.
pub(super) fn pop_saved_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
) -> Option<SavedDrawingState> {
    with_canvas_state(scope, context, |state| {
        let saved = state.saved.pop()?;
        state.fill = saved.fill;
        state.stroke = saved.stroke;
        state.text_baseline = saved.baseline;
        state.text = saved.text;
        state.effects = saved.effects.clone();
        state.clip = saved.clip.clone();
        Some(saved)
    })
}

pub(super) fn reset_canvas_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
) {
    if get_private_value(scope, context, CANVAS_STATE_SLOT).is_some() {
        with_canvas_state(scope, context, |state| {
            *state.path.borrow_mut() = Canvas2dPathState::default();
            state.fill = AbsoluteColor::BLACK;
            state.stroke = AbsoluteColor::BLACK;
            state.text_baseline = TextBaseline::default();
            state.text = CanvasTextSettings::default();
            state.effects = CanvasEffectSettings::default();
            state.clip.clear();
            state.saved.clear();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_state_is_reclaimed_with_context_gc_and_isolate_destruction() {
        aries_v8_test_util::ensure_v8();
        let state = {
            let mut isolate = v8::Isolate::new(Default::default());
            let state = {
                let scope = std::pin::pin!(v8::HandleScope::new(&mut isolate));
                let scope = &mut scope.init();
                let context = v8::Context::new(scope, Default::default());
                let scope = &mut v8::ContextScope::new(scope, context);
                let object = v8::Object::new(scope);
                let state = canvas_path_state(scope, object);
                state.borrow_mut().rect(0.0, 0.0, 10.0, 10.0);
                assert!(Rc::ptr_eq(&state, &canvas_path_state(scope, object)));
                Rc::downgrade(&state)
            };
            isolate.low_memory_notification();
            assert!(state.upgrade().is_none(), "GC must drop native path data");
            assert!(
                isolate
                    .get_slot::<StateStore>()
                    .unwrap()
                    .borrow()
                    .entries
                    .is_empty()
            );

            let scope = std::pin::pin!(v8::HandleScope::new(&mut isolate));
            let scope = &mut scope.init();
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            let object = v8::Object::new(scope);
            Rc::downgrade(&canvas_path_state(scope, object))
        };
        assert!(
            state.upgrade().is_none(),
            "isolate teardown must not depend on GC"
        );
    }
}

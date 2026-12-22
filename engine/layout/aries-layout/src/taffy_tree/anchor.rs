//! CSS anchor positioning: `anchor-name`, `position-anchor`, `anchor()`,
//! `anchor-size()`, `position-area` and `position-try-fallbacks`.
//!
//! Taffy lays every absolutely positioned box out as if anchor functions were
//! `auto`. This pass runs after the numeric layout and the static-position
//! passes, when every anchor has final unrounded geometry. It resolves each
//! anchored box's insets, sizes and inset-modified containing block, then
//! re-lays the box out through the same absolute-positioning routine used for
//! boxes inside inline formatting contexts.

use std::{fmt::Debug, hash::Hash};

use style::{
    Atom,
    properties::ComputedValues,
    servo_arc::Arc as ServoArc,
    values::{
        computed::{CSSPixelLength, LengthPercentage, Percentage, position::Inset},
        generics::{
            length::{AnchorSizeKeyword, GenericMaxSize, GenericSize},
            position::{AnchorSideKeyword, GenericAnchorSide, GenericInset},
        },
        specified::position::{
            PositionArea, PositionAnchorKeyword, PositionAreaTrack,
            PositionTryFallbacksItem, PositionTryFallbacksTryTacticKeyword,
        },
    },
};
use taffy::{CoreStyle, Point, Size};

use super::{
    PositionedContainingArea, layout_inline_absolute_child, positioned_containing_area,
    unrounded_global_origin,
};
use crate::{LayoutBoxId, LayoutWorld, PaintViewport};

/// Values that replace what Taffy read from the style for one anchored box.
/// `inset` entries are `Some(None)` for "resolve to auto".
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AnchorOverrides {
    pub(super) inset: [Option<Option<f32>>; 4],
    pub(super) size: [Option<f32>; 2],
    pub(super) min_size: [Option<f32>; 2],
    pub(super) max_size: [Option<f32>; 2],
}

#[derive(Clone, Copy, Debug)]
struct Rect4 {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Rect4 {
    fn width(self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }
    fn height(self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    const ALL: [Side; 4] = [Side::Left, Side::Right, Side::Top, Side::Bottom];

    fn index(self) -> usize {
        match self {
            Side::Left => 0,
            Side::Right => 1,
            Side::Top => 2,
            Side::Bottom => 3,
        }
    }
    fn is_horizontal(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }
    fn opposite(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
        }
    }
    fn transposed(self) -> Side {
        match self {
            Side::Left => Side::Top,
            Side::Top => Side::Left,
            Side::Right => Side::Bottom,
            Side::Bottom => Side::Right,
        }
    }
}

/// Position-try tactic state applied to anchor insets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TryState {
    flip_x: bool,
    flip_y: bool,
    transpose: bool,
}

impl TryState {
    fn map_side(self, side: Side) -> Side {
        let mut side = side;
        if self.transpose {
            side = side.transposed();
        }
        if self.flip_x && side.is_horizontal() {
            side = side.opposite();
        }
        if self.flip_y && !side.is_horizontal() {
            side = side.opposite();
        }
        side
    }

    fn apply_keyword(&mut self, keyword: PositionTryFallbacksTryTacticKeyword, vertical_wm: bool) {
        use PositionTryFallbacksTryTacticKeyword as K;
        match keyword {
            K::FlipBlock => {
                if vertical_wm {
                    self.flip_x = !self.flip_x;
                } else {
                    self.flip_y = !self.flip_y;
                }
            }
            K::FlipInline => {
                if vertical_wm {
                    self.flip_y = !self.flip_y;
                } else {
                    self.flip_x = !self.flip_x;
                }
            }
            K::FlipStart => self.transpose = !self.transpose,
            K::FlipX => self.flip_x = !self.flip_x,
            K::FlipY => self.flip_y = !self.flip_y,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    Start,
    End,
    Center,
    AnchorCenter,
}

struct AnchorTable {
    /// (tree position, box, names) for every box with a non-`none` anchor-name.
    entries: Vec<(usize, LayoutBoxId, Vec<Atom>)>,
}

impl AnchorTable {
    fn find(&self, name: &Atom, before: usize, exclude: LayoutBoxId) -> Option<LayoutBoxId> {
        let named = |entry: &&(usize, LayoutBoxId, Vec<Atom>)| {
            entry.1 != exclude && entry.2.iter().any(|candidate| candidate == name)
        };
        self.entries
            .iter()
            .rev()
            .filter(|entry| entry.0 < before)
            .find(named)
            .or_else(|| self.entries.iter().find(named))
            .map(|entry| entry.1)
    }
}

fn anchor_names(computed: &ComputedValues) -> Vec<Atom> {
    computed
        .get_box()
        .anchor_name
        .value
        .0
        .iter()
        .map(|ident| ident.0.clone())
        .collect()
}

fn size_uses_anchor<L>(size: &GenericSize<L>) -> bool {
    matches!(
        size,
        GenericSize::AnchorSizeFunction(_) | GenericSize::AnchorContainingCalcFunction(_)
    )
}

fn max_size_uses_anchor<L>(size: &GenericMaxSize<L>) -> bool {
    matches!(
        size,
        GenericMaxSize::AnchorSizeFunction(_) | GenericMaxSize::AnchorContainingCalcFunction(_)
    )
}

fn inset_uses_anchor(inset: &Inset) -> bool {
    matches!(
        inset,
        GenericInset::AnchorFunction(_)
            | GenericInset::AnchorSizeFunction(_)
            | GenericInset::AnchorContainingCalcFunction(_)
    )
}

fn uses_anchor(computed: &ComputedValues) -> bool {
    let position = computed.get_position();
    !position.position_area.is_none()
        || inset_uses_anchor(&position.left)
        || inset_uses_anchor(&position.right)
        || inset_uses_anchor(&position.top)
        || inset_uses_anchor(&position.bottom)
        || size_uses_anchor(&position.width)
        || size_uses_anchor(&position.height)
        || size_uses_anchor(&position.min_width)
        || size_uses_anchor(&position.min_height)
        || max_size_uses_anchor(&position.max_width)
        || max_size_uses_anchor(&position.max_height)
}

fn lp_px(value: &LengthPercentage, basis: f32) -> f32 {
    value.resolve(CSSPixelLength::new(basis)).px()
}

/// Everything about one anchored box that stays fixed across try attempts.
struct Candidate {
    child: LayoutBoxId,
    index: usize,
    computed: ServoArc<ComputedValues>,
    default_anchor: Option<Atom>,
    base_area: Option<PositionArea>,
    fallbacks: Vec<PositionTryFallbacksItem>,
    /// Cascaded style of each fallback entry, when the resolver supplied it.
    try_styles: Vec<Option<ServoArc<ComputedValues>>>,
    static_global: Point<f32>,
    parent_origin: Point<f32>,
    vertical_wm: bool,
}

pub(super) fn finish_anchor_positioned_layout<N>(world: &mut LayoutWorld<N>, viewport: PaintViewport)
where
    N: Copy + Debug + Eq + Hash,
{
    let ids: Vec<LayoutBoxId> = world.boxes.keys().collect();
    let mut table = AnchorTable { entries: Vec::new() };
    let mut candidates = Vec::new();
    for (index, &id) in ids.iter().enumerate() {
        let layout_box = &world.boxes[id];
        let Some(computed) = layout_box.style.aries_style_computed_values() else {
            continue;
        };
        let names = anchor_names(computed);
        if !names.is_empty() {
            table.entries.push((index, id, names));
        }
        let is_abs = layout_box.style.is_absolute_positioned()
            || layout_box.style.is_fixed_positioned();
        if is_abs && uses_anchor(computed) {
            candidates.push((index, id, computed.clone()));
        }
    }
    if candidates.is_empty() {
        return;
    }

    for (index, child, computed) in candidates {
        let position = computed.get_position();
        let default_anchor = match &position.position_anchor.value {
            PositionAnchorKeyword::Ident(ident) => Some(ident.0.clone()),
            _ => None,
        };
        let base_area = (!position.position_area.is_none()).then_some(position.position_area);
        let fallbacks: Vec<PositionTryFallbacksItem> = position
            .position_try_fallbacks
            .value
            .0
            .iter()
            .cloned()
            .collect();
        let layout = world.boxes[child].unrounded_layout;
        let origin = unrounded_global_origin(world, child);
        let static_global = Point {
            x: origin.x - layout.margin.left,
            y: origin.y - layout.margin.top,
        };
        let parent_origin = world.boxes[child]
            .layout_parent
            .map(|parent| unrounded_global_origin(world, parent))
            .unwrap_or(Point::ZERO);
        let vertical_wm = computed.writing_mode.is_vertical();
        let try_styles = world.boxes[child].style.position_try_styles().to_vec();
        let candidate = Candidate {
            child,
            index,
            computed,
            default_anchor,
            base_area,
            fallbacks,
            try_styles,
            static_global,
            parent_origin,
            vertical_wm,
        };
        place_with_fallbacks(world, viewport, &table, &candidate);
    }
}

fn place_with_fallbacks<N>(
    world: &mut LayoutWorld<N>,
    viewport: PaintViewport,
    table: &AnchorTable,
    candidate: &Candidate,
) where
    N: Copy + Debug + Eq + Hash,
{
    // Each option: tactic state still to apply, position-area, the style
    // the option's values come from, and whether those values replace the
    // primary style even where they hold no anchor function.
    let mut options: Vec<(TryState, Option<PositionArea>, ServoArc<ComputedValues>, bool)> =
        vec![(TryState::default(), candidate.base_area, candidate.computed.clone(), false)];
    for (index, item) in candidate.fallbacks.iter().enumerate() {
        if let Some(Some(style)) = candidate.try_styles.get(index) {
            // The cascade already applied the @position-try rule and the
            // try tactic to this style.
            let position = style.get_position();
            let area = (!position.position_area.is_none()).then_some(position.position_area);
            options.push((TryState::default(), area, style.clone(), true));
            continue;
        }
        if candidate.try_styles.get(index).is_some() {
            // The resolver looked the entry up and found no @position-try.
            continue;
        }
        match item {
            PositionTryFallbacksItem::PositionArea(area) => {
                options.push((TryState::default(), Some(*area), candidate.computed.clone(), false));
            }
            PositionTryFallbacksItem::IdentAndOrTactic(spec) => {
                // A named rule needs the cascaded style, which the resolver
                // supplies; without it only the tactic can be applied.
                if !spec.ident.is_empty() {
                    continue;
                }
                let mut state = TryState::default();
                let mut area = candidate.base_area;
                for keyword in spec.try_tactic.iter() {
                    state.apply_keyword(*keyword, candidate.vertical_wm);
                    area = area.map(|area| {
                        area.with_tactic(candidate.computed.writing_mode, *keyword)
                    });
                }
                options.push((state, area, candidate.computed.clone(), false));
            }
        }
    }

    let mut accepted = false;
    for (state, area, style, force) in &options {
        if !apply_attempt(world, viewport, table, candidate, *state, *area, style, *force) {
            accepted = true;
            break;
        }
    }
    if !accepted {
        if options.len() > 1 {
            let (state, area, style, force) = options[0].clone();
            apply_attempt(world, viewport, table, candidate, state, area, &style, force);
        }
        // `position-visibility: no-overflow` hides a box that overflows in
        // every option.
        if candidate
            .computed
            .get_position()
            .position_visibility
            .contains(style::values::specified::position::PositionVisibility::NO_OVERFLOW)
        {
            world.boxes[candidate.child]
                .style
                .hide_for_position_visibility();
        }
    }
    // `position-visibility: anchors-visible` (the initial value) hides the
    // box when its default anchor is itself hidden.
    if candidate
        .computed
        .get_position()
        .position_visibility
        .contains(style::values::specified::position::PositionVisibility::ANCHORS_VISIBLE)
        && let Some(name) = candidate.default_anchor.as_ref()
        && let Some(anchor) = table.find(name, candidate.index, candidate.child)
        && !world.boxes[anchor].style.is_visible()
    {
        world.boxes[candidate.child]
            .style
            .hide_for_position_visibility();
    }
}

fn anchor_rect<N>(world: &LayoutWorld<N>, anchor: LayoutBoxId) -> Rect4
where
    N: Copy + Debug + Eq + Hash,
{
    let anchor_box = &world.boxes[anchor];
    if anchor_box.inline_flattened
        && let Some(owner) = anchor_box.inline_context_owner
        && let Some(rect) = super::inline_box_containing_rect(world, owner, anchor)
    {
        let owner_layout = world.boxes[owner].unrounded_layout;
        let owner_origin = unrounded_global_origin(world, owner);
        let x0 = owner_origin.x + owner_layout.border.left + owner_layout.padding.left + rect.x;
        let y0 = owner_origin.y + owner_layout.border.top + owner_layout.padding.top + rect.y;
        return Rect4 {
            x0,
            y0,
            x1: x0 + rect.width,
            y1: y0 + rect.height,
        };
    }
    let origin = unrounded_global_origin(world, anchor);
    let layout = anchor_box.unrounded_layout;
    Rect4 {
        x0: origin.x,
        y0: origin.y,
        x1: origin.x + layout.size.width,
        y1: origin.y + layout.size.height,
    }
}

struct Resolver<'a, N>
where
    N: Copy + Debug + Eq + Hash,
{
    world: &'a LayoutWorld<N>,
    table: &'a AnchorTable,
    candidate: &'a Candidate,
    style: &'a ComputedValues,
    force: bool,
    area: Rect4,
    state: TryState,
    rtl: bool,
}

impl<N> Resolver<'_, N>
where
    N: Copy + Debug + Eq + Hash,
{
    fn rect_for(&self, name: Option<&Atom>) -> Option<Rect4> {
        let name = name.or(self.candidate.default_anchor.as_ref())?;
        let anchor = self
            .table
            .find(name, self.candidate.index, self.candidate.child)?;
        Some(anchor_rect(self.world, anchor))
    }

    fn coordinate(
        &self,
        anchor: Rect4,
        side: &GenericAnchorSide<Percentage>,
        effective: Side,
    ) -> Option<f32> {
        let horizontal = effective.is_horizontal();
        let edge = |side: Side| match side {
            Side::Left => anchor.x0,
            Side::Right => anchor.x1,
            Side::Top => anchor.y0,
            Side::Bottom => anchor.y1,
        };
        let flipped = if horizontal {
            self.state.flip_x
        } else {
            self.state.flip_y
        };
        let (start, end) = if horizontal {
            (anchor.x0, anchor.x1)
        } else {
            (anchor.y0, anchor.y1)
        };
        match side {
            GenericAnchorSide::Percentage(percentage) => {
                let fraction = if flipped { 1.0 - percentage.0 } else { percentage.0 };
                Some(start + fraction * (end - start))
            }
            GenericAnchorSide::Keyword(keyword) => match keyword {
                AnchorSideKeyword::Left
                | AnchorSideKeyword::Right
                | AnchorSideKeyword::Top
                | AnchorSideKeyword::Bottom => {
                    let physical = match keyword {
                        AnchorSideKeyword::Left => Side::Left,
                        AnchorSideKeyword::Right => Side::Right,
                        AnchorSideKeyword::Top => Side::Top,
                        _ => Side::Bottom,
                    };
                    // A physical keyword is only valid on its own axis.
                    if physical.is_horizontal() != horizontal {
                        return None;
                    }
                    Some(edge(self.state.map_side(physical)))
                }
                AnchorSideKeyword::Inside => Some(edge(effective)),
                AnchorSideKeyword::Outside => Some(edge(effective.opposite())),
                AnchorSideKeyword::Start | AnchorSideKeyword::SelfStart => {
                    let use_far_edge = (horizontal && self.rtl) != flipped;
                    Some(if use_far_edge { end } else { start })
                }
                AnchorSideKeyword::End | AnchorSideKeyword::SelfEnd => {
                    let use_far_edge = (horizontal && self.rtl) != flipped;
                    Some(if use_far_edge { start } else { end })
                }
                AnchorSideKeyword::Center => Some((start + end) * 0.5),
            },
        }
    }

    fn size_of(&self, anchor: Rect4, keyword: AnchorSizeKeyword, property_horizontal: bool) -> f32 {
        let mut horizontal = match keyword {
            AnchorSizeKeyword::Width => true,
            AnchorSizeKeyword::Height => false,
            AnchorSizeKeyword::Inline | AnchorSizeKeyword::SelfInline => {
                !self.candidate.vertical_wm
            }
            AnchorSizeKeyword::Block | AnchorSizeKeyword::SelfBlock => self.candidate.vertical_wm,
            AnchorSizeKeyword::None => property_horizontal,
        };
        if self.state.transpose && matches!(keyword, AnchorSizeKeyword::None) {
            horizontal = !horizontal;
        }
        if horizontal { anchor.width() } else { anchor.height() }
    }

    /// Resolves one inset side. `None` leaves the style value untouched.
    fn inset(&self, effective: Side) -> Option<Option<f32>> {
        let position = self.style.get_position();
        let declared = self.state.map_side(effective);
        let value = match declared {
            Side::Left => &position.left,
            Side::Right => &position.right,
            Side::Top => &position.top,
            Side::Bottom => &position.bottom,
        };
        self.inset_value(value, effective, self.force || declared != effective)
    }

    fn inset_value(&self, value: &Inset, effective: Side, remapped: bool) -> Option<Option<f32>> {
        let basis = if effective.is_horizontal() {
            self.area.width()
        } else {
            self.area.height()
        };
        match value {
            GenericInset::LengthPercentage(length) => {
                remapped.then(|| Some(lp_px(length, basis)))
            }
            GenericInset::Auto => remapped.then_some(None),
            GenericInset::AnchorFunction(function) => {
                let name = (!function.target_element.value.is_empty())
                    .then(|| function.target_element.value.0.clone());
                let coordinate = self
                    .rect_for(name.as_ref())
                    .and_then(|anchor| self.coordinate(anchor, &function.side, effective));
                match coordinate {
                    Some(coordinate) => Some(Some(match effective {
                        Side::Left => coordinate - self.area.x0,
                        Side::Right => self.area.x1 - coordinate,
                        Side::Top => coordinate - self.area.y0,
                        Side::Bottom => self.area.y1 - coordinate,
                    })),
                    None => match function.fallback.as_ref() {
                        Some(fallback) => self
                            .inset_value(fallback, effective, true)
                            .or(Some(None)),
                        None => Some(None),
                    },
                }
            }
            GenericInset::AnchorSizeFunction(function) => {
                let name = (!function.target_element.value.is_empty())
                    .then(|| function.target_element.value.0.clone());
                match self.rect_for(name.as_ref()) {
                    Some(anchor) => Some(Some(self.size_of(
                        anchor,
                        function.size,
                        effective.is_horizontal(),
                    ))),
                    None => match function.fallback.as_ref() {
                        Some(fallback) => self
                            .inset_value(fallback, effective, true)
                            .or(Some(None)),
                        None => Some(None),
                    },
                }
            }
            GenericInset::AnchorContainingCalcFunction(_) => Some(None),
        }
    }

    fn size_value<L>(
        &self,
        value: &GenericSize<L>,
        horizontal: bool,
        fallback_px: impl Fn(&GenericSize<L>) -> Option<f32>,
    ) -> Option<f32> {
        let GenericSize::AnchorSizeFunction(function) = value else {
            return if self.force { fallback_px(value) } else { None };
        };
        let name = (!function.target_element.value.is_empty())
            .then(|| function.target_element.value.0.clone());
        match self.rect_for(name.as_ref()) {
            Some(anchor) => Some(self.size_of(anchor, function.size, horizontal)),
            None => function.fallback.as_ref().and_then(|fallback| fallback_px(fallback)),
        }
    }

    fn max_size_value<L>(
        &self,
        value: &GenericMaxSize<L>,
        horizontal: bool,
        fallback_px: impl Fn(&GenericMaxSize<L>) -> Option<f32>,
    ) -> Option<f32> {
        let GenericMaxSize::AnchorSizeFunction(function) = value else {
            return if self.force { fallback_px(value) } else { None };
        };
        let name = (!function.target_element.value.is_empty())
            .then(|| function.target_element.value.0.clone());
        match self.rect_for(name.as_ref()) {
            Some(anchor) => Some(self.size_of(anchor, function.size, horizontal)),
            None => function.fallback.as_ref().and_then(|fallback| fallback_px(fallback)),
        }
    }

    fn overrides(&self) -> AnchorOverrides {
        let position = self.style.get_position();
        let size_fallback = |basis: f32| {
            move |value: &GenericSize<style::values::computed::NonNegativeLengthPercentage>| {
                match value {
                    GenericSize::LengthPercentage(length) => Some(lp_px(&length.0, basis)),
                    _ => None,
                }
            }
        };
        let max_fallback = |basis: f32| {
            move |value: &GenericMaxSize<style::values::computed::NonNegativeLengthPercentage>| {
                match value {
                    GenericMaxSize::LengthPercentage(length) => Some(lp_px(&length.0, basis)),
                    _ => None,
                }
            }
        };
        let (width, height) = (self.area.width(), self.area.height());
        let mut overrides = AnchorOverrides::default();
        for side in Side::ALL {
            overrides.inset[side.index()] = self.inset(side);
        }
        overrides.size = [
            self.size_value(&position.width, true, size_fallback(width)),
            self.size_value(&position.height, false, size_fallback(height)),
        ];
        overrides.min_size = [
            self.size_value(&position.min_width, true, size_fallback(width)),
            self.size_value(&position.min_height, false, size_fallback(height)),
        ];
        overrides.max_size = [
            self.max_size_value(&position.max_width, true, max_fallback(width)),
            self.max_size_value(&position.max_height, false, max_fallback(height)),
        ];
        overrides
    }
}

fn track_range(track: PositionAreaTrack) -> (usize, usize) {
    match track {
        PositionAreaTrack::Start => (0, 1),
        PositionAreaTrack::SpanStart => (0, 2),
        PositionAreaTrack::Center => (1, 2),
        PositionAreaTrack::End => (2, 3),
        PositionAreaTrack::SpanEnd => (1, 3),
        PositionAreaTrack::SpanAll => (0, 3),
    }
}

fn track_alignment(track: PositionAreaTrack) -> Align {
    match track {
        PositionAreaTrack::Center => Align::Center,
        PositionAreaTrack::SpanAll => Align::AnchorCenter,
        PositionAreaTrack::Start | PositionAreaTrack::SpanStart => Align::End,
        PositionAreaTrack::End | PositionAreaTrack::SpanEnd => Align::Start,
    }
}

/// Inset-modified containing block for a physical `position-area`, with the
/// default alignment of each axis.
fn inset_modified_block(
    area: PositionArea,
    anchor: Rect4,
    block: Rect4,
    computed: &ComputedValues,
) -> (Rect4, Align, Align) {
    let physical = area.to_physical(computed.writing_mode, computed.writing_mode);
    let x_track = physical.first.track().unwrap_or(PositionAreaTrack::SpanAll);
    let y_track = physical.second.track().unwrap_or(PositionAreaTrack::SpanAll);
    let clamp = |value: f32, low: f32, high: f32| value.max(low).min(high.max(low));
    let xs = [
        block.x0,
        clamp(anchor.x0, block.x0, block.x1),
        clamp(anchor.x1, block.x0, block.x1),
        block.x1,
    ];
    let ys = [
        block.y0,
        clamp(anchor.y0, block.y0, block.y1),
        clamp(anchor.y1, block.y0, block.y1),
        block.y1,
    ];
    let (x_start, x_end) = track_range(x_track);
    let (y_start, y_end) = track_range(y_track);
    (
        Rect4 {
            x0: xs[x_start],
            y0: ys[y_start],
            x1: xs[x_end],
            y1: ys[y_end],
        },
        track_alignment(x_track),
        track_alignment(y_track),
    )
}

fn aligned_start(align: Align, area: (f32, f32), anchor: (f32, f32), size: f32, margin: (f32, f32)) -> f32 {
    match align {
        Align::Start => area.0 + margin.0,
        Align::End => area.1 - size - margin.1,
        Align::Center => (area.0 + area.1) * 0.5 - size * 0.5 + (margin.0 - margin.1) * 0.5,
        Align::AnchorCenter => {
            let centre = (anchor.0 + anchor.1) * 0.5;
            let start = centre - size * 0.5 + (margin.0 - margin.1) * 0.5;
            if size <= area.1 - area.0 {
                start.max(area.0).min(area.1 - size)
            } else {
                start
            }
        }
    }
}

/// Lays the box out once under `state`/`area_override`. Returns whether the
/// resulting margin box overflows its original containing block.
fn apply_attempt<N>(
    world: &mut LayoutWorld<N>,
    viewport: PaintViewport,
    table: &AnchorTable,
    candidate: &Candidate,
    state: TryState,
    position_area: Option<PositionArea>,
    style: &ComputedValues,
    force: bool,
) -> bool
where
    N: Copy + Debug + Eq + Hash,
{
    let base_area = positioned_containing_area(world, candidate.child, viewport);
    let block = Rect4 {
        x0: base_area.origin.x,
        y0: base_area.origin.y,
        x1: base_area.origin.x + base_area.size.width,
        y1: base_area.origin.y + base_area.size.height,
    };
    let rtl = base_area.direction == taffy::Direction::Rtl;
    // Axes aligned by `anchor-center` alone (no position-area).
    let mut anchor_center_only: Option<(bool, bool)> = None;
    let default_rect = candidate.default_anchor.as_ref().and_then(|name| {
        table
            .find(name, candidate.index, candidate.child)
            .map(|anchor| anchor_rect(world, anchor))
    });

    let mut effective = block;
    let mut alignments = None;
    if let (Some(area), Some(anchor)) = (position_area, default_rect) {
        let (rect, x_align, y_align) = inset_modified_block(area, anchor, block, style);
        effective = rect;
        alignments = Some((x_align, y_align, anchor));
    } else if let Some(anchor) = default_rect {
        // `justify-self` / `align-self: anchor-center` without a
        // position-area centres the box on its default anchor.
        let position = style.get_position();
        let anchor_center = |flags: style::values::specified::align::AlignFlags| {
            flags.value() == style::values::specified::align::AlignFlags::ANCHOR_CENTER
        };
        let justify = anchor_center(position.justify_self.0);
        let align = anchor_center(position.align_self.0);
        if justify || align {
            let (x_align, y_align) = if candidate.vertical_wm {
                (align, justify)
            } else {
                (justify, align)
            };
            alignments = Some((
                if x_align { Align::AnchorCenter } else { Align::Start },
                if y_align { Align::AnchorCenter } else { Align::Start },
                anchor,
            ));
            anchor_center_only = Some((x_align, y_align));
        }
    }

    let overrides = Resolver {
        world: &*world,
        table,
        candidate,
        style,
        force,
        area: effective,
        state,
        rtl,
    }
    .overrides();

    let area = PositionedContainingArea {
        origin: Point {
            x: effective.x0,
            y: effective.y0,
        },
        size: Size {
            width: effective.width(),
            height: effective.height(),
        },
        ..base_area
    };
    // With a position-area, auto insets resolve against the inset-modified
    // block and the box is aligned inside it afterwards; otherwise the box
    // keeps its hypothetical static position for auto insets.
    let static_in_area = if alignments.is_some() && anchor_center_only.is_none() {
        Point::ZERO
    } else {
        Point {
            x: candidate.static_global.x - area.origin.x,
            y: candidate.static_global.y - area.origin.y,
        }
    };
    layout_inline_absolute_child(
        world,
        candidate.child,
        area,
        static_in_area,
        false,
        candidate.parent_origin,
        Some(&overrides),
    );

    if let Some((x_align, y_align, anchor)) = alignments {
        let numeric_inset = world.boxes[candidate.child].style.numeric().inset();
        let auto_of = |side: Side, style_auto: bool| match overrides.inset[side.index()] {
            Some(value) => value.is_none(),
            None => style_auto,
        };
        let x_auto = auto_of(Side::Left, numeric_inset.left.is_auto())
            && auto_of(Side::Right, numeric_inset.right.is_auto());
        let y_auto = auto_of(Side::Top, numeric_inset.top.is_auto())
            && auto_of(Side::Bottom, numeric_inset.bottom.is_auto());
        let (x_auto, y_auto) = match anchor_center_only {
            Some((x, y)) => (x_auto && x, y_auto && y),
            None => (x_auto, y_auto),
        };
        let layout = &mut world.boxes[candidate.child].unrounded_layout;
        if x_auto {
            let x = aligned_start(
                x_align,
                (effective.x0, effective.x1),
                (anchor.x0, anchor.x1),
                layout.size.width,
                (layout.margin.left, layout.margin.right),
            );
            layout.location.x = x - candidate.parent_origin.x;
        }
        if y_auto {
            let y = aligned_start(
                y_align,
                (effective.y0, effective.y1),
                (anchor.y0, anchor.y1),
                layout.size.height,
                (layout.margin.top, layout.margin.bottom),
            );
            layout.location.y = y - candidate.parent_origin.y;
        }
    }

    let layout = world.boxes[candidate.child].unrounded_layout;
    let x0 = candidate.parent_origin.x + layout.location.x - layout.margin.left;
    let y0 = candidate.parent_origin.y + layout.location.y - layout.margin.top;
    let x1 = x0 + layout.size.width + layout.margin.left + layout.margin.right;
    let y1 = y0 + layout.size.height + layout.margin.top + layout.margin.bottom;
    const TOLERANCE: f32 = 0.5;
    x0 < block.x0 - TOLERANCE
        || y0 < block.y0 - TOLERANCE
        || x1 > block.x1 + TOLERANCE
        || y1 > block.y1 + TOLERANCE
}

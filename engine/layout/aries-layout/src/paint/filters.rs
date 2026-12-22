//! Computed CSS filter projection.
//!
//! Conversion follows `blitz-paint/src/filters.rs` at the reference engine d788124a. A list
//! is retained as individual owned effects because the selected Vello CPU
//! backend currently executes only one node from an AnyRender filter graph.

use style::computed_values::filter::single_value::T as AriesStyleFilter;

use crate::{
    LayoutPoint, LayoutRect, PaintFilter, ResolvedLayoutStyle, style::absolute_paint_color,
};

pub(crate) struct ProjectedFilters {
    pub(crate) effects: Vec<PaintFilter>,
    pub(super) has_identity_effect: bool,
    pub(super) skipped_url: bool,
    pub(super) has_backdrop_filter: bool,
}

pub(crate) fn project_filters(style: &ResolvedLayoutStyle) -> ProjectedFilters {
    project_computed_filters(style.aries_style_computed_values().map(std::ops::Deref::deref))
}

pub(crate) fn project_computed_filters(
    computed: Option<&style::properties::ComputedValues>,
) -> ProjectedFilters {
    let Some(computed) = computed else {
        return ProjectedFilters {
            effects: Vec::new(),
            has_identity_effect: false,
            skipped_url: false,
            has_backdrop_filter: false,
        };
    };
    let current_color = computed.clone_color();
    let mut has_identity_effect = false;
    let mut skipped_url = false;
    let effects = computed
        .get_effects()
        .filter
        .0
        .iter()
        .filter_map(|filter| {
            let effect = css_filter_effect(filter, &current_color);
            skipped_url |= effect.is_none();
            effect
        })
        .filter(|effect| {
            let identity = is_identity_color_filter(effect);
            has_identity_effect |= identity;
            !identity
        })
        .collect();
    ProjectedFilters {
        effects,
        has_identity_effect,
        skipped_url,
        has_backdrop_filter: !computed.get_effects().backdrop_filter.0.is_empty(),
    }
}

/// One computed filter function as a paint effect. `url()` returns `None`;
/// it is resolved against the document by the layout pass.
pub(crate) fn css_filter_effect(
    filter: &AriesStyleFilter,
    current_color: &style::color::AbsoluteColor,
) -> Option<PaintFilter> {
    Some(match filter {
        AriesStyleFilter::Blur(radius) => PaintFilter::Blur(radius.px().max(0.0)),
        AriesStyleFilter::Brightness(amount) => PaintFilter::Brightness(amount.0),
        AriesStyleFilter::Contrast(amount) => PaintFilter::Contrast(amount.0),
        AriesStyleFilter::Grayscale(amount) => PaintFilter::Grayscale(amount.0),
        AriesStyleFilter::HueRotate(angle) => PaintFilter::HueRotate(angle.radians()),
        AriesStyleFilter::Invert(amount) => PaintFilter::Invert(amount.0),
        AriesStyleFilter::Opacity(amount) => PaintFilter::Opacity(amount.0),
        AriesStyleFilter::Saturate(amount) => PaintFilter::Saturate(amount.0),
        AriesStyleFilter::Sepia(amount) => PaintFilter::Sepia(amount.0),
        AriesStyleFilter::DropShadow(shadow) => PaintFilter::DropShadow {
            offset: LayoutPoint::new(shadow.horizontal.px(), shadow.vertical.px()),
            blur_radius: shadow.blur.px().max(0.0),
            color: absolute_paint_color(shadow.color.resolve_to_absolute(current_color)),
        },
        AriesStyleFilter::Url(_) => return None,
    })
}

pub(crate) fn is_identity_color_filter(filter: &PaintFilter) -> bool {
    match *filter {
        PaintFilter::Brightness(amount)
        | PaintFilter::Contrast(amount)
        | PaintFilter::Opacity(amount)
        | PaintFilter::Saturate(amount) => amount == 1.0,
        PaintFilter::Grayscale(amount)
        | PaintFilter::HueRotate(amount)
        | PaintFilter::Invert(amount)
        | PaintFilter::Sepia(amount) => amount == 0.0,
        PaintFilter::Blur(_)
        | PaintFilter::DropShadow { .. }
        | PaintFilter::Offset(_)
        | PaintFilter::LuminanceToAlpha { .. }
        | PaintFilter::SvgGraph(_)
        | PaintFilter::Plane(_) => false,
    }
}

/// Mirrors AnyRender's filter expansion rectangle used by the reference engine.
pub(super) fn expanded_filter_clip(rect: LayoutRect, effects: &[PaintFilter]) -> LayoutRect {
    let mut left = 0.0_f32;
    let mut top = 0.0_f32;
    let mut right = 0.0_f32;
    let mut bottom = 0.0_f32;
    for effect in effects {
        let (effect_left, effect_top, effect_right, effect_bottom) = match *effect {
            PaintFilter::Blur(radius) => {
                let expansion = radius.max(0.0) * 3.0;
                (-expansion, -expansion, expansion, expansion)
            }
            PaintFilter::DropShadow {
                offset,
                blur_radius,
                ..
            } => {
                let expansion = blur_radius.max(0.0) * 3.0;
                (
                    -(expansion + (-offset.x).max(0.0)),
                    -(expansion + (-offset.y).max(0.0)),
                    expansion + offset.x.max(0.0),
                    expansion + offset.y.max(0.0),
                )
            }
            PaintFilter::Offset(offset) => (
                -(-offset.x).max(0.0),
                -(-offset.y).max(0.0),
                offset.x.max(0.0),
                offset.y.max(0.0),
            ),
            PaintFilter::SvgGraph(ref graph) => {
                let outset = graph.maximum_outset();
                (-outset, -outset, outset, outset)
            }
            PaintFilter::Brightness(_)
            | PaintFilter::Contrast(_)
            | PaintFilter::Grayscale(_)
            | PaintFilter::HueRotate(_)
            | PaintFilter::Invert(_)
            | PaintFilter::Opacity(_)
            | PaintFilter::Saturate(_)
            | PaintFilter::Sepia(_)
            | PaintFilter::LuminanceToAlpha { .. } => (0.0, 0.0, 0.0, 0.0),
            // A plane moves its content anywhere; callers disable culling
            // below planes instead of expanding this rectangle.
            PaintFilter::Plane(_) => (0.0, 0.0, 0.0, 0.0),
        };
        left = left.min(effect_left);
        top = top.min(effect_top);
        right = right.max(effect_right);
        bottom = bottom.max(effect_bottom);
    }
    LayoutRect::new(
        rect.x + left,
        rect.y + top,
        (rect.width + right - left).max(0.0),
        (rect.height + bottom - top).max(0.0),
    )
}

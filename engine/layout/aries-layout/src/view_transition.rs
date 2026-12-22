//! Same-document view transition compositing.
//! <https://drafts.csswg.org/css-view-transitions-1/>
//!
//! The renderer keeps the last presented frame as the "old" capture and the
//! live frame as the "new" capture. While the transition runs, every frame is
//! built from both: the `root` group cross-fades the two documents, and every
//! named group (`view-transition-name`) morphs its old and new images from
//! the old border box to the new one while cross-fading them. The live
//! elements underneath a named group are cut out, as the pseudo-element tree
//! replaces them while the transition is active.

use crate::{
    LayoutRect, PaintBlendMode, PaintBrush, PaintColor, PaintCompositeMode, PaintFillRule,
    PaintFragment, PaintPath, PaintPathElement, PaintPoint, PaintRect, PaintShape, PaintSnapshot,
    PaintTransform2D,
};

/// One `::view-transition-group()` for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewTransitionGroupFrame {
    /// Border box of the captured old element in viewport CSS pixels.
    pub old_rect: Option<LayoutRect>,
    /// Border box of the captured new element in viewport CSS pixels.
    pub new_rect: Option<LayoutRect>,
    /// Eased group progress in `0..=1` (geometry interpolation).
    pub geometry_progress: f32,
    /// Eased opacity of `::view-transition-old()`.
    pub old_opacity: f32,
    /// Eased opacity of `::view-transition-new()`.
    pub new_opacity: f32,
    /// Author transform of `::view-transition-group()`, about its centre.
    pub group_transform: PaintTransform2D,
    /// Author transform of `::view-transition-old()`, about its centre.
    pub old_transform: PaintTransform2D,
    /// Author transform of `::view-transition-new()`, about its centre.
    pub new_transform: PaintTransform2D,
}

/// The whole transition for one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewTransitionFrame {
    pub root_old_opacity: f32,
    pub root_new_opacity: f32,
    /// Author transforms of the root's old and new images about the
    /// viewport centre.
    pub root_old_transform: PaintTransform2D,
    pub root_new_transform: PaintTransform2D,
    pub groups: Vec<ViewTransitionGroupFrame>,
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn interpolate_rect(from: LayoutRect, to: LayoutRect, t: f32) -> LayoutRect {
    LayoutRect::new(
        lerp(from.x, to.x, t),
        lerp(from.y, to.y, t),
        lerp(from.width, to.width, t),
        lerp(from.height, to.height, t),
    )
}

fn usable(rect: LayoutRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

/// Maps `from` onto `to` keeping the image's aspect ratio: the width is
/// matched and the image is top-aligned (the default sizing of
/// `::view-transition-old/new`).
fn image_transform(from: LayoutRect, to: LayoutRect) -> PaintTransform2D {
    let scale = f64::from(to.width / from.width.max(f32::EPSILON));
    PaintTransform2D::translation(to.x, to.y)
        .concatenate(PaintTransform2D::scale(scale, scale))
        .concatenate(PaintTransform2D::translation(-from.x, -from.y))
}

/// `matrix` applied about the centre of `rect`.
fn about_center(matrix: PaintTransform2D, rect: PaintRect) -> PaintTransform2D {
    if matrix == PaintTransform2D::IDENTITY {
        return matrix;
    }
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    PaintTransform2D::translation(cx, cy)
        .concatenate(matrix)
        .concatenate(PaintTransform2D::translation(-cx, -cy))
}

fn rect_elements(rect: PaintRect, clockwise: bool) -> [PaintPathElement; 5] {
    let (x0, y0, x1, y1) = (rect.x, rect.y, rect.x + rect.width, rect.y + rect.height);
    if clockwise {
        [
            PaintPathElement::MoveTo(PaintPoint::new(x0, y0)),
            PaintPathElement::LineTo(PaintPoint::new(x1, y0)),
            PaintPathElement::LineTo(PaintPoint::new(x1, y1)),
            PaintPathElement::LineTo(PaintPoint::new(x0, y1)),
            PaintPathElement::Close,
        ]
    } else {
        [
            PaintPathElement::MoveTo(PaintPoint::new(x0, y0)),
            PaintPathElement::LineTo(PaintPoint::new(x0, y1)),
            PaintPathElement::LineTo(PaintPoint::new(x1, y1)),
            PaintPathElement::LineTo(PaintPoint::new(x1, y0)),
            PaintPathElement::Close,
        ]
    }
}

/// Surface rectangle with holes; the holes use the opposite winding so the
/// non-zero clip rule excludes them.
fn rect_with_holes(outer: PaintRect, holes: &[PaintRect]) -> PaintShape {
    if holes.is_empty() {
        return PaintShape::Rect(outer);
    }
    let mut elements = Vec::with_capacity(5 * (holes.len() + 1));
    elements.extend(rect_elements(outer, true));
    for hole in holes {
        elements.extend(rect_elements(*hole, false));
    }
    PaintShape::Path(PaintPath {
        elements,
        bounds: outer,
    })
}

fn map_rect(transform: PaintTransform2D, rect: LayoutRect) -> PaintRect {
    let a = transform.map_point(PaintPoint::new(rect.x, rect.y));
    let b = transform.map_point(PaintPoint::new(rect.x + rect.width, rect.y + rect.height));
    PaintRect::new(
        a.x.min(b.x),
        a.y.min(b.y),
        (b.x - a.x).abs(),
        (b.y - a.y).abs(),
    )
}

impl PaintSnapshot {
    /// Appends `layer` as one isolated layer with the given opacity and blend.
    /// `clip` and `transform` are in `layer`'s surface coordinates.
    fn append_transition_layer(
        &mut self,
        layer: &PaintSnapshot,
        opacity: f32,
        blend_mode: PaintBlendMode,
        clip: Option<PaintShape>,
        transform: PaintTransform2D,
        paint_canvas: bool,
    ) {
        if opacity <= 0.0 {
            return;
        }
        let surface = PaintRect::new(0.0, 0.0, self.surface.css_width, self.surface.css_height);
        self.push_fragment(PaintFragment::PushLayer {
            opacity: opacity.min(1.0),
            blend_mode,
            composite: PaintCompositeMode::SrcOver,
            clip: PaintShape::Rect(surface),
            transform: PaintTransform2D::IDENTITY,
            filter: None,
        });
        if let Some(clip) = clip.clone() {
            self.push_fragment(PaintFragment::PushClip {
                shape: clip,
                transform,
            });
        }
        let mut copy = layer.clone();
        if !paint_canvas {
            copy.canvas_color = PaintColor::TRANSPARENT;
        }
        self.append_subtree_snapshot(copy, None, transform);
        if clip.is_some() {
            self.push_fragment(PaintFragment::PopLayer);
        }
        self.push_fragment(PaintFragment::PopLayer);
    }
}

/// Builds one transition frame from the old capture and the live frame.
pub fn compose_view_transition_frame(
    old: &PaintSnapshot,
    new: &PaintSnapshot,
    frame: &ViewTransitionFrame,
) -> PaintSnapshot {
    let mut out = new.clone();
    out.fragments.clear();
    out.fonts.clear();
    out.images.clear();
    out.svg_images.clear();
    out.links.clear();
    out.print_canvas_end = 0;

    let surface = PaintRect::new(0.0, 0.0, out.surface.css_width, out.surface.css_height);
    let to_new = new.viewport_to_surface;
    let to_old = old.viewport_to_surface;
    let groups: Vec<ViewTransitionGroupFrame> = frame
        .groups
        .iter()
        .copied()
        .filter(|group| {
            group.old_rect.is_some_and(usable) || group.new_rect.is_some_and(usable)
        })
        .collect();
    let new_holes: Vec<PaintRect> = groups
        .iter()
        .filter_map(|group| group.new_rect.filter(|rect| usable(*rect)))
        .map(|rect| map_rect(to_new, rect))
        .collect();
    let old_holes: Vec<PaintRect> = groups
        .iter()
        .filter_map(|group| group.old_rect.filter(|rect| usable(*rect)))
        .map(|rect| map_rect(to_old, rect))
        .collect();

    // ::view-transition-group(root): old and new documents, cross-faded with
    // plus-lighter so equal pixels stay fully opaque mid-transition.
    if out.canvas_color.alpha > 0.0 {
        out.push_fragment(PaintFragment::Fill {
            fill_rule: PaintFillRule::NonZero,
            shape: PaintShape::Rect(surface),
            brush: PaintBrush::Solid(out.canvas_color),
            transform: PaintTransform2D::IDENTITY,
        });
    }
    out.push_fragment(PaintFragment::PushLayer {
        opacity: 1.0,
        blend_mode: PaintBlendMode::Normal,
        composite: PaintCompositeMode::SrcOver,
        clip: PaintShape::Rect(surface),
        transform: PaintTransform2D::IDENTITY,
        filter: None,
    });
    out.append_transition_layer(
        old,
        frame.root_old_opacity,
        PaintBlendMode::PlusLighter,
        Some(rect_with_holes(
            PaintRect::new(0.0, 0.0, old.surface.css_width, old.surface.css_height),
            &old_holes,
        )),
        about_center(frame.root_old_transform, surface),
        true,
    );
    out.append_transition_layer(
        new,
        frame.root_new_opacity,
        PaintBlendMode::PlusLighter,
        Some(rect_with_holes(surface, &new_holes)),
        about_center(frame.root_new_transform, surface),
        true,
    );
    out.push_fragment(PaintFragment::PopLayer);

    // Named groups paint above the root in document order of their names.
    for group in groups {
        let (from, to) = match (group.old_rect, group.new_rect) {
            (Some(old_rect), Some(new_rect)) if usable(old_rect) && usable(new_rect) => {
                (old_rect, new_rect)
            }
            (Some(old_rect), _) if usable(old_rect) => (old_rect, old_rect),
            (_, Some(new_rect)) => (new_rect, new_rect),
            _ => continue,
        };
        let current = interpolate_rect(from, to, group.geometry_progress.clamp(0.0, 1.0));
        let current_surface = map_rect(to_new, current);
        let group_space = about_center(group.group_transform, current_surface);
        out.push_fragment(PaintFragment::PushLayer {
            opacity: 1.0,
            blend_mode: PaintBlendMode::Normal,
            composite: PaintCompositeMode::SrcOver,
            clip: PaintShape::Rect(surface),
            transform: PaintTransform2D::IDENTITY,
            filter: None,
        });
        if let Some(old_rect) = group.old_rect.filter(|rect| usable(*rect)) {
            let source = map_rect(to_old, old_rect);
            out.append_transition_layer(
                old,
                group.old_opacity,
                PaintBlendMode::PlusLighter,
                Some(PaintShape::Rect(source)),
                group_space
                    .concatenate(about_center(group.old_transform, current_surface))
                    .concatenate(image_transform(source, current_surface)),
                false,
            );
        }
        if let Some(new_rect) = group.new_rect.filter(|rect| usable(*rect)) {
            let source = map_rect(to_new, new_rect);
            out.append_transition_layer(
                new,
                group.new_opacity,
                PaintBlendMode::PlusLighter,
                Some(PaintShape::Rect(source)),
                group_space
                    .concatenate(about_center(group.new_transform, current_surface))
                    .concatenate(image_transform(source, current_surface)),
                false,
            );
        }
        out.push_fragment(PaintFragment::PopLayer);
    }
    out
}

/// CSS `<easing-function>` subset used for view transition timing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewTransitionEasing {
    Linear,
    CubicBezier(f32, f32, f32, f32),
    Steps(u32, bool),
}

impl ViewTransitionEasing {
    pub const EASE: Self = Self::CubicBezier(0.25, 0.1, 0.25, 1.0);

    /// Parses a serialized computed `animation-timing-function`.
    pub fn parse(text: &str) -> Self {
        let text = text.trim();
        match text {
            "linear" => return Self::Linear,
            "ease" => return Self::EASE,
            "ease-in" => return Self::CubicBezier(0.42, 0.0, 1.0, 1.0),
            "ease-out" => return Self::CubicBezier(0.0, 0.0, 0.58, 1.0),
            "ease-in-out" => return Self::CubicBezier(0.42, 0.0, 0.58, 1.0),
            "step-start" => return Self::Steps(1, true),
            "step-end" => return Self::Steps(1, false),
            _ => {}
        }
        let arguments = |prefix: &str| {
            text.strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(')'))
                .map(|inner| inner.split(',').map(str::trim).collect::<Vec<_>>())
        };
        if let Some(values) = arguments("cubic-bezier(") {
            let numbers: Vec<f32> = values.iter().filter_map(|v| v.parse().ok()).collect();
            if numbers.len() == 4 {
                return Self::CubicBezier(numbers[0], numbers[1], numbers[2], numbers[3]);
            }
        }
        if let Some(values) = arguments("steps(") {
            let count = values.first().and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
            let start = values
                .get(1)
                .is_some_and(|v| matches!(*v, "start" | "jump-start"));
            return Self::Steps(count, start);
        }
        Self::EASE
    }

    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::Steps(count, start) => {
                let count = count as f32;
                let step = if start { (t * count).ceil() } else { (t * count).floor() };
                (step / count).clamp(0.0, 1.0)
            }
            Self::CubicBezier(x1, y1, x2, y2) => {
                let bezier = |a: f32, b: f32, s: f32| {
                    let inv = 1.0 - s;
                    3.0 * inv * inv * s * a + 3.0 * inv * s * s * b + s * s * s
                };
                // Solve x(s) = t by bisection; x is monotonic for x1,x2 in [0,1].
                let (mut low, mut high) = (0.0_f32, 1.0_f32);
                for _ in 0..32 {
                    let mid = (low + high) * 0.5;
                    if bezier(x1, x2, mid) < t {
                        low = mid;
                    } else {
                        high = mid;
                    }
                }
                bezier(y1, y2, (low + high) * 0.5)
            }
        }
    }
}

/// Parses a serialized computed `<time>` list item ("0.25s", "300ms").
pub fn parse_css_time_seconds(text: &str) -> Option<f64> {
    let text = text.split(',').next()?.trim();
    if let Some(ms) = text.strip_suffix("ms") {
        return ms.trim().parse::<f64>().ok().map(|value| value / 1000.0);
    }
    text.strip_suffix('s')?.trim().parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_endpoints_are_exact() {
        for easing in [
            ViewTransitionEasing::Linear,
            ViewTransitionEasing::EASE,
            ViewTransitionEasing::parse("cubic-bezier(0.1, 0.7, 1, 0.1)"),
        ] {
            assert!(easing.apply(0.0).abs() < 1e-4);
            assert!((easing.apply(1.0) - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn times_parse() {
        assert_eq!(parse_css_time_seconds("0.25s"), Some(0.25));
        assert_eq!(parse_css_time_seconds("300ms, 1s"), Some(0.3));
    }
}

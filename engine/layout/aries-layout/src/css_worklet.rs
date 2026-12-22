//! Host interface for the CSS Paint API (`paint()`) and the CSS Layout API
//! (`display: layout()`).
//!
//! The layout crate never runs script. A renderer registers one
//! [`CssWorkletHost`] for the process. Paint requests are answered from the
//! host's image cache (a miss starts the worklet and reports `Pending`; the
//! host asks for a repaint when the image is ready). A layout request is a
//! synchronous call: the host runs the worklet's `layout()` on the worklet
//! thread and answers each `child.layoutNextFragment()` /
//! `child.intrinsicSizes()` call back through [`LayoutWorkletChildren`] while
//! the layout pass waits.
//! <https://drafts.css-houdini.org/css-paint-api/>
//! <https://drafts.css-houdini.org/css-layout-api/>

use std::sync::{Arc, RwLock};

use style::properties::{ComputedValues, PropertyDeclarationId, PropertyId};

use crate::LayoutCssImageState;

/// What `registerPaint()` declared for one paint class.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaintWorkletDefinition {
    /// `static get inputProperties()`: native and custom property names.
    pub input_properties: Vec<String>,
    /// `static get inputArguments()`: one syntax string per argument.
    pub input_argument_syntaxes: Vec<String>,
    /// `static get contextOptions().alpha`.
    pub alpha: bool,
}

/// One paint worklet invocation: the image the host must produce.
#[derive(Clone, Debug, PartialEq)]
pub struct PaintWorkletRequest {
    pub name: String,
    /// The concrete object size in CSS pixels.
    pub width: f32,
    pub height: f32,
    pub device_scale_factor: f32,
    /// `(property name, serialized computed value)` for each input property.
    pub properties: Vec<(String, String)>,
    /// The serialized arguments of `paint(name, arg, ...)`.
    pub arguments: Vec<String>,
}

/// What `registerLayout()` declared for one layout class.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutWorkletDefinition {
    pub input_properties: Vec<String>,
    pub child_input_properties: Vec<String>,
    /// Whether the class defines `intrinsicSizes()`.
    pub has_intrinsic_sizes: bool,
}

/// `LayoutConstraints` for the container itself, in logical (inline/block)
/// terms. `None` means the value is not definite.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutWorkletConstraints {
    pub available_inline_size: Option<f32>,
    pub available_block_size: Option<f32>,
    pub fixed_inline_size: Option<f32>,
    pub fixed_block_size: Option<f32>,
    pub percentage_inline_size: Option<f32>,
    pub percentage_block_size: Option<f32>,
}

/// `[inline-start, inline-end, block-start, block-end]` in CSS pixels.
pub type LayoutWorkletEdgeSizes = [f32; 4];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutWorkletRequest {
    pub name: String,
    pub constraints: LayoutWorkletConstraints,
    pub border: LayoutWorkletEdgeSizes,
    pub padding: LayoutWorkletEdgeSizes,
    pub scrollbar: LayoutWorkletEdgeSizes,
    /// Input properties of the container.
    pub properties: Vec<(String, String)>,
    /// Child input properties, one list per in-flow child.
    pub child_properties: Vec<Vec<(String, String)>>,
}

/// A child's constraints for `layoutNextFragment(constraints)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutWorkletChildConstraints {
    pub available_inline_size: Option<f32>,
    pub available_block_size: Option<f32>,
    pub fixed_inline_size: Option<f32>,
    pub fixed_block_size: Option<f32>,
    pub percentage_inline_size: Option<f32>,
    pub percentage_block_size: Option<f32>,
}

/// The fragment a child produced for a set of constraints.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutWorkletChildFragment {
    pub inline_size: f32,
    pub block_size: f32,
    /// First baseline from the block-start edge, if the child has one.
    pub baseline: Option<f32>,
}

/// `IntrinsicSizes`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutWorkletIntrinsicSizes {
    pub min_content_size: f32,
    pub max_content_size: f32,
}

/// Where the worklet put one child fragment it was given earlier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutWorkletPlacement {
    /// The child the fragment belongs to.
    pub child_index: usize,
    /// The constraints the fragment was produced with. The final layout of
    /// the child is performed with the fragment's size again.
    pub inline_offset: f32,
    pub block_offset: f32,
    pub inline_size: f32,
    pub block_size: f32,
}

/// The worklet's `FragmentResult`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutWorkletResult {
    pub inline_size: f32,
    pub block_size: f32,
    pub placements: Vec<LayoutWorkletPlacement>,
    pub baseline: Option<f32>,
}

/// The layout engine's side of a running layout worklet. The host calls these
/// while the layout pass is blocked on [`CssWorkletHost::run_layout`].
pub trait LayoutWorkletChildren {
    /// `child.layoutNextFragment(constraints)` for the `index`-th in-flow child.
    fn layout_child(
        &mut self,
        index: usize,
        constraints: &LayoutWorkletChildConstraints,
    ) -> LayoutWorkletChildFragment;

    /// `child.intrinsicSizes()` for the `index`-th in-flow child.
    fn child_intrinsic_sizes(&mut self, index: usize) -> LayoutWorkletIntrinsicSizes;
}

/// The pixels a paint worklet produced.
#[derive(Clone, Debug)]
pub enum PaintWorkletImage {
    /// The worklet has not finished; the host repaints when it does.
    Pending,
    /// The class is not registered or its `paint()` threw.
    Failed,
    /// Straight-alpha RGBA8, `device_scale_factor` times the CSS size.
    Ready(Arc<aries_image::RgbaImage>),
}

/// Implemented by the renderer; see the module documentation.
pub trait CssWorkletHost: Send + Sync {
    fn paint_definition(&self, name: &str) -> Option<PaintWorkletDefinition>;
    fn paint_image(&self, request: &PaintWorkletRequest) -> PaintWorkletImage;
    fn layout_definition(&self, name: &str) -> Option<LayoutWorkletDefinition>;
    /// The union of `childInputProperties` over every registered layout class.
    /// A change of any of these on any element can change an ancestor's
    /// worklet layout, so it must not take the paint-only update path.
    fn layout_child_input_properties(&self) -> Vec<String> {
        Vec::new()
    }
    /// Runs `layout()`. `None` means the worklet is gone, threw, or timed out;
    /// the box then falls back to `flow-root` layout.
    fn run_layout(
        &self,
        request: &LayoutWorkletRequest,
        children: &mut dyn LayoutWorkletChildren,
    ) -> Option<LayoutWorkletResult>;
    /// Runs `intrinsicSizes()`.
    fn run_intrinsic_sizes(
        &self,
        request: &LayoutWorkletRequest,
        children: &mut dyn LayoutWorkletChildren,
    ) -> Option<LayoutWorkletIntrinsicSizes>;
}

static HOST: RwLock<Option<Arc<dyn CssWorkletHost>>> = RwLock::new(None);

/// Installs (or removes) the process-wide worklet host.
pub fn set_css_worklet_host(host: Option<Arc<dyn CssWorkletHost>>) {
    if let Ok(mut slot) = HOST.write() {
        *slot = host;
    }
}

pub(crate) fn css_worklet_host() -> Option<Arc<dyn CssWorkletHost>> {
    HOST.read().ok().and_then(|slot| slot.clone())
}

/// The serialized computed value of one property for a worklet's
/// `StylePropertyMapReadOnly`. A shorthand is expanded: its value is its
/// longhands' computed values in order, separated by spaces. Unknown names
/// give an empty string, which the worklet's map reports as an unset property.
pub(crate) fn computed_property_string(computed: &ComputedValues, name: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(name) else {
        return String::new();
    };
    match id.as_shorthand() {
        Err(declaration) => computed.computed_value_to_string(declaration),
        Ok(shorthand) => shorthand
            .longhands()
            .map(|longhand| computed.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)))
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

pub(crate) fn input_property_values(
    computed: &ComputedValues,
    names: &[String],
) -> Vec<(String, String)> {
    names
        .iter()
        .map(|name| (name.clone(), computed_property_string(computed, name)))
        .collect()
}

/// The `layout(<name>)` worklet a computed style selects, if any.
pub(crate) fn layout_worklet_name(computed: &ComputedValues) -> Option<String> {
    computed.clone_display().layout_worklet_name()
}

/// Builds the request for one `paint()` image and asks the host for it.
pub(crate) fn paint_image_state(
    computed: &ComputedValues,
    worklet: &style::values::generics::image::PaintWorklet,
    width: f32,
    height: f32,
    device_scale_factor: f32,
) -> LayoutCssImageState {
    let Some(host) = css_worklet_host() else {
        return LayoutCssImageState::Failed;
    };
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
        return LayoutCssImageState::Failed;
    }
    let name = worklet.name.to_string();
    let Some(definition) = host.paint_definition(&name) else {
        // Not registered (yet). The host repaints when a class registers.
        return LayoutCssImageState::Pending;
    };
    let arguments = worklet
        .arguments
        .iter()
        .map(|argument| argument.css_text().to_owned())
        .collect();
    let request = PaintWorkletRequest {
        name,
        width,
        height,
        device_scale_factor: if device_scale_factor.is_finite() && device_scale_factor > 0.0 {
            device_scale_factor
        } else {
            1.0
        },
        properties: input_property_values(computed, &definition.input_properties),
        arguments,
    };
    match host.paint_image(&request) {
        PaintWorkletImage::Pending => LayoutCssImageState::Pending,
        PaintWorkletImage::Failed => LayoutCssImageState::Failed,
        PaintWorkletImage::Ready(image) => LayoutCssImageState::Ready(crate::LayoutImageResource {
            intrinsic_width: width,
            intrinsic_height: height,
            content: crate::LayoutImageContent::Raster(image),
        }),
    }
}

fn paint_worklet_names(computed: &ComputedValues) -> Vec<String> {
    use style::values::generics::image::GenericImage;

    computed
        .get_background()
        .background_image
        .0
        .iter()
        .chain(computed.get_svg().mask_image.0.iter())
        .chain(std::iter::once(&computed.get_border().border_image_source))
        .filter_map(|image| match image {
            GenericImage::PaintWorklet(worklet) => Some(worklet.name.to_string()),
            _ => None,
        })
        .collect()
}

/// Whether every value a worklet reads is equal in `old` and `new`. A style
/// update where this is `false` must rebuild layout and repaint: a changed
/// custom property is how a page animates `paint()` and `layout()` output
/// (<https://drafts.css-houdini.org/css-paint-api/#paint-invalidation>).
pub(crate) fn worklet_inputs_unchanged(old: &ComputedValues, new: &ComputedValues) -> bool {
    let Some(host) = css_worklet_host() else {
        return true;
    };
    let same = |names: &[String]| {
        input_property_values(old, names) == input_property_values(new, names)
    };
    let mut paint_names = paint_worklet_names(old);
    paint_names.extend(paint_worklet_names(new));
    paint_names.sort();
    paint_names.dedup();
    for name in &paint_names {
        if let Some(definition) = host.paint_definition(name)
            && !same(&definition.input_properties)
        {
            return false;
        }
    }
    for computed in [old, new] {
        if let Some(name) = layout_worklet_name(computed)
            && let Some(definition) = host.layout_definition(&name)
            && !same(&definition.input_properties)
        {
            return false;
        }
    }
    let child_properties = host.layout_child_input_properties();
    child_properties.is_empty() || same(&child_properties)
}

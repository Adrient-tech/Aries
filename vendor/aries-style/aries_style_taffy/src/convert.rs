//! Conversion functions from AriesStyle computed style types to Taffy equivalents

/// Private module of type aliases so we can refer to aries_style types with nicer names
pub(crate) mod aries_style {
    pub(crate) use style::Atom;
    pub(crate) use style::logical_geometry::WritingMode;
    pub(crate) use style::properties::ComputedValues;
    pub(crate) use style::properties::generated::longhands::box_sizing::computed_value::T as BoxSizing;
    pub(crate) use style::properties::generated::longhands::direction::computed_value::T as Direction;
    pub(crate) use style::properties::longhands::aspect_ratio::computed_value::T as AspectRatio;
    pub(crate) use style::properties::longhands::position::computed_value::T as Position;
    pub(crate) use style::values::computed::CSSPixelLength;
    pub(crate) use style::values::computed::length_percentage::CalcLengthPercentage;
    pub(crate) use style::values::computed::length_percentage::Unpacked as UnpackedLengthPercentage;
    pub(crate) use style::values::computed::{
        BorderSideWidth, Contain, LengthPercentage, Percentage,
    };
    pub(crate) use style::values::generics::NonNegative;
    pub(crate) use style::values::generics::length::{
        GenericLengthPercentageOrNormal, GenericMargin, GenericMaxSize, GenericSize,
    };
    pub(crate) use style::values::generics::position::{Inset as GenericInset, PreferredRatio};
    pub(crate) use style::values::specified::align::{AlignFlags, ContentDistribution};
    pub(crate) use style::values::specified::border::BorderStyle;
    pub(crate) use style::values::specified::box_::{
        Display, DisplayInside, DisplayOutside, Overflow,
    };
    pub(crate) use style::values::specified::position::GridTemplateAreas;
    pub(crate) use style::values::specified::position::NamedArea;
    pub(crate) use style_atoms::atom;
    pub(crate) type MarginVal = GenericMargin<LengthPercentage>;
    pub(crate) type InsetVal = GenericInset<Percentage, LengthPercentage>;
    pub(crate) type Size = GenericSize<NonNegative<LengthPercentage>>;
    pub(crate) type MaxSize = GenericMaxSize<NonNegative<LengthPercentage>>;

    pub(crate) type Gap = GenericLengthPercentageOrNormal<NonNegative<LengthPercentage>>;

    #[cfg(feature = "floats")]
    pub(crate) use style::values::computed::{Clear, Float};

    #[cfg(feature = "flexbox")]
    pub(crate) use style::{
        computed_values::{flex_direction::T as FlexDirection, flex_wrap::T as FlexWrap},
        values::generics::flex::GenericFlexBasis,
    };
    #[cfg(feature = "flexbox")]
    pub(crate) type FlexBasis = GenericFlexBasis<Size>;

    #[cfg(feature = "block")]
    pub(crate) use style::values::computed::text::TextAlign;
    #[cfg(feature = "block")]
    pub(crate) use style::values::computed::{AlignmentBaseline, BaselineShift};
    #[cfg(feature = "block")]
    pub(crate) use style::values::generics::box_::BaselineShiftKeyword;
    #[cfg(feature = "grid")]
    pub(crate) use style::{
        computed_values::grid_auto_flow::T as GridAutoFlow,
        values::{
            computed::{GridLine, GridTemplateComponent, ImplicitGridTracks},
            generics::grid::{RepeatCount, TrackBreadth, TrackListValue, TrackSize},
            specified::GenericGridTemplateComponent,
        },
    };
}

use aries_style::Atom;
use taffy::CompactLength;
use taffy::style_helpers::*;

#[inline]
#[cfg(any(feature = "flexbox", feature = "grid"))]
pub(crate) fn saturating_i16(input: i32) -> i16 {
    input.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

#[inline]
#[cfg(any(feature = "flexbox", feature = "grid"))]
/// Clamps unsigned counts to the nonnegative i16 range.
pub(crate) fn saturating_u16<T: Ord + From<u16> + TryInto<i32>>(input: T) -> u16 {
    let input = input.max(u16::MIN.into()).try_into().unwrap_or(i32::MAX);
    saturating_i16(input) as u16
}

#[inline]
pub fn length_percentage(val: &aries_style::LengthPercentage) -> taffy::LengthPercentage {
    match val.unpack() {
        aries_style::UnpackedLengthPercentage::Calc(calc_ptr) => {
            let val =
                CompactLength::calc(calc_ptr as *const aries_style::CalcLengthPercentage as *const ());
            // SAFETY: calc is a valid value for LengthPercentage
            unsafe { taffy::LengthPercentage::from_raw(val) }
        }
        aries_style::UnpackedLengthPercentage::Length(len) => length(len.px()),
        aries_style::UnpackedLengthPercentage::Percentage(percentage) => percent(percentage.0),
    }
}

#[inline]
pub fn dimension(val: &aries_style::Size) -> taffy::Dimension {
    match val {
        aries_style::Size::LengthPercentage(val) => length_percentage(&val.0).into(),
        aries_style::Size::Auto => taffy::Dimension::AUTO,

        aries_style::Size::MaxContent => taffy::Dimension::max_content(),
        aries_style::Size::MinContent => taffy::Dimension::min_content(),
        aries_style::Size::FitContent => taffy::Dimension::fit_content(),
        aries_style::Size::FitContentFunction(val) => match val.0.unpack() {
            aries_style::UnpackedLengthPercentage::Length(len) => {
                taffy::Dimension::fit_content_px(len.px())
            }
            aries_style::UnpackedLengthPercentage::Percentage(percentage) => {
                taffy::Dimension::fit_content_percent(percentage.0)
            }
            aries_style::UnpackedLengthPercentage::Calc(calc_ptr) => taffy::Dimension::fit_content_calc(
                calc_ptr as *const aries_style::CalcLengthPercentage as *const (),
            ),
        },

        aries_style::Size::Stretch => taffy::Dimension::stretch(),
        aries_style::Size::WebkitFillAvailable => taffy::Dimension::stretch(),

        // Anchor positioning will be flagged off for time being
        aries_style::Size::AnchorSizeFunction(_) | aries_style::Size::AnchorContainingCalcFunction(_) => taffy::Dimension::AUTO,
    }
}

#[inline]
pub fn min_size(val: &aries_style::Size) -> taffy::LengthPercentageAuto {
    match val {
        aries_style::Size::LengthPercentage(val) => length_percentage(&val.0).into(),
        aries_style::Size::Auto => taffy::LengthPercentageAuto::AUTO,

        // Sizing keywords are not supported for min/max size properties in Taffy
        aries_style::Size::MaxContent => taffy::LengthPercentageAuto::AUTO,
        aries_style::Size::MinContent => taffy::LengthPercentageAuto::AUTO,
        aries_style::Size::FitContent => taffy::LengthPercentageAuto::AUTO,
        aries_style::Size::FitContentFunction(_) => taffy::LengthPercentageAuto::AUTO,
        aries_style::Size::Stretch => taffy::LengthPercentageAuto::AUTO,
        aries_style::Size::WebkitFillAvailable => taffy::LengthPercentageAuto::AUTO,

        // Anchor positioning will be flagged off for time being
        aries_style::Size::AnchorSizeFunction(_) | aries_style::Size::AnchorContainingCalcFunction(_) => taffy::LengthPercentageAuto::AUTO,
    }
}

#[inline]
pub fn max_size(val: &aries_style::MaxSize) -> taffy::LengthPercentageAuto {
    match val {
        aries_style::MaxSize::LengthPercentage(val) => length_percentage(&val.0).into(),
        aries_style::MaxSize::None => taffy::LengthPercentageAuto::AUTO,

        // Sizing keywords are not supported for min/max size properties in Taffy
        aries_style::MaxSize::MaxContent => taffy::LengthPercentageAuto::AUTO,
        aries_style::MaxSize::MinContent => taffy::LengthPercentageAuto::AUTO,
        aries_style::MaxSize::FitContent => taffy::LengthPercentageAuto::AUTO,
        aries_style::MaxSize::FitContentFunction(_) => taffy::LengthPercentageAuto::AUTO,
        aries_style::MaxSize::Stretch => taffy::LengthPercentageAuto::AUTO,
        aries_style::MaxSize::WebkitFillAvailable => taffy::LengthPercentageAuto::AUTO,

        // Anchor positioning will be flagged off for time being
        aries_style::MaxSize::AnchorSizeFunction(_) | aries_style::MaxSize::AnchorContainingCalcFunction(_) => taffy::LengthPercentageAuto::AUTO,
    }
}

#[inline]
pub fn margin(val: &aries_style::MarginVal) -> taffy::LengthPercentageAuto {
    match val {
        aries_style::MarginVal::Auto => taffy::LengthPercentageAuto::AUTO,
        aries_style::MarginVal::LengthPercentage(val) => length_percentage(val).into(),

        // Anchor positioning will be flagged off for time being
        aries_style::MarginVal::AnchorSizeFunction(_) | aries_style::MarginVal::AnchorContainingCalcFunction(_) => taffy::style_helpers::zero(),
    }
}

#[inline]
pub fn border(
    width: &aries_style::BorderSideWidth,
    style: aries_style::BorderStyle,
) -> taffy::LengthPercentage {
    if style.none_or_hidden() {
        return taffy::style_helpers::zero();
    }
    taffy::style_helpers::length(width.0.to_f32_px())
}

#[inline]
pub fn inset(val: &aries_style::InsetVal) -> taffy::LengthPercentageAuto {
    match val {
        aries_style::InsetVal::Auto => taffy::LengthPercentageAuto::AUTO,
        aries_style::InsetVal::LengthPercentage(val) => length_percentage(val).into(),

        // Anchor positioning will be flagged off for time being
        // Anchor-dependent insets are resolved after the anchor box is
        // laid out (see the layout crate's anchor pass). Until then the
        // inset behaves as `auto`.
        aries_style::InsetVal::AnchorSizeFunction(_)
        | aries_style::InsetVal::AnchorFunction(_)
        | aries_style::InsetVal::AnchorContainingCalcFunction(_) => taffy::LengthPercentageAuto::AUTO,
    }
}

#[inline]
pub fn button_input_display(input: aries_style::Display) -> aries_style::Display {
    match input.outside() {
        aries_style::DisplayOutside::None => input,
        aries_style::DisplayOutside::Inline => aries_style::Display::InlineBlock,
        _ => aries_style::Display::Block,
    }
}

#[inline]
pub fn is_block(input: aries_style::Display) -> bool {
    self::display(input) == taffy::Display::Block
}

#[inline]
pub fn is_table(input: aries_style::Display) -> bool {
    matches!(input.inside(), aries_style::DisplayInside::Table)
}

#[inline]
pub fn display(input: aries_style::Display) -> taffy::Display {
    let mut display = match input.inside() {
        aries_style::DisplayInside::None => taffy::Display::None,
        #[cfg(feature = "flexbox")]
        aries_style::DisplayInside::Flex => taffy::Display::Flex,
        #[cfg(feature = "grid")]
        aries_style::DisplayInside::Grid => taffy::Display::Grid,
        #[cfg(feature = "grid")]
        aries_style::DisplayInside::GridLanes => taffy::Display::Grid,
        #[cfg(feature = "block")]
        aries_style::DisplayInside::Flow => taffy::Display::Block,
        #[cfg(feature = "block")]
        aries_style::DisplayInside::FlowRoot => taffy::Display::FlowRoot,
        #[cfg(feature = "block")]
        aries_style::DisplayInside::TableCell => taffy::Display::Block,
        // TODO: Support display:contents in Taffy
        // TODO: Support table layout in Taffy
        #[cfg(feature = "grid")]
        aries_style::DisplayInside::Table => taffy::Display::Grid,
        _ => {
            // println!("FALLBACK {:?} {:?}", input.inside(), input.outside());
            taffy::Display::DEFAULT
        }
    };

    match input.outside() {
        // This is probably redundant as I suspect display.inside() is always None
        // when display.outside() is None.
        aries_style::DisplayOutside::None => display = taffy::Display::None,

        // TODO: Support flow and table layout
        aries_style::DisplayOutside::Inline => {}
        aries_style::DisplayOutside::Block => {}
        aries_style::DisplayOutside::TableCaption => {}
        aries_style::DisplayOutside::InternalTable => {}
    };

    display
}

#[inline]
pub fn box_generation_mode(input: aries_style::Display) -> taffy::BoxGenerationMode {
    match input.inside() {
        aries_style::DisplayInside::None => taffy::BoxGenerationMode::None,
        // aries_style::DisplayInside::Contents => display = taffy::BoxGenerationMode::Contents,
        _ => taffy::BoxGenerationMode::Normal,
    }
}

#[inline]
pub fn box_sizing(input: aries_style::BoxSizing) -> taffy::BoxSizing {
    match input {
        aries_style::BoxSizing::BorderBox => taffy::BoxSizing::BorderBox,
        aries_style::BoxSizing::ContentBox => taffy::BoxSizing::ContentBox,
    }
}

/// Convert the inset properties to a Taffy `Rect`. Insets have no effect on
/// `position: static` boxes, so they are reported as `auto` in that case.
#[inline]
/// Resolve a `calc()` length-percentage (as stored in a [`taffy::LengthPercentage`] created by
/// [`length_percentage`]) against `parent_size`
pub fn resolve_calc_value(calc_ptr: *const (), parent_size: f32) -> f32 {
    let calc = unsafe { &*(calc_ptr as *const aries_style::CalcLengthPercentage) };
    calc.resolve(aries_style::CSSPixelLength::new(parent_size)).px()
}

pub fn inset_rect(style: &aries_style::ComputedValues) -> taffy::Rect<taffy::LengthPercentageAuto> {
    if style.get_box().position == aries_style::Position::Static {
        return taffy::Rect::auto();
    }
    let pos = style.get_position();
    taffy::Rect {
        left: self::inset(&pos.left),
        right: self::inset(&pos.right),
        top: self::inset(&pos.top),
        bottom: self::inset(&pos.bottom),
    }
}

pub fn position(input: aries_style::Position) -> taffy::Position {
    match input {
        aries_style::Position::Static => taffy::Position::Static,
        aries_style::Position::Relative => taffy::Position::Relative,
        aries_style::Position::Absolute => taffy::Position::Absolute,
        aries_style::Position::Fixed => taffy::Position::Fixed,
        aries_style::Position::Sticky => taffy::Position::Sticky,
    }
}

/// Whether a style establishes a containing block for `position: fixed` (and therefore also
/// `position: absolute`) descendants, independently of its `position` value.
///
/// <https://developer.mozilla.org/en-US/docs/Web/CSS/CSS_positioned_layout/Containing_block#identifying_the_containing_block>
pub fn establishes_fixed_containing_block(style: &aries_style::ComputedValues) -> bool {
    use style::values::computed::{Perspective, Rotate, Scale, Translate};
    use style::values::specified::box_::{Contain, ContainerType, WillChangeBits};

    let box_style = style.get_box();
    if !box_style.transform.0.is_empty()
        || !matches!(box_style.translate, Translate::None)
        || !matches!(box_style.rotate, Rotate::None)
        || !matches!(box_style.scale, Scale::None)
        || !matches!(box_style.perspective, Perspective::None)
    {
        return true;
    }
    if box_style.will_change.bits.intersects(
        WillChangeBits::TRANSFORM
            | WillChangeBits::PERSPECTIVE
            | WillChangeBits::FIXPOS_CB_NON_SVG
            | WillChangeBits::CONTAIN,
    ) {
        return true;
    }
    if box_style
        .contain
        .intersects(Contain::LAYOUT | Contain::PAINT)
    {
        return true;
    }
    if box_style
        .container_type
        .intersects(ContainerType::SIZE | ContainerType::INLINE_SIZE)
    {
        return true;
    }

    let effects = style.get_effects();
    !effects.filter.0.is_empty() || !effects.backdrop_filter.0.is_empty()
}

/// Whether a style establishes a containing block for `position: absolute` descendants even
/// when it is not positioned (e.g. `will-change: position`).
///
/// <https://drafts.csswg.org/css-will-change/#will-change>
pub fn establishes_absolute_containing_block(style: &aries_style::ComputedValues) -> bool {
    use style::values::specified::box_::WillChangeBits;

    style
        .get_box()
        .will_change
        .bits
        .intersects(WillChangeBits::POSITION)
}

/// Which out-of-flow positions a style establishes a containing block for.
///
/// Positioned (non-`static`) elements are containing blocks for `absolute` boxes; elements that
/// establish a fixed containing block (transforms, filters, `will-change`, `contain`, ...) are
/// containing blocks for both `absolute` and `fixed` boxes.
pub fn containing_block_claims(style: &aries_style::ComputedValues) -> taffy::ContainingBlockClaims {
    let is_positioned = style.get_box().position != aries_style::Position::Static;
    let fixed = establishes_fixed_containing_block(style);
    taffy::ContainingBlockClaims {
        absolute: is_positioned || fixed || establishes_absolute_containing_block(style),
        fixed,
    }
}

/// [`containing_block_claims`] for a non-atomic inline box, to which transforms and containment
/// do not apply.
pub fn inline_containing_block_claims(
    style: &aries_style::ComputedValues,
) -> taffy::ContainingBlockClaims {
    use style::values::specified::box_::WillChangeBits;

    let box_style = style.get_box();
    let effects = style.get_effects();
    let fixed = !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
        || box_style
            .will_change
            .bits
            .intersects(WillChangeBits::FIXPOS_CB_NON_SVG);
    taffy::ContainingBlockClaims {
        absolute: box_style.position != aries_style::Position::Static
            || fixed
            || establishes_absolute_containing_block(style),
        fixed,
    }
}

#[inline]
pub fn overflow(input: aries_style::Overflow) -> taffy::Overflow {
    match input {
        aries_style::Overflow::Visible => taffy::Overflow::Visible,
        aries_style::Overflow::Clip => taffy::Overflow::Clip,
        aries_style::Overflow::Hidden => taffy::Overflow::Hidden,
        aries_style::Overflow::Scroll => taffy::Overflow::Scroll,
        // TODO: Support Overflow::Auto in Taffy
        aries_style::Overflow::Auto => taffy::Overflow::Scroll,
    }
}

#[inline]
pub fn contain(input: aries_style::Contain, display: aries_style::Display) -> taffy::Contain {
    // Layout and paint containment do not apply to non-atomic inline-level boxes
    // (https://drafts.csswg.org/css-contain-1/#containment-layout)
    if display.outside() == aries_style::DisplayOutside::Inline
        && display.inside() == aries_style::DisplayInside::Flow
    {
        return taffy::Contain::NONE;
    }
    let mut result = taffy::Contain::NONE;
    if input.contains(aries_style::Contain::LAYOUT) {
        result |= taffy::Contain::LAYOUT;
    }
    if input.contains(aries_style::Contain::PAINT) {
        result |= taffy::Contain::PAINT;
    }
    result
}

#[inline]
pub fn direction(input: aries_style::Direction) -> taffy::Direction {
    match input {
        aries_style::Direction::Ltr => taffy::Direction::Ltr,
        aries_style::Direction::Rtl => taffy::Direction::Rtl,
    }
}

#[inline]
pub fn aspect_ratio(input: aries_style::AspectRatio) -> Option<f32> {
    match input.ratio {
        // A degenerate ratio (either side zero) behaves as `auto`:
        // <https://drafts.csswg.org/css-sizing-4/#aspect-ratio>
        aries_style::PreferredRatio::Ratio(val) if !val.is_degenerate() => Some(val.0.0 / val.1.0),
        _ => None,
    }
}

/// Convert `align-content`/`justify-content` for a container with the given `display`.
///
/// In a block container the whole in-flow content is a single alignment subject, and positional
/// keywords default to `safe` overflow alignment, only opted out of by an explicit `unsafe`
/// (<https://github.com/w3c/csswg-drafts/issues/10154>).
#[inline]
pub fn content_alignment(
    input: aries_style::ContentDistribution,
    display: aries_style::Display,
) -> taffy::AlignContent {
    let primary = input.primary();
    let mut align = match primary.value() {
        aries_style::AlignFlags::NORMAL => return taffy::AlignContent::NORMAL,
        aries_style::AlignFlags::AUTO => return taffy::AlignContent::NORMAL,
        aries_style::AlignFlags::START => taffy::AlignContent::START,
        aries_style::AlignFlags::END => taffy::AlignContent::END,
        aries_style::AlignFlags::LEFT => taffy::AlignContent::START,
        aries_style::AlignFlags::RIGHT => taffy::AlignContent::END,
        aries_style::AlignFlags::FLEX_START => taffy::AlignContent::FLEX_START,
        aries_style::AlignFlags::STRETCH => taffy::AlignContent::STRETCH,
        aries_style::AlignFlags::FLEX_END => taffy::AlignContent::FLEX_END,
        aries_style::AlignFlags::CENTER => taffy::AlignContent::CENTER,
        aries_style::AlignFlags::SPACE_BETWEEN => taffy::AlignContent::SPACE_BETWEEN,
        aries_style::AlignFlags::SPACE_AROUND => taffy::AlignContent::SPACE_AROUND,
        aries_style::AlignFlags::SPACE_EVENLY => taffy::AlignContent::SPACE_EVENLY,
        // Baseline content-alignment is not supported: it falls back to start/end
        // (<https://www.w3.org/TR/css-align-3/#baseline-align-self>)
        aries_style::AlignFlags::BASELINE => taffy::AlignContent::START,
        aries_style::AlignFlags::LAST_BASELINE => taffy::AlignContent::END,
        // Should never be hit. But no real reason to panic here.
        _ => return taffy::AlignContent::NORMAL,
    };
    let is_block_container = matches!(
        display.inside(),
        aries_style::DisplayInside::Flow
            | aries_style::DisplayInside::FlowRoot
            | aries_style::DisplayInside::TableCell
    );
    let safe = primary.flags().contains(aries_style::AlignFlags::SAFE)
        || (is_block_container && !primary.flags().contains(aries_style::AlignFlags::UNSAFE));
    if safe {
        align.safety = taffy::AlignmentSafety::Safe;
    }
    align
}

/// The `align-content` value that a table cell's `vertical-align` is equivalent to when the
/// cell's own `align-content` is `normal`: `top`, `middle` and `bottom` behave as
/// `safe start`, `safe center` and `safe end` respectively
/// (<https://drafts.csswg.org/css-align-3/#distribution-block>). Baseline alignment is left
/// to the table's row layout.
#[cfg(feature = "block")]
#[inline]
pub fn table_cell_vertical_align(style: &aries_style::ComputedValues) -> Option<taffy::AlignContent> {
    let box_styles = style.get_box();
    let mut align = match (
        box_styles.clone_alignment_baseline(),
        box_styles.clone_baseline_shift(),
    ) {
        (_, aries_style::BaselineShift::Keyword(aries_style::BaselineShiftKeyword::Top)) => {
            taffy::AlignContent::START
        }
        (_, aries_style::BaselineShift::Keyword(aries_style::BaselineShiftKeyword::Bottom)) => {
            taffy::AlignContent::END
        }
        (aries_style::AlignmentBaseline::Middle, _) => taffy::AlignContent::CENTER,
        _ => return None,
    };
    align.safety = taffy::AlignmentSafety::Safe;
    Some(align)
}

/// Convert `justify-content`, resolving the physical `left`/`right` keywords against the
/// container's flex main axis and text direction. `left`/`right` behave as `start` when the
/// main axis is not the inline axis (<https://www.w3.org/TR/css-align-3/#positional-values>).
#[inline]
pub fn justify_content(
    input: aries_style::ContentDistribution,
    flex_direction: aries_style::FlexDirection,
    direction: aries_style::Direction,
    display: aries_style::Display,
) -> taffy::AlignContent {
    let is_row = matches!(
        flex_direction,
        aries_style::FlexDirection::Row | aries_style::FlexDirection::RowReverse
    );
    let is_rtl = matches!(direction, aries_style::Direction::Rtl);
    justify_content_in(input, is_row.then_some(is_rtl), display)
}

/// Convert `justify-content`. `left_is_end` is how the physical `left` keyword resolves when the
/// main axis is parallel to the left/right axis; `None` makes `left`/`right` behave as `start`.
#[inline]
pub fn justify_content_in(
    input: aries_style::ContentDistribution,
    left_is_end: Option<bool>,
    display: aries_style::Display,
) -> taffy::AlignContent {
    let primary = input.primary();
    let is_right = match primary.value() {
        aries_style::AlignFlags::LEFT => false,
        aries_style::AlignFlags::RIGHT => true,
        _ => return self::content_alignment(input, display),
    };
    let mut align = match left_is_end {
        Some(left_is_end) if is_right != left_is_end => taffy::AlignContent::END,
        _ => taffy::AlignContent::START,
    };
    if primary.flags().contains(aries_style::AlignFlags::SAFE) {
        align.safety = taffy::AlignmentSafety::Safe;
    }
    align
}

/// Convert item alignment values (`align-items`/`align-self`/`justify-items`/`justify-self`),
/// resolving the physical `left`/`right` keywords against `is_horiz_rtl`: whether the axis being
/// aligned is a horizontal axis with right-to-left text direction. Pass `false` for the vertical
/// axis (<https://www.w3.org/TR/css-align-3/#positional-values>).
///
/// `auto` maps to `None` (for the `*-self` properties Taffy then defers to the container's
/// `*-items` value). `normal` maps to Taffy's `NORMAL` keyword, which Taffy resolves according
/// to the layout mode of the box being aligned.
#[inline]
pub fn item_alignment(input: aries_style::AlignFlags, is_horiz_rtl: bool) -> Option<taffy::AlignItems> {
    let mut align = match input.value() {
        aries_style::AlignFlags::AUTO => return None,
        aries_style::AlignFlags::NORMAL => return Some(taffy::AlignItems::NORMAL),
        aries_style::AlignFlags::STRETCH => taffy::AlignItems::STRETCH,
        aries_style::AlignFlags::FLEX_START => taffy::AlignItems::FLEX_START,
        aries_style::AlignFlags::FLEX_END => taffy::AlignItems::FLEX_END,
        aries_style::AlignFlags::SELF_START => taffy::AlignItems::SELF_START,
        aries_style::AlignFlags::SELF_END => taffy::AlignItems::SELF_END,
        aries_style::AlignFlags::START => taffy::AlignItems::START,
        aries_style::AlignFlags::END => taffy::AlignItems::END,
        aries_style::AlignFlags::LEFT if is_horiz_rtl => taffy::AlignItems::END,
        aries_style::AlignFlags::LEFT => taffy::AlignItems::START,
        aries_style::AlignFlags::RIGHT if is_horiz_rtl => taffy::AlignItems::START,
        aries_style::AlignFlags::RIGHT => taffy::AlignItems::END,
        aries_style::AlignFlags::CENTER => taffy::AlignItems::CENTER,
        aries_style::AlignFlags::BASELINE => taffy::AlignItems::BASELINE,
        // Taffy does not support last-baseline alignment, so map it to its
        // fallback alignment of `self-end` (https://www.w3.org/TR/css-align-3/#baseline-values)
        aries_style::AlignFlags::LAST_BASELINE => taffy::AlignItems::END,
        // Should never be hit. But no real reason to panic here.
        _ => return None,
    };
    if input.flags().contains(aries_style::AlignFlags::SAFE) {
        align.safety = taffy::AlignmentSafety::Safe;
    } else if input.flags().contains(aries_style::AlignFlags::UNSAFE) {
        align.safety = taffy::AlignmentSafety::Unsafe;
    }
    Some(align)
}

/// Convert the `align-self`/`justify-self` value of an absolutely positioned box. This only
/// differs from [`item_alignment`] in its handling of the physical `left`/`right` keywords.
///
/// `is_inline_axis` is whether the property aligns the box in its inline (horizontal) axis.
/// The physical `left`/`right` keywords behave as `start` in the block axis.
///
/// `is_item_rtl` is whether the box's own `direction` is `rtl`. Taffy resolves alignment
/// relative to the *containing block's* direction, which is not known here, so the physical
/// `left`/`right` keywords are expressed in terms of the box's own direction as
/// `self-start`/`self-end` (which Taffy resolves against the containing block's direction).
#[inline]
pub fn oof_item_alignment(
    input: aries_style::AlignFlags,
    is_inline_axis: bool,
    is_item_rtl: bool,
) -> Option<taffy::AlignItems> {
    let mut align = match input.value() {
        aries_style::AlignFlags::LEFT | aries_style::AlignFlags::RIGHT if !is_inline_axis => {
            taffy::AlignItems::START
        }
        aries_style::AlignFlags::LEFT if is_item_rtl => taffy::AlignItems::SELF_END,
        aries_style::AlignFlags::LEFT => taffy::AlignItems::SELF_START,
        aries_style::AlignFlags::RIGHT if is_item_rtl => taffy::AlignItems::SELF_START,
        aries_style::AlignFlags::RIGHT => taffy::AlignItems::SELF_END,
        _ => return item_alignment(input, is_item_rtl),
    };
    if input.flags().contains(aries_style::AlignFlags::SAFE) {
        align.safety = taffy::AlignmentSafety::Safe;
    } else if input.flags().contains(aries_style::AlignFlags::UNSAFE) {
        align.safety = taffy::AlignmentSafety::Unsafe;
    }
    Some(align)
}

/// Convert a container's `align-items`/`justify-items`. `auto` is not a valid value of these
/// properties, so it is treated as `normal`.
#[inline]
pub fn default_item_alignment(input: aries_style::AlignFlags, is_horiz_rtl: bool) -> taffy::AlignItems {
    item_alignment(input, is_horiz_rtl).unwrap_or(taffy::AlignItems::NORMAL)
}

#[inline]
pub fn gap(input: &aries_style::Gap) -> taffy::LengthPercentage {
    match input {
        // For Flexbox and CSS Grid the "normal" value is 0px. This may need to be updated
        // if we ever implement multi-column layout.
        aries_style::Gap::Normal => taffy::LengthPercentage::ZERO,
        aries_style::Gap::LengthPercentage(val) => length_percentage(&val.0),
    }
}

#[inline]
#[cfg(feature = "block")]
pub(crate) fn text_align(input: aries_style::TextAlign) -> taffy::TextAlign {
    match input {
        aries_style::TextAlign::MozLeft => taffy::TextAlign::LegacyLeft,
        aries_style::TextAlign::MozRight => taffy::TextAlign::LegacyRight,
        aries_style::TextAlign::MozCenter => taffy::TextAlign::LegacyCenter,
        _ => taffy::TextAlign::Auto,
    }
}

#[inline]
#[cfg(feature = "flexbox")]
pub fn flex_basis(input: &aries_style::FlexBasis) -> taffy::Dimension {
    match input {
        aries_style::FlexBasis::Content => taffy::Dimension::content(),
        aries_style::FlexBasis::Size(size) => dimension(size),
    }
}

#[inline]
#[cfg(feature = "flexbox")]
pub fn flex_direction(input: aries_style::FlexDirection) -> taffy::FlexDirection {
    match input {
        aries_style::FlexDirection::Row => taffy::FlexDirection::Row,
        aries_style::FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
        aries_style::FlexDirection::Column => taffy::FlexDirection::Column,
        aries_style::FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
    }
}

#[inline]
#[cfg(feature = "flexbox")]
pub fn flex_wrap(input: aries_style::FlexWrap) -> taffy::FlexWrap {
    if input.contains(aries_style::FlexWrap::BALANCE) {
        if input.contains(aries_style::FlexWrap::WRAP_REVERSE) {
            taffy::FlexWrap::BalanceReverse
        } else {
            taffy::FlexWrap::Balance
        }
    } else if input.contains(aries_style::FlexWrap::WRAP_REVERSE) {
        taffy::FlexWrap::WrapReverse
    } else if input.contains(aries_style::FlexWrap::WRAP) {
        taffy::FlexWrap::Wrap
    } else {
        taffy::FlexWrap::NoWrap
    }
}

#[inline]
#[cfg(feature = "flexbox")]
pub fn flex_line_count(input: i32) -> u16 {
    saturating_u16(input).max(1)
}

#[inline]
#[cfg(feature = "floats")]
pub fn float(input: aries_style::Float) -> taffy::Float {
    match input {
        aries_style::Float::Left => taffy::Float::Left,
        aries_style::Float::Right => taffy::Float::Right,
        aries_style::Float::None => taffy::Float::None,

        aries_style::Float::InlineStart => taffy::Float::Left,
        aries_style::Float::InlineEnd => taffy::Float::Right,
    }
}

#[inline]
#[cfg(feature = "floats")]
pub fn clear(input: aries_style::Clear) -> taffy::Clear {
    match input {
        aries_style::Clear::Left => taffy::Clear::Left,
        aries_style::Clear::Right => taffy::Clear::Right,
        aries_style::Clear::Both => taffy::Clear::Both,
        aries_style::Clear::None => taffy::Clear::None,

        aries_style::Clear::InlineStart => taffy::Clear::Left,
        aries_style::Clear::InlineEnd => taffy::Clear::Right,
    }
}

// CSS Grid styles
// ===============

#[inline]
#[cfg(feature = "grid")]
pub fn grid_auto_flow(input: aries_style::GridAutoFlow) -> taffy::GridAutoFlow {
    let is_row = input.contains(aries_style::GridAutoFlow::ROW);
    let is_dense = input.contains(aries_style::GridAutoFlow::DENSE);

    match (is_row, is_dense) {
        (true, false) => taffy::GridAutoFlow::Row,
        (true, true) => taffy::GridAutoFlow::RowDense,
        (false, false) => taffy::GridAutoFlow::Column,
        (false, true) => taffy::GridAutoFlow::ColumnDense,
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn grid_line(input: &aries_style::GridLine) -> taffy::GridPlacement<Atom> {
    if input.is_auto() {
        taffy::GridPlacement::Auto
    } else if input.is_span {
        if input.ident.0 != aries_style::atom!("") {
            taffy::GridPlacement::NamedSpan(input.ident.0.clone(), saturating_u16(input.line_num))
        } else {
            taffy::GridPlacement::Span(saturating_u16(input.line_num))
        }
    } else if input.ident.0 != aries_style::atom!("") {
        taffy::GridPlacement::NamedLine(input.ident.0.clone(), saturating_i16(input.line_num))
    } else if input.line_num != 0 {
        taffy::style_helpers::line(saturating_i16(input.line_num))
    } else {
        taffy::GridPlacement::Auto
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn grid_template_tracks(
    input: &aries_style::GridTemplateComponent,
) -> Vec<taffy::GridTemplateComponent<Atom>> {
    match input {
        aries_style::GenericGridTemplateComponent::None => Vec::new(),
        aries_style::GenericGridTemplateComponent::TrackList(list) => list
            .values
            .iter()
            .map(|track| match track {
                aries_style::TrackListValue::TrackSize(size) => {
                    taffy::GridTemplateComponent::Single(track_size(size))
                }
                aries_style::TrackListValue::TrackRepeat(repeat) => {
                    taffy::GridTemplateComponent::Repeat(taffy::GridTemplateRepetition {
                        count: track_repeat(repeat.count),
                        tracks: repeat.track_sizes.iter().map(track_size).collect(),
                        line_names: repeat
                            .line_names
                            .iter()
                            .map(|line_name_set| {
                                line_name_set
                                    .iter()
                                    .map(|ident| ident.0.clone())
                                    .collect::<Vec<_>>()
                            })
                            .collect::<Vec<_>>(),
                    })
                }
            })
            .collect(),

        // TODO: Implement subgrid and masonry
        aries_style::GenericGridTemplateComponent::Subgrid(_) => Vec::new(),
        aries_style::GenericGridTemplateComponent::Masonry => Vec::new(),
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn grid_template_line_names(
    input: &aries_style::GridTemplateComponent,
) -> Option<crate::wrapper::AriesStyleLineNameIter<'_>> {
    match input {
        aries_style::GenericGridTemplateComponent::None => None,
        aries_style::GenericGridTemplateComponent::TrackList(list) => {
            Some(crate::wrapper::AriesStyleLineNameIter::new(&list.line_names))
        }

        // TODO: Implement subgrid and masonry
        aries_style::GenericGridTemplateComponent::Subgrid(_) => None,
        aries_style::GenericGridTemplateComponent::Masonry => None,
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn grid_template_area(input: &aries_style::NamedArea) -> taffy::GridTemplateArea<Atom> {
    taffy::GridTemplateArea {
        name: input.name.clone(),
        row_start: saturating_u16(input.rows.start),
        row_end: saturating_u16(input.rows.end),
        column_start: saturating_u16(input.columns.start),
        column_end: saturating_u16(input.columns.end),
    }
}

#[inline]
#[cfg(feature = "grid")]
fn grid_template_areas(input: &aries_style::GridTemplateAreas) -> Option<taffy::GridTemplateAreas<Atom>> {
    match input {
        aries_style::GridTemplateAreas::None => None,
        aries_style::GridTemplateAreas::Areas(template_areas_arc) => {
            let template = &template_areas_arc.0;
            Some(taffy::GridTemplateAreas {
                areas: crate::wrapper::GridAreaWrapper(&template.areas)
                    .into_iter()
                    .collect(),
                row_count: saturating_u16(template.strings.len()),
                column_count: saturating_u16(template.width),
            })
        }
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn grid_auto_tracks(input: &aries_style::ImplicitGridTracks) -> Vec<taffy::TrackSizingFunction> {
    input.0.iter().map(track_size).collect()
}

#[inline]
#[cfg(feature = "grid")]
pub fn track_repeat(input: aries_style::RepeatCount<i32>) -> taffy::RepetitionCount {
    match input {
        aries_style::RepeatCount::Number(val) => taffy::RepetitionCount::Count(saturating_u16(val)),
        aries_style::RepeatCount::AutoFill => taffy::RepetitionCount::AutoFill,
        aries_style::RepeatCount::AutoFit => taffy::RepetitionCount::AutoFit,
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn track_size(input: &aries_style::TrackSize<aries_style::LengthPercentage>) -> taffy::TrackSizingFunction {
    use taffy::MaxTrackSizingFunction;

    match input {
        aries_style::TrackSize::Breadth(breadth) => taffy::MinMax {
            min: min_track(breadth),
            max: max_track(breadth),
        },
        aries_style::TrackSize::Minmax(min, max) => taffy::MinMax {
            min: min_track(min),
            max: max_track(max),
        },
        aries_style::TrackSize::FitContent(limit) => taffy::MinMax {
            min: taffy::MinTrackSizingFunction::AUTO,
            max: match limit {
                aries_style::TrackBreadth::Breadth(lp) => {
                    MaxTrackSizingFunction::fit_content(length_percentage(lp))
                }

                // The grammar only allows a length-percentage here, and Taffy
                // has no other form. Fall back to the keyword's closest track
                // so page CSS can never reach a panic.
                aries_style::TrackBreadth::Flex(_) | aries_style::TrackBreadth::Auto => {
                    MaxTrackSizingFunction::AUTO
                }
                aries_style::TrackBreadth::MinContent => MaxTrackSizingFunction::MIN_CONTENT,
                aries_style::TrackBreadth::MaxContent => MaxTrackSizingFunction::MAX_CONTENT,
            },
        },
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn min_track(
    input: &aries_style::TrackBreadth<aries_style::LengthPercentage>,
) -> taffy::MinTrackSizingFunction {
    use taffy::prelude::*;
    match input {
        aries_style::TrackBreadth::Breadth(lp) => {
            taffy::MinTrackSizingFunction::from(length_percentage(lp))
        }
        aries_style::TrackBreadth::Flex(_) => taffy::MinTrackSizingFunction::AUTO,
        aries_style::TrackBreadth::Auto => taffy::MinTrackSizingFunction::AUTO,
        aries_style::TrackBreadth::MinContent => taffy::MinTrackSizingFunction::MIN_CONTENT,
        aries_style::TrackBreadth::MaxContent => taffy::MinTrackSizingFunction::MAX_CONTENT,
    }
}

#[inline]
#[cfg(feature = "grid")]
pub fn max_track(
    input: &aries_style::TrackBreadth<aries_style::LengthPercentage>,
) -> taffy::MaxTrackSizingFunction {
    use taffy::prelude::*;

    match input {
        aries_style::TrackBreadth::Breadth(lp) => {
            taffy::MaxTrackSizingFunction::from(length_percentage(lp))
        }
        aries_style::TrackBreadth::Flex(val) => taffy::MaxTrackSizingFunction::from_fr(val.0),
        aries_style::TrackBreadth::Auto => taffy::MaxTrackSizingFunction::AUTO,
        aries_style::TrackBreadth::MinContent => taffy::MaxTrackSizingFunction::MIN_CONTENT,
        aries_style::TrackBreadth::MaxContent => taffy::MaxTrackSizingFunction::MAX_CONTENT,
    }
}

/// Eagerly convert an entire [`aries_style::ComputedValues`] into a [`taffy::Style`]
/// Convert a aries_style style into a concrete [`taffy::Style`] expressed in the axes of `layout_wm`, the
/// writing mode of the algorithm laying the box out (see [`crate::writing_mode`]).
pub fn to_taffy_style_in(
    style: &aries_style::ComputedValues,
    layout_wm: aries_style::WritingMode,
) -> taffy::Style<Atom> {
    use crate::writing_mode::WritingModeExt;
    let mut taffy_style = to_taffy_style(style);
    layout_wm.transpose_style(&mut taffy_style);
    taffy_style
}

pub fn to_taffy_style(style: &aries_style::ComputedValues) -> taffy::Style<Atom> {
    let display = style.clone_display();
    let pos = style.get_position();
    let margin = style.get_margin();
    let padding = style.get_padding();
    let border = style.get_border();

    taffy::Style {
        dummy: core::marker::PhantomData,
        display: self::display(display),
        box_sizing: self::box_sizing(style.clone_box_sizing()),
        item_is_table: display.inside() == aries_style::DisplayInside::Table,
        item_is_replaced: false,
        item_is_compressible_replaced: false,
        position: self::position(style.clone_position()),
        overflow: taffy::Point {
            x: self::overflow(style.clone_overflow_x()),
            y: self::overflow(style.clone_overflow_y()),
        },
        direction: self::direction(style.clone_direction()),
        scrollbar_width: 0.0,
        contain: self::contain(style.clone_contain(), style.clone_display()),

        #[cfg(feature = "floats")]
        float: self::float(style.clone_float()),
        #[cfg(feature = "floats")]
        clear: self::clear(style.clone_clear()),

        size: taffy::Size {
            width: self::dimension(&pos.width),
            height: self::dimension(&pos.height),
        },
        min_size: taffy::Size {
            width: self::min_size(&pos.min_width),
            height: self::min_size(&pos.min_height),
        },
        max_size: taffy::Size {
            width: self::max_size(&pos.max_width),
            height: self::max_size(&pos.max_height),
        },
        aspect_ratio: self::aspect_ratio(pos.aspect_ratio),

        inset: self::inset_rect(style),
        margin: taffy::Rect {
            left: self::margin(&margin.margin_left),
            right: self::margin(&margin.margin_right),
            top: self::margin(&margin.margin_top),
            bottom: self::margin(&margin.margin_bottom),
        },
        padding: taffy::Rect {
            left: self::length_percentage(&padding.padding_left.0),
            right: self::length_percentage(&padding.padding_right.0),
            top: self::length_percentage(&padding.padding_top.0),
            bottom: self::length_percentage(&padding.padding_bottom.0),
        },
        border: taffy::Rect {
            left: self::border(&border.border_left_width, border.border_left_style),
            right: self::border(&border.border_right_width, border.border_right_style),
            top: self::border(&border.border_top_width, border.border_top_style),
            bottom: self::border(&border.border_bottom_width, border.border_bottom_style),
        },

        // Gap
        #[cfg(any(feature = "flexbox", feature = "grid"))]
        gap: taffy::Size {
            width: self::gap(&pos.column_gap),
            height: self::gap(&pos.row_gap),
        },

        // Alignment
        #[cfg(any(feature = "flexbox", feature = "block", feature = "grid"))]
        align_content: self::content_alignment(pos.align_content, display),
        #[cfg(any(feature = "flexbox", feature = "grid"))]
        justify_content: self::justify_content(
            pos.justify_content,
            pos.flex_direction,
            style.clone_direction(),
            display,
        ),
        #[cfg(any(feature = "flexbox", feature = "grid"))]
        align_items: self::default_item_alignment(pos.align_items.0, false),
        #[cfg(any(feature = "flexbox", feature = "grid"))]
        align_self: self::item_alignment(pos.align_self.0, false),
        #[cfg(feature = "grid")]
        justify_items: self::default_item_alignment(
            (pos.justify_items.computed.0).0,
            style.clone_direction() == aries_style::Direction::Rtl,
        ),
        #[cfg(feature = "grid")]
        justify_self: self::item_alignment(
            pos.justify_self.0,
            style.clone_direction() == aries_style::Direction::Rtl,
        ),
        #[cfg(feature = "block")]
        text_align: self::text_align(style.clone_text_align()),

        // Flexbox
        #[cfg(feature = "flexbox")]
        flex_direction: self::flex_direction(pos.flex_direction),
        #[cfg(feature = "flexbox")]
        flex_wrap: self::flex_wrap(pos.flex_wrap),
        #[cfg(feature = "flexbox")]
        flex_line_count: self::flex_line_count(pos.flex_line_count),
        #[cfg(feature = "flexbox")]
        flex_grow: pos.flex_grow.0,
        #[cfg(feature = "flexbox")]
        flex_shrink: pos.flex_shrink.0,
        #[cfg(feature = "flexbox")]
        flex_basis: self::flex_basis(&pos.flex_basis),

        // Grid
        #[cfg(feature = "grid")]
        grid_auto_flow: self::grid_auto_flow(pos.grid_auto_flow),
        #[cfg(feature = "grid")]
        grid_template_rows: self::grid_template_tracks(&pos.grid_template_rows),
        #[cfg(feature = "grid")]
        grid_template_columns: self::grid_template_tracks(&pos.grid_template_columns),
        #[cfg(feature = "grid")]
        grid_template_row_names: match self::grid_template_line_names(&pos.grid_template_rows) {
            Some(iter) => iter
                .map(|line_name_set| line_name_set.cloned().collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            None => Vec::new(),
        },
        #[cfg(feature = "grid")]
        grid_template_column_names: match self::grid_template_line_names(&pos.grid_template_columns)
        {
            Some(iter) => iter
                .map(|line_name_set| line_name_set.cloned().collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            None => Vec::new(),
        },
        #[cfg(feature = "grid")]
        grid_template_areas: self::grid_template_areas(&pos.grid_template_areas),
        #[cfg(feature = "grid")]
        grid_auto_rows: self::grid_auto_tracks(&pos.grid_auto_rows),
        #[cfg(feature = "grid")]
        grid_auto_columns: self::grid_auto_tracks(&pos.grid_auto_columns),
        #[cfg(feature = "grid")]
        grid_row: taffy::Line {
            start: self::grid_line(&pos.grid_row_start),
            end: self::grid_line(&pos.grid_row_end),
        },
        #[cfg(feature = "grid")]
        grid_column: taffy::Line {
            start: self::grid_line(&pos.grid_column_start),
            end: self::grid_line(&pos.grid_column_end),
        },
    }
}

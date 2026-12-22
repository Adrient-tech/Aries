//! Shared window UI pieces, ported from the upstream UI's shared/ui (IconButton,
//! Menu, Chip/SegmentedControl) and its control tokens (styles/controls.css).
//!
//! Sizes, radii and states follow Aries: 28 px flat icon buttons with a
//! 10 px radius, a hover wash that settles a step stronger while pressed, and
//! floating sheets with a 22 px radius and 34 px rows. GPUI cannot scale an
//! element on press, so the press state is only the stronger wash.

use gpui::{
    Animation, AnimationExt, Context, Div, ElementId, FontWeight, MotionDurationExt, Render,
    SharedString, Stateful, Window, div, ease_in_out, millis, prelude::*, px,
};

use crate::{
    icons::{Icon, glyph},
    palette::{Palette, radius, text},
};

/// Chrome button size (the upstream UI `.chrome-button`).
pub const BUTTON: f32 = 28.;
/// Height of a row in a floating menu (the upstream UI `--menu-row`).
pub const MENU_ROW: f32 = 34.;

/// Hover label for a button (the upstream UI's tooltip: a small float sheet).
pub struct Tooltip(pub &'static str);

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_window(window.appearance());
        div()
            .bg(colors.float)
            .text_color(colors.text)
            .border_1()
            .border_color(colors.border_strong)
            .rounded(px(radius::CONTROL_COMPACT))
            .text_size(px(text::LABEL))
            .px_2()
            .py_1()
            .shadow_md()
            .child(self.0)
    }
}

/// A flat square button: transparent at rest, washed on hover, stronger while
/// pressed. Callers add the child and the click handler.
pub fn button(
    id: impl Into<ElementId>,
    label: &'static str,
    enabled: bool,
    colors: Palette,
) -> Stateful<Div> {
    let button = div()
        .id(id)
        .size(px(BUTTON))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::CONTROL_COMPACT))
        .bg(colors.off)
        .text_color(if enabled { colors.text } else { colors.faint })
        .tooltip(move |_, cx| cx.new(|_| Tooltip(label)).into());
    if enabled {
        button
            .cursor_pointer()
            .hover_style(move |style| style.bg(colors.hover))
            .active_style(move |style| style.bg(colors.pressed))
            .transitions(|transitions| transitions.bg(millis(120).with_easing(ease_in_out)))
    } else {
        button.opacity(0.45)
    }
}

/// A [`button`] with a 16 px icon.
pub fn icon_button(
    id: impl Into<ElementId>,
    symbol: Icon,
    label: &'static str,
    enabled: bool,
    colors: Palette,
) -> Stateful<Div> {
    button(id, label, enabled, colors).child(glyph(
        symbol,
        if enabled { colors.label } else { colors.faint },
    ))
}

/// An icon button that shows a lit plate while its panel is open (the upstream UI
/// `.icon-button-active`).
pub fn toggle_button(
    id: impl Into<ElementId>,
    symbol: Icon,
    label: &'static str,
    on: bool,
    colors: Palette,
) -> Stateful<Div> {
    let base = icon_button(id, symbol, label, true, colors);
    if on {
        base.bg(colors.row_active).text_color(colors.text)
    } else {
        base
    }
}

/// A selectable choice in a row of choices (the upstream UI segmented control): the
/// chosen one is a plate of its own.
pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    colors: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .rounded(px(radius::CONTROL_COMPACT))
        .px_3()
        .py(px(7.))
        .text_size(px(text::BODY))
        .text_center()
        .cursor_pointer()
        .bg(if selected { colors.row_active } else { colors.off })
        .text_color(if selected { colors.text } else { colors.label })
        .when(selected, |chip| chip.font_weight(FontWeight::MEDIUM))
        .hover_style(move |style| style.bg(colors.hover))
        .transitions(|transitions| transitions.bg(millis(120).with_easing(ease_in_out)))
        .child(label.into())
}

/// The floating sheet for menus and panels. The caller positions it.
pub fn menu_panel(id: impl Into<ElementId>, colors: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .p(px(6.))
        .bg(colors.float)
        .text_color(colors.text)
        .text_size(px(text::BODY))
        .border_1()
        .border_color(colors.border_strong)
        .rounded(px(radius::PANEL))
        .shadow_lg()
        .occlude()
}

/// Fades a freshly opened sheet in (the upstream UI's menus ease in over ~140 ms).
pub fn pop_in(panel: Stateful<Div>, key: &'static str) -> impl IntoElement {
    panel.with_animation(
        key,
        Animation::new(millis(140)).with_easing(ease_in_out),
        |panel, progress| panel.opacity(progress),
    )
}

/// A menu row with a leading icon and an optional shortcut hint.
pub fn menu_item(
    id: impl Into<ElementId>,
    symbol: Option<Icon>,
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
    colors: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(MENU_ROW))
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(8.))
        .rounded(px(radius::CONTROL_COMPACT))
        .bg(colors.off)
        .cursor_pointer()
        .hover_style(move |style| style.bg(colors.hover))
        .active_style(move |style| style.bg(colors.pressed))
        .transitions(|transitions| transitions.bg(millis(100).with_easing(ease_in_out)))
        .child(match symbol {
            Some(symbol) => glyph(symbol, colors.label).into_any_element(),
            None => div().size(px(16.)).flex_shrink_0().into_any_element(),
        })
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .when_some(hint, |row, hint| {
            row.child(
                div()
                    .text_size(px(text::LABEL))
                    .text_color(colors.faint)
                    .child(hint),
            )
        })
}

/// A plain text row without an icon.
pub fn menu_row(id: &'static str, label: &'static str, colors: Palette) -> Stateful<Div> {
    menu_item(id, None, label, None, colors)
}

/// A hairline between groups of rows.
pub fn separator(colors: Palette) -> Div {
    div()
        .h(px(1.))
        .mx(px(8.))
        .my(px(5.))
        .bg(colors.border_strong)
}

/// A small caption above a group (the upstream UI section heading).
pub fn heading(label: impl Into<SharedString>, colors: Palette) -> Div {
    div()
        .px(px(8.))
        .pt(px(8.))
        .pb(px(4.))
        .text_size(px(text::CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.faint)
        .child(label.into())
}

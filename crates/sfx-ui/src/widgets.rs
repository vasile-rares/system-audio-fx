//! Small pieces the screens are built from: icons, buttons, menu rows, meter bars.

use gpui::prelude::FluentBuilder;
use gpui::{
    Div, FontWeight, InteractiveElement, ParentElement, Rgba, SharedString, Stateful, Styled, div,
    px, relative,
};

use crate::theme::{ICON_FONT, Tokens, tabular};

/// The same colour, with another opacity.
pub fn faded(colour: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..colour }
}

pub fn icon(glyph: &'static str, size: f32, colour: Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size + 4.0))
        .flex_none()
        .font_family(ICON_FONT)
        .text_size(px(size))
        .text_color(colour)
        .child(glyph)
}

/// A square button with only an icon on it.
pub fn icon_button(
    id: impl Into<gpui::ElementId>,
    glyph: &'static str,
    tokens: Tokens,
    colour: Rgba,
) -> Stateful<Div> {
    let hover = tokens.hover;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .flex_none()
        .rounded(px(6.0))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icon(glyph, 14.0, colour))
}

/// A button with a text label, on a raised surface.
pub fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    tokens: Tokens,
) -> Stateful<Div> {
    let hover = tokens.hover;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(32.0))
        .px(px(12.0))
        .rounded(px(8.0))
        .bg(tokens.raised)
        .border_1()
        .border_color(tokens.line)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label.into())
}

/// The main action of a screen: the accent colour, used rarely.
pub fn primary_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    tokens: Tokens,
) -> Stateful<Div> {
    let accent = tokens.accent;
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(32.0))
        .px(px(14.0))
        .rounded(px(8.0))
        .bg(accent)
        .text_color(tokens.on_accent)
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(move |style| style.opacity(0.9))
        .child(label.into())
}

/// The floating panel of a menu.
pub fn menu_panel(tokens: Tokens, width: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .w(px(width))
        .p(px(4.0))
        .rounded(px(10.0))
        .bg(tokens.raised)
        .border_1()
        .border_color(tokens.line)
        .shadow_lg()
        .occlude()
}

/// One row of a menu; `ticked` marks the current choice.
pub fn menu_item(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    ticked: bool,
    enabled: bool,
    tokens: Tokens,
) -> Stateful<Div> {
    let hover = tokens.hover;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(8.0))
        .h(px(32.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .when(enabled, |row| {
            row.cursor_pointer().hover(move |style| style.bg(hover))
        })
        .when(!enabled, |row| row.text_color(tokens.faint))
        .child(div().w(px(16.0)).flex_none().when(ticked, |tick| {
            tick.child(icon(crate::theme::glyph::CHECK, 12.0, tokens.accent))
        }))
        .child(div().flex_1().truncate().child(label.into()))
}

/// A horizontal level bar; `level` and `peak` are fractions of the bar.
pub fn meter_bar(level: f32, peak: f32, tokens: Tokens) -> Div {
    let level = level.clamp(0.0, 1.0);
    let peak = peak.clamp(0.0, 1.0);
    div()
        .relative()
        .h(px(5.0))
        .w_full()
        .rounded(px(3.0))
        .bg(tokens.meter_back)
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .h_full()
                .w(relative(level))
                .rounded(px(3.0))
                .bg(tokens.meter_colour(level)),
        )
        .when(peak > 0.02, |bar| {
            bar.child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .h_full()
                    .w(px(2.0))
                    .left(relative((peak - 0.01).max(0.0)))
                    .bg(tokens.meter_colour(peak)),
            )
        })
}

/// Text that keeps its digits at one width.
pub fn number(text: impl Into<SharedString>) -> Div {
    div().font_features(tabular()).child(text.into())
}

//! The row of a form: the label on the left, 96 wide, right-aligned, 10 from the control; the
//! control and what goes under it on the right. The label lines up with the first line of the
//! control, whatever goes under it.

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{HIT, HIT_LG, TEXT_SM, color, tokens};

pub const LABEL_WIDTH: f32 = 96.;
/// A label longer than the column goes on a second line under the first.
const LABEL_LINE: f32 = 18.;

/// A row whose control starts with a 28 px line: a field, a picker, a button.
pub fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    field_on(label, control, HIT_LG, cx)
}

/// A row whose control starts with a 24 px line: checkboxes, a switch.
pub fn field_24(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    field_on(label, control, HIT, cx)
}

fn field_on(label: impl Into<SharedString>, control: impl IntoElement, line: f32, cx: &App) -> Div {
    h_flex()
        .items_start()
        .gap(px(10.))
        .child(label_box(label, line, cx))
        .child(div().flex_1().min_w_0().child(control))
}

fn label_box(label: impl Into<SharedString>, line: f32, cx: &App) -> Div {
    div()
        .w(px(LABEL_WIDTH))
        .min_h(px(line))
        .flex_none()
        .pt(px((line - LABEL_LINE) / 2.))
        .line_height(px(LABEL_LINE))
        .text_right()
        .text_color(color(tokens(cx).fg2))
        .child(label.into())
}

/// A row whose control is a column that stands as high as the form leaves it: the list in it
/// shrinks in a low window.
pub fn field_column(label: impl Into<SharedString>, column: Div, cx: &App) -> Div {
    h_flex()
        .items_stretch()
        .gap(px(10.))
        .child(label_box(label, HIT, cx))
        .child(column.flex().flex_col().flex_1().min_w_0())
}

/// The control with the line that says more about it under it, when there is one.
pub fn with_hint(control: impl IntoElement, text: Option<SharedString>, cx: &App) -> Div {
    v_flex()
        .child(control)
        .when_some(text, |column, text| column.child(hint(text, cx)))
}

/// The same, with a line that tests find by `id`.
pub fn with_named_hint(
    control: impl IntoElement,
    id: &'static str,
    text: SharedString,
    cx: &App,
) -> Div {
    v_flex().child(control).child(
        hint(text.clone(), cx)
            .id(id)
            .test_support()
            .aria_label(text),
    )
}

/// The same, in the color of a warning.
pub fn with_named_warning(
    control: impl IntoElement,
    id: &'static str,
    text: SharedString,
    cx: &App,
) -> Div {
    v_flex().child(control).child(
        hint(text.clone(), cx)
            .text_color(color(tokens(cx).warn))
            .id(id)
            .test_support()
            .aria_label(text),
    )
}

/// The line under a control that says more about it.
pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .mt(px(3.))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens(cx).fg2))
        .child(text.into())
}

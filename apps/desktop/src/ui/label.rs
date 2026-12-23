//! Labels: the environment's badge, a tag, a dot and the keys of a command. Each keeps the look it
//! had before the set.

use gpui_kit::*;

use crate::theme::{TEXT_XS, color, tokens};

/// Keys after a button's label or a tooltip's text, 11 px at 75 %.
pub fn kbd(keys: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .text_size(px(TEXT_XS))
        .opacity(0.75)
        .font_weight(FontWeight::NORMAL)
        .child(keys.into())
}

/// What a thing is, as `Script` in History: 11 px in a 1 px `line`.
pub fn tag(text: impl Into<SharedString>, cx: &App) -> Div {
    let tokens = tokens(cx);
    div()
        .flex_none()
        .px(px(5.))
        .text_size(px(TEXT_XS))
        .line_height(px(16.))
        .border_1()
        .border_color(color(tokens.line))
        .text_color(color(tokens.fg2))
        .child(text.into())
}

/// A name in capitals on its color.
pub fn badge(text: &str, fill: Hsla, ink: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .text_size(px(TEXT_XS))
        .line_height(px(18.))
        .font_weight(FontWeight::BOLD)
        .whitespace_nowrap()
        .text_color(ink)
        .bg(fill)
        .child(text.to_uppercase())
}

/// Round.
pub fn dot(fill: Hsla, size: f32) -> Div {
    div().size(px(size)).flex_none().rounded_full().bg(fill)
}

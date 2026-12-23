//! A progress bar: 4 high, a `line` track, the part done in the accent. 120 wide in a thick bar;
//! across a dialog it takes the width it is given.

use gpui_kit::*;

use crate::theme::{color, tokens};

/// `done` is from 0 to 1.
pub fn bar(done: f32, cx: &App) -> Div {
    let tokens = tokens(cx);
    div()
        .w(px(120.))
        .h(px(4.))
        .flex_none()
        .bg(color(tokens.line))
        .child(
            div()
                .h_full()
                .w(relative(done.clamp(0., 1.)))
                .bg(color(tokens.accent)),
        )
}

/// [`bar`] across the width of a dialog.
pub fn wide(done: f32, cx: &App) -> Div {
    bar(done, cx).w_auto().flex_1().min_w_0()
}

//! Waiting: one spinner, `LoaderCircle` 12 px in the 14 px box of an icon, in the accent
//! everywhere. It stands before the text of what is waited for, never alone.

use gpui_kit::assets::IconName;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::*;

use crate::theme::{ICON_SM, color, tokens};

pub fn spinner(cx: &App) -> Div {
    h_flex()
        .size(px(ICON_SM))
        .flex_none()
        .justify_center()
        .child(
            Spinner::new()
                .icon(Icon::new(IconName::LoaderCircle))
                .color(color(tokens(cx).accent))
                .with_size(px(12.)),
        )
}

/// The spinner and what it waits for: `Running… 2.1 s`, `Loading…`.
pub fn waiting(text: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .gap(px(6.))
        .min_w_0()
        .child(spinner(cx))
        .child(div().min_w_0().truncate().child(text.into()))
}

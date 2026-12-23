//! Text fields: 28 high with 13 px text, or 24 with 12 px in the small size. gpui-component's
//! `small()` sizes a field in rem, which comes out 19.5 high with 11.4 px text at the app's 13 px
//! rem; the pixels here refine over it.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::*;

use super::Size;
use crate::theme::{ICON_SM, color, tokens};

pub fn input(state: &Entity<InputState>, id: impl Into<ElementId>, size: Size) -> Input {
    let input = Input::new(state).id(id).small();
    let input = Styled::h(input, px(size.height()));
    let input = Styled::text_size(input, px(size.text()));
    Styled::px(input, px(size.padding()))
}

/// A field to search or filter with: a magnifier before the text and × to clear it.
pub fn search(state: &Entity<InputState>, id: impl Into<ElementId>, size: Size, cx: &App) -> Input {
    input(state, id, size)
        .prefix(
            Icon::new(IconName::Search)
                .size(px(ICON_SM))
                .text_color(color(tokens(cx).fg2)),
        )
        .cleanable(true)
}

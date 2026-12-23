//! Pickers: a value and ▾ that opens a menu. One height for each size, regular text, `panel` on
//! hover, the accent edge while the menu is open. `Space`, `Enter` and ↓ open it from the keys.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::button::focus_ring;
use super::{OpenMenu, PICKER, Size};
use crate::theme::{ICON, ICON_SM, color, tokens};

/// The button of a picker; the view puts the value in it, then [`chevron`]. `on_open` opens the
/// menu, or closes it when it is open; `behind` is the color around it, for the focus ring.
pub fn picker(
    id: impl Into<ElementId>,
    size: Size,
    open: bool,
    behind: u32,
    on_open: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> BaseButton {
    let tokens = tokens(cx);
    let ring = focus_ring(behind, tokens);
    let on_open = Rc::new(on_open);
    let close = on_open.clone();
    let button = super::button::keeps_focus(BaseButton::new(id));
    super::button::closes_by_press(button, open, move |window, cx| close(window, cx))
        .key_context(PICKER)
        .on_action({
            let on_open = on_open.clone();
            move |_: &OpenMenu, window, cx| on_open(window, cx)
        })
        .on_click(move |_, window, cx| on_open(window, cx))
        .h(px(size.height()))
        .flex_none()
        .px(px(size.padding()))
        .gap(px(6.))
        .justify_start()
        .bg(color(tokens.bg))
        .border_1()
        .border_color(color(if open { tokens.accent } else { tokens.edge }))
        .text_size(px(size.text()))
        .text_color(color(tokens.fg))
        // The base button's line is as high as its text size, which cuts the tail of a `g` off a
        // value that hides what does not fit.
        .line_height(relative(1.25))
        .whitespace_nowrap()
        .hover(|style| style.bg(color(tokens.panel)))
        .focus_visible(move |style| style.shadow(ring.clone()))
}

/// The value shown, cut with … when it does not fit.
pub fn value(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_left()
        .child(text.into())
}

/// ▾ at the end of a picker of a form (14 px).
pub fn chevron(cx: &App) -> Icon {
    Icon::new(IconName::ChevronDown)
        .size(px(ICON_SM))
        .flex_none()
        .text_color(color(tokens(cx).fg2))
}

/// ▾ of the toolbar's connection picker, with the toolbar's 16 px icons.
pub fn toolbar_chevron(cx: &App) -> Icon {
    Icon::new(IconName::ChevronDown)
        .size(px(ICON))
        .flex_none()
        .text_color(color(tokens(cx).fg2))
}

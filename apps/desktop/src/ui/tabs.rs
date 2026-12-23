//! Underline tabs: Result · Messages and General · SSH · TLS, 12 px of margin, the chosen one in
//! `fg` over 2 px of the accent, as high as the bar that holds them.

use gpui_kit::base::Button as BaseButton;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::button::focus_ring;
use crate::theme::{TEXT, color, tokens};

/// A tab that holds other controls, as a Result tab and its ×; the view adds its name.
pub fn tab(id: impl Into<ElementId>, on: bool, height: f32, cx: &App) -> Stateful<Div> {
    styled(div().id(id).flex().items_center(), on, height, cx)
}

/// A tab that takes the focus from `Tab`; `Space` opens it. `behind` is the color around it,
/// for the gap of its focus ring.
pub fn focusable_tab(
    id: impl Into<ElementId>,
    on: bool,
    height: f32,
    behind: u32,
    cx: &App,
) -> BaseButton {
    let ring = focus_ring(behind, tokens(cx));
    styled(BaseButton::new(id), on, height, cx)
        .selected(on)
        .aria_selected(on)
        .focus_visible(move |style| style.shadow(ring.clone()))
}

fn styled<E>(tab: E, on: bool, height: f32, cx: &App) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let tokens = tokens(cx);
    tab.flex_none()
        .h(px(height))
        .pt(px(2.))
        .px(px(12.))
        .gap(px(6.))
        .border_b_2()
        .border_color(if on {
            color(tokens.accent)
        } else {
            transparent_black()
        })
        .text_size(px(TEXT))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color(if on { tokens.fg } else { tokens.fg2 }))
        .when(!on, |tab| {
            tab.hover(|style| style.text_color(color(tokens.fg)))
        })
}

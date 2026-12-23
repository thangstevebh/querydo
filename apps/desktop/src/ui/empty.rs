//! An empty area: why it is empty, in its middle, 13 px in the secondary color; a second line at 12
//! px with the next step, and the button that takes it when it can be taken now. In the sidebar it
//! has no background of its own.

use gpui_kit::base::ObservedElement;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{TEXT, TEXT_SM, color, tokens};

pub fn empty(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    hint: Option<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let text = text.into();
    let label: SharedString = match &hint {
        Some(hint) => format!("{text}\n{hint}").into(),
        None => text.clone(),
    };
    area(id, cx)
        .aria_label(label)
        .child(div().text_center().child(text))
        .when_some(hint, |area, hint| {
            area.child(div().text_center().text_size(px(TEXT_SM)).child(hint))
        })
}

/// A large area waiting for what it shows: the spinner and what it waits for, in its middle.
pub fn waiting(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let text = text.into();
    area(id, cx)
        .aria_label(text.clone())
        .child(super::spinner::waiting(text, cx))
}

fn area(id: impl Into<ElementId>, cx: &App) -> ObservedElement<Stateful<Div>> {
    v_flex()
        .id(id)
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .py(px(20.))
        .px(px(16.))
        .text_size(px(TEXT))
        .line_height(relative(1.5))
        .text_color(color(tokens(cx).fg2))
        .test_support()
}

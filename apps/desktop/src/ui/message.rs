//! A message with a colored rule on the left: in dialogs, the band over the editor and Messages.
//! Four tones, a 16 px icon, a small button at the end when there is something to do at once.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{ICON, TEXT, Tokens, color, tokens};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Ok,
    Err,
    Warn,
    Info,
}

impl Tone {
    /// The rule's color; Info takes the accent.
    pub fn color(self, tokens: &Tokens) -> u32 {
        match self {
            Tone::Ok => tokens.ok,
            Tone::Err => tokens.err,
            Tone::Warn => tokens.warn,
            Tone::Info => tokens.accent,
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Tone::Ok => IconName::CircleCheck,
            Tone::Err => IconName::CircleX,
            Tone::Warn => IconName::TriangleAlert,
            Tone::Info => IconName::Info,
        }
    }
}

pub fn plain(id: &'static str, tone: Tone, text: SharedString, cx: &App) -> AnyElement {
    row(id, tone, None, text.clone(), text, cx)
}

/// [`plain`] with the names between `**` in bold, and another icon when given.
pub fn rich(
    id: &'static str,
    tone: Tone,
    icon: Option<IconName>,
    marked: &str,
    cx: &App,
) -> AnyElement {
    let (text, bold) = crate::safety::bold(marked);
    let text: SharedString = text.into();
    let highlights = bold.into_iter().map(|range| {
        (
            range,
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )
    });
    let styled = StyledText::new(text.clone()).with_highlights(highlights);
    row(id, tone, icon, text, styled, cx)
}

/// [`plain`] with a second line in the secondary color that says how to fix it, and the button that
/// does, on the right.
pub fn with_fix(
    id: &'static str,
    tone: Tone,
    icon: Option<IconName>,
    text: SharedString,
    hint: Option<SharedString>,
    button: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let label: SharedString = match &hint {
        Some(hint) => format!("{text}\n{hint}").into(),
        None => text.clone(),
    };
    let content = v_flex().child(text).when_some(hint, |content, hint| {
        content.child(div().text_color(color(tokens(cx).fg2)).child(hint))
    });
    let content = h_flex()
        .items_start()
        .gap(px(10.))
        .child(div().flex_1().min_w_0().child(content))
        .when_some(button, |row, button| {
            row.child(div().flex_none().child(button))
        });
    row(id, tone, icon, label, content, cx)
}

fn row(
    id: &'static str,
    tone: Tone,
    icon: Option<IconName>,
    label: SharedString,
    content: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let rule = tone.color(tokens(cx));
    h_flex()
        .id(id)
        .items_start()
        .gap(px(8.))
        .py(px(6.))
        .pl(px(9.))
        .pr(px(10.))
        .border_l(px(3.))
        .border_color(color(rule))
        .text_size(px(TEXT))
        .line_height(relative(1.45))
        .test_support()
        .aria_label(label)
        .child(
            Icon::new(icon.unwrap_or(tone.icon()))
                .size(px(ICON))
                .mt(px(1.))
                .flex_none()
                .text_color(color(rule)),
        )
        .child(div().flex_1().min_w_0().child(content))
        .into_any_element()
}

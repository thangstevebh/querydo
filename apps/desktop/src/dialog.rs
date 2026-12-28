//! Dialogs in the window: a title, a line of explanation when needed, the content, and a row of
//! buttons with the main one on the right. Square, a 1 px border, no shadow; gpui-component's
//! dialog and menus draw a soft shadow, so the app draws its own. `Esc` closes; `Enter` presses the
//! main button. `Tab` goes through the fields and then the buttons.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{ICON, TEXT, TEXT_LG, color, tokens};

actions!(dialog, [Confirm, Dismiss]);

/// The key context of a dialog or menu: `Enter` and `Esc` reach it after the text field
/// inside has had them.
pub const CONTEXT: &str = "QdDialog";

/// A dialog's place under the top of the window, or under the menu row.
const TOP: f32 = 64.;

/// The most a dialog that scrolls inside may take of the window, with 16 px under it.
pub fn max_height(window: &Window, cx: &App) -> Pixels {
    let menu_row = if crate::menu_row::in_window(cx) {
        crate::menu_row::HEIGHT
    } else {
        0.
    };
    window.viewport_size().height - px(menu_row + TOP + 16.)
}

/// The color over what is behind a dialog: 50 % black on the dark theme.
pub fn scrim(cx: &App) -> u32 {
    if cx.theme().is_dark() {
        0x00000080
    } else {
        0x00000024
    }
}

/// Covers the window and takes its clicks while a dialog is open.
pub fn overlay(dialog: impl IntoElement, cx: &App) -> Stateful<Div> {
    div()
        .id("dialog-overlay")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(TOP))
        .px(px(16.))
        .bg(color(scrim(cx)))
        .child(dialog)
}

/// The dialog's background: a step lighter than the window on the dark theme.
pub fn background(cx: &App) -> u32 {
    let tokens = tokens(cx);
    if cx.theme().is_dark() {
        tokens.chrome
    } else {
        tokens.bg
    }
}

pub fn footer_background(cx: &App) -> u32 {
    let tokens = tokens(cx);
    if cx.theme().is_dark() {
        tokens.side
    } else {
        tokens.panel
    }
}

pub fn panel(id: &'static str, width: f32, cx: &App) -> Stateful<Div> {
    let tokens = tokens(cx);
    v_flex()
        .id(id)
        .w(px(width))
        .max_w_full()
        .bg(color(background(cx)))
        .border_1()
        .border_color(color(tokens.line))
        .text_color(color(tokens.fg))
}

/// The title row of a dialog. Titles have no icon, except the warning of [`title`].
pub fn heading() -> Div {
    h_flex()
        .gap(px(8.))
        .pt(px(16.))
        .px(px(20.))
        .pb(px(2.))
        .text_size(px(TEXT_LG))
        .font_weight(FontWeight::SEMIBOLD)
}

/// The title of the question before dangerous statements, the one dialog whose icon tells how
/// serious it is.
pub fn title(icon: IconName, icon_color: Option<u32>, text: impl Into<SharedString>) -> Div {
    heading()
        .child(
            div().id("title-icon").test_support().flex_none().child(
                Icon::new(icon)
                    .size(px(ICON))
                    .when_some(icon_color, |icon, token| icon.text_color(color(token))),
            ),
        )
        .child(text.into())
}

pub fn explanation(text: impl Into<SharedString>, cx: &App) -> Div {
    explanation_box(cx).child(text.into())
}

fn explanation_box(cx: &App) -> Div {
    div()
        .px(px(20.))
        .text_size(px(TEXT))
        .text_color(color(tokens(cx).fg2))
}

/// [`explanation`] with the names between `**` in bold.
pub fn rich_explanation(id: &'static str, marked: &str, cx: &App) -> AnyElement {
    rich(id, marked, explanation_box(cx), cx)
}

/// The label of a field, with the names between `**` in bold.
pub fn marked(id: &'static str, marked: &str, cx: &App) -> AnyElement {
    let label = div().flex_none().text_color(color(tokens(cx).fg2));
    rich(id, marked, label, cx)
}

fn rich(id: &'static str, marked: &str, around: Div, cx: &App) -> AnyElement {
    let (text, bold) = crate::safety::bold(marked);
    let text: SharedString = text.into();
    let highlights = bold.into_iter().map(|range| {
        (
            range,
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                color: Some(color(tokens(cx).fg)),
                ..Default::default()
            },
        )
    });
    around
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .child(StyledText::new(text).with_highlights(highlights))
        .into_any_element()
}

/// [`rich_explanation`] with a label after the first name in bold: `badge` has its text and itself.
pub fn explanation_with(
    id: &'static str,
    marked: &str,
    badge: Option<(SharedString, Div)>,
    cx: &App,
) -> AnyElement {
    let parts = marked.split_once("**");
    let parts = parts.and_then(|(before, rest)| Some((before, rest.split_once("**")?)));
    let (Some((before, (name, after))), Some((label, badge))) = (parts, badge) else {
        return rich_explanation(id, marked, cx);
    };
    // What closes the name stays on its line.
    let closes = after.find(' ').unwrap_or(after.len());
    let (close, after) = after.split_at(closes);
    let words = |text: &str| -> Vec<Div> {
        let words = text.split_whitespace();
        words.map(|word| div().child(word.to_owned())).collect()
    };
    let named = h_flex()
        .child(
            div()
                .mr(px(5.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tokens(cx).fg))
                .child(name.to_owned()),
        )
        .child(badge)
        .child(close.to_owned());
    explanation_box(cx)
        .id(id)
        .test_support()
        .aria_label(format!("{before}{name} {label}{close}{after}"))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(4.))
        .children(words(before))
        .child(named)
        .children(words(after))
        .into_any_element()
}

pub fn body() -> Div {
    v_flex().gap(px(10.)).pt(px(14.)).px(px(20.)).pb(px(16.))
}

/// The middle of a dialog of at most [`max_height`]: it scrolls in a window too low for it, while
/// the title and the buttons stay.
pub fn scrolling(id: &'static str, scroll: &ScrollHandle, content: impl IntoElement) -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .min_h_0()
        .child(
            div()
                .id(id)
                .test_support()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(content),
        )
        .vertical_scrollbar(scroll)
}

/// Facts about what a dialog acts on, a label and a value a row.
pub fn facts(id: &'static str, rows: Vec<(SharedString, SharedString)>, cx: &App) -> AnyElement {
    let tokens = tokens(cx);
    let label = rows
        .iter()
        .map(|(label, value)| format!("{label} {value}"))
        .collect::<Vec<_>>()
        .join(", ");
    v_flex()
        .id(id)
        .test_support()
        .aria_label(label)
        .gap(px(5.))
        .py(px(9.))
        .px(px(12.))
        .bg(color(tokens.bg))
        .border_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT))
        .line_height(relative(1.45))
        .children(rows.into_iter().map(|(label, value)| {
            h_flex()
                .items_start()
                .gap(px(12.))
                .child(
                    div()
                        .w(px(96.))
                        .flex_none()
                        .text_color(color(tokens.fg2))
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(value))
        }))
        .into_any_element()
}

pub fn footer(cx: &App) -> Div {
    let tokens = tokens(cx);
    h_flex()
        .flex_wrap()
        .gap(px(8.))
        .py(px(12.))
        .px(px(20.))
        .bg(color(footer_background(cx)))
        .border_t_1()
        .border_color(color(tokens.line))
}

/// SQL or a command inside a dialog.
pub fn code(id: &'static str, text: impl Into<SharedString>, cx: &App) -> AnyElement {
    let tokens = tokens(cx);
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .py(px(8.))
        .px(px(10.))
        .bg(color(tokens.panel))
        .border_1()
        .border_color(color(tokens.line))
        .font_family(crate::theme::code_font(cx))
        .text_size(px(crate::theme::code_text_sm(cx)))
        .line_height(relative(1.5))
        .child(text)
        .into_any_element()
}

/// The statements a dialog shows before they run: keywords, strings and comments in the editor's
/// colors, and a scroll bar past a screenful.
pub fn sql(
    id: &'static str,
    text: impl Into<SharedString>,
    kind: qd_core::DbKind,
    cx: &App,
) -> AnyElement {
    let tokens = tokens(cx);
    let text: SharedString = text.into();
    let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = qd_sql::tokenize(&text, kind)
        .into_iter()
        .filter_map(|token| {
            let paint = match token.kind {
                qd_sql::TokenKind::Word if qd_sql::is_keyword(&text[token.range.clone()], kind) => {
                    tokens.kw
                }
                qd_sql::TokenKind::String => tokens.str,
                qd_sql::TokenKind::LineComment | qd_sql::TokenKind::BlockComment => tokens.com,
                _ => return None,
            };
            Some((
                token.range,
                HighlightStyle {
                    color: Some(color(paint)),
                    ..Default::default()
                },
            ))
        })
        .collect();
    code_block(id, text, highlights, cx)
}

/// Commands of a database of documents, colored as its filters are.
pub fn commands(id: &'static str, text: SharedString, cx: &App) -> AnyElement {
    let highlights = crate::highlight::document_styles(&text, cx);
    code_block(id, text, highlights, cx)
}

/// [`commands`] as high as they are, where something around them scrolls.
pub fn whole_commands(id: &'static str, text: SharedString, cx: &App) -> AnyElement {
    let highlights = crate::highlight::document_styles(&text, cx);
    code_box(id, text, highlights, cx).into_any_element()
}

fn code_block(
    id: &'static str,
    text: SharedString,
    highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    cx: &App,
) -> AnyElement {
    code_box(id, text, highlights, cx)
        .max_h(px(320.))
        .overflow_y_scroll()
        .into_any_element()
}

fn code_box(
    id: &'static str,
    text: SharedString,
    highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    cx: &App,
) -> impl StatefulInteractiveElement + Styled + IntoElement + use<> {
    let tokens = tokens(cx);
    div()
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .py(px(8.))
        .px(px(10.))
        .bg(color(tokens.panel))
        .border_1()
        .border_color(color(tokens.line))
        .font_family(crate::theme::code_font(cx))
        .text_size(px(crate::theme::code_text_sm(cx)))
        .line_height(relative(1.5))
        .child(StyledText::new(text).with_highlights(highlights))
}

//! A splitter: a 1 px `line` between two panels, grabbed within 6 px around it; hovered or dragged,
//! 2 px of the accent, and the pointer turns into a two-headed arrow. Between the sidebar and the
//! tabs it stands; between the editor and the results it lies. gpui-base's handle is 9 px to grab
//! and paints its own pill, so the app draws its own.

use gpui_kit::base::ObservedElement;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{color, tokens};

const GRAB: f32 = 6.;

/// What a drag of the splitter `0` carries.
pub struct Drag(pub &'static str);

/// Nothing follows the pointer while the splitter is dragged.
struct Ghost;

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The line between two side-by-side panels, in the row that holds them.
pub fn line(cx: &App) -> Div {
    div()
        .w(px(1.))
        .h_full()
        .flex_none()
        .bg(color(tokens(cx).line))
}

/// Where the line can be grabbed, `at` the line from the left of the row that holds the panels.
/// It goes after both panels, so it is over them and takes their clicks within its 6 px.
/// `dragging` keeps it lit while the pointer runs ahead of it. `on_press` is given where the
/// pointer went down, so the panel moves by as much as the pointer, wherever it took the line.
pub fn grab(
    id: &'static str,
    at: Pixels,
    dragging: bool,
    on_press: impl Fn(Pixels, &mut Window, &mut App) + 'static,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let accent = color(tokens(cx).accent);
    div()
        .id(id)
        .test_support()
        .absolute()
        .top_0()
        .bottom_0()
        .left(at - px(2.))
        .w(px(GRAB))
        .occlude()
        .cursor_col_resize()
        .group(id)
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            on_press(event.position.x, window, cx)
        })
        .on_drag(Drag(id), |_, _, _, cx| cx.new(|_| Ghost))
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(2.))
                .w(px(2.))
                .when(dragging, |lit| lit.bg(accent))
                .group_hover(id, |lit| lit.bg(accent)),
        )
}

/// Where the line between two stacked panels can be grabbed, `at` the line from the top of the
/// column that holds them. As [`grab`], across: `on_press` is given where the pointer went down,
/// and a double click calls `on_double` instead.
pub fn grab_across(
    id: &'static str,
    at: Pixels,
    dragging: bool,
    on_press: impl Fn(Pixels, &mut Window, &mut App) + 'static,
    on_double: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let accent = color(tokens(cx).accent);
    div()
        .id(id)
        .test_support()
        .absolute()
        .left_0()
        .right_0()
        .top(at - px(2.))
        .h(px(GRAB))
        .occlude()
        .cursor_row_resize()
        .group(id)
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            if event.click_count == 2 {
                on_double(window, cx)
            } else {
                on_press(event.position.y, window, cx)
            }
        })
        .on_drag(Drag(id), |_, _, _, cx| cx.new(|_| Ghost))
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(2.))
                .h(px(2.))
                .when(dragging, |lit| lit.bg(accent))
                .group_hover(id, |lit| lit.bg(accent)),
        )
}

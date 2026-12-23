//! A double click on a control of the title bar does not zoom the window; one on the bar's empty
//! space still does. The test platform does not zoom, so the first test stands a parent that counts
//! double clicks in for gpui-component's `TitleBar`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::Button;
use gpui_kit::test::{TestAppContextExt as _, TestSupportExt as _, TestWindowExt as _};
use gpui_kit::{
    App, AppContext as _, Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels, PlatformInput, Point, Render,
    StatefulInteractiveElement as _, Styled as _, TestAppContext, Window, WindowOptions, div,
    point, px,
};
use qd_desktop::ui;

#[allow(dead_code)]
mod common;

use common::*;

struct Bar {
    zooms: Rc<Cell<usize>>,
    clicks: Rc<Cell<usize>>,
}

impl Render for Bar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let zooms = self.zooms.clone();
        let clicks = self.clicks.clone();
        div()
            .id("bar")
            .size_full()
            .flex()
            .on_click(move |event, _, _| {
                if event.click_count() == 2 {
                    zooms.set(zooms.get() + 1);
                }
            })
            .child(ui::button::in_title_bar(
                Button::new("enabled")
                    .label("Run")
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            ))
            .child(ui::button::in_title_bar(
                Button::new("disabled").label("Cancel").disabled(true),
            ))
            .child(div().id("space").w(px(300.)).h(px(28.)).test_support())
    }
}

#[gpui_kit::test]
async fn a_double_click_on_a_control_stays_with_the_control(cx: &mut TestAppContext) {
    start(cx, &store(&[]), None);
    let zooms = Rc::new(Cell::new(0));
    let clicks = Rc::new(Cell::new(0));
    let window = cx
        .update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| Bar {
                    zooms: zooms.clone(),
                    clicks: clicks.clone(),
                })
            })
        })
        .unwrap()
        .0;
    cx.update_window(window, |_, window, cx| {
        window.double_click("enabled", cx);
        assert_eq!(clicks.get(), 2, "the button takes both clicks");
        assert_eq!(zooms.get(), 0, "a double click on a button");

        window.double_click("disabled", cx);
        assert_eq!(zooms.get(), 0, "a double click on a disabled button");

        window.double_click("space", cx);
        assert_eq!(zooms.get(), 1, "a double click on the empty space");
    })
    .unwrap();
}

/// A press that keeps propagating after the controls is one the title bar receives, and a
/// second one would zoom the window.
#[gpui_kit::test]
async fn the_title_bar_controls_keep_their_presses(cx: &mut TestAppContext) {
    let saved = store(&[("scratch", "sqlite:///tmp/qd-desktop-scratch.db")]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    let reaches_bar = |window: &mut Window, at: Point<Pixels>, cx: &mut App| {
        let down = window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 2,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count: 2,
            }),
            cx,
        );
        down.propagate
    };
    cx.update_window(window, |_, window, cx| {
        window.click("new-tab", cx);
        window.render_frame(cx);
        for id in [
            "toggle-sidebar",
            "connection",
            "run",
            "run-script",
            "cancel",
            "history",
        ] {
            let control = window.find(id).bounds();
            assert!(
                !reaches_bar(window, control.center(), cx),
                "a press on {id} reached the title bar"
            );
            window.render_frame(cx);
        }
        // The gap between Run Script and Cancel is the bar's own space.
        let cancel = window.find("cancel").bounds();
        let gap = point(cancel.left() - px(4.), cancel.center().y);
        assert!(reaches_bar(window, gap, cx), "a press between two buttons");
    })
    .unwrap();
}

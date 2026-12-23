//! Keyboard focus in dialogs: `Tab` reaches the buttons and stays in the dialog, `Space` presses
//! the focused button, `Enter` stays the dialog's. The delete dialog has Enter as Cancel, so a
//! wrong Enter would delete. A question with no field opens with the focus on the button of
//! `Enter`, its colored one, on the right.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{TestAppContext, Window};

#[allow(dead_code)]
mod common;

use common::*;

fn focused(window: &mut Window, id: &'static str) -> bool {
    window.within("delete-dialog").find(id).focused() == Some(true)
}

fn left(window: &mut Window, id: &'static str) -> f32 {
    f32::from(window.within("delete-dialog").find(id).bounds().origin.x)
}

async fn open_delete_dialog(cx: &mut TestAppContext) -> (Saved, gpui_kit::AnyWindowHandle) {
    let saved = store(&[
        ("keep", "sqlite:///tmp/qd-desktop-keep.db"),
        ("scratch", "sqlite:///tmp/qd-desktop-scratch.db"),
    ]);
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(1), cx);
        window.click("menu-delete", cx);
    });
    (saved, window)
}

#[gpui_kit::test]
async fn the_question_opens_on_its_enter_button(cx: &mut TestAppContext) {
    let (_saved, window) = open_delete_dialog(cx).await;
    act(cx, window, |window, _| {
        assert!(shows(window, "delete-dialog"));
        assert!(focused(window, "cancel"), "Enter is Cancel here");
        assert!(!focused(window, "confirm-delete"));
        assert!(
            left(window, "confirm-delete") < left(window, "cancel"),
            "the button of Enter is on the right"
        );
        assert!(
            window
                .within("delete-dialog")
                .try_find("title-icon")
                .is_none(),
            "only the question before dangerous statements has an icon"
        );
    });
}

#[gpui_kit::test]
async fn tab_goes_through_the_buttons_and_stays_in_the_dialog(cx: &mut TestAppContext) {
    let (_saved, window) = open_delete_dialog(cx).await;
    act(cx, window, |window, cx| {
        assert!(focused(window, "cancel"));
        window.press("tab", cx);
        assert!(
            focused(window, "confirm-delete"),
            "Tab wraps inside the dialog"
        );
        window.press("tab", cx);
        assert!(focused(window, "cancel"));
        window.press("shift-tab", cx);
        assert!(focused(window, "confirm-delete"));
        window.press("shift-tab", cx);
        assert!(focused(window, "cancel"), "Shift-Tab wraps too");
    });
}

#[gpui_kit::test]
async fn enter_on_a_focused_button_is_still_the_dialogs(cx: &mut TestAppContext) {
    let (saved, window) = open_delete_dialog(cx).await;
    act(cx, window, |window, cx| {
        window.press("tab", cx);
        assert!(focused(window, "confirm-delete"));
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(!shows(window, "delete-dialog"));
    });
    pause(cx).await;
    assert_eq!(
        saved.list().len(),
        2,
        "Enter is Cancel here, not the focused Delete"
    );
}

#[gpui_kit::test]
async fn space_presses_the_focused_button(cx: &mut TestAppContext) {
    let (saved, window) = open_delete_dialog(cx).await;
    act(cx, window, |window, cx| {
        assert!(focused(window, "cancel"));
        window.press("space", cx);
        window.render_frame(cx);
        assert!(!shows(window, "delete-dialog"));
    });
    pause(cx).await;
    assert_eq!(saved.list().len(), 2);

    act(cx, window, |window, cx| {
        window.right_click(row(1), cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| {
        window.press("tab", cx);
        window.press("space", cx);
    });
    settle(cx, window, "the row to go", |window, _| {
        window.try_find(row(1)).is_none() && window.try_find(row(0)).is_some()
    })
    .await;
    assert_eq!(saved.list().len(), 1);
}

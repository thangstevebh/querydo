//! About querydo: the build it names, its buttons and the ways it closes.

use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Action as _, AnyWindowHandle, Bounds, Pixels, TestAppContext};
use qd_desktop::{ShowAbout, about};

#[allow(dead_code)]
mod common;

use common::*;

async fn open_about(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        window.dispatch_action(ShowAbout.boxed_clone(), cx)
    });
    settle(cx, window, "About", |window, _| {
        shows(window, "about-dialog")
    })
    .await;
}

async fn about_closed(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "About to close", |window, _| {
        !shows(window, "about-dialog")
    })
    .await;
}

#[gpui_kit::test]
async fn about_names_the_build_and_closes_on_ok_enter_and_esc(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    open_about(cx, window).await;
    act(cx, window, |window, _| {
        let version = label(window, "about-version");
        assert_eq!(version, about::version_line());
        assert!(
            version.starts_with(&format!("Version {} (", env!("CARGO_PKG_VERSION"))),
            "{version}"
        );
        assert!(version.contains(about::COMMIT), "{version}");
        assert_eq!(
            version.ends_with(", debug build)"),
            cfg!(debug_assertions),
            "{version}"
        );
        let built = label(window, "about-built");
        assert_eq!(built, about::built_line());
        assert!(built.starts_with(&format!("Built {} for ", about::BUILT)));
        assert!(
            !has_title_icon(window, "about-dialog"),
            "no icon in its title"
        );
        opens_on(window, "about-dialog", "about-ok", &["about-licenses"]);
        let panel = window.find("about-dialog").bounds();
        assert_eq!(f32::from(panel.size.width), 380.);
        let icon = window.find("about-icon").bounds();
        assert_eq!(
            (f32::from(icon.size.width), f32::from(icon.size.height)),
            (64., 64.)
        );
        let middle = |bounds: Bounds<Pixels>| f32::from(bounds.origin.x + bounds.size.width / 2.);
        assert_eq!(middle(icon), middle(panel), "centred");
        let version = window.find("about-version").bounds();
        assert!(icon.bottom() < version.top(), "the icon is above the name");
        for id in ["about-ok", "about-licenses"] {
            let height = f32::from(window.find(id).bounds().size.height);
            assert_eq!(height, 28., "{id} is {height} high");
        }
    });
    act(cx, window, |window, cx| window.press("enter", cx));
    about_closed(cx, window).await;

    open_about(cx, window).await;
    act(cx, window, |window, cx| window.press("escape", cx));
    about_closed(cx, window).await;

    open_about(cx, window).await;
    act(cx, window, |window, cx| window.click("about-ok", cx));
    about_closed(cx, window).await;
}

/// Run from `target/`, the app has no notices beside it: the button is off and says why.
#[gpui_kit::test]
async fn third_party_licenses_is_off_outside_the_app(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    open_about(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("about-licenses").disabled(), Some(true));
        assert!(window.try_find("about-licenses-off").is_none());
    });
    act(cx, window, |window, cx| {
        window.hover("about-licenses-tip", cx)
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "about-licenses-off"),
            "In the packaged app only."
        );
    });
    act(cx, window, |window, cx| window.click("about-licenses", cx));
    act(cx, window, |window, _| {
        assert!(shows(window, "about-dialog"), "a click on it does nothing");
    });
}

/// Over another dialog, About waits: the menu item does nothing.
#[gpui_kit::test]
async fn about_does_not_open_over_another_dialog(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx)
    });
    settle(cx, window, "the connection dialog", |window, _| {
        shows(window, "connection-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        window.dispatch_action(ShowAbout.boxed_clone(), cx)
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "about-dialog"));
        assert!(shows(window, "connection-dialog"));
    });
}

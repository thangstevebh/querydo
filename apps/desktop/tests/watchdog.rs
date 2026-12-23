//! The watchdog follows whether macOS presents the main window (`src/watchdog.rs`): App Nap slows
//! the timers of an app whose window is hidden, so late beats then are not the main thread's. A
//! file of its own, since the flag is the whole process's.

use gpui_kit::{TestAppContext, WindowVisibility};
use qd_desktop::watchdog;

#[allow(dead_code)]
mod common;

use common::*;

#[gpui_kit::test]
async fn the_watchdog_follows_the_window(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    cx.run_until_parked();
    assert!(watchdog::is_window_visible());

    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    cx.run_until_parked();
    assert!(!watchdog::is_window_visible());

    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    cx.run_until_parked();
    assert!(watchdog::is_window_visible());
}

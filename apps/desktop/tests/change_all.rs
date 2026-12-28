//! Update All… and Delete All… of a collection of documents, on the MongoDB 9.0 of
//! `docker/compose.yml`: what the user reads before it, the run in the tab, and what is on the
//! server then, counted by another client. Each test has a collection of its own, in a database
//! that only these tests write to.

use std::time::{Duration, Instant};

use bson::doc;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, Focusable as _, TestAppContext, Window,
};
use qd_desktop::bulk_dialog::BulkDialog;
use qd_desktop::history::History;
use qd_desktop::{CloseTab, DeleteAll, DisconnectConnection, Quit, UpdateAll};
use qd_store::{EntryKind, Environment, HistoryQuery, Status};
use qd_tunnel::testing::Proxy;

#[allow(dead_code)]
mod common;
#[path = "change_all/grid.rs"]
mod grid;
#[path = "change_all/leaving.rs"]
mod leaving;
#[path = "change_all/review.rs"]
mod review;
#[path = "change_all/run.rs"]
mod run;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-mongodb/tests/common/server.rs"]
mod server;
#[allow(dead_code)]
#[path = "common/shop.rs"]
mod shop;

use common::*;
use server::Server;
use shop::*;

/// The columns of the grid, after the row numbers.
const ID: usize = 1;
const STATUS: usize = 2;
const TOTAL: usize = 3;

fn dialog(window: &Window, cx: &App) -> Entity<BulkDialog> {
    let main = main_window(window, cx).read(cx);
    main.bulk_dialog().expect("the dialog").clone()
}

/// The menu of the button, and one of its items.
fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, item: &'static str) {
    click(cx, window, "change-all");
    click(cx, window, item);
    frame(cx, window);
}

fn write_change(cx: &mut TestAppContext, window: AnyWindowHandle, change: &str) {
    act(cx, window, |window, cx| {
        let editor = dialog(window, cx).read(cx).editor().unwrap().clone();
        put(window, cx, &editor, change);
        window.render_frame(cx);
    });
    frame(cx, window);
}

/// Update All…, `change` and Review…, up to what there is to agree to.
async fn review(cx: &mut TestAppContext, window: AnyWindowHandle, change: &str) {
    choose(cx, window, "change-all-update");
    write_change(cx, window, change);
    press(cx, window, "cmd-enter");
    reviewed(cx, window).await;
}

async fn reviewed(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the review", |window, _| {
        window.try_find("bulk-run").is_some() || window.try_find("bulk-said").is_some()
    })
    .await;
}

fn type_name(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    act(cx, window, |window, cx| fill(window, "bulk-name", name, cx));
    frame(cx, window);
}

/// What the line of the last run says, once it has ended and the grid was read again.
async fn told(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    settle(cx, window, "the end of the run", |window, cx| {
        let over = view_of(window, cx, |view, _| view.changing().is_none());
        over && window.try_find("bulk-told").is_some()
            && !window
                .try_find("edit-state")
                .and_then(|state| state.label().map(str::to_owned))
                .is_some_and(|label| label.starts_with("Read-only until"))
    })
    .await;
    said(cx, window, "bulk-told").unwrap()
}

/// The run stands at a document that another client holds.
async fn stands(cx: &mut TestAppContext, window: AnyWindowHandle) -> usize {
    let mut last = (0, Instant::now());
    let mut at = 0;
    settle(cx, window, "a run under way", |window, cx| {
        let done = view_of(window, cx, |view, _| {
            view.changing().map_or(0, |it| it.progress.done)
        });
        if last.0 != done {
            last = (done, Instant::now());
        }
        at = done as usize;
        done > 0 && last.1.elapsed() > Duration::from_millis(300)
    })
    .await;
    at
}

/// What `⌘C` takes from the grid.
fn copied(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    press(cx, window, "cmd-c");
    clipboard(cx)
}

/// Types `text` over the value of a cell.
fn samples(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        (0usize..)
            .map_while(|ix| window.try_find(("bulk-sample", ix)))
            .map(|row| row.label().unwrap_or_default().to_owned())
            .collect()
    })
    .unwrap()
}

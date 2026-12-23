//! What checks before a run cost the editor, ignored by default:
//! `cargo test --release -p qd-desktop --test check_timing -- --ignored --nocapture --test-threads 1`.
//! Nothing here names the checks, so the same file times a build without them.

use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, TestAppContext, Window};
use qd_core::ConnectionConfig;
use qd_desktop::catalogs::Catalogs;
use qd_store::{AddOptions, Prompt};

#[allow(dead_code)]
mod common;

use common::*;

const NAMESPACE: &str = "qd_check_timing";

fn tables() {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {NAMESPACE} cascade;
             create schema {NAMESPACE};
             create table {NAMESPACE}.orders (id integer primary key, status text, total numeric);"
        ),
    );
}

/// 10,000 statements, each with a column the table does not have.
fn big() -> String {
    (0..10_000)
        .map(|line| {
            format!("select o.id, o.statsu from {NAMESPACE}.orders o where o.id = {line};\n")
        })
        .collect()
}

fn line_start(text: &str, line: usize) -> usize {
    text.split_inclusive('\n').take(line).map(str::len).sum()
}

async fn draft_on_postgres(cx: &mut TestAppContext) -> AnyWindowHandle {
    let (config, password) = ConnectionConfig::from_url(&postgres_url()).unwrap();
    let saved = store(&[]);
    saved
        .store
        .add(
            "pg",
            &config,
            AddOptions::default(),
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| keys(window, &["cmd-i"], cx));
    settle(cx, window, "the metadata connection", |window, cx| {
        connected(window, cx)
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
    window
}

fn connected(window: &Window, cx: &App) -> bool {
    main_window(window, cx)
        .read(cx)
        .active_query()
        .and_then(|tab| tab.read(cx).connection())
        .and_then(|id| Catalogs::get(id, cx))
        .is_some_and(|metadata| metadata.is_connected())
}

fn set_text(window: &mut Window, text: &str, cursor: usize, cx: &mut App) {
    let editor = main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor");
    editor.update(cx, |editor, cx| {
        editor.set_value(text.to_owned(), window, cx);
        editor.set_selected_range(cursor..cursor, cx);
        editor.focus(window, cx);
    });
    window.render_frame(cx);
}

fn put_cursor(window: &mut Window, at: usize, cx: &mut App) {
    let editor = main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor");
    editor.update(cx, |editor, cx| editor.set_selected_range(at..at, cx));
    window.render_frame(cx);
}

/// A second and a half for a check, as the editor's timer counts it, and time for the server.
async fn rest(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(1500));
    pause(cx).await;
    pause(cx).await;
}

/// A key in the editor over 10,000 statements, the frame after it included, with the marks of four
/// checked statements and the cursor in one of them, against 7.8 ms.
#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn time_a_key_in_the_editor_over_ten_thousand_lines(cx: &mut TestAppContext) {
    tables();
    let window = draft_on_postgres(cx).await;
    let text = big();
    act(cx, window, |window, cx| {
        set_text(window, &text, line_start(&text, 100) + 20, cx)
    });
    rest(cx).await;
    for line in [2_000, 4_000, 5_000] {
        act(cx, window, |window, cx| {
            put_cursor(window, line_start(&text, line) + 20, cx)
        });
        rest(cx).await;
    }
    // The frame of the last answer is not the first key's.
    act(cx, window, |_, _| {});
    let mut times = Vec::new();
    for key in ["x", "backspace", "s", "t", "a", "t", "u", "s"] {
        let started = Instant::now();
        act(cx, window, |window, cx| {
            if key == "backspace" {
                window.press(key, cx);
            } else {
                window.input(key, cx);
            }
        });
        act(cx, window, |_, _| {});
        times.push(started.elapsed());
    }
    eprintln!("keys: {times:?}");
    let slowest = times.iter().max().unwrap();
    eprintln!("slowest key: {slowest:?}");
    assert!(*slowest < Duration::from_millis(16), "slowest {slowest:?}");
}

/// `.` asks for the columns of a table the tree has not read, right after a check went to the
/// metadata connection: the menu against 100 ms.
#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn time_suggestions_while_a_check_runs(cx: &mut TestAppContext) {
    tables();
    let window = draft_on_postgres(cx).await;
    act(cx, window, |window, cx| {
        type_text(
            window,
            &format!("select o.statsu from {NAMESPACE}.orders o where o"),
            cx,
        )
    });
    cx.executor().advance_clock(Duration::from_millis(1000));
    let started = Instant::now();
    act(cx, window, |window, cx| type_text(window, ".", cx));
    suggests(cx, window, "id").await;
    let took = started.elapsed();
    eprintln!("suggestions: {took:?}");
    assert!(took < Duration::from_millis(100), "{took:?}");
}

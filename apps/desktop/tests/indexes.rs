//! Create Index… and Drop Index… of a collection of documents, on the MongoDB 9.0 of
//! `docker/compose.yml`: what the user reads before either, the indexes in Properties and in the
//! tree while the server is at them, and what is on the server then, as another client sees it.

use std::time::{Duration, Instant};

use bson::{DateTime, Document, doc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, TestAppContext, Window, point, px,
    size,
};
use qd_desktop::drop_index_dialog::DropIndexDialog;
use qd_desktop::index_dialog::IndexDialog;
use qd_desktop::{CloseTab, DisconnectConnection};
use qd_store::{DocumentsWrite, Entry, Environment, Status};
use qd_tunnel::testing::Proxy;

#[path = "indexes/building.rs"]
mod building;
#[allow(dead_code)]
mod common;
#[path = "indexes/create.rs"]
mod create;
#[path = "indexes/drop.rs"]
mod drop;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-mongodb/tests/common/server.rs"]
mod server;
#[allow(dead_code)]
#[path = "common/shop.rs"]
mod shop;

use common::*;
use shop::*;

impl Shop {
    /// Properties of the collection, read.
    async fn properties(&self, cx: &mut TestAppContext) {
        click(cx, self.window, "page-properties");
        self.is_listed(cx).await;
    }

    async fn is_listed(&self, cx: &mut TestAppContext) {
        settle(cx, self.window, "the indexes", |window, cx| {
            !view_of(window, cx, |view, _| view.is_running()) && shows(window, "part-grid")
        })
        .await;
    }

    /// The indexes on the server, as it lists them.
    fn indexes(&self) -> Vec<Document> {
        let answer = self.ask(doc! { "listIndexes": self.name });
        let first = answer.get_document("cursor").unwrap();
        let first = first.get_array("firstBatch").unwrap().iter();
        first.map(|it| it.as_document().unwrap().clone()).collect()
    }

    fn index_names(&self) -> Vec<String> {
        let names = self.indexes().into_iter();
        names
            .map(|it| it.get_str("name").unwrap().to_owned())
            .collect()
    }

    fn index(&self, name: &str) -> Document {
        let mut indexes = self.indexes().into_iter();
        let found = indexes.find(|it| it.get_str("name").unwrap() == name);
        found.unwrap_or_else(|| panic!("no index {name}: {:?}", self.index_names()))
    }

    /// Another client makes one.
    fn has_index(&self, name: &str, keys: Document) {
        let index = doc! { "key": keys, "name": name };
        self.ask(doc! { "createIndexes": self.name, "indexes": [index] });
    }
}

fn index_dialog(window: &Window, cx: &App) -> Entity<IndexDialog> {
    let main = main_window(window, cx).read(cx);
    main.index_dialog().expect("Create Index…").clone()
}

fn drop_dialog(window: &Window, cx: &App) -> Entity<DropIndexDialog> {
    let main = main_window(window, cx).read(cx);
    main.drop_index_dialog().expect("Drop Index…").clone()
}

fn type_key(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, path: &str) {
    act(cx, window, |window, cx| {
        let editor = index_dialog(window, cx).read(cx).key_editor(row).cloned();
        put(window, cx, &editor.expect("the row of a key"), path);
        window.render_frame(cx);
    });
    frame(cx, window);
}

/// The way the key at `row` goes, by its place in the menu.
fn pick_order(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, item: usize) {
    click(cx, window, ("index-order", row));
    click(cx, window, ("index-order-item", item));
    frame(cx, window);
}

fn type_condition(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| {
        let editor = index_dialog(window, cx).read(cx).condition_editor().clone();
        put(window, cx, &editor, text);
        window.render_frame(cx);
    });
    frame(cx, window);
}

fn type_in(cx: &mut TestAppContext, window: AnyWindowHandle, field: &'static str, text: &str) {
    act(cx, window, |window, cx| fill(window, field, text, cx));
    frame(cx, window);
}

/// The line over Properties that begins with `start`.
async fn line_starting(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    let mut found = String::new();
    settle(cx, window, start, |window, _| {
        let mut lines = told(window).into_iter();
        match lines.find(|line| line.starts_with(start)) {
            Some(line) => found = line,
            None => return false,
        }
        true
    })
    .await;
    found
}

/// The command of the dialog, on one line.
fn command(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let command = said(cx, window, "index-command").expect("a command");
    command.replace("(\n  ", "(").replace(",\n  ", ", ")
}

/// The lines over Properties about indexes.
fn told(window: &Window) -> Vec<String> {
    // Each has a number of its own, which runs have too.
    let lines = (0usize..40).filter_map(|id| window.try_find(("index-told", id)));
    lines
        .map(|line| line.label().unwrap_or_default().to_owned())
        .collect()
}

/// The first button `name` of those lines.
fn line_button(window: &Window, name: &'static str) -> ElementId {
    let ids = (0usize..40).map(|id| ElementId::from((name, id)));
    let mut there = ids.filter(|id| window.try_find(id.clone()).is_some());
    there.next().unwrap_or_else(|| panic!("no {name}"))
}

/// The cells of the rows of Properties, as `⌘C` would take them.
fn rows(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<Vec<String>> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let table = view_of(window, cx, |view, _| view.shown_table()).expect("the grid");
        let grid = table.read(cx).delegate();
        let text = |value: &qd_core::Value| match value {
            qd_core::Value::Text(text) => text.to_string(),
            _ => String::new(),
        };
        let row = |row| {
            let cells = 0..grid.columns().len();
            cells
                .map(|col| grid.with_shown_value(row, col, text).unwrap())
                .collect()
        };
        (0..grid.row_count()).map(row).collect()
    })
    .unwrap()
}

fn row_of(cx: &mut TestAppContext, window: AnyWindowHandle, index: &str) -> usize {
    let rows = rows(cx, window);
    let at = rows.iter().position(|row| row[0] == index);
    at.unwrap_or_else(|| panic!("no row of {index}: {rows:?}"))
}

/// Right-click on the row of `index` in Properties.
async fn menu_of(cx: &mut TestAppContext, window: AnyWindowHandle, index: &str) {
    let row = row_of(cx, window, index);
    act(cx, window, |window, cx| {
        window.right_click(cell(row, 1), cx)
    });
    appears(cx, window, "index-menu").await;
}

/// The command of an entry of the history, and whether the server was left at it.
fn kept(entry: &Entry) -> (String, bool) {
    let write = DocumentsWrite::parse(entry.sql.as_deref().unwrap()).expect("a write");
    let index = write.index.expect("of an index");
    (write.command, index.goes_on)
}

/// Why a button is off, as the mouse over it finds out.
async fn off_because(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    button: &'static str,
    tooltip: &'static str,
) -> String {
    act(cx, window, |window, cx| {
        assert_eq!(window.find(button).disabled(), Some(true));
        window.hover("properties-title", cx);
        window.hover(button, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    appears(cx, window, tooltip).await;
    said(cx, window, tooltip).unwrap()
}

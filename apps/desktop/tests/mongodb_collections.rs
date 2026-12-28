//! New Collection…, Drop Collection… and Drop View… of the tree, on the MongoDB 9.0 of
//! `docker/compose.yml`: what the user reads before each, what the tree and the tabs show then, and
//! what is on the server, as another client sees it. Each test has a database of its own.

use std::time::{Duration, Instant};

use bson::{Document, doc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, Window};
use qd_desktop::CloseTab;
use qd_desktop::drop_collection_dialog::DropCollectionDialog;
use qd_desktop::new_collection_dialog::NewCollectionDialog;
use qd_desktop::tree::NodeKey;
use qd_desktop::workspace::Workspaces;
use qd_store::{DocumentsWrite, Entry, Environment, Status};
use qd_tunnel::testing::Proxy;

#[allow(dead_code)]
mod common;
#[path = "mongodb_collections/create.rs"]
mod create;
#[path = "mongodb_collections/drop.rs"]
mod drop;
#[path = "mongodb_collections/gone.rs"]
mod gone;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-mongodb/tests/common/server.rs"]
mod server;
#[allow(dead_code)]
#[path = "common/shop.rs"]
mod shop;

use common::folders::{menu_items, selected};
use common::*;
use server::Server;
use shop::*;

/// The columns of the grid, after the row numbers.
const STATUS: usize = 2;

fn own(database: &'static str) -> Setup {
    Setup {
        database: Some(database),
        ..Setup::default()
    }
}

fn production(database: &'static str) -> Setup {
    let [production, ..] = Environment::built_in();
    Setup {
        environment: Some(production),
        ..own(database)
    }
}

/// The network between the app and the server.
fn proxy() -> Proxy {
    let config = Server::Main.config("qd");
    CLIENTS.block_on(Proxy::start((config.host.unwrap(), config.port.unwrap())))
}

/// `orders` in a database of its own, its row in the tree, and no tab.
async fn listed(cx: &mut TestAppContext, documents: Vec<Document>, setup: Setup) -> Shop {
    let shop = Shop::before(cx, "orders", documents, setup);
    let window = shop.window;
    tree_shows(cx, window, &["shop-dev"]).await;
    act(cx, window, |window, cx| {
        open_node(window, &["shop-dev"], cx);
        window.activate_window();
    });
    tree_shows(cx, window, &["shop-dev", shop.database, "orders"]).await;
    pause(cx).await;
    shop
}

impl Shop {
    /// The collections and the views of the database, by name.
    fn there(&self) -> Vec<String> {
        let answer = self.ask(doc! { "listCollections": 1, "nameOnly": true });
        let first = answer.get_document("cursor").unwrap();
        let first = first.get_array("firstBatch").unwrap().iter();
        let names = first.map(|it| it.as_document().unwrap().get_str("name").unwrap());
        // That of the views is of the server itself.
        let names = names.filter(|name| !name.starts_with("system."));
        let mut names: Vec<_> = names.map(str::to_owned).collect();
        names.sort();
        names
    }

    fn has_view(&self, name: &str, on: &str, pipeline: Vec<Document>) {
        self.ask(doc! { "create": name, "viewOn": on, "pipeline": pipeline });
    }

    /// The menu of a row under the connection.
    fn menu(&self, cx: &mut TestAppContext, path: &[&str]) {
        let mut whole = vec!["shop-dev"];
        whole.extend(path);
        act(cx, self.window, |window, cx| {
            let ix = place(window, cx, &whole);
            let id = reveal(window, ix, cx);
            window.right_click(id, cx);
            window.render_frame(cx);
        });
        frame(cx, self.window);
    }

    /// New Collection… of the database.
    async fn new_collection(&self, cx: &mut TestAppContext) {
        self.menu(cx, &[self.database]);
        click(cx, self.window, "menu-new-collection");
        appears(cx, self.window, "new-collection-dialog").await;
    }

    /// Drop Collection… or Drop View… of `name`, up to what the server said.
    async fn drop_of(&self, cx: &mut TestAppContext, name: &str) {
        self.menu(cx, &[self.database, name]);
        click(cx, self.window, "menu-drop-collection");
        settle(cx, self.window, "the review", |window, _| {
            shows(window, "drop-collection-command") || shows(window, "drop-collection-error")
        })
        .await;
    }

    /// Agrees to the review of `name`.
    fn agree(&self, cx: &mut TestAppContext, name: &str) {
        type_into(cx, self.window, "drop-collection-name", name);
        click(cx, self.window, "drop-collection-run");
    }

    async fn dropped(&self, cx: &mut TestAppContext, name: &str) {
        self.drop_of(cx, name).await;
        self.agree(cx, name);
        let told = format!("Dropped {}.{name}.", self.database);
        assert_eq!(toast(cx, self.window, "Dropped ").await, told);
    }

    async fn tree_loses(&self, cx: &mut TestAppContext, path: &[&str]) {
        settle(cx, self.window, "the row to go", |window, cx| {
            find(window, cx, path).is_none()
        })
        .await;
    }
}

fn new_dialog(window: &Window, cx: &App) -> Entity<NewCollectionDialog> {
    let main = main_window(window, cx).read(cx);
    main.new_collection_dialog().expect("the dialog").clone()
}

fn drop_dialog(window: &Window, cx: &App) -> Entity<DropCollectionDialog> {
    let main = main_window(window, cx).read(cx);
    main.drop_collection_dialog().expect("the dialog").clone()
}

fn type_into(cx: &mut TestAppContext, window: AnyWindowHandle, field: &'static str, text: &str) {
    act(cx, window, |window, cx| fill(window, field, text, cx));
    frame(cx, window);
}

async fn toast(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    label_starting(cx, window, "toast", start).await
}

fn title(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> String {
    said(cx, window, id).unwrap_or_else(|| panic!("no {id}"))
}

/// The command of an entry that made or dropped a collection.
fn command_of(entry: &Entry) -> String {
    let write = DocumentsWrite::parse(entry.sql.as_deref().unwrap()).expect("a write");
    assert!(write.whole && write.bulk.is_none() && write.index.is_none());
    write.command
}

/// What an item of the menu that is off says of it.
fn why_off(cx: &mut TestAppContext, window: AnyWindowHandle, item: &'static str) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let row = window.find(item);
        assert_eq!(row.disabled(), Some(true), "{item} is on");
        let why = row.description().unwrap_or_default();
        why.to_owned()
    })
    .unwrap()
}

fn no_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    for dialog in ["new-collection-dialog", "drop-collection-dialog"] {
        assert_eq!(said(cx, window, dialog), None);
    }
}

fn row_of(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<(String, String)> {
    let picked = cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        selected(window, cx)
    });
    match picked.unwrap()? {
        NodeKey::Documents(_, database, collection) => {
            Some((database.to_string(), collection.to_string()))
        }
        NodeKey::Database(_, database) => Some((database.to_string(), String::new())),
        _ => None,
    }
}

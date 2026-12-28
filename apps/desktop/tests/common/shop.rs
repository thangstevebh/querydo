//! A window on the MongoDB 9.0 of `docker/compose.yml`, at the tab of a collection that only one test
//! has, in a database that only such tests write to, and another client beside it.

use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bson::{Document, doc};
use gpui_kit::component::input::EditorState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, ElementId, Entity, TestAppContext, Window};
use qd_desktop::documents_tab::DocumentsView;
use qd_desktop::history::History;
use qd_desktop::workspace::Workspaces;
use qd_store::{AddOptions, Entry, EntryKind, Environment, HistoryQuery, Prompt};
use tokio::runtime::Runtime;

use crate::common::*;
use crate::server::{Admin, PASSWORD, Server};

pub static CLIENTS: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

pub const SHOP: &str = "qd_change_all_test";
/// How the connection is set up.
#[derive(Default)]
pub struct Setup {
    pub read_only: bool,
    pub environment: Option<Environment>,
    /// A port of this computer that leads to the server.
    pub port: Option<u16>,
    /// One that only this test has, and that goes with it.
    pub database: Option<&'static str>,
}

/// A collection on the server, and the tab of it in a window in front.
pub struct Shop {
    pub window: AnyWindowHandle,
    pub _saved: Saved,
    pub database: &'static str,
    /// The database goes with the test.
    own: bool,
    pub name: &'static str,
    pub admin: Mutex<Admin>,
}

/// `_id` from 0, `status` open, `total` 100.
pub fn orders(count: i32) -> Vec<Document> {
    (0..count)
        .map(|n| doc! { "_id": n, "status": "open", "total": 100 })
        .collect()
}

impl Shop {
    pub async fn open(
        cx: &mut TestAppContext,
        name: &'static str,
        documents: Vec<Document>,
    ) -> Self {
        Self::with(cx, name, documents, Setup::default()).await
    }

    pub async fn with(
        cx: &mut TestAppContext,
        name: &'static str,
        documents: Vec<Document>,
        setup: Setup,
    ) -> Self {
        let shop = Self::before(cx, name, documents, setup);
        shop.show(cx, name).await;
        shop
    }

    /// Without the tab.
    pub fn before(
        cx: &mut TestAppContext,
        name: &'static str,
        documents: Vec<Document>,
        setup: Setup,
    ) -> Self {
        let database = setup.database.unwrap_or(SHOP);
        let mut admin = CLIENTS.block_on(Server::Main.admin("root"));
        CLIENTS.block_on(async {
            match setup.database {
                Some(own) => admin.run(own, doc! { "dropDatabase": 1 }).await,
                None => admin.ask(SHOP, doc! { "drop": name }).await,
            };
            admin.run(database, doc! { "create": name }).await;
            for some in documents.chunks(10_000) {
                let insert = doc! { "insert": name, "documents": some.to_vec() };
                let answer = admin.run(database, insert).await;
                assert!(!answer.contains_key("writeErrors"), "{answer}");
            }
        });
        let mut config = Server::Main.config("qd");
        config.database = Some(database.into());
        if let Some(port) = setup.port {
            config.port = Some(port);
            config.options.insert("connect_timeout".into(), "1".into());
        }
        let saved = store(&[]);
        let options = AddOptions {
            environment: setup.environment.map(|environment| environment.id),
            read_only: setup.read_only,
            ..AddOptions::default()
        };
        let password = PASSWORD.into();
        saved
            .store
            .add("shop-dev", &config, options, Some(&password), Prompt::Never)
            .unwrap();
        start(cx, &saved, None::<Workspaces>);
        let history = History::open(Some(empty_dir().join("history.sqlite")));
        cx.update(|cx| cx.set_global(history));
        Self {
            window: open_window(cx),
            _saved: saved,
            database,
            own: setup.database.is_some(),
            name,
            admin: Mutex::new(admin),
        }
    }

    /// The tab of a collection of the same database, with its first documents.
    pub async fn show(&self, cx: &mut TestAppContext, name: &str) {
        let window = self.window;
        tree_shows(cx, window, &["shop-dev"]).await;
        act(cx, window, |window, cx| {
            if !is_open(window, cx, &["shop-dev"]) {
                open_node(window, &["shop-dev"], cx)
            }
        });
        let path = ["shop-dev", self.database, name];
        tree_shows(cx, window, &path).await;
        act(cx, window, |window, cx| {
            let ix = place(window, cx, &path);
            let id = reveal(window, ix, cx);
            window.double_click(id, cx);
        });
        self.is_read(cx).await;
        // The keys go to a window in front.
        act(cx, window, |window, _| window.activate_window());
        pause(cx).await;
    }

    pub async fn is_read(&self, cx: &mut TestAppContext) {
        settle(cx, self.window, "the documents", |window, cx| {
            view_of(window, cx, |view, _| {
                !view.is_running() && view.shown_table().is_some()
            })
        })
        .await;
    }

    /// Runs `filter` in the tab.
    pub async fn filter(&self, cx: &mut TestAppContext, filter: &str) {
        self.type_filter(cx, filter);
        click(cx, self.window, "run");
        self.is_read(cx).await;
    }

    pub fn type_filter(&self, cx: &mut TestAppContext, filter: &str) {
        let filter = filter.to_owned();
        act(cx, self.window, |window, cx| {
            let view = view(window, cx);
            view.update(cx, |view, cx| {
                view.filter_text().set_text(filter, window, cx)
            });
        });
    }

    /// Another client's command, in this database.
    pub fn ask(&self, command: Document) -> Document {
        let mut admin = self.admin.lock().unwrap();
        let answer = CLIENTS.block_on(admin.run(self.database, command));
        assert!(!answer.contains_key("writeErrors"), "{answer}");
        answer
    }

    pub fn count(&self, filter: Document) -> usize {
        let stages = vec![doc! { "$match": filter }, doc! { "$count": "n" }];
        let count = doc! { "aggregate": self.name, "pipeline": stages, "cursor": {} };
        let answer = self.ask(count);
        let first = answer.get_document("cursor").unwrap();
        let first = first.get_array("firstBatch").unwrap().first();
        let n = first.map(|it| it.as_document().unwrap().get_i32("n").unwrap());
        n.unwrap_or(0) as usize
    }

    /// Another client changes the documents that `filter` finds.
    pub fn theirs(&self, filter: Document, update: Document) {
        let update = doc! { "q": filter, "u": update, "multi": true };
        self.ask(doc! { "update": self.name, "updates": [update] });
    }

    /// Another client's transaction has written to the document `id`: a run stands still when it
    /// comes there, and gives up after five seconds.
    pub fn hold(&self, id: i32) -> Held<'_> {
        let session = bson::Uuid::new();
        let update = doc! { "q": { "_id": id }, "u": { "$set": { "held": true } } };
        self.ask(doc! {
            "update": self.name, "updates": [update], "lsid": { "id": session },
            "txnNumber": 1_i64, "autocommit": false, "startTransaction": true,
        });
        Held {
            shop: self,
            session,
            over: false,
        }
    }

    /// The last act of a test: nothing of it stays on the server.
    pub fn end(self) {
        match self.own {
            true => self.ask(doc! { "dropDatabase": 1 }),
            false => self.ask(doc! { "drop": self.name }),
        };
    }
}

pub struct Held<'a> {
    shop: &'a Shop,
    session: bson::Uuid,
    over: bool,
}

impl Held<'_> {
    pub fn let_go(mut self) {
        self.abort();
    }

    pub fn abort(&mut self) {
        if std::mem::replace(&mut self.over, true) {
            return;
        }
        let abort = doc! {
            "abortTransaction": 1, "lsid": { "id": self.session }, "txnNumber": 1_i64,
            "autocommit": false,
        };
        let admin = self.shop.admin.lock();
        let mut admin = admin.unwrap_or_else(PoisonError::into_inner);
        CLIENTS.block_on(admin.ask("admin", abort));
    }
}

/// The lock does not outlive a test that failed: the next one would wait for it.
impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.abort();
    }
}

pub fn view(window: &Window, cx: &App) -> Entity<DocumentsView> {
    let main = main_window(window, cx).read(cx);
    main.active_documents().expect("a tab of documents").clone()
}

pub fn view_of<T>(window: &Window, cx: &App, read: impl FnOnce(&DocumentsView, &App) -> T) -> T {
    read(view(window, cx).read(cx), cx)
}

pub fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, |window, cx| {
        window.click(id, cx);
        window.render_frame(cx);
    });
}

pub fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| {
        keys(window, &[key], cx);
        window.render_frame(cx);
    });
}

pub fn frame(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| window.render_frame(cx));
}

pub fn said(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> Option<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some().then(|| label(window, id))
    })
    .unwrap()
}

pub async fn appears(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| window.try_find(id).is_some()).await;
}

pub fn is_off(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.find(id).disabled() == Some(true)
    })
    .unwrap()
}

/// `text` in the place of what the editor holds, as a paste would.
pub fn put(window: &mut Window, cx: &mut App, editor: &Entity<EditorState>, text: &str) {
    let text = text.to_owned();
    editor.update(cx, |editor, cx| {
        let all = 0..editor.value().len();
        editor.set_selected_range(all, cx);
        editor.replace(text, window, cx);
    });
}

/// Types `text` into a cell of the grid, and keeps it.
pub fn edit(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize, text: &str) {
    click(cx, window, cell(row, col));
    act(cx, window, |window, cx| {
        window.double_click(cell(row, col), cx)
    });
    frame(cx, window);
    press(cx, window, "cmd-a");
    act(cx, window, |window, cx| window.input(text, cx));
    press(cx, window, "enter");
    frame(cx, window);
}

pub fn cell_text(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        label(window, cell(row, col))
    })
    .unwrap()
}

/// Documents whose index on `at` takes the server some seconds, and hardly any memory.
pub fn has_places(shop: &Shop) {
    let around = |of_angle: &str, middle: i32| {
        let angle = doc! { "$multiply": ["$$i", std::f64::consts::TAU / 48.0] };
        let place = doc! { "$subtract": [{ "$mod": ["$n", 2 * middle] }, middle] };
        doc! { "$add": [place, { "$multiply": [3, { of_angle: angle }] }] }
    };
    let point = vec![around("$cos", 170), around("$sin", 70)];
    let ring = doc! { "$map": { "input": { "$range": [0, 48] }, "as": "i", "in": point } };
    let closed = doc! { "$concatArrays": ["$r", [{ "$first": "$r" }]] };
    let stages = vec![
        doc! { "$documents": [{ "n": { "$range": [0, 20_000] } }] },
        doc! { "$unwind": "$n" },
        doc! { "$set": { "r": ring } },
        doc! { "$project": {
            "_id": "$n", "n": 1, "at": { "type": "Polygon", "coordinates": [closed] },
        } },
        doc! { "$merge": shop.name },
    ];
    shop.ask(doc! { "aggregate": 1, "pipeline": stages, "cursor": {} });
}

/// The writes of the history, the newest first, once there are `count`.
pub async fn recorded(cx: &mut TestAppContext, count: usize) -> Vec<Entry> {
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let found = store.search(&HistoryQuery::default()).unwrap();
        let writes = found.into_iter();
        let writes: Vec<Entry> = writes
            .filter(|entry| entry.kind == EntryKind::DocumentsWrite)
            .collect();
        if writes.len() == count {
            return writes;
        }
        assert!(Instant::now() < deadline, "{} entries", writes.len());
        cx.executor().timer(Duration::from_millis(10)).await;
        std::thread::sleep(Duration::from_millis(5));
    }
}

//! Properties of a collection of documents: its sizes and indexes, the stages of a view, and what
//! an account may not see.

use qd_store::DocumentsPage;

use super::*;

const MB: i64 = 1024 * 1024;

pub fn asks_sizes(command: &Document) -> bool {
    let stages = command.get_array("pipeline");
    let first = stages.ok().and_then(|stages| stages.first()?.as_document());
    first.is_some_and(|stage| stage.contains_key("$collStats"))
}

pub fn sizes(collection: &str, dropped: bool) -> Reply {
    if collection == "paid" {
        return refused(166, "CommandNotSupportedOnView", "shop.paid is a view");
    }
    if dropped && collection == "orders" {
        return refused(
            26,
            "NamespaceNotFound",
            "Collection [shop.orders] not found.",
        );
    }
    let stats = match collection {
        "long" => doc! {
            "size": 9_000, "count": 1, "storageSize": 4_096, "totalIndexSize": 8_192,
            "indexSizes": { "_id_": 4_096, "items_1__id_-1": 4_096 },
        },
        _ => doc! {
            "size": 372_000_000_i64, "count": 1_000_000, "storageSize": 116 * MB,
            "totalIndexSize": 54 * MB, "indexSizes": { "_id_": 26 * MB, "n_1": 28 * MB },
        },
    };
    list("shop.stats", vec![doc! { "storageStats": stats }])
}

pub fn indexes_of_long() -> Vec<Document> {
    vec![
        doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
        doc! {
            "v": 2, "key": { "items": 1, "_id": -1 }, "name": "items_1__id_-1", "unique": true,
            "sparse": true, "partialFilterExpression": { "items": { "$gt": 5 } },
        },
    ]
}

/// The heads and the cells of the part shown.
fn rows(window: &Window, cx: &App) -> (Vec<String>, Vec<Vec<String>>) {
    let table = documents(window, cx, |view| view.shown_table()).expect("a grid");
    let grid = table.read(cx).delegate();
    let columns = grid.columns().iter();
    let columns = columns.map(|column| column.name.clone()).collect();
    let text = |value: &qd_core::Value| match value {
        qd_core::Value::Null => String::new(),
        qd_core::Value::Text(text) => text.to_string(),
        other => panic!("{other:?}"),
    };
    let cells = |row| {
        let cells = (0..grid.columns().len()).map(|col| {
            grid.with_shown_value(row, col, |value| text(value))
                .unwrap()
        });
        cells.collect()
    };
    (columns, (0..grid.row_count()).map(cells).collect())
}

fn words<const N: usize>(words: [&str; N]) -> Vec<String> {
    words.map(String::from).to_vec()
}

fn part_text(window: &Window, cx: &App) -> String {
    let editor = documents(window, cx, |view| view.text_editor().cloned()).expect("a text");
    editor.read(cx).value().to_string()
}

fn from_tree(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str, item: &'static str) {
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev", "shop", name]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        window.click(item, cx);
    });
}

async fn properties_of(
    cx: &mut TestAppContext,
    server: &Server,
    name: &str,
) -> (AnyWindowHandle, Saved) {
    let (window, saved) = tree(cx, server).await;
    from_tree(cx, window, name, "menu-open-properties");
    appears(cx, window, "properties-title").await;
    (window, saved)
}

async fn appears(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

/// The connection each command of `asked` came over, but the logins.
fn over(server: &Server, asked: &str) -> Vec<usize> {
    let seen = server.fake.seen();
    let of = seen
        .iter()
        .filter(|seen| seen.connection > 0 && seen.name() == asked)
        .filter(|seen| !is_index_look(&seen.command));
    of.map(|seen| seen.connection).collect()
}

const FACTS: &str = "About 1,000,000 documents · 170 MB in all: 116 MB data, 54 MB indexes · \
                     372 B a document on average";

#[gpui_kit::test]
async fn a_collection_says_its_sizes_and_its_indexes(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    let asked = server.asked().len();
    click(cx, window, "page-properties");
    label_starting(cx, window, "properties-facts", FACTS).await;
    assert_eq!(
        server.asked()[asked..],
        [
            "listCollections -",
            "listIndexes orders",
            "currentOp -",
            "aggregate orders"
        ]
    );
    let find = over(&server, "find");
    assert_ne!(
        over(&server, "aggregate"),
        find,
        "over a connection of its own"
    );
    act(cx, window, |window, cx| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(label(window, "properties-title"), "orders");
        assert_eq!(
            ["part-indexes", "part-json"].map(|id| label(window, id)),
            ["Indexes 2", "JSON"]
        );
        assert!(!shows(window, "part-definition"));
        assert_eq!(
            rows(window, cx),
            (
                words(["Name", "Keys", "Unique", "Options", "Size"]),
                vec![
                    words(["_id_", "_id ↑", "✓", "", "26 MB"]),
                    words(["n_1", "n ↑", "", "", "28 MB"]),
                ]
            )
        );
        assert!(label(window, "properties-read-at").starts_with("Read at "));
        for id in [
            "value-panel-button",
            "documents-filter",
            "result-rows",
            "pipeline-pane",
        ] {
            assert!(!shows(window, id), "{id}");
        }
        assert_eq!(window.find("run").disabled(), Some(true));
        assert_eq!(window.find("run-script").disabled(), Some(true));
        window.click(cell(1, 1), cx);
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "n_1");
    // Neither the cell of an index nor what it says leads anywhere.
    press(cx, window, "cmd-down");
    press(cx, window, "cmd-f");
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders"]);
        assert!(shows(window, "result-find-bar"));
    });
    press(cx, window, "escape");

    click(cx, window, "part-json");
    act(cx, window, |window, cx| {
        let json = "{\n  \"name\": \"orders\",\n  \"type\": \"collection\",\n  \"options\": {}\n}";
        assert_eq!(part_text(window, cx), json);
        window.click("json-copy", cx);
    });
    assert!(clipboard(cx).starts_with("{\n  \"name\": \"orders\""));
    label_starting(cx, window, "toast", "Copied the JSON.").await;
    press(cx, window, "cmd-f");
    act(cx, window, |window, _| {
        assert!(shows(window, "find-bar"), "Find finds in the JSON")
    });

    let asked = server.asked().len();
    click(cx, window, "read-again");
    settle(cx, window, "the answers", |window, cx| {
        let running = documents(window, cx, |view| view.is_running());
        server.asked().len() == asked + 4 && !running
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(
            shows(window, "find-bar"),
            "the part and its text keep their place"
        );
        window.click("page-data", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "result-rows"), "3 documents");
        assert!(shows(window, "value-panel-button"));
    });
    assert_eq!(server.count("find"), 1, "the documents are not read again");
}

/// Everything the server says an index sets, in the words the user would type to make one.
#[gpui_kit::test]
async fn an_index_says_all_that_it_sets(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = properties_of(cx, &server, "long").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "properties-facts"),
            "About 1 document · 12 KB in all: 4 KB data, 8 KB indexes · 8.8 KB a document on \
             average"
        );
        let (_, rows) = rows(window, cx);
        assert_eq!(
            rows[1],
            [
                "items_1__id_-1",
                "items ↑, _id ↓",
                "✓",
                "sparse: true, partialFilterExpression: {items: {$gt: 5}}",
                "4 KB",
            ]
        );
    });
}

#[gpui_kit::test]
async fn a_view_shows_its_stages(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = properties_of(cx, &server, "paid").await;
    let stages = "[\n  {$match: {status: 'paid'}},\n  {$limit: 5},\n]";
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "properties-title"), "paid");
        assert_eq!(label(window, "properties-facts"), "View on orders");
        assert_eq!(label(window, "part-definition"), "Definition");
        assert!(!shows(window, "part-indexes"));
        assert_eq!(part_text(window, cx), stages);
        window.click("json-copy", cx);
    });
    assert_eq!(clipboard(cx), stages);
    label_starting(cx, window, "toast", "Copied the definition.").await;
    assert_eq!(
        server.asked(),
        ["listCollections -"],
        "a view takes nothing, and to count it the server would read all of it"
    );
    click(cx, window, "part-json");
    act(cx, window, |window, cx| {
        assert!(part_text(window, cx).contains("\"viewOn\": \"orders\""));
    });
}

/// Open Properties of the tree reads no document until Data is asked for.
#[gpui_kit::test]
async fn open_properties_of_the_tree_reads_no_document(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = properties_of(cx, &server, "orders").await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders"]);
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(label(window, "status-session"), "Connected");
        assert_eq!(label(window, "cursor-position"), "shop.orders");
    });
    assert_eq!(server.count("find"), 0);
    click(cx, window, "page-pipeline");
    pause(cx).await;
    assert_eq!(
        server.count("aggregate"),
        1,
        "a pipeline runs only when asked"
    );
    click(cx, window, "page-data");
    label_starting(cx, window, "result-rows", "3 documents").await;

    // The tab there comes to the front at the part asked for, and asks nothing again.
    let asked = server.asked().len();
    from_tree(cx, window, "orders", "menu-open-properties");
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders"]);
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert!(shows(window, "properties-title"));
    });
    from_tree(cx, window, "orders", "menu-open-collection");
    act(cx, window, |window, _| {
        assert_eq!(window.find("page-data").selected(), Some(true));
        assert_eq!(label(window, "result-rows"), "3 documents");
    });
    pause(cx).await;
    assert_eq!(server.asked().len(), asked);
}

/// The tab comes back at Properties, and waits for Load.
#[gpui_kit::test]
async fn a_tab_comes_back_at_properties_and_waits_for_load(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    open_tree(cx, window).await;
    from_tree(cx, window, "orders", "menu-open-properties");
    appears(cx, window, "properties-title").await;
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        let workspace = workspace(&dir);
        assert_eq!(workspace.index.documents[0].page, DocumentsPage::Properties);
        cx.set_global(workspace);
    });
    let asked = server.asked().len();
    let window = open_window(cx);
    open_tree(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(
            label(window, "collection-load"),
            "orders is not loaded.\nLoad connects to shop-dev and reads it."
        );
        assert!(!shows(window, "read-again"));
    });
    pause(cx).await;
    // The new window's tree is another first connection, which `asked` does not know.
    let tabs = |server: &Server| server.count("aggregate");
    assert_eq!(tabs(&server), 1, "{:?}", &server.asked()[asked..]);
    press(cx, window, "cmd-enter");
    appears(cx, window, "properties-title").await;
    assert_eq!(tabs(&server), 2);
    assert_eq!(server.count("find"), 0);
}

/// An account that reads the documents and may not see the rest: what it may see is there.
#[gpui_kit::test]
async fn what_an_account_may_not_see_is_left_out(cx: &mut TestAppContext) {
    let server = Server::on("aggregate", Shop::new(3));
    server.set(REFUSES);
    let (window, _saved) = properties_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "properties-facts"), "About 3 documents");
        assert!(!shows(window, "properties-problem"));
        let (heads, cells) = rows(window, cx);
        assert_eq!(heads, words(["Name", "Keys", "Unique", "Options"]));
        assert_eq!(cells.len(), 2);
    });
    // Granted since: the sizes come, with their column.
    server.set(ANSWERS);
    click(cx, window, "read-again");
    label_starting(cx, window, "properties-facts", FACTS).await;
    act(cx, window, |window, cx| {
        assert_eq!(rows(window, cx).0.last().unwrap(), "Size")
    });
}

#[gpui_kit::test]
async fn indexes_an_account_may_not_see_say_so(cx: &mut TestAppContext) {
    let server = Server::on("listIndexes", Shop::new(3));
    server.set(REFUSES);
    let (window, _saved) = properties_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "properties-facts"), FACTS);
        assert_eq!(label(window, "part-indexes"), "Indexes");
        let said = label(window, "part-empty");
        assert_eq!(
            said,
            "Could not read the indexes of orders: ERROR Unauthorized: not authorized on shop."
        );
        window.click("part-json", cx);
        window.render_frame(cx);
        assert!(part_text(window, cx).contains("\"name\": \"orders\""));
    });
}

#[gpui_kit::test]
async fn a_list_an_account_may_not_see_leaves_the_indexes(cx: &mut TestAppContext) {
    let server = Server::on("listCollections", Shop::new(3));
    server.set(REFUSES);
    let (window, _saved) = properties_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "properties-facts"), FACTS);
        assert_eq!(rows(window, cx).1.len(), 2);
        window.click("part-json", cx);
        window.render_frame(cx);
        let said = label(window, "part-empty");
        assert_eq!(
            said,
            "Could not read the properties of orders: ERROR Unauthorized: not authorized on shop."
        );
        assert!(!shows(window, "json-copy"));
    });
    press(cx, window, "cmd-f");
    act(cx, window, |window, _| assert!(!shows(window, "find-bar")));
}

/// Properties does not wait for a read that takes long, nor does its Cancel stop that.
#[gpui_kit::test]
async fn properties_do_not_wait_for_the_documents(cx: &mut TestAppContext) {
    let server = Server::start(3);
    server.set(HANGS);
    let (window, _saved) = tree(cx, &server).await;
    open_shop(cx, window, "orders");
    appears(cx, window, "collection-waiting").await;
    click(cx, window, "page-properties");
    label_starting(cx, window, "properties-facts", FACTS).await;
    act(cx, window, |window, cx| {
        assert!(!documents(window, cx, |view| view.is_running()));
        assert_eq!(window.find("cancel").disabled(), Some(true));
        assert_eq!(window.find("read-again").disabled(), None);
        window.click("page-data", cx);
        window.render_frame(cx);
        assert!(shows(window, "collection-waiting"), "still on its way");
    });
}

/// The first read of Properties: Cancel stops it, and a failure says why with Retry.
#[gpui_kit::test]
async fn the_first_read_of_properties_can_wait_and_fail(cx: &mut TestAppContext) {
    let server = Server::on("aggregate", Shop::new(3));
    server.set(HANGS);
    let (window, _saved) = tree(cx, &server).await;
    from_tree(cx, window, "orders", "menu-open-properties");
    let waiting = "Reading the properties of orders…";
    label_starting(cx, window, "collection-waiting", waiting).await;
    click(cx, window, "collection-cancel");
    label_starting(cx, window, "collection-cancelled", "Cancelled after").await;

    server.set(CLOSES);
    press(cx, window, "cmd-enter");
    let failed = "Could not read the properties of orders: ";
    label_starting(cx, window, "properties-problem", failed).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "properties-title"));
    });

    server.set(ANSWERS);
    click(cx, window, "properties-retry");
    label_starting(cx, window, "properties-facts", FACTS).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "properties-problem"));
    });

    // Read again and lost, or cancelled: what was read stays.
    server.set(CLOSES);
    click(cx, window, "read-again");
    label_starting(cx, window, "properties-problem", failed).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "properties-facts"), FACTS);
    });
    server.set(HANGS);
    click(cx, window, "properties-retry");
    appears(cx, window, "run-progress").await;
    press(cx, window, "cmd-.");
    settle(cx, window, "the cancel", |window, cx| {
        !documents(window, cx, |view| view.is_running())
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "properties-facts"), FACTS);
        assert!(!shows(window, "properties-problem"));
    });
}

/// Dropped since it was read: what was read stays under the reason, and once it is back no part
/// says that it is gone.
#[gpui_kit::test]
async fn a_dropped_collection_says_so_over_what_was_read(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = properties_of(cx, &server, "orders").await;
    server.drop_orders();
    click(cx, window, "read-again");
    let gone =
        "orders no longer exists on shop-dev. Refresh the connection to read the list again.";
    label_starting(cx, window, "properties-problem", gone).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "properties-title"), "orders");
        assert_eq!(rows(window, cx).1.len(), 2);
        assert_eq!(documents(window, cx, |view| view.is_gone()), Some(true));
    });
    server.dropped.store(false, Ordering::SeqCst);
    click(cx, window, "page-data");
    label_starting(cx, window, "result-rows", "3 documents").await;
    act(cx, window, |window, cx| {
        assert_eq!(documents(window, cx, |view| view.is_gone()), Some(false));
    });
}

#[gpui_kit::test]
async fn a_collection_never_read_and_gone_says_so_alone(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tree(cx, &server).await;
    server.drop_orders();
    from_tree(cx, window, "orders", "menu-open-properties");
    label_starting(cx, window, "collection-gone", "orders no longer exists").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "properties-title"));
        assert!(!shows(window, "properties-problem"));
    });
}

#[gpui_kit::test]
async fn disconnect_and_delete_leave_properties(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = properties_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(DisconnectConnection), cx);
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "properties-facts"), FACTS);
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    label_starting(cx, window, "deleted-notice", "shop-dev was deleted.").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "properties-title"), "orders");
        assert_eq!(window.find("read-again").disabled(), Some(true));
    });
}

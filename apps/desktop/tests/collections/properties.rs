//! Properties of a collection.

use super::*;

const INFO: &str = r#"{"status":"yellow","points_count":5,"config":{"params":{"vectors":{"colbert":{"size":2,"distance":"Cosine","multivector_config":{"comparator":"max_sim"}},"image":{"size":3,"distance":"Euclid"}},"sparse_vectors":{"words":{}}}},"payload_schema":{"country":{"data_type":"keyword","points":50000},"created":{"data_type":"datetime","points":0}},"created_at":"2026-12-20T16:28:03.120Z"}"#;

const BARE: &str =
    r#"{"status":"green","points_count":1,"config":{"params":{"vectors":{}}},"payload_schema":{}}"#;

fn is_info(seen: &Seen) -> bool {
    seen.method == "GET" && seen.path == "/collections/products"
}

fn saying(info: &'static str) -> Server {
    Server::answering(3, |_| {}, move |seen| is_info(seen).then(|| ok(info)))
}

fn infos(server: &Server) -> usize {
    server
        .fake
        .seen()
        .iter()
        .filter(|seen| is_info(seen))
        .count()
}

/// The parts of the list, as they are read aloud.
fn parts(window: &Window) -> [String; 3] {
    ["part-vectors", "part-payload-indexes", "part-json"].map(|id| label(window, id))
}

/// The heads and the cells of the part shown.
fn rows(window: &Window, cx: &App) -> (Vec<String>, Vec<Vec<String>>) {
    let table = view(window, cx).read(cx).shown_table().expect("a grid");
    let grid = table.read(cx).delegate();
    let columns = grid
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect();
    let rows = (0..grid.row_count())
        .map(|row| {
            (0..grid.columns().len())
                .map(|col| {
                    grid.with_shown_value(row, col, |value| match value {
                        qd_core::Value::Null => String::new(),
                        qd_core::Value::Text(text) => text.to_string(),
                        qd_core::Value::UInt(number) => number.to_string(),
                        other => panic!("{other:?}"),
                    })
                    .unwrap()
                })
                .collect()
        })
        .collect();
    (columns, rows)
}

/// The menu of `products` in the tree, then its item `item`.
fn tree_menu(cx: &mut TestAppContext, window: AnyWindowHandle, item: &'static str) {
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["vectors", "products"]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        window.click(item, cx);
    });
}

/// What the collection is came with its points: Properties shows it without a request. Read
/// Again asks for it alone, over the second connection.
#[gpui_kit::test]
async fn properties_show_what_the_read_of_the_points_said(cx: &mut TestAppContext) {
    let server = saying(INFO);
    let (window, _saved) = products(cx, &server).await;
    let asked = server.paths().len();
    click_on(cx, window, "page-properties");
    pause(cx).await;
    assert_eq!(server.paths().len(), asked, "nothing is asked");
    act(cx, window, |window, cx| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(label(window, "properties-title"), "products");
        let facts = label(window, "properties-facts");
        assert!(
            facts.starts_with("About 5 points · Status yellow · Created 2026-12-2"),
            "{facts}"
        );
        assert_eq!(
            parts(window),
            ["Vectors 3", "Payload Indexes 2", "JSON"].map(String::from)
        );
        assert_eq!(
            rows(window, cx),
            (
                ["Name", "Kind", "Size", "Distance"]
                    .map(String::from)
                    .into(),
                vec![
                    ["colbert", "multivector", "2", "Cosine"]
                        .map(String::from)
                        .into(),
                    ["image", "dense", "3", "Euclid"].map(String::from).into(),
                    ["words", "sparse", "", ""].map(String::from).into(),
                ]
            )
        );
        assert!(label(window, "properties-read-at").starts_with("Read at "));
        for id in [
            "points-bar",
            "value-panel-button",
            "similar-bar",
            "result-rows",
        ] {
            assert!(!shows(window, id), "{id}");
        }
        assert_eq!(window.find("run").disabled(), Some(true));
        window.click(cell(1, 1), cx);
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "image");
    press(cx, window, "cmd-f");
    act(cx, window, |window, _| {
        assert!(shows(window, "result-find-bar"))
    });
    press(cx, window, "escape");

    click_on(cx, window, "part-payload-indexes");
    act(cx, window, |window, cx| {
        assert_eq!(
            rows(window, cx),
            (
                ["Key", "Type", "Points"].map(String::from).into(),
                vec![
                    ["country", "keyword", "50,000"].map(String::from).into(),
                    ["created", "datetime", "0"].map(String::from).into(),
                ]
            )
        );
    });

    click_on(cx, window, "part-json");
    let json = check(cx, window, |window, cx| {
        assert!(shows(window, "collection-json"));
        let view = view(window, cx).read(cx);
        let editor = view.json_editor().expect("the answer");
        editor.read(cx).value().to_string()
    });
    assert!(json.starts_with("{\n  \"status\": \"yellow\",\n"), "{json}");
    let as_read: Json = serde_json::from_str(&json).unwrap();
    assert_eq!(as_read, serde_json::from_str::<Json>(INFO).unwrap());
    toast_gone(cx);
    click_on(cx, window, "json-copy");
    assert_eq!(clipboard(cx), json);
    toast_gone(cx);
    press(cx, window, "cmd-f");
    act(cx, window, |window, _| {
        assert!(shows(window, "find-bar"), "Find finds in the JSON")
    });

    let before = infos(&server);
    click_on(cx, window, "read-again");
    settle(cx, window, "the answer", |window, cx| {
        infos(&server) == before + 1 && !view(window, cx).read(cx).is_running()
    })
    .await;
    let last = server.fake.seen().pop().unwrap();
    assert!(is_info(&last));
    assert_ne!(last.connection, tab_connection(&server));
    assert_eq!(server.reads(), 1, "the points are not read again");
}

#[gpui_kit::test]
async fn a_part_with_nothing_in_it_says_so(cx: &mut TestAppContext) {
    let server = saying(BARE);
    let (window, _saved) = products(cx, &server).await;
    click_on(cx, window, "page-properties");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "properties-facts"),
            "About 1 point · Status green",
            "no creation date said, none shown"
        );
        assert_eq!(
            parts(window),
            ["Vectors 0", "Payload Indexes 0", "JSON"].map(String::from)
        );
        assert_eq!(label(window, "part-empty"), "No vectors.");
    });
    click_on(cx, window, "part-payload-indexes");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "part-empty"),
            "No payload indexes.\nFilters still work, but read more points. Sorting needs an \
             index."
        );
    });
}

/// Open Properties of the tree reads no points until Data is asked for.
#[gpui_kit::test]
async fn open_properties_of_the_tree_reads_no_points(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tree(cx, &server).await;
    tree_menu(cx, window, "menu-open-properties");
    label_starting(cx, window, "properties-facts", "About 3 points").await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["products"]);
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(label(window, "status-session"), "Connected");
    });
    assert_eq!(server.reads(), 0);
    click_on(cx, window, "page-data");
    label_starting(cx, window, "result-rows", "3 points").await;

    // The tab there comes to the front at the page asked for, and reads nothing again.
    let asked = server.paths().len();
    tree_menu(cx, window, "menu-open-properties");
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["products"]);
        assert_eq!(window.find("page-properties").selected(), Some(true));
    });
    tree_menu(cx, window, "menu-open-collection");
    act(cx, window, |window, _| {
        assert_eq!(window.find("page-data").selected(), Some(true));
        assert_eq!(label(window, "result-rows"), "3 points");
    });
    pause(cx).await;
    assert_eq!(server.paths().len(), asked);
}

/// The tab comes back at Properties, and waits for Load.
#[gpui_kit::test]
async fn a_tab_comes_back_at_properties_and_waits_for_load(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let saved = store(&[("vectors", &server.url())]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    list(cx, window).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "3 points").await;
    click_on(cx, window, "page-properties");
    let asked = server.paths().len();

    let window = again(cx, window, &dir).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(
            label(window, "collection-load"),
            "products is not loaded.\nLoad connects to vectors and reads it."
        );
        assert!(!shows(window, "read-again"));
    });
    assert_eq!(server.paths().len(), asked, "nothing is read on its own");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "properties-facts", "About 3 points").await;
    let reads = server.reads();
    click_on(cx, window, "page-data");
    settle(cx, window, "the points", |_, _| server.reads() == reads + 1).await;
}

/// A collection deleted since, and a server gone: what was read stays under the reason.
#[gpui_kit::test]
async fn a_read_again_that_fails_keeps_what_it_showed(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    click_on(cx, window, "page-properties");
    server.set(GONE);
    click_on(cx, window, "read-again");
    label_starting(
        cx,
        window,
        "properties-problem",
        "products no longer exists on vectors. Refresh the connection to read the list again.",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "properties-title"), "products");
        assert_eq!(parts(window)[0], "Vectors 1");
    });
    server.set(ANSWERS);
    click_on(cx, window, "properties-retry");
    settle(cx, window, "the answer", |window, _| {
        !shows(window, "properties-problem")
    })
    .await;
}

/// The first read of Properties: Cancel stops it, and a failure says why with Retry.
#[gpui_kit::test]
async fn the_first_read_of_properties_can_wait_and_fail(cx: &mut TestAppContext) {
    let how = Arc::new(AtomicU8::new(HANGS));
    let now = how.clone();
    let server = Server::answering(
        3,
        |_| {},
        move |seen| match now.load(Ordering::SeqCst) {
            HANGS if is_info(seen) => Some(Reply::Hang),
            DROPS if is_info(seen) => Some(refused(500, "Service internal error: out of disk")),
            _ => None,
        },
    );
    let (window, _saved) = tree(cx, &server).await;
    tree_menu(cx, window, "menu-open-properties");
    label_starting(
        cx,
        window,
        "collection-waiting",
        "Reading the properties of products…",
    )
    .await;
    click_on(cx, window, "collection-cancel");
    label_starting(cx, window, "collection-cancelled", "Cancelled after").await;

    how.store(DROPS, Ordering::SeqCst);
    press(cx, window, "cmd-enter");
    let failed = "Could not read the properties of products: ";
    label_starting(cx, window, "properties-problem", failed).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "properties-title"));
    });

    how.store(ANSWERS, Ordering::SeqCst);
    click_on(cx, window, "properties-retry");
    label_starting(cx, window, "properties-facts", "About 3 points").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "properties-problem"));
    });
}

#[gpui_kit::test]
async fn a_deleted_connection_leaves_properties_and_reads_no_more(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    click_on(cx, window, "page-properties");
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    label_starting(cx, window, "deleted-notice", "vectors was deleted.").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "properties-title"), "products");
        assert_eq!(window.find("read-again").disabled(), Some(true));
    });
}

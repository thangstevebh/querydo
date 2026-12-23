//! A collection in the history.

use std::time::{Duration, Instant, SystemTime};

use qd_core::{Database, DbKind, PointId, PointOrder, Similar};
use qd_desktop::history::History;
use qd_store::{
    CollectionPage, ConnectionId, Entry, EntryKind, HistoryQuery, HistoryStore, NewEntry,
    PointsRead, Status,
};

use super::*;

const RANK: &str = r#"{"must":[{"key":"rank","match":{"value":0}}]}"#;

fn history_of(cx: &mut TestAppContext) -> Arc<HistoryStore> {
    cx.update(|cx| cx.global::<History>().store().unwrap())
}

fn entries(cx: &mut TestAppContext) -> Vec<Entry> {
    history_of(cx).search(&HistoryQuery::default()).unwrap()
}

/// The newest first, once there are `count`: they are written on the engine's threads.
async fn recorded(cx: &mut TestAppContext, count: usize) -> Vec<Entry> {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let found = entries(cx);
        if found.len() == count {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} entries, there are {}",
            found.len()
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

fn read_of(entry: &Entry) -> PointsRead {
    assert_eq!(
        (entry.kind, entry.db_kind),
        (EntryKind::Points, Database::Qdrant)
    );
    PointsRead::parse(entry.sql.as_deref().expect("its text")).expect("a read of points")
}

fn read(filter: Option<&str>) -> PointsRead {
    PointsRead {
        collection: "products".to_owned(),
        filter: filter.map(str::to_owned),
        order: None,
        similar: None,
        visualize: false,
    }
}

fn search_of(to: u64, limit: usize, filter: Option<&str>) -> PointsRead {
    PointsRead {
        similar: Some(Similar {
            to: PointId::Number(to),
            vector: None,
            limit,
            exact: true,
        }),
        ..read(filter)
    }
}

fn descending(key: &str) -> Option<PointOrder> {
    Some(PointOrder {
        key: key.to_owned(),
        descending: true,
    })
}

/// A window with the history open, on `vectors`, and `kept` in it, the first one the newest.
async fn with_history(
    cx: &mut TestAppContext,
    server: &Server,
    kept: &[PointsRead],
) -> (AnyWindowHandle, Saved) {
    let saved = store(&[("vectors", &server.url())]);
    start(cx, &saved, None);
    cx.update(|cx| cx.set_global(History::open(Some(empty_dir().join("history.sqlite")))));
    let id = saved.list()[0].id;
    for (ago, read) in kept.iter().enumerate() {
        keep(cx, id, "vectors", read, ago as u64);
    }
    let window = open_window(cx);
    list(cx, window).await;
    (window, saved)
}

fn keep(cx: &mut TestAppContext, id: ConnectionId, name: &str, read: &PointsRead, ago: u64) {
    let entry = NewEntry {
        connection_id: id,
        connection_name: name.to_owned(),
        db_kind: Database::Qdrant,
        started_at: SystemTime::now() - Duration::from_secs(ago),
        duration: Duration::from_millis(6),
        status: Status::Ok,
        row_count: Some(200),
        error: None,
        sql: read.text(),
        script_run: None,
        kind: EntryKind::Points,
    };
    history_of(cx).record(entry).unwrap();
}

async fn history(cx: &mut TestAppContext, window: AnyWindowHandle) {
    press(cx, window, "cmd-y");
    settle(cx, window, "the history", |window, _| {
        window.try_find(("history-entry", 0usize)).is_some()
    })
    .await;
}

fn listed(window: &Window) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find(("history-entry", ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// Open Collection of the entry at `ix`.
async fn reopen(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    history(cx, window).await;
    click_on(cx, window, ("history-entry", ix));
    click_on(cx, window, "history-open");
    settle(cx, window, "the tab", |window, _| {
        !shows(window, "history-dialog")
    })
    .await;
}

fn asked(server: &Server) -> usize {
    server
        .paths()
        .iter()
        .filter(|path| path.contains("/points/"))
        .count()
}

/// A read with a filter and a search are kept, with the sort and as the server took them; a look at
/// the collection, a sort alone and JSON that was never sent are not.
#[gpui_kit::test]
async fn reads_with_a_filter_and_searches_are_kept(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = with_history(cx, &server, &[]).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    let rank = check(cx, window, |window, cx| head(window, cx, "rank"));
    let reads = point_reads(&server).len();
    click_on(cx, window, rank.clone());
    read_after(cx, window, &server, reads).await;
    pause(cx).await;
    assert!(entries(cx).is_empty(), "no filter, no search");

    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    let kept = recorded(cx, 1).await;
    assert_eq!(kept[0].connection_name, "vectors");
    assert_eq!((kept[0].status, kept[0].row_count), (Status::Ok, Some(200)));
    assert_eq!(
        read_of(&kept[0]),
        PointsRead {
            order: Some(PointOrder {
                key: "rank".to_owned(),
                descending: false,
            }),
            ..read(Some(RANK))
        },
        "at the first points, with more on the server"
    );

    act(cx, window, |window, cx| {
        window.right_click(cell(1, 1), cx);
        window.render_frame(cx);
    });
    click_on(cx, window, "menu-find-similar");
    let kept = recorded(cx, 2).await;
    assert_eq!(kept[0].row_count, Some(3));
    let search = read_of(&kept[0]);
    let to = search.similar.expect("a search");
    assert_eq!((to.limit, to.exact, to.vector), (20, false, None));
    assert_eq!(search.filter.as_deref(), Some(RANK));
    assert_eq!(search.order, None);

    click_on(cx, window, "similar-all");
    click_on(cx, window, "points-json");
    let before = asked(&server);
    act(cx, window, |window, cx| {
        let field = view(window, cx).read(cx).json_field().clone();
        field.update(cx, |field, cx| field.set_value("{\"must\": [", window, cx));
    });
    press(cx, window, "cmd-enter");
    settle(cx, window, "the problem", |window, cx| {
        view(window, cx).read(cx).filter_problem().is_some()
    })
    .await;
    pause(cx).await;
    assert_eq!(asked(&server), before);
    assert_eq!(entries(cx).len(), 2, "nothing was sent");

    act(cx, window, |window, cx| {
        let field = view(window, cx).read(cx).json_field().clone();
        field.update(cx, |field, cx| field.set_value("{ }", window, cx));
    });
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    pause(cx).await;
    assert_eq!(entries(cx).len(), 2, "an object without a condition");
}

/// As a statement's, with what the server said.
#[gpui_kit::test]
async fn a_read_that_fails_or_is_cancelled_is_kept(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = with_history(cx, &server, &[]).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "3 points").await;
    click_on(cx, window, "points-json");
    let put = |cx: &mut TestAppContext, text: String| {
        act(cx, window, move |window, cx| {
            let field = view(window, cx).read(cx).json_field().clone();
            field.update(cx, |field, cx| field.set_value(text, window, cx));
        });
        press(cx, window, "cmd-enter");
    };
    put(cx, format!("{{\"{REFUSED}\": []}}"));
    let kept = recorded(cx, 1).await;
    assert_eq!((kept[0].status, kept[0].row_count), (Status::Error, None));
    let error = kept[0].error.clone().unwrap_or_default();
    assert!(error.contains("unknown field `musst`"), "{error}");

    server.set(HANGS);
    let reads = point_reads(&server).len();
    put(cx, RANK.to_owned());
    settle(cx, window, "the read", |_, _| {
        point_reads(&server).len() > reads
    })
    .await;
    press(cx, window, "cmd-.");
    let kept = recorded(cx, 2).await;
    assert_eq!(
        (kept[0].status, kept[0].row_count),
        (Status::Cancelled, None)
    );
    assert_eq!(read_of(&kept[0]), read(Some(RANK)));

    // A tab closed under its read.
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    settle(cx, window, "the read", |_, _| {
        point_reads(&server).len() > reads
    })
    .await;
    press(cx, window, "cmd-w");
    let kept = recorded(cx, 3).await;
    assert_eq!(kept[0].status, Status::Cancelled);
}

/// A filtered Run of Visualize is kept as one, and opens Visualize again.
#[gpui_kit::test]
async fn a_filtered_run_of_visualize_is_kept_and_opens_visualize(cx: &mut TestAppContext) {
    let server = Server::start(30);
    let (window, _saved) = with_history(cx, &server, &[]).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "30 points").await;
    click_on(cx, window, "page-visualize");
    let drawn = |window: &mut Window, cx: &mut App| {
        let view = view(window, cx);
        let view = view.read(cx);
        view.map_chart().is_some() && !view.is_running()
    };
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map", drawn).await;
    pause(cx).await;
    assert!(entries(cx).is_empty(), "no filter");

    add_condition(cx, window, "ran", "0").await;
    pause(cx).await;
    let kept = entries(cx).len();
    assert_eq!(kept, 1, "the list, which was read before, is read again");
    press(cx, window, "cmd-enter");
    let kept = recorded(cx, 2).await;
    assert_eq!((kept[0].status, kept[0].row_count), (Status::Ok, Some(30)));
    let map = PointsRead {
        visualize: true,
        ..read(Some(RANK))
    };
    assert_eq!(read_of(&kept[0]), map);

    press(cx, window, "cmd-w");
    history(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(
            listed(window),
            [
                format!("products · Visualize · filter {RANK}"),
                format!("products · filter {RANK}"),
            ]
        );
        let detail = label(window, "history-detail");
        assert!(
            detail.starts_with("vectors · Qdrant · products · Visualize · Today "),
            "{detail}"
        );
        assert!(detail.contains(" · 30 points · "), "{detail}");
    });
    let before = asked(&server);
    click_on(cx, window, "history-open");
    pause(cx).await;
    act(cx, window, |window, cx| {
        let view = view(window, cx);
        let view = view.read(cx);
        assert_eq!(view.page(), CollectionPage::Visualize);
        assert!(view.map_chart().is_none() && !view.is_running());
    });
    assert_eq!(asked(&server), before, "waits for Run");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map", drawn).await;
    let last = server.fake.seen();
    let matrix = last.iter().rfind(|seen| seen.path.contains("matrix"));
    assert_eq!(
        matrix.unwrap().json()["filter"],
        serde_json::from_str::<Json>(RANK).unwrap()
    );
}

/// What a row, the pane and the buttons say of each kind of read, and Copy.
#[gpui_kit::test]
async fn the_dialog_says_what_was_read(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let sorted = PointsRead {
        order: descending("rank"),
        ..read(Some(RANK))
    };
    let named = PointsRead {
        similar: Some(Similar {
            to: PointId::Number(5),
            vector: Some("image".to_owned()),
            limit: 1_000,
            exact: false,
        }),
        ..read(Some(RANK))
    };
    let kept = [sorted, search_of(5, 20, None), named];
    let (window, saved) = with_history(cx, &server, &kept).await;
    keep(
        cx,
        ConnectionId::new(),
        "old-vectors",
        &read(Some(RANK)),
        90,
    );
    let shop = NewEntry {
        connection_id: saved.list()[0].id,
        connection_name: "shop".to_owned(),
        db_kind: DbKind::Sqlite.into(),
        started_at: SystemTime::now() - Duration::from_secs(120),
        duration: Duration::from_millis(6),
        status: Status::Ok,
        row_count: Some(4),
        error: None,
        sql: "select 1".to_owned(),
        script_run: None,
        kind: EntryKind::Statement,
    };
    history_of(cx).record(shop).unwrap();
    history(cx, window).await;
    let rows = [
        format!("products · filter {RANK} · sort rank descending"),
        "products · similar to point 5 · 20 results · exact".to_owned(),
        format!("products · similar to point 5 · vector image · 1,000 results · filter {RANK}"),
        format!("products · filter {RANK}"),
        "select 1".to_owned(),
    ];
    act(cx, window, |window, _| {
        assert_eq!(listed(window), rows);
        assert_eq!(label(window, "history-open"), "Open Collection");
        assert_ne!(window.find("history-open").disabled(), Some(true));
        assert_eq!(window.find("history-insert").disabled(), Some(true));
        let detail = label(window, "history-detail");
        assert!(
            detail.starts_with("vectors · Qdrant · products · sort rank descending · Today "),
            "{detail}"
        );
        assert!(detail.contains(" · 200 points · 6 ms"), "{detail}");
    });
    click_on(cx, window, "history-copy");
    let laid_out = "{\n  \"must\": [\n    {\"key\": \"rank\", \"match\": {\"value\": 0}}\n  ]\n}";
    assert_eq!(clipboard(cx), laid_out);

    // A search without a filter has nothing to copy.
    click_on(cx, window, ("history-entry", 1usize));
    act(cx, window, |window, _| {
        assert_eq!(window.find("history-copy").disabled(), Some(true));
        assert_ne!(window.find("history-open").disabled(), Some(true));
    });

    // The connection is gone, and no tab can show the collection.
    click_on(cx, window, ("history-entry", 3usize));
    act(cx, window, |window, _| {
        let detail = label(window, "history-detail");
        assert!(detail.starts_with("old-vectors · Qdrant"), "{detail}");
        assert_eq!(window.find("history-open").disabled(), Some(true));
        assert_ne!(window.find("history-copy").disabled(), Some(true));
    });
    press(cx, window, "enter");
    act(cx, window, |window, _| {
        assert!(shows(window, "history-dialog"), "nothing to open")
    });
    click_on(cx, window, ("history-entry", 4usize));
    act(cx, window, |window, _| {
        assert_eq!(label(window, "history-open"), "Open in New Tab");
        assert_ne!(window.find("history-insert").disabled(), Some(true));
    });

    click_on(cx, window, "history-kind");
    click_on(cx, window, "kind-collections");
    settle(cx, window, "the reads", |window, _| {
        listed(window).len() == 4
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "history-kind"), "Collection Reads");
        assert_eq!(listed(window), rows[..4]);
    });
    act(cx, window, |window, cx| {
        fill(window, "history-search", "nope", cx)
    });
    label_starting(
        cx,
        window,
        "history-empty",
        "No collection reads match \"nope\".",
    )
    .await;
}

/// Open Collection fills the conditions of a new tab and waits for Run, though its connection is
/// open and reads by itself otherwise.
#[gpui_kit::test]
async fn open_collection_fills_a_new_tab_and_waits(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let sorted = PointsRead {
        order: descending("rank"),
        ..read(Some(
            "{ \"must\": [\n{\"key\":\"rank\",\"match\":{\"value\":0}}] }",
        ))
    };
    let (window, _saved) = with_history(cx, &server, &[sorted]).await;
    let before = server.paths().len();
    reopen(cx, window, 0).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "collection-load-button"));
        assert!(view(window, cx).read(cx).is_blank());
        assert_eq!(label(window, "point-sort"), "rank descending");
    });
    // Another tab and back, or another part and back: still waiting.
    press(cx, window, "cmd-t");
    click_on(cx, window, group(0));
    click_on(cx, window, "page-visualize");
    click_on(cx, window, "page-data");
    pause(cx).await;
    assert_eq!(server.paths().len(), before, "nothing was asked");

    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    let asked = last_read(&server);
    assert_eq!(asked["filter"], serde_json::from_str::<Json>(RANK).unwrap());
    assert_eq!(
        asked["order_by"],
        json!({ "key": "rank", "direction": "desc" })
    );
    act(cx, window, |window, cx| {
        let view = view(window, cx);
        assert_eq!(view.read(cx).chips(), ["rank = 0"], "as the form shows it");
    });
}

/// The tree asks for the points of a tab that waits, as it does for any other.
#[gpui_kit::test]
async fn the_tree_reads_a_tab_that_waits_for_run(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = with_history(cx, &server, &[read(Some(RANK))]).await;
    reopen(cx, window, 0).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "3 points").await;
    assert_eq!(
        last_read(&server)["filter"],
        serde_json::from_str::<Json>(RANK).unwrap()
    );
}

/// On an open tab the conditions change and the points stay until Run.
#[gpui_kit::test]
async fn open_collection_changes_the_conditions_of_an_open_tab(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let name = r#"{"must":[{"key":"name","match":{"value":"p3"}}]}"#;
    let deep = r#"{"should":[{"must":[{"key":"rank","match":{"value":1}}]}]}"#;
    let kept = [read(Some(name)), read(Some(deep)), search_of(7, 50, None)];
    let (window, _saved) = with_history(cx, &server, &kept).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    recorded(cx, 4).await;

    let before = server.paths().len();
    reopen(cx, window, 1).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        let view = view(window, cx);
        assert_eq!(view.read(cx).chips(), ["name = 'p3'"]);
        assert!(label(window, "result-rows").starts_with("200 points loaded"));
        assert_eq!(tabs(window).len(), 1, "the same tab");
    });
    assert_eq!(server.paths().len(), before, "waits for Run");

    // One the form cannot show comes as JSON.
    reopen(cx, window, 2).await;
    act(cx, window, |window, cx| {
        let view = view(window, cx);
        assert!(view.read(cx).is_json());
        assert_eq!(view.read(cx).json_field().read(cx).value(), deep);
    });

    // A search: its bar filled in over no points, and the list under it.
    reopen(cx, window, 3).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "similar-to"), "Similar to point 7");
        assert_eq!(window.find("similar-exact").checked(), Some(true));
        let view = view(window, cx);
        assert!(view.read(cx).shown_table().is_none());
        assert!(!view.read(cx).is_running());
    });
    assert_eq!(server.paths().len(), before, "waits for Run");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "3 points").await;
    let seen = server.fake.seen();
    let search = seen.iter().rfind(|seen| seen.path.ends_with("/query"));
    let search = search.unwrap().json();
    assert_eq!(
        (&search["query"], &search["limit"], search.get("filter")),
        (&json!(7), &json!(50), None)
    );
    assert_eq!(search["params"]["exact"], json!(true));

    // A list from the bar: the list comes back with the conditions of the entry.
    recorded(cx, 5).await;
    let before = server.paths().len();
    reopen(cx, window, 2).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "similar-bar"));
        let view = view(window, cx);
        assert_eq!(view.read(cx).chips(), ["name = 'p3'"]);
        assert!(label(window, "result-rows").starts_with("200 points loaded"));
    });
    assert_eq!(server.paths().len(), before, "waits for Run");
}

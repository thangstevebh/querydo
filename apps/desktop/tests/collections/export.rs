//! Export… of a collection. The save panel is the test platform's: each export answers it with a
//! path.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use qd_desktop::Quit;
use qd_desktop::history::History;
use qd_store::HistoryQuery;

use super::*;

const HEAD: &str = "id,n,name,rank,other keys";
const FROM_MEMORY: &str = "All 3 points are loaded. querydo writes them from memory and does not \
                           read the collection again.";
const AGAIN: &str = "200 points are loaded, and the collection has more. Export reads every point \
                     of the collection again and writes it to the file. Points may differ from \
                     what you see.";

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

fn disabled(window: &Window, id: &'static str) -> bool {
    window.find(id).disabled() == Some(true)
}

/// Export… of the line under the points.
async fn open_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    toast_gone(cx);
    settle(cx, window, "Export… on", |window, _| {
        !disabled(window, "footer-export")
    })
    .await;
    click(cx, window, "footer-export");
    asks(cx, window, "export-dialog").await;
}

/// `Enter` in the dialog, then the save panel answers `path`.
async fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, path: &Path) {
    press(cx, window, "enter");
    closed(cx, window, "export-dialog").await;
    assert!(cx.did_prompt_for_new_path(), "the save panel opens");
    let path = path.to_owned();
    cx.simulate_new_path_selection(|_| Some(path));
}

/// The toast an export ends with.
async fn said(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    label_starting(cx, window, "toast", start).await
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The ids of a CSV of points, in the order of the file.
fn ids_of(path: &Path) -> Vec<u64> {
    read(path)
        .lines()
        .skip(1)
        .map(|line| line.split(',').next().unwrap().parse().unwrap())
        .collect()
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The reads of points over a connection other than the tab's, with what they asked.
fn reads_of_export(server: &Server) -> Vec<Json> {
    let tab = tab_connection(server);
    let seen = server.fake.seen();
    assert_only_reads(&seen);
    seen.iter()
        .filter(|seen| seen.path.ends_with("/points/scroll") && seen.connection != tab)
        .map(Seen::json)
        .collect()
}

/// A server that keeps the read of an export waiting at point 1,001, until the test lets it go.
fn held(count: u64) -> (Server, Arc<AtomicBool>) {
    let open = Arc::new(AtomicBool::new(false));
    let gate = open.clone();
    let server = Server::answering(
        count,
        |_| {},
        move |seen| {
            let late = seen.json()["offset"].as_u64().is_some_and(|at| at > 1000);
            while late && !gate.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            None
        },
    );
    (server, open)
}

/// A server that never answers a read past point 1,000.
fn stuck(count: u64) -> Server {
    Server::answering(
        count,
        |_| {},
        |seen| {
            let late = seen.json()["offset"].as_u64().is_some_and(|at| at > 1000);
            late.then_some(Reply::Hang)
        },
    )
}

/// The line under the points, once the export has written some.
async fn exporting(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> String {
    let mut text = String::new();
    settle(cx, window, "points written", |window, _| {
        text = window
            .try_find(id)
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        text.starts_with("Exporting to ") && !text.contains(" · 0 points · ")
    })
    .await;
    text
}

/// With every point loaded the file comes from memory; the formats have no SQL INSERT; the button,
/// `⌘⇧E` and the menu of a cell open the same dialog, which has the choices of the last one,
/// Vectors aside. The history does not keep an export.
#[gpui_kit::test]
async fn the_points_loaded_go_to_the_file_from_memory(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    cx.update(|cx| cx.set_global(History::open(Some(empty_dir().join("history.sqlite")))));
    let before = server.paths().len();
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-subtitle"), "products on vectors");
        assert_eq!(label(window, "export-source"), FROM_MEMORY);
        assert_eq!(window.find("format-csv").selected(), Some(true));
        for format in ["format-tsv", "format-json", "format-jsonl"] {
            assert!(shows(window, format));
        }
        assert!(!shows(window, "format-insert"), "points make no INSERT");
        assert_eq!(window.find("export-vectors").checked(), Some(false));
        assert_eq!(
            label(window, "export-vectors-hint"),
            "One more column, vector, as JSON. The file can be many times larger."
        );
        assert!(!shows(window, "export-left-out"));
        assert!(!shows(window, "export-every-row"));
    });
    let out = empty_dir();
    let csv = out.join("products.csv");
    choose(cx, window, &csv).await;
    let toast = said(cx, window, "Exported ").await;
    assert!(
        toast.starts_with("Exported 3 points (1 KB) to products.csv in "),
        "{toast}"
    );
    act(cx, window, |window, _| {
        let show = if cfg!(target_os = "linux") {
            "Show in Folder"
        } else {
            "Show in Finder"
        };
        assert_eq!(label(window, "toast-action"), show);
        assert_eq!(label(window, "result-rows"), "3 points");
    });
    assert_eq!(
        read(&csv),
        format!("{HEAD}\n1,1,p1,,\n2,2,p2,0,\n3,3,p3,,\n")
    );

    toast_gone(cx);
    press(cx, window, "cmd-shift-e");
    asks(cx, window, "export-dialog").await;
    click(cx, window, "format-json");
    act(cx, window, |window, _| {
        assert!(shows(window, "export-vectors"), "JSON has vectors too");
        assert!(!shows(window, "export-header"));
    });
    click(cx, window, "format-jsonl");
    let lines = out.join("products.jsonl");
    choose(cx, window, &lines).await;
    said(cx, window, "Exported 3 points (1 KB) to products.jsonl").await;
    let first: Json = serde_json::from_str(read(&lines).lines().next().unwrap()).unwrap();
    assert_eq!((&first["id"], &first["name"]), (&json!(1), &json!("p1")));

    toast_gone(cx);
    act(cx, window, |window, cx| {
        window.right_click(cell(0, 1), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        assert!(!disabled(window, "menu-export"))
    });
    click(cx, window, "menu-export");
    asks(cx, window, "export-dialog").await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("format-jsonl").selected(), Some(true));
    });
    press(cx, window, "escape");
    closed(cx, window, "export-dialog").await;
    assert_eq!(entries(&out), ["products.csv", "products.jsonl"]);
    assert_eq!(
        server.paths().len(),
        before,
        "nothing is asked of the server"
    );
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    assert!(store.search(&HistoryQuery::default()).unwrap().is_empty());
}

/// The points left on the server are read from the first one, on a connection of the export's own
/// that closes at its end; the points in the tab stay open for more.
#[gpui_kit::test]
async fn points_left_on_the_server_are_read_again(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    let closed_before = server.fake.closed_by_client();
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-source"), AGAIN);
    });
    let path = empty_dir().join("products.csv");
    choose(cx, window, &path).await;
    said(cx, window, "Exported 1,200 points (").await;
    assert_eq!(ids_of(&path), (1..=1200).collect::<Vec<u64>>());
    let reads = reads_of_export(&server);
    assert_eq!(reads[0].get("offset"), None, "from the first point");
    assert!(reads.iter().all(|body| body["with_vector"] == false));
    settle(cx, window, "its connection closed", |_, _| {
        server.fake.closed_by_client() == closed_before + 1
    })
    .await;

    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "result-rows"),
            "200 points loaded · scroll for more"
        );
        window.scroll(
            "result-grid",
            ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
            cx,
        );
    });
    settle(cx, window, "more points", |window, _| {
        label(window, "result-rows").starts_with("1,200 points")
    })
    .await;
}

/// The file has the filter and the sort of the points shown, not those written on the strip since;
/// the dialog says which points the sort leaves out.
#[gpui_kit::test]
async fn the_file_has_the_filter_and_the_sort_of_the_points_shown(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    add_condition(cx, window, "ran", "0").await;
    settle(cx, window, "the filter", |window, _| {
        !last_read(&server)["filter"].is_null() && !shows(window, "run-progress")
    })
    .await;
    let rank = check(cx, window, |window, cx| head(window, cx, "rank"));
    let reads = point_reads(&server).len();
    click_on(cx, window, rank);
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "points-left-out", "600 points have no number").await;
    let shown = last_read(&server);
    let field = filter_open(cx, window).await;
    act(cx, window, |window, cx| {
        field.update(cx, |field, cx| {
            field.set_value(r#"{"must": [{"key": "name", "#, window, cx)
        });
    });

    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-source"),
            "200 points are loaded, and the collection has more. Export reads every point of \
             this filter again and writes it to the file. Points may differ from what you see."
        );
        assert_eq!(
            label(window, "export-left-out"),
            "600 points have no number in rank, so the file leaves them out. Clear the sort to \
             export them too."
        );
    });
    let path = empty_dir().join("ranked.csv");
    choose(cx, window, &path).await;
    said(cx, window, "Exported 600 points (").await;
    let ids = ids_of(&path);
    assert_eq!(ids.len(), 600);
    assert!(ids.iter().all(|id| id % 2 == 0));
    let first = &reads_of_export(&server)[0];
    assert_eq!(first["filter"], shown["filter"]);
    assert_eq!(first["order_by"], shown["order_by"]);
}

/// The points a sort leaves out are counted beside the read: a count that comes after the
/// dialog opens still says so in it.
#[gpui_kit::test]
async fn a_late_count_reaches_the_open_dialog(cx: &mut TestAppContext) {
    let open = Arc::new(AtomicBool::new(false));
    let gate = open.clone();
    let server = Server::answering(
        3,
        |_| {},
        move |seen| {
            let count = seen.path.ends_with("/points/count");
            while count && !gate.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            None
        },
    );
    let (window, _saved) = products(cx, &server).await;
    let rank = check(cx, window, |window, cx| head(window, cx, "rank"));
    let reads = point_reads(&server).len();
    click_on(cx, window, rank);
    read_after(cx, window, &server, reads).await;
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "export-left-out"));
    });
    open.store(true, Ordering::SeqCst);
    label_starting(
        cx,
        window,
        "export-left-out",
        "2 points have no number in rank",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-source"),
            "1 point is loaded. querydo writes it from memory and does not read the collection \
             again."
        );
    });
    let path = empty_dir().join("one.csv");
    choose(cx, window, &path).await;
    said(cx, window, "Exported 1 point (1 KB) to one.csv in ").await;
    assert_eq!(ids_of(&path), [2]);
}

/// Vectors reads the collection again even with every point loaded, and adds one column of JSON;
/// the box is off again the next time.
#[gpui_kit::test]
async fn vectors_are_one_more_column_read_again(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    open_dialog(cx, window).await;
    click(cx, window, "export-vectors");
    act(cx, window, |window, _| {
        assert_eq!(window.find("export-vectors").checked(), Some(true));
        assert_eq!(
            label(window, "export-source"),
            "The points are loaded without their vectors. Export reads every point of the \
             collection again and writes it to the file. Points may differ from what you see."
        );
    });
    let path = empty_dir().join("vectors.csv");
    choose(cx, window, &path).await;
    said(cx, window, "Exported 3 points (").await;
    let text = read(&path);
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("id,n,name,rank,other keys,vector"));
    assert_eq!(lines.next(), Some(r#"1,1,p1,,,"[0.5,0.25]""#));
    assert!(
        reads_of_export(&server)
            .iter()
            .all(|body| body["with_vector"] == true)
    );
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("export-vectors").checked(), Some(false));
        assert_eq!(label(window, "export-source"), FROM_MEMORY);
    });
}

#[gpui_kit::test]
async fn a_collection_without_vectors_has_none_to_write(cx: &mut TestAppContext) {
    let server = Server::with(3, |data| data.vectors = json!({}));
    let (window, _saved) = products(cx, &server).await;
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert!(disabled(window, "export-vectors"));
        assert_eq!(
            label(window, "export-vectors-hint"),
            "This collection has no vectors."
        );
    });
}

/// Similar points go to the file as they show, with their scores, and nothing is searched again.
#[gpui_kit::test]
async fn similar_points_are_written_as_they_show(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, cx| {
        window.right_click(cell(0, 1), cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-find-similar");
    label_starting(cx, window, "result-rows", "3 points").await;
    let asked = server.paths().len();
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-source"),
            "querydo writes the 3 similar points from memory, in the order they show."
        );
        assert!(disabled(window, "export-vectors"));
        assert_eq!(
            label(window, "export-vectors-hint"),
            "Similar points are written as they show, without vectors."
        );
    });
    click(cx, window, "export-vectors");
    let path = empty_dir().join("similar.csv");
    choose(cx, window, &path).await;
    said(cx, window, "Exported 3 points (").await;
    assert_eq!(ids_of(&path), [2, 3, 4]);
    let text = read(&path);
    let score = text
        .lines()
        .next()
        .unwrap()
        .split(',')
        .position(|name| name == "score")
        .expect("the scores");
    let first = text.lines().nth(1).unwrap().split(',').nth(score).unwrap();
    assert!(first.starts_with("0.9"), "{first}");
    assert_eq!(server.paths().len(), asked);
}

/// Export Selection… writes the rows picked, in the order they show; its box writes every point
/// instead, with vectors if asked.
#[gpui_kit::test]
async fn the_rows_picked_go_to_the_file(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    let pick = |cx: &mut TestAppContext| {
        act(cx, window, |window, cx| {
            window.click(cell(4, 0), cx);
            window.render_frame(cx);
        });
        act(cx, window, |window, cx| {
            window.click_with_modifiers(cell(1, 0), one_more(), cx);
            window.render_frame(cx);
        });
    };
    pick(cx);
    click(cx, window, "selection-export");
    asks(cx, window, "export-dialog").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-subtitle"),
            "2 selected points of products"
        );
        assert_eq!(
            label(window, "export-source"),
            "querydo writes the 2 selected points from memory, in the order they show."
        );
        assert!(disabled(window, "export-vectors"));
        assert_eq!(
            label(window, "export-vectors-hint"),
            "Selected points are written as they show, without vectors."
        );
        assert_eq!(
            label(window, "export-every-row"),
            "Every point of the collection, not only the 2 selected"
        );
    });
    let out = empty_dir();
    let some = out.join("some.csv");
    choose(cx, window, &some).await;
    said(cx, window, "Exported 2 points (").await;
    assert_eq!(ids_of(&some), [2, 5]);
    assert!(reads_of_export(&server).is_empty());

    toast_gone(cx);
    click(cx, window, "selection-export");
    asks(cx, window, "export-dialog").await;
    click(cx, window, "export-every-row");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-source"), AGAIN);
        assert_eq!(label(window, "export-subtitle"), "products on vectors");
        assert!(!disabled(window, "export-vectors"));
    });
    click(cx, window, "export-vectors");
    let every = out.join("every.csv");
    choose(cx, window, &every).await;
    said(cx, window, "Exported 1,200 points (").await;
    assert!(read(&every).starts_with("id,n,name,rank,other keys,vector\n"));
}

/// The tab reads other points while the file is written; the status bar says how far it is once the
/// points it writes are gone from the tab. Cancel there closes the export's connection, and the
/// file of that name stays as it was.
#[gpui_kit::test]
async fn the_tab_goes_on_while_the_file_is_written(cx: &mut TestAppContext) {
    let server = stuck(3000);
    let (window, _saved) = products(cx, &server).await;
    let out = empty_dir();
    let path = out.join("all.csv");
    std::fs::write(&path, "old").unwrap();
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    let progress = exporting(cx, window, "export-progress").await;
    assert_eq!(
        progress.split(" · ").take(2).collect::<Vec<_>>(),
        ["Exporting to all.csv", "1,200 points"]
    );
    act(cx, window, |window, _| {
        assert!(!disabled(window, "run"), "Run is on");
        assert!(!disabled(window, "cancel"), "Cancel stops the export");
        assert!(
            !shows(window, "status-export"),
            "the line under the points says it"
        );
    });
    press(cx, window, "cmd-shift-e");
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "export-dialog"), "one export at a time");
    });

    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    let status = exporting(cx, window, "status-export").await;
    assert!(
        status.starts_with("Exporting to all.csv · 1,200 points · "),
        "{status}"
    );
    act(cx, window, |window, _| {
        assert!(!shows(window, "export-progress"));
        assert!(disabled(window, "footer-export"), "one export at a time");
    });
    let closed_before = server.fake.closed_by_client();
    click(cx, window, "status-export-cancel");
    let toast = said(cx, window, "Export cancelled after 1,200 points (").await;
    assert!(toast.ends_with(" KB). all.csv was not written."), "{toast}");
    act(cx, window, |window, _| {
        assert!(!disabled(window, "footer-export"));
        assert!(!shows(window, "status-export"));
        assert!(shows(window, "result-rows"), "the points stay");
    });
    settle(cx, window, "the export's connection closed", |_, _| {
        server.fake.closed_by_client() == closed_before + 1
    })
    .await;
    assert_eq!(read(&path), "old");
    assert_eq!(entries(&out), ["all.csv"]);

    // `⌘.` of a tab that reads nothing.
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    exporting(cx, window, "export-progress").await;
    press(cx, window, "cmd-.");
    said(cx, window, "Export cancelled after 1,200 points (").await;
    assert_eq!(entries(&out), ["all.csv"]);
}

/// Two exports do not write one file. The toast of an export that ends behind another tab shows its
/// tab.
#[gpui_kit::test]
async fn an_export_goes_on_behind_another_tab(cx: &mut TestAppContext) {
    let (server, open) = held(3000);
    let (window, _saved) = products(cx, &server).await;
    let path = empty_dir().join("all.csv");
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    exporting(cx, window, "export-progress").await;

    double_click(cx, window, &["vectors", "z"]);
    settle(cx, window, "the points of z", |window, cx| {
        view(window, cx).read(cx).title() == "z" && shows(window, "result-rows")
    })
    .await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "export-progress"));
        assert!(!shows(window, "status-export"), "the export of another tab");
    });
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    let toast = said(cx, window, "Another export").await;
    assert_eq!(
        toast,
        "Another export is writing all.csv. Choose another name, or wait until it ends."
    );

    toast_gone(cx);
    open.store(true, Ordering::SeqCst);
    said(cx, window, "Exported 3,000 points (").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "toast-action"), "Show Tab");
    });
    click(cx, window, "toast-action");
    act(cx, window, |window, cx| {
        assert_eq!(view(window, cx).read(cx).title(), "products");
    });
    assert_eq!(ids_of(&path).len(), 3000);
}

/// Cancel while the export's connection opens ends it at once and closes that connection, and the
/// next one may start.
#[gpui_kit::test]
async fn cancel_does_not_wait_for_the_connection(cx: &mut TestAppContext) {
    let hangs = Arc::new(AtomicBool::new(false));
    let how = hangs.clone();
    let server = Server::answering(
        1200,
        |_| {},
        move |seen| (seen.path == "/" && how.load(Ordering::SeqCst)).then_some(Reply::Hang),
    );
    let (window, _saved) = products(cx, &server).await;
    let out = empty_dir();
    let path = out.join("all.csv");
    hangs.store(true, Ordering::SeqCst);
    let asked = server.paths().len();
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    settle(cx, window, "the connection asked for", |_, _| {
        server.paths().len() > asked
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-progress"),
            "Exporting to all.csv · 0 points · 0 KB"
        );
    });
    let closed_before = server.fake.closed_by_client();
    click(cx, window, "export-cancel");
    let toast = said(cx, window, "Export cancelled").await;
    assert_eq!(toast, "Export cancelled. all.csv was not written.");
    assert!(entries(&out).is_empty());
    settle(cx, window, "the connection on its way closed", |_, _| {
        server.fake.closed_by_client() == closed_before + 1
    })
    .await;

    hangs.store(false, Ordering::SeqCst);
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    said(cx, window, "Exported 1,200 points (").await;
}

/// The export reads over its own connection, so Disconnect leaves it, as in a query tab.
#[gpui_kit::test]
async fn disconnect_leaves_the_export(cx: &mut TestAppContext) {
    let (server, open) = held(3000);
    let (window, _saved) = products(cx, &server).await;
    let path = empty_dir().join("all.csv");
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    exporting(cx, window, "export-progress").await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-disconnect", cx);
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    act(cx, window, |window, _| {
        assert!(shows(window, "export-progress"))
    });
    open.store(true, Ordering::SeqCst);
    said(cx, window, "Exported 3,000 points (").await;
    assert_eq!(ids_of(&path).len(), 3000);
}

/// Quitting asks about the export, and names its tab. Closing the tab stops it.
#[gpui_kit::test]
async fn quitting_asks_and_closing_the_tab_stops_it(cx: &mut TestAppContext) {
    let server = stuck(3000);
    let (window, _saved) = products(cx, &server).await;
    let out = empty_dir();
    open_dialog(cx, window).await;
    choose(cx, window, &out.join("all.csv")).await;
    exporting(cx, window, "export-progress").await;
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(Quit), cx)
    });
    asks(cx, window, "quit-dialog").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "quit-title"),
            "Quit while an export is running?"
        );
        let row = label(window, ("quit-export", 0usize));
        assert!(row.starts_with("products"), "{row}");
        assert!(row.ends_with(" exporting to all.csv"), "{row}");
    });
    press(cx, window, "escape");
    closed(cx, window, "quit-dialog").await;
    act(cx, window, |window, _| {
        assert!(shows(window, "export-progress"))
    });

    let closed_before = server.fake.closed_by_client();
    press(cx, window, "cmd-w");
    settle(cx, window, "both connections closed", |_, _| {
        server.fake.closed_by_client() == closed_before + 2
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Query 1"])
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !entries(&out).is_empty() {
        assert!(std::time::Instant::now() < deadline, "{:?}", entries(&out));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A server that stops answering for the collection, or lets no connection in: the toast says
/// why, the file of that name stays, and the points stay in the tab.
#[gpui_kit::test]
async fn an_export_the_server_fails_says_so(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, saved) = products(cx, &server).await;
    let out = empty_dir();
    let path = out.join("all.csv");
    std::fs::write(&path, "old").unwrap();
    for (how, why) in [
        (GONE, "Collection `products` doesn't exist"),
        (DROPS, "connection"),
    ] {
        server.set(how);
        open_dialog(cx, window).await;
        choose(cx, window, &path).await;
        let toast = said(cx, window, "Export failed: ").await;
        assert!(toast.contains(why), "{toast}");
        assert!(toast.ends_with(" all.csv was not written."), "{toast}");
        click(cx, window, "toast-close");
    }
    server.set(ANSWERS);
    let mut to = saved.list()[0].clone();
    to.config.port = Some(1);
    let update = qd_store::Update {
        config: Some(&to.config),
        ..Default::default()
    };
    saved
        .store
        .update("vectors", update, qd_store::Prompt::Never)
        .unwrap();
    act(cx, window, |window, cx| {
        let sidebar = main_window(window, cx).read(cx).sidebar().clone();
        sidebar.update(cx, |sidebar, cx| sidebar.reload(None, cx));
    });
    pause(cx).await;
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    let toast = said(cx, window, "Export failed: ").await;
    assert!(toast.ends_with(" all.csv was not written."), "{toast}");
    act(cx, window, |window, _| {
        assert!(label(window, "result-rows").starts_with("200 points"));
        assert!(!disabled(window, "footer-export"));
    });
    assert_eq!(read(&path), "old");
    assert_eq!(entries(&out), ["all.csv"]);
}

/// The other points cannot be read any more: the file has those loaded, and the dialog says so.
#[gpui_kit::test]
async fn a_deleted_connection_writes_the_points_loaded(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    label_starting(cx, window, "deleted-notice", "vectors was deleted.").await;
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-subtitle"), "products on vectors");
        assert_eq!(
            label(window, "export-source"),
            "The connection was deleted, so querydo can't read the other points. Export writes \
             the 200 points loaded."
        );
        assert!(disabled(window, "export-vectors"));
        assert_eq!(
            label(window, "export-vectors-hint"),
            "The connection was deleted, so querydo can't read the vectors."
        );
    });
    let path = empty_dir().join("loaded.csv");
    choose(cx, window, &path).await;
    said(cx, window, "Exported 200 points (").await;
    assert_eq!(ids_of(&path), (1..=200).collect::<Vec<u64>>());
}

/// Export… is off where there is no list of points to write.
#[gpui_kit::test]
async fn export_is_off_without_points(cx: &mut TestAppContext) {
    let server = Server::start(0);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "footer-export") || disabled(window, "footer-export"));
    });
    let off = |cx: &mut TestAppContext| {
        press(cx, window, "cmd-shift-e");
        act(cx, window, |window, _| {
            assert!(!shows(window, "export-dialog"))
        });
    };
    off(cx);
    server.count.store(3, Ordering::SeqCst);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "3 points").await;
    click(cx, window, "page-properties");
    off(cx);
    click(cx, window, "page-visualize");
    off(cx);
    click(cx, window, "page-data");
    open_dialog(cx, window).await;
}

/// Files of the app and of `qd` in the same form: numbered ones, with the same dialog as a
/// result's.
#[gpui_kit::test]
async fn the_points_go_to_numbered_files(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    open_dialog(cx, window).await;
    click(cx, window, "export-split");
    act(cx, window, |window, cx| {
        fill(window, "export-split-rows", "1000", cx);
        window.render_frame(cx);
    });
    let out: PathBuf = empty_dir();
    choose(cx, window, &out.join("part.csv")).await;
    let toast = said(cx, window, "Exported 1,200 points (").await;
    assert!(toast.contains("2 files"), "{toast}");
    assert_eq!(entries(&out), ["part-001.csv", "part-002.csv"]);
    assert_eq!(ids_of(&out.join("part-002.csv")).len(), 200);
}

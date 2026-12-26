//! Export… of a tab of documents, and Export Collection… of the tree. The save panel is the test
//! platform's: each export answers it with a path.

use gpui_kit::{Modifiers, UpdateGlobal as _};
use qd_desktop::Quit;
use qd_desktop::history::History;
use qd_store::{DocumentsPage, HistoryQuery};

use super::filter::{appears, filters, said, send, to_front, write as write_filter};
use super::pipeline::{pipeline_of, ran, write as write_stages};
use super::*;

const AGAIN: &str = "200 documents are loaded, and the result has more. Export reads every \
                     document of the collection again and writes it to the file. Documents may \
                     differ from what you see.";
const WHOLE: &str = "Export reads every document of the collection, without a filter, and writes \
                     it to the file.";

fn disabled(window: &Window, id: &'static str) -> bool {
    window.find(id).disabled() == Some(true)
}

/// One with a button stays for eight seconds.
fn toast_gone(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(9));
    cx.run_until_parked();
}

/// Export… of the line under the documents.
async fn open_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    toast_gone(cx);
    settle(cx, window, "Export… on", |window, _| {
        !disabled(window, "footer-export")
    })
    .await;
    click(cx, window, "footer-export");
    appears(cx, window, "export-dialog").await;
}

/// Export Collection… of `name` in the tree.
async fn of_the_tree(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    toast_gone(cx);
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev", "shop", name]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-export-collection");
}

/// `Enter` in the dialog, then the save panel answers `path`.
async fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, path: &Path) {
    press(cx, window, "enter");
    dialog_closed(cx, window).await;
    settle(cx, window, "the dialog gone", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    assert!(cx.did_prompt_for_new_path(), "the save panel opens");
    let path = path.to_owned();
    cx.simulate_new_path_selection(|_| Some(path));
}

/// The toast an export ends with.
async fn toast(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    label_starting(cx, window, "toast", start).await
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The ids of a CSV of `orders`, in the order of the file.
fn ids_of(path: &Path) -> Vec<i64> {
    let text = read(path);
    let lines = text.lines().skip(1);
    lines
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

/// The reads of documents over the last connection opened.
fn last_reads(server: &Server) -> Vec<Document> {
    let seen = server.fake.seen();
    only_reads(&seen);
    let last = seen.iter().map(|seen| seen.connection).max().unwrap();
    seen.iter()
        .filter(|seen| seen.connection == last)
        .filter(|seen| matches!(seen.name(), "find" | "aggregate"))
        .map(|seen| seen.command.clone())
        .collect()
}

/// The line under the documents, or the one of the status bar, once the export has written some.
async fn exporting(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> String {
    let mut text = String::new();
    settle(cx, window, "documents written", |window, _| {
        text = window
            .try_find(id)
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        text.starts_with("Exporting to ") && !text.contains(" · 0 documents · ")
    })
    .await;
    text
}

/// With every document loaded the file comes from memory: the columns shown in CSV, whole documents
/// in JSON. The button, `⌘⇧E` and the menu of a cell open the same dialog. The history keeps no
/// export.
#[gpui_kit::test]
async fn the_documents_loaded_go_to_the_file_from_memory(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "mixed").await;
    cx.update(|cx| {
        History::set_global(cx, History::open(Some(empty_dir().join("history.sqlite"))))
    });
    let before = server.asked().len();
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-subtitle"), "shop.mixed on shop-dev");
        assert_eq!(
            label(window, "export-source"),
            "All 3 documents are loaded. querydo writes them from memory and does not read the \
             collection again."
        );
        assert_eq!(
            label(window, "export-format-hint"),
            "The columns shown. A key without a column goes to the last one, other keys."
        );
        for format in ["format-csv", "format-tsv", "format-json", "format-jsonl"] {
            assert!(shows(window, format));
        }
        assert!(!shows(window, "format-insert"), "documents make no INSERT");
        assert!(!shows(window, "export-vectors"));
        assert!(!shows(window, "export-every-row"));
    });
    let out = empty_dir();
    let csv = out.join("mixed.csv");
    choose(cx, window, &csv).await;
    let done = toast(cx, window, "Exported ").await;
    assert!(
        done.starts_with("Exported 3 documents (1 KB) to mixed.csv in "),
        "{done}"
    );
    let text = read(&csv);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert_eq!(lines[0], "_id,status,coupon,address,items,other keys");
    assert!(lines[1].starts_with("1,paid,WELCOME,"), "{}", lines[1]);
    assert_eq!(lines[3], "3,sent,,,,", "a missing key is an empty cell");

    toast_gone(cx);
    press(cx, window, "cmd-shift-e");
    appears(cx, window, "export-dialog").await;
    click(cx, window, "format-jsonl");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-format-hint"),
            "Extended JSON, as mongoexport writes it. mongoimport reads it back."
        );
        assert!(!shows(window, "export-header"));
    });
    let whole = out.join("mixed.jsonl");
    choose(cx, window, &whole).await;
    toast(cx, window, "Exported 3 documents (1 KB) to mixed.jsonl").await;
    let text = read(&whole);
    let found: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let kept = [
        serde_json::json!({
            "_id": 1, "status": "paid", "coupon": "WELCOME",
            "address": { "city": "Hue", "geo": { "lat": 7.5 } },
            "items": [{ "sku": "S1", "quantity": 2 }, { "sku": "S2", "quantity": 1 }],
        }),
        serde_json::json!({
            "_id": 2, "status": "", "coupon": null,
            "address": { "city": "Turin", "geo": { "lat": 8.5 } }, "items": [],
        }),
        serde_json::json!({ "_id": 3, "status": "sent" }),
    ];
    assert_eq!(found, kept, "every key, and null apart from missing");

    toast_gone(cx);
    act(cx, window, |window, cx| {
        window.right_click(cell(0, 1), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        assert!(!disabled(window, "menu-export"))
    });
    click(cx, window, "menu-export");
    appears(cx, window, "export-dialog").await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("format-jsonl").selected(), Some(true));
    });
    press(cx, window, "escape");
    pause(cx).await;
    assert_eq!(entries(&out), ["mixed.csv", "mixed.jsonl"]);
    assert_eq!(server.asked().len(), before, "nothing is asked");
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    assert!(store.search(&HistoryQuery::default()).unwrap().is_empty());
}

/// The documents left on the server are read from the first one, on a connection of the export's
/// own; those in the tab stay open for more.
#[gpui_kit::test]
async fn documents_left_on_the_server_are_read_again(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-source"), AGAIN);
    });
    let path = empty_dir().join("orders.csv");
    choose(cx, window, &path).await;
    toast(cx, window, "Exported 1,200 documents (").await;
    assert!(read(&path).starts_with("_id,n,other keys\n1,1,\n2,2,\n"));
    assert_eq!(ids_of(&path), (1..=1_200).collect::<Vec<i64>>());
    act(cx, window, |window, _| {
        assert!(label(window, "result-rows").starts_with("200 of about 1,200"));
    });
    scroll_down(cx, window);
    settle(cx, window, "more documents", |window, _| {
        !label(window, "result-rows").starts_with("200 of")
    })
    .await;
}

/// The file has the filter and the sort of the documents shown, not those written in the bar since.
#[gpui_kit::test]
async fn the_file_has_the_filter_and_the_sort_of_the_documents_shown(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    to_front(cx, window).await;
    super::sort::click_head(cx, window, &server, 1, Modifiers::default()).await;
    send(cx, window, &server, "{n: {$gte: 1}}").await;
    write_filter(cx, window, "{n: {$lt: 5}}");
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-source"),
            "200 documents are loaded, and the result has more. Export reads every document of \
             this filter again and writes it to the file. Documents may differ from what you see."
        );
    });
    let path = empty_dir().join("orders.csv");
    choose(cx, window, &path).await;
    toast(cx, window, "Exported 1,200 documents (").await;
    let reads = last_reads(&server);
    assert_eq!(reads.len(), 1);
    assert_eq!(
        reads[0].get_document("filter").unwrap(),
        &doc! { "n": { "$gte": 1 } }
    );
    assert_eq!(reads[0].get_document("sort").unwrap(), &doc! { "n": 1 });
    act(cx, window, |window, cx| {
        let text = documents(window, cx, |view| view.filter_text().text(cx));
        assert_eq!(text, "{n: {$lt: 5}}", "the text stays as typed");
    });
}

/// At Pipeline the file has what the stages gave: those that ran, however the text reads now. The
/// dialog says that the others did not.
#[gpui_kit::test]
async fn the_file_has_what_the_stages_that_ran_gave(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write_stages(
        cx,
        window,
        "[\n  |{$match: {gift: false}},\n  {$group: {_id: '$status'}},\n]",
    );
    press(cx, window, "cmd-shift-enter");
    ran(cx, window, &server, 1).await;
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-subtitle"), "shop.sales on shop-dev");
        assert_eq!(
            label(window, "export-source"),
            "All 2 documents are loaded. querydo writes them from memory; the pipeline does not \
             run again. The file has the documents after stage 1 of 2, $match."
        );
    });
    let path = empty_dir().join("sales.csv");
    choose(cx, window, &path).await;
    toast(cx, window, "Exported 2 documents (").await;
    assert_eq!(ids_of(&path), [2, 3]);
    assert_eq!(pipeline::sent(&server).len(), 1);

    // One with more documents on the server runs again, as far as it ran.
    super::pipeline::open_pipeline(cx, window, "orders");
    write_stages(
        cx,
        window,
        "[\n  |{$match: {n: {$gte: 0}}},\n  {$limit: 5},\n]",
    );
    press(cx, window, "cmd-shift-enter");
    ran(cx, window, &server, 2).await;
    write_stages(cx, window, "[{$limit: 1}]");
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-source"),
            "200 documents are loaded, and the result has more. Export runs the pipeline again \
             and writes every document it gives to the file. Documents may differ from what you \
             see. The file has the documents after stage 1 of 2, $match."
        );
    });
    let path = empty_dir().join("orders.csv");
    choose(cx, window, &path).await;
    toast(cx, window, "Exported 1,200 documents (").await;
    assert_eq!(ids_of(&path).len(), 1_200);
    assert_eq!(pipeline::sent(&server)[2], ["$match"]);

    // Data was not read, so it has nothing to write.
    click(cx, window, "page-data");
    act(cx, window, |window, cx| {
        assert!(!shows(window, "footer-export"));
        assert!(!documents(window, cx, |view| view.can_export(cx)));
    });
    press(cx, window, "cmd-shift-e");
    assert_eq!(said(cx, window, "export-dialog"), None);
}

/// Export Selection… writes the rows picked, in the order they show; its box writes every document
/// instead.
#[gpui_kit::test]
async fn the_rows_picked_go_to_the_file(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        window.click(cell(4, 0), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        window.click_with_modifiers(cell(1, 0), one_more(), cx);
        window.render_frame(cx);
    });
    let asked = server.asked().len();
    click(cx, window, "selection-export");
    appears(cx, window, "export-dialog").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-subtitle"),
            "2 selected documents of shop.orders"
        );
        assert_eq!(
            label(window, "export-source"),
            "querydo writes the 2 selected documents from memory, in the order they show."
        );
        assert_eq!(
            label(window, "export-every-row"),
            "Every document of the collection, not only the 2 selected"
        );
    });
    let out = empty_dir();
    let some = out.join("some.csv");
    choose(cx, window, &some).await;
    toast(cx, window, "Exported 2 documents (").await;
    assert_eq!(ids_of(&some), [2, 5]);
    assert_eq!(server.asked().len(), asked);

    toast_gone(cx);
    click(cx, window, "selection-export");
    appears(cx, window, "export-dialog").await;
    click(cx, window, "export-every-row");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-source"), AGAIN);
        assert_eq!(label(window, "export-subtitle"), "shop.orders on shop-dev");
    });
    let every = out.join("every.csv");
    choose(cx, window, &every).await;
    toast(cx, window, "Exported 1,200 documents (").await;
    assert_eq!(ids_of(&every).len(), 1_200);
}

/// The tab reads other documents while the file is written; the status bar says how far it is once
/// the documents it writes are gone from the tab, and at another part. Cancel closes the export's
/// connection, and the file of that name stays as it was.
#[gpui_kit::test]
async fn the_tab_goes_on_while_the_file_is_written(cx: &mut TestAppContext) {
    let server = Server::on("getMore", Shop::new(3_000));
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    to_front(cx, window).await;
    server.set(HANGS);
    let out = empty_dir();
    let path = out.join("all.csv");
    std::fs::write(&path, "old").unwrap();
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    let progress = exporting(cx, window, "export-progress").await;
    assert!(
        progress.starts_with("Exporting to all.csv · "),
        "{progress}"
    );
    act(cx, window, |window, _| {
        assert!(!disabled(window, "run"), "Run is on");
        assert!(!disabled(window, "cancel"), "Cancel stops the export");
        assert!(!shows(window, "status-export"));
    });
    press(cx, window, "cmd-shift-e");
    pause(cx).await;
    assert_eq!(said(cx, window, "export-dialog"), None, "one at a time");
    click(cx, window, "page-pipeline");
    exporting(cx, window, "status-export").await;
    click(cx, window, "page-data");
    exporting(cx, window, "export-progress").await;

    send(cx, window, &server, "{n: {$gte: 1}}").await;
    let status = exporting(cx, window, "status-export").await;
    assert!(status.starts_with("Exporting to all.csv · "), "{status}");
    act(cx, window, |window, _| {
        assert!(!shows(window, "export-progress"));
        assert!(disabled(window, "footer-export"), "one export at a time");
    });
    let closed = server.fake.closed.load(Ordering::SeqCst);
    click(cx, window, "status-export-cancel");
    let done = toast(cx, window, "Export cancelled after ").await;
    assert!(done.ends_with(" KB). all.csv was not written."), "{done}");
    act(cx, window, |window, _| {
        assert!(!disabled(window, "footer-export"));
        assert!(!shows(window, "status-export"));
        assert!(shows(window, "result-rows"), "the documents stay");
    });
    settle(cx, window, "the export's connection closed", |_, _| {
        server.fake.closed.load(Ordering::SeqCst) == closed + 1
    })
    .await;
    assert_eq!(read(&path), "old");
    assert_eq!(entries(&out), ["all.csv"]);

    // `⌘.` of a tab that reads nothing.
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    exporting(cx, window, "export-progress").await;
    press(cx, window, "cmd-.");
    toast(cx, window, "Export cancelled after ").await;
    assert_eq!(entries(&out), ["all.csv"]);
}

/// Export Collection… writes every document, whatever the tab shows, and changes nothing there. A
/// collection without a tab gets one that waits for Load.
#[gpui_kit::test]
async fn the_tree_exports_a_whole_collection(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tree(cx, &server).await;
    of_the_tree(cx, window, "orders").await;
    appears(cx, window, "export-dialog").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-subtitle"), "shop.orders on shop-dev");
        assert_eq!(label(window, "export-source"), WHOLE);
        assert_eq!(
            label(window, "export-format-hint"),
            "A column for each key of the first documents. Any other key goes to the last one, \
             other keys."
        );
        assert!(!shows(window, "export-every-row"));
        assert!(!shows(window, "collection-load"), "no tab before the file");
    });
    let out = empty_dir();
    let path = out.join("orders.csv");
    choose(cx, window, &path).await;
    toast(cx, window, "Exported 1,200 documents (").await;
    assert_eq!(ids_of(&path), (1..=1_200).collect::<Vec<i64>>());
    assert!(read(&path).starts_with("_id,n,other keys\n"));
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["orders"]);
        assert!(shows(window, "collection-load-button"), "waits for Load");
        assert!(documents(window, cx, |view| view.is_blank()));
    });
    assert_eq!(server.count("find"), 1, "the read of the export");

    // A tab with a filter, at Pipeline: both stay.
    to_front(cx, window).await;
    send(cx, window, &server, "{n: {$gte: 1}}").await;
    click(cx, window, "page-pipeline");
    let reads = filters(&server).len();
    of_the_tree(cx, window, "orders").await;
    appears(cx, window, "export-dialog").await;
    click(cx, window, "format-json");
    let json = out.join("orders.json");
    choose(cx, window, &json).await;
    toast(cx, window, "Exported 1,200 documents (").await;
    let found: serde_json::Value = serde_json::from_str(&read(&json)).unwrap();
    assert_eq!(found.as_array().unwrap().len(), 1_200);
    assert_eq!(filters(&server)[reads..], [None], "without the filter");
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["orders"]);
        let page = documents(window, cx, |view| view.page());
        assert_eq!(page, DocumentsPage::Pipeline);
        let text = documents(window, cx, |view| view.filter_text().text(cx));
        assert_eq!(text, "{n: {$gte: 1}}");
    });
}

/// One file at a time for each collection: the tab that writes one comes to the front and says so.
#[gpui_kit::test]
async fn the_tree_says_when_the_collection_is_being_written(cx: &mut TestAppContext) {
    let server = Server::on("getMore", Shop::new(3_000));
    let (window, _saved) = tree(cx, &server).await;
    server.set(HANGS);
    let out = empty_dir();
    of_the_tree(cx, window, "orders").await;
    appears(cx, window, "export-dialog").await;
    choose(cx, window, &out.join("orders.csv")).await;
    let status = exporting(cx, window, "status-export").await;
    assert!(status.starts_with("Exporting to orders.csv · "), "{status}");
    open_shop(cx, window, "mixed");
    label_starting(cx, window, "result-rows", "3 documents").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "status-export"), "the export of another tab");
    });

    of_the_tree(cx, window, "orders").await;
    let said = toast(cx, window, "Export to orders.csv").await;
    assert_eq!(said, "Export to orders.csv is under way in this tab.");
    act(cx, window, |window, cx| {
        assert!(!shows(window, "export-dialog"));
        let name = documents(window, cx, |view| view.name().to_string());
        assert_eq!(name, "shop.orders");
        assert!(shows(window, "status-export"));
    });
    // Quitting asks about it. Closing the tab stops it.
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(Quit), cx)
    });
    appears(cx, window, "quit-dialog").await;
    act(cx, window, |window, _| {
        let row = label(window, ("quit-export", 0usize));
        assert!(row.ends_with(" exporting to orders.csv"), "{row}");
    });
    press(cx, window, "escape");
    press(cx, window, "cmd-w");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !entries(&out).is_empty() {
        assert!(std::time::Instant::now() < deadline, "{:?}", entries(&out));
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A server that has no such collection any more, forgets the result, or lets no connection in: the
/// toast says why, and the file of that name stays.
#[gpui_kit::test]
async fn an_export_the_server_fails_says_so(cx: &mut TestAppContext) {
    let server = Server::on("getMore", Shop::new(1_200));
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    let out = empty_dir();
    let path = out.join("all.csv");
    std::fs::write(&path, "old").unwrap();
    server.set(FORGETS);
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    let forgot = toast(cx, window, "Export failed: ").await;
    assert!(forgot.ends_with(" all.csv was not written."), "{forgot}");
    click(cx, window, "toast-close");
    server.set(CLOSES);
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    let lost = toast(cx, window, "Export failed: ").await;
    assert_ne!(lost, forgot);
    click(cx, window, "toast-close");
    server.set(ANSWERS);

    server.drop_orders();
    of_the_tree(cx, window, "orders").await;
    appears(cx, window, "export-dialog").await;
    choose(cx, window, &path).await;
    let gone = toast(cx, window, "Export failed: ").await;
    assert!(gone.contains("orders"), "{gone}");
    assert!(gone.ends_with(" all.csv was not written."), "{gone}");
    act(cx, window, |window, _| {
        assert!(label(window, "result-rows").starts_with("200 "));
        assert!(!disabled(window, "footer-export"));
    });
    assert_eq!(read(&path), "old");
    assert_eq!(entries(&out), ["all.csv"]);
}

/// Cancel while the export's connection opens ends it at once, and the next one may start.
#[gpui_kit::test]
async fn cancel_does_not_wait_for_the_connection(cx: &mut TestAppContext) {
    let server = Server::on("hello", Shop::new(1_200));
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    let out = empty_dir();
    let path = out.join("all.csv");
    server.set(HANGS);
    let asked = server.fake.seen().len();
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    settle(cx, window, "the connection asked for", |_, _| {
        server.fake.seen().len() > asked
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-progress"),
            "Exporting to all.csv · 0 documents · 0 KB"
        );
    });
    click(cx, window, "export-cancel");
    let done = toast(cx, window, "Export cancelled").await;
    assert_eq!(done, "Export cancelled. all.csv was not written.");
    assert!(entries(&out).is_empty());
    server.set(ANSWERS);
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    toast(cx, window, "Exported 1,200 documents (").await;
}

/// The other documents cannot be read any more: the file has those loaded, and the dialog says so.
#[gpui_kit::test]
async fn a_deleted_connection_writes_the_documents_loaded(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    label_starting(cx, window, "deleted-notice", "shop-dev was deleted.").await;
    open_dialog(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "export-subtitle"), "shop.orders on shop-dev");
        assert_eq!(
            label(window, "export-source"),
            "The connection was deleted, so querydo can't read the other documents. Export writes \
             the 200 documents loaded."
        );
    });
    let path = empty_dir().join("loaded.csv");
    choose(cx, window, &path).await;
    toast(cx, window, "Exported 200 documents (").await;
    assert_eq!(ids_of(&path), (1..=200).collect::<Vec<i64>>());
}

/// Export… is off where there is nothing to write: no document, a filter that matches none, and
/// Properties.
#[gpui_kit::test]
async fn export_is_off_without_documents(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "sales").await;
    to_front(cx, window).await;
    let off = |cx: &mut TestAppContext| {
        act(cx, window, |window, cx| {
            assert!(!shows(window, "footer-export") || disabled(window, "footer-export"));
            assert!(!documents(window, cx, |view| view.can_export(cx)));
        });
        press(cx, window, "cmd-shift-e");
        assert_eq!(said(cx, window, "export-dialog"), None);
    };
    send(cx, window, &server, "{customer_id: 'none'}").await;
    off(cx);
    send(cx, window, &server, "{}").await;
    act(cx, window, |window, _| {
        assert!(!disabled(window, "footer-export"));
    });
    click(cx, window, "page-properties");
    pause(cx).await;
    off(cx);
}

//! A collection of documents in the history.

use std::time::{Instant, SystemTime};

use gpui_kit::{Modifiers, UpdateGlobal as _};
use qd_core::{CollectionName, Database, DocumentOrder};
use qd_desktop::history::History;
use qd_store::{
    ConnectionId, DocumentsAsked, DocumentsPage, DocumentsRead, DocumentsWrite, Entry, EntryKind,
    HistoryQuery, HistoryStore, NewEntry, Status,
};

use super::filter::{appears, filters, last_filter, read_after, said, send, text, to_front, write};
use super::pipeline::{
    BY_STATUS, caret_at, open_pipeline, ran, sent, text as stages, write as write_stages,
};
use super::sort::click_head;
use super::*;

const PAID: &str = "{status: 'paid', total: {$gte: 400}}";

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

fn read_of(entry: &Entry) -> DocumentsRead {
    let kinds = (entry.kind, entry.db_kind);
    assert_eq!(kinds, (EntryKind::Documents, Database::MongoDb));
    DocumentsRead::parse(entry.sql.as_deref().expect("its text")).expect("a read of documents")
}

fn of(collection: &str, asked: DocumentsAsked) -> DocumentsRead {
    DocumentsRead {
        name: CollectionName::new("shop", collection),
        asked,
    }
}

fn filtered(collection: &str, filter: &str, order: Vec<DocumentOrder>) -> DocumentsRead {
    let filter = Some(filter.to_owned()).filter(|filter| !filter.is_empty());
    of(collection, DocumentsAsked::Filter { filter, order })
}

fn piped(collection: &str, stages: &str, up_to: Option<usize>) -> DocumentsRead {
    let stages = stages.to_owned();
    of(collection, DocumentsAsked::Pipeline { stages, up_to })
}

fn by(key: &str, descending: bool) -> DocumentOrder {
    DocumentOrder {
        path: vec![key.to_owned()],
        descending,
    }
}

fn keep(cx: &mut TestAppContext, id: ConnectionId, name: &str, read: &DocumentsRead, ago: u64) {
    let entry = NewEntry {
        connection_id: id,
        connection_name: name.to_owned(),
        db_kind: Database::MongoDb,
        started_at: SystemTime::now() - Duration::from_secs(ago),
        duration: Duration::from_millis(6),
        status: Status::Ok,
        row_count: Some(200),
        error: None,
        sql: read.text(),
        script_run: None,
        kind: EntryKind::Documents,
    };
    history_of(cx).record(entry).unwrap();
}

/// A window in front with the tree open, and `kept` in its history, the first one the newest.
async fn with_history(
    cx: &mut TestAppContext,
    server: &Server,
    kept: &[DocumentsRead],
) -> (AnyWindowHandle, Saved) {
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    start(cx, &saved, None);
    cx.update(|cx| {
        History::set_global(cx, History::open(Some(empty_dir().join("history.sqlite"))))
    });
    let id = saved.list()[0].id;
    for (ago, read) in kept.iter().enumerate() {
        keep(cx, id, "shop-dev", read, ago as u64);
    }
    let window = open_window(cx);
    open_tree(cx, window).await;
    to_front(cx, window).await;
    (window, saved)
}

async fn shop(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    open_shop(cx, window, name);
    appears(cx, window, "result-rows").await;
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

fn pick(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    act(cx, window, |window, cx| {
        window.click(("history-entry", ix), cx);
        window.render_frame(cx);
    });
}

/// Open Collection or Open Pipeline of the entry at `ix`.
async fn reopen(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    history(cx, window).await;
    pick(cx, window, ix);
    click(cx, window, "history-open");
    settle(cx, window, "the tab", |window, _| {
        !shows(window, "history-dialog")
    })
    .await;
}

fn disabled(window: &Window, id: &'static str) -> bool {
    window.find(id).disabled() == Some(true)
}

/// The keys of the sort, as the chips have them.
fn sorted(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        (0usize..)
            .map_while(|at| window.try_find(("documents-sort", at)))
            .map(|chip| chip.label().unwrap_or_default().to_owned())
            .collect()
    })
    .unwrap()
}

/// A command that changed a document is listed and copied as it was sent. No tab takes it.
#[gpui_kit::test]
async fn a_command_that_changed_a_document_is_listed(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, saved) = with_history(cx, &server, &[]).await;
    let command = "db.sales.updateOne(\n  {_id: 1},\n  {$set: {status: 'sent'}}\n)";
    let write = DocumentsWrite {
        name: CollectionName::new("shop", "sales"),
        command: command.into(),
        bulk: None,
        index: None,
        whole: false,
    };
    let entry = NewEntry {
        connection_id: saved.list()[0].id,
        connection_name: "shop-dev".into(),
        db_kind: Database::MongoDb,
        started_at: SystemTime::now(),
        duration: Duration::from_millis(9),
        status: Status::Ok,
        row_count: Some(1),
        error: None,
        sql: write.text(),
        script_run: Some(1),
        kind: EntryKind::DocumentsWrite,
    };
    history_of(cx).record(entry).unwrap();
    history(cx, window).await;
    pick(cx, window, 0);
    act(cx, window, |window, _| {
        assert_eq!(
            listed(window),
            ["db.sales.updateOne( {_id: 1}, {$set: {status: 'sent'}} )"]
        );
        let detail = label(window, "history-detail");
        assert!(detail.contains("shop.sales"), "{detail}");
        assert!(detail.ends_with("1 document · 9 ms"), "{detail}");
        assert!(disabled(window, "history-open"));
        assert!(disabled(window, "history-insert"));
    });
    click(cx, window, "history-copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(command));
}

/// A read with a filter, one with only a sort, and a pipeline are kept, as they were typed; a look
/// at the collection, a filter that keeps every document and a text that was never sent are not.
#[gpui_kit::test]
async fn filters_sorts_and_pipelines_are_kept(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = with_history(cx, &server, &[]).await;
    shop(cx, window, "sales").await;
    send(cx, window, &server, "{ }").await;
    let reads = filters(&server).len();
    write(cx, window, "{ status: ");
    press(cx, window, "cmd-enter");
    pause(cx).await;
    assert_eq!(filters(&server).len(), reads);
    assert!(entries(cx).is_empty(), "nothing was asked for");

    send(cx, window, &server, "").await;
    press(cx, window, "escape");
    click_head(cx, window, &server, 0, Modifiers::default()).await;
    let kept = recorded(cx, 1).await;
    assert_eq!(
        read_of(&kept[0]),
        filtered("sales", "", vec![by("_id", false)])
    );
    assert_eq!(kept[0].connection_name, "shop-dev");
    assert_eq!((kept[0].status, kept[0].row_count), (Status::Ok, Some(3)));

    send(
        cx,
        window,
        &server,
        "{\n  status: 'paid', // all\n  total: {$gte: 400}\n}",
    )
    .await;
    let kept = recorded(cx, 2).await;
    let DocumentsAsked::Filter { filter, order } = read_of(&kept[0]).asked else {
        panic!("a filter");
    };
    let filter = filter.unwrap();
    assert!(filter.contains("status: 'paid'"), "{filter}");
    assert_eq!(order, [by("_id", false)]);

    open_pipeline(cx, window, "sales");
    write_stages(cx, window, BY_STATUS);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    let kept = recorded(cx, 3).await;
    assert_eq!(read_of(&kept[0]), piped("sales", BY_STATUS, None));
    assert_eq!((kept[0].status, kept[0].row_count), (Status::Ok, Some(2)));
    caret_at(cx, window, "$group");
    press(cx, window, "cmd-shift-enter");
    ran(cx, window, &server, 2).await;
    let kept = recorded(cx, 4).await;
    assert_eq!(read_of(&kept[0]), piped("sales", BY_STATUS, Some(2)));

    write_stages(cx, window, "[{$out: 'paid'}]");
    press(cx, window, "cmd-enter");
    appears(cx, window, "pipeline-problem").await;
    pause(cx).await;
    assert_eq!(entries(cx).len(), 4, "a stage that writes is not sent");
}

/// More documents of a read are no other one: the entry has those of the first page.
#[gpui_kit::test]
async fn a_read_is_kept_at_its_first_page(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = with_history(cx, &server, &[]).await;
    shop(cx, window, "orders").await;
    send(cx, window, &server, "{n: {$gte: 1}}").await;
    let kept = recorded(cx, 1).await;
    assert_eq!(kept[0].row_count, Some(200));
    scroll_down(cx, window);
    settle(cx, window, "more documents", |window, _| {
        !label(window, "result-rows").starts_with("200 ")
    })
    .await;
    pause(cx).await;
    assert_eq!(entries(cx).len(), 1);
}

/// As a statement's, with what the server said. A tab closed under its read gave it up.
#[gpui_kit::test]
async fn a_read_that_fails_or_is_cancelled_is_kept(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = with_history(cx, &server, &[]).await;
    shop(cx, window, "sales").await;
    send(cx, window, &server, "{total: {$gtt: 5}}").await;
    let kept = recorded(cx, 1).await;
    assert_eq!((kept[0].status, kept[0].row_count), (Status::Error, None));
    let error = kept[0].error.clone().unwrap_or_default();
    assert!(error.contains("unknown operator: $gtt"), "{error}");

    server.set(HANGS);
    let reads = filters(&server).len();
    write(cx, window, "{status: 'paid'}");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the read", |_, _| {
        filters(&server).len() > reads
    })
    .await;
    press(cx, window, "cmd-.");
    let kept = recorded(cx, 2).await;
    assert_eq!(
        (kept[0].status, kept[0].row_count),
        (Status::Cancelled, None)
    );
    assert_eq!(
        read_of(&kept[0]),
        filtered("sales", "{status: 'paid'}", vec![])
    );

    settle(cx, window, "Run on", |window, _| !disabled(window, "run")).await;
    let reads = filters(&server).len();
    press(cx, window, "cmd-enter");
    settle(cx, window, "the read", |_, _| {
        filters(&server).len() > reads
    })
    .await;
    press(cx, window, "cmd-w");
    let kept = recorded(cx, 3).await;
    assert_eq!(kept[0].status, Status::Cancelled);
}

/// What a row, the pane and the buttons say of each kind of read, and Copy.
#[gpui_kit::test]
async fn the_dialog_says_what_was_read(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let kept = [
        filtered("orders", PAID, vec![by("placed_at", true), by("n", false)]),
        filtered("orders", "", vec![by("total", false)]),
        piped("sales", BY_STATUS, None),
        piped("sales", BY_STATUS, Some(1)),
        piped("sales", "[\n  {$limit: 5},\n  {$foo: 1},\n]", Some(1)),
    ];
    let (window, _saved) = with_history(cx, &server, &kept).await;
    let gone = filtered("orders", PAID, vec![]);
    keep(cx, ConnectionId::new(), "old-shop", &gone, 90);
    history(cx, window).await;
    let rows = [
        format!("shop.orders · filter {PAID} · sort placed_at descending, n ascending"),
        "shop.orders · sort total ascending".to_owned(),
        "shop.sales · $match, $group, $sort".to_owned(),
        "shop.sales · $match, $group, $sort · to stage 1".to_owned(),
        "shop.sales · $limit, … · to stage 1".to_owned(),
        format!("shop.orders · filter {PAID}"),
    ];
    act(cx, window, |window, _| {
        assert_eq!(listed(window), rows);
        assert_eq!(label(window, "history-open"), "Open Collection");
        assert!(!disabled(window, "history-open"));
        assert!(disabled(window, "history-insert"));
        let detail = label(window, "history-detail");
        assert!(
            detail.starts_with(
                "shop-dev · MongoDB · shop.orders · sort placed_at descending, n ascending · Today "
            ),
            "{detail}"
        );
        assert!(detail.ends_with(" · 200 documents · 6 ms"), "{detail}");
    });
    click(cx, window, "history-copy");
    assert_eq!(
        clipboard(cx),
        "{\n  status: 'paid',\n  total: {$gte: 400}\n}"
    );
    label_starting(cx, window, "toast", "Copied the filter.").await;

    // A sort alone has nothing to copy.
    pick(cx, window, 1);
    act(cx, window, |window, _| {
        assert!(disabled(window, "history-copy"));
        assert!(!disabled(window, "history-open"));
    });
    pick(cx, window, 3);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "history-open"), "Open Pipeline");
        let detail = label(window, "history-detail");
        assert!(
            detail.starts_with("shop-dev · MongoDB · shop.sales · to stage 1 · Today "),
            "{detail}"
        );
    });
    click(cx, window, "history-copy");
    assert_eq!(clipboard(cx), BY_STATUS, "as it was typed");
    label_starting(cx, window, "toast", "Copied the pipeline.").await;

    // The connection is gone, and no tab can show the collection.
    pick(cx, window, 5);
    act(cx, window, |window, _| {
        assert!(disabled(window, "history-open"));
        assert!(!disabled(window, "history-copy"));
    });
    press(cx, window, "enter");
    act(cx, window, |window, _| {
        assert!(shows(window, "history-dialog"), "nothing to open")
    });

    click(cx, window, "history-kind");
    click(cx, window, "kind-statements");
    label_starting(cx, window, "history-empty", "No statements.").await;
    click(cx, window, "history-kind");
    click(cx, window, "kind-collections");
    settle(cx, window, "the reads", |window, _| {
        listed(window).len() == 6
    })
    .await;
    // A search finds the words of a stage.
    act(cx, window, |window, cx| {
        fill(window, "history-search", "$group", cx)
    });
    settle(cx, window, "the pipelines", |window, _| {
        listed(window) == rows[2..4]
    })
    .await;
}

/// Open Collection fills a new tab and waits for Run, though its connection is open.
#[gpui_kit::test]
async fn open_collection_fills_a_new_tab_and_waits(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let kept = [filtered("sales", PAID, vec![by("total", true)])];
    let (window, _saved) = with_history(cx, &server, &kept).await;
    reopen(cx, window, 0).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "collection-load-button"));
        assert!(documents(window, cx, |view| view.is_blank()));
        assert_eq!(tabs(window), ["sales"]);
    });
    assert_eq!(text(cx, window), PAID);
    assert_eq!(sorted(cx, window), ["total descending"]);
    // Another part and back: still waiting.
    click(cx, window, "page-pipeline");
    click(cx, window, "page-data");
    pause(cx).await;
    assert!(server.asked().is_empty(), "{:?}", server.asked());

    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, 0).await;
    assert_eq!(
        last_filter(&server),
        doc! { "status": "paid", "total": { "$gte": 400 } }
    );
    recorded(cx, 2).await;
}

/// On an open tab the text and the sort change and the documents stay until Run. `⌘Z` in the field
/// brings back what was typed there, and its sort.
#[gpui_kit::test]
async fn open_collection_changes_an_open_tab(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let kept = [filtered("sales", PAID, vec![by("total", true)])];
    let (window, _saved) = with_history(cx, &server, &kept).await;
    shop(cx, window, "sales").await;
    click_head(cx, window, &server, 0, Modifiers::default()).await;
    recorded(cx, 2).await;
    write(cx, window, "{ gift: ");
    press(cx, window, "escape");
    click(cx, window, "page-properties");
    let reads = filters(&server).len();
    reopen(cx, window, 1).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["sales"], "the same tab");
        let page = documents(window, cx, |view| view.page());
        assert_eq!(page, DocumentsPage::Data);
        assert_eq!(label(window, "result-rows"), "3 documents");
    });
    assert_eq!(text(cx, window), PAID);
    assert_eq!(sorted(cx, window), ["total descending"]);
    assert_eq!(filters(&server).len(), reads, "waits for Run");

    click(cx, window, "documents-filter");
    press(cx, window, "cmd-z");
    assert_eq!(text(cx, window).trim(), "{ gift:");
    assert_eq!(sorted(cx, window), ["_id ascending"]);
    assert_eq!(filters(&server).len(), reads);

    // A sort picked since is the user's, and stays.
    press(cx, window, "escape");
    reopen(cx, window, 1).await;
    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        window.render_frame(cx);
    });
    click_head(cx, window, &server, 2, Modifiers::default()).await;
    let after = sorted(cx, window);
    click(cx, window, "documents-filter");
    press(cx, window, "cmd-z");
    assert_eq!(text(cx, window).trim(), "{ gift:");
    assert_eq!(sorted(cx, window), after);
}

/// Open Pipeline brings the stages back with the cursor in the last one that ran, and runs none.
/// `⌘Z` brings back those typed.
#[gpui_kit::test]
async fn open_pipeline_brings_the_stages_back(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let kept = [
        piped("sales", BY_STATUS, Some(2)),
        piped("sales", BY_STATUS, None),
    ];
    let (window, _saved) = with_history(cx, &server, &kept).await;
    reopen(cx, window, 0).await;
    pause(cx).await;
    assert_eq!(stages(cx, window), BY_STATUS);
    act(cx, window, |window, cx| {
        assert_eq!(window.find("page-pipeline").selected(), Some(true));
        let stage = documents(window, cx, |view| view.stage_at_cursor(cx));
        assert_eq!(stage, Some(1));
    });
    assert!(server.asked().is_empty(), "{:?}", server.asked());
    press(cx, window, "cmd-shift-enter");
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$match", "$group"]]);

    let typed = "[\n  {$limit: 3},\n  {$so\n]";
    write_stages(cx, window, typed);
    reopen(cx, window, 2).await;
    assert_eq!(stages(cx, window), BY_STATUS);
    assert_eq!(
        said(cx, window, "result-rows").as_deref(),
        Some("2 documents"),
        "those of the last run stay"
    );
    click(cx, window, "pipeline-pane");
    press(cx, window, "cmd-z");
    assert_eq!(stages(cx, window), typed);
    pause(cx).await;
    assert_eq!(sent(&server).len(), 1);
}

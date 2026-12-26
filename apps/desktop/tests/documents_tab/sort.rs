//! The sort of a collection of documents, which the server does.

use gpui_kit::{ElementId, Modifiers};

use super::filter::{
    appears, filters, front_tab, open_box, read_after, said, send, text, to_front, typed,
};
use super::*;

pub const TOTAL: usize = 3;
const GIFT: usize = 4;
const CODE: usize = 7;

/// The sort of the last read.
fn last_sort(server: &Server) -> Option<Document> {
    let seen = server.fake.seen();
    only_reads(&seen);
    let last = seen.iter().rfind(|seen| seen.name() == "find").unwrap();
    last.command.get_document("sort").ok().cloned()
}

/// How often the server was asked how it would do a find.
fn plans(server: &Server) -> usize {
    let seen = server.fake.seen();
    let of_a_find = |seen: &&Seen| {
        let explained = seen.command.get_document("explain");
        explained.is_ok_and(|explained| explained.contains_key("find"))
    };
    seen.iter().filter(of_a_find).count()
}

fn head(col: usize) -> ElementId {
    ("column-head", col).into()
}

fn chip(at: usize) -> ElementId {
    ("documents-sort", at).into()
}

pub async fn click_head(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    server: &Server,
    col: usize,
    with: Modifiers,
) {
    let reads = filters(server).len();
    act(cx, window, |window, cx| {
        window.click_with_modifiers(head(col), with, cx)
    });
    read_after(cx, window, server, reads).await;
}

/// An item of the menu of a head.
async fn choose(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    server: &Server,
    col: usize,
    item: &'static str,
) {
    let reads = filters(server).len();
    act(cx, window, |window, cx| {
        window.right_click(head(col), cx);
        window.render_frame(cx);
    });
    click(cx, window, item);
    read_after(cx, window, server, reads).await;
}

fn ids(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        (0..3).map(|row| cell_text(window, row, 1)).collect()
    })
    .unwrap()
}

/// What stands at a head, for a screen reader.
fn marked(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize) -> Option<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.find(head(col)).description().map(str::to_owned)
    })
    .unwrap()
}

#[gpui_kit::test]
async fn a_head_sorts_on_the_server(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    assert_eq!(last_sort(&server), None);
    let none = Modifiers::none();
    click_head(cx, window, &server, TOTAL, none).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": 1 }));
    assert_eq!(ids(cx, window), ["3", "1", "2"]);
    assert_eq!(marked(cx, window, TOTAL).as_deref(), Some("ascending 1"));
    act(cx, window, |window, _| {
        assert_eq!(label(window, chip(0)), "total ascending");
        assert!(!shows(window, "sort-strip"), "the grid does not sort");
        let (chip, field) = (window.find(chip(0)), window.find("documents-filter"));
        assert!(chip.bounds().right() < field.bounds().left());
    });
    click_head(cx, window, &server, TOTAL, none).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1 }));
    assert_eq!(ids(cx, window), ["2", "1", "3"]);

    // `⇧` adds a key, in the order of the clicks.
    click_head(cx, window, &server, 2, Modifiers::shift()).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1, "status": 1 }));
    assert_eq!(marked(cx, window, 2).as_deref(), Some("ascending 2"));
    act(cx, window, |window, _| {
        assert_eq!(label(window, chip(1)), "status ascending")
    });
    let reads = filters(&server).len();
    act(cx, window, |window, cx| {
        window.click(("documents-sort-remove", 0usize), cx)
    });
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_sort(&server), Some(doc! { "status": 1 }));
    assert_eq!(marked(cx, window, TOTAL), None);
    assert_eq!(marked(cx, window, 2).as_deref(), Some("ascending 1"));

    // A third click ends a sort.
    click_head(cx, window, &server, 2, none).await;
    click_head(cx, window, &server, 2, none).await;
    assert_eq!(last_sort(&server), None);
    act(cx, window, |window, _| {
        assert!(window.try_find(chip(0)).is_none())
    });
    assert_eq!(plans(&server), 0, "three documents are sorted at once");
}

#[gpui_kit::test]
async fn the_menu_of_a_head_sorts_by_it_alone(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    click_head(cx, window, &server, 2, Modifiers::none()).await;
    choose(cx, window, &server, TOTAL, "menu-sort-descending").await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1 }));
    act(cx, window, |window, cx| {
        window.right_click(head(TOTAL), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("menu-sort-descending").selected(), Some(true));
        assert_eq!(window.find("menu-sort-ascending").selected(), Some(false));
        assert_ne!(window.find("menu-clear-sort").disabled(), Some(true));
        keys(window, &["escape"], cx);
    });
    choose(cx, window, &server, TOTAL, "menu-clear-sort").await;
    assert_eq!(last_sort(&server), None);
    // `other keys` holds many keys, and no sort can name them.
    let reads = filters(&server).len();
    let others = cx
        .update_window(window, |_, window, cx| {
            let table = documents(window, cx, |view| view.shown_table().unwrap());
            table.read(cx).delegate().columns().len() - 1
        })
        .unwrap();
    let table = cx
        .update_window(window, |_, window, cx| {
            documents(window, cx, |view| view.shown_table().unwrap())
        })
        .unwrap();
    act(cx, window, |window, cx| {
        table.update(cx, |table, cx| table.scroll_to_col(others + 1, cx));
        window.render_frame(cx);
        window.render_frame(cx);
        window.click(head(others), cx);
        window.right_click(head(others), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        for off in ["menu-sort-ascending", "menu-sort-descending", "menu-filter"] {
            assert_eq!(window.find(off).disabled(), Some(true), "{off}");
        }
    });
    pause(cx).await;
    assert_eq!(filters(&server).len(), reads);
}

/// Both are sent, and each stays when the other changes.
#[gpui_kit::test]
async fn a_sort_and_a_filter_go_together(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    send(cx, window, &server, "{gift: false}").await;
    assert_eq!(last_sort(&server), Some(doc! { "total": 1 }));
    press(cx, window, "escape");
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1 }));
    assert_eq!(
        filters(&server).pop().unwrap(),
        Some(doc! { "gift": false })
    );
    // The box of a head keeps the sort too.
    let reads = filters(&server).len();
    open_box(cx, window, 2);
    typed(cx, window, "paid");
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1 }));
    assert_eq!(text(cx, window), "{gift: false, status: 'paid'}");
}

/// The line comes for a collection whose documents take the server long to read, when it would read
/// all of them, and goes with the sort.
#[gpui_kit::test]
async fn a_sort_no_index_serves_says_so(cx: &mut TestAppContext) {
    let server = Server::start(1_000_000);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    assert_eq!(plans(&server), 0, "nothing is sorted yet");
    click_head(cx, window, &server, 1, Modifiers::none()).await;
    assert_eq!(said(cx, window, "documents-unindexed"), None, "an index");
    let place = |window: &Window| window.find(head(TOTAL)).bounds().origin;
    let before = cx.update_window(window, |_, window, _| place(window));
    let before = before.unwrap();
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    assert_eq!(
        said(cx, window, "documents-unindexed").as_deref(),
        Some("total has no index, so the server reads all 1,000,000 documents to sort them.")
    );
    act(cx, window, |window, _| {
        assert_eq!(place(window), before, "the heads stay under the pointer");
        let line = window.find("documents-unindexed").bounds();
        assert!(line.top() >= window.find("result-grid").bounds().bottom());
        assert!(line.bottom() <= window.find("result-rows").bounds().top());
    });
    assert_eq!(
        ids(cx, window),
        ["3", "1", "2"],
        "and the documents are there"
    );
    click_head(cx, window, &server, 1, Modifiers::shift()).await;
    assert_eq!(
        said(cx, window, "documents-unindexed").as_deref(),
        Some(
            "No index sorts by total, customer_id, so the server reads all 1,000,000 documents to \
             sort them."
        )
    );

    // An index on the filter leaves the server few documents to sort.
    let ann = format!("{{customer_id: ObjectId('{}')}}", super::filter::ANN);
    send(cx, window, &server, &ann).await;
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "documents-unindexed"), None);
    send(cx, window, &server, "").await;
    press(cx, window, "escape");
    appears(cx, window, "documents-unindexed").await;
    let reads = filters(&server).len();
    click(cx, window, "documents-clear-sort");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_sort(&server), None);
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-unindexed"));
        assert!(window.try_find(chip(0)).is_none());
    });
}

#[gpui_kit::test]
async fn a_smaller_collection_and_a_view_are_not_asked_about(cx: &mut TestAppContext) {
    let server = Server::start(99_999);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    assert_eq!(said(cx, window, "documents-unindexed"), None);
    assert_eq!(plans(&server), 0);

    let server = Server::start(1_000_000);
    let (window, _saved) = front_tab(cx, &server, "paid").await;
    click_head(cx, window, &server, 1, Modifiers::none()).await;
    assert_eq!(last_sort(&server), Some(doc! { "n": 1 }));
    assert_eq!(server.count("count"), 0, "the server would count them all");
    assert_eq!(plans(&server), 0);
}

/// From the click on, also before the first document is there; and Cancel stops the read.
#[gpui_kit::test]
async fn a_long_sort_says_why_and_can_be_cancelled(cx: &mut TestAppContext) {
    let server = Server::start(1_000_000);
    let dir = empty_dir();
    let (window, _saved) = kept_tab(cx, &server, &dir).await;
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    server.set(HANGS);
    click(cx, window, "run");
    settle(cx, window, "the read", |_, _| filters(&server).len() == 3).await;
    act(cx, window, |window, _| {
        assert!(shows(window, "documents-unindexed"));
        assert_eq!(cell_text(window, 0, 1), "3", "the documents before");
    });
    press(cx, window, "cmd-.");
    label_starting(cx, window, "documents-cancelled", "Cancelled after ").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, chip(0)), "total ascending");
        assert!(shows(window, "documents-unindexed"));
    });
    // Another sort, stopped too: the line is not of the sort the chip has.
    act(cx, window, |window, cx| window.click(head(2), cx));
    settle(cx, window, "the read", |_, _| filters(&server).len() == 4).await;
    assert_eq!(
        said(cx, window, "documents-unindexed").as_deref(),
        Some("status has no index, so the server reads all 1,000,000 documents to sort them.")
    );
    press(cx, window, "cmd-.");
    label_starting(cx, window, "documents-cancelled", "Cancelled after ").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, chip(0)), "status ascending");
        assert!(!shows(window, "documents-unindexed"));
        // `total` again, for the tab to come back with.
        window.click(head(TOTAL), cx);
    });
    settle(cx, window, "the read", |_, _| filters(&server).len() == 5).await;
    press(cx, window, "cmd-.");
    label_starting(cx, window, "documents-cancelled", "Cancelled after ").await;

    // Reopened, the tab has no documents to show while it waits.
    let window = reopened(cx, window, &dir).await;
    click(cx, window, "collection-load-button");
    settle(cx, window, "the reason", |window, _| {
        window.try_find("collection-waiting").is_some_and(|area| {
            let text = area.label().unwrap_or_default();
            text.contains("No index on total: the server reads the whole collection.")
        })
    })
    .await;
    click(cx, window, "collection-cancel");
    label_starting(cx, window, "collection-cancelled", "Cancelled after ").await;
    server.set(ANSWERS);
    let reads = filters(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": 1 }));
}

/// The question comes before the read: one refused is left out, and one that hangs can be stopped.
#[gpui_kit::test]
async fn the_read_does_not_depend_on_the_plan(cx: &mut TestAppContext) {
    let server = Server::on("explain", Shop::new(1_000_000));
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    server.set(REFUSES);
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    assert_eq!(ids(cx, window), ["3", "1", "2"]);
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-unindexed"));
        assert!(!shows(window, "collection-problem"));
    });
    server.set(HANGS);
    let reads = filters(&server).len();
    act(cx, window, |window, cx| window.click(head(TOTAL), cx));
    settle(cx, window, "the question", |_, _| plans(&server) == 2).await;
    press(cx, window, "cmd-.");
    label_starting(cx, window, "documents-cancelled", "Cancelled after ").await;
    assert_eq!(filters(&server).len(), reads, "nothing was read");
    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1 }));
    appears(cx, window, "documents-unindexed").await;
}

/// The server answers a sort it cannot do with the code of a filter it cannot read.
#[gpui_kit::test]
async fn a_sort_refused_is_not_the_filters(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    send(cx, window, &server, "{status: 'paid'}").await;
    press(cx, window, "escape");
    click_head(cx, window, &server, CODE, Modifiers::none()).await;
    click_head(cx, window, &server, GIFT, Modifiers::shift()).await;
    appears(cx, window, "collection-problem").await;
    let line = said(cx, window, "collection-problem").unwrap();
    assert!(line.contains("parallel arrays"), "{line}");
    assert_eq!(said(cx, window, "documents-filter-problem"), None);
    assert_eq!(
        marked(cx, window, GIFT),
        None,
        "the documents shown have the sort before"
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, chip(1)), "gift ascending")
    });
    let reads = filters(&server).len();
    act(cx, window, |window, cx| {
        window.click(("documents-sort-remove", 1usize), cx)
    });
    read_after(cx, window, &server, reads).await;
    assert_eq!(said(cx, window, "collection-problem"), None);
}

/// Another click takes the place of a read under way.
#[gpui_kit::test]
async fn a_click_ends_the_sort_before_it(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    server.set(HANGS);
    act(cx, window, |window, cx| window.click(head(TOTAL), cx));
    settle(cx, window, "the read", |_, _| filters(&server).len() == 2).await;
    server.set(ANSWERS);
    act(cx, window, |window, cx| window.click(head(TOTAL), cx));
    settle(cx, window, "the last read", |window, cx| {
        filters(&server).len() == 3 && documents(window, cx, |view| !view.is_running())
    })
    .await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1 }));
    assert_eq!(ids(cx, window), ["2", "1", "3"]);
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-cancelled"));
        assert!(!shows(window, "collection-problem"));
    });
}

/// A window whose tabs are kept in `dir`, with the tab of `sales`.
pub async fn kept_tab(
    cx: &mut TestAppContext,
    server: &Server,
    dir: &Path,
) -> (AnyWindowHandle, Saved) {
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    start(cx, &saved, Some(workspace(dir)));
    let window = open_window(cx);
    open_tree(cx, window).await;
    open_shop(cx, window, "sales");
    label_starting(cx, window, "result-rows", "3 ").await;
    to_front(cx, window).await;
    (window, saved)
}

/// The app closed and opened again.
pub async fn reopened(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    dir: &Path,
) -> AnyWindowHandle {
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace(dir));
    });
    let window = open_window(cx);
    tree_shows(cx, window, &["shop-dev"]).await;
    to_front(cx, window).await;
    label_starting(cx, window, "collection-load", "sales is not loaded.").await;
    window
}

/// The sort comes back with the app; changed before Load, it goes on waiting.
#[gpui_kit::test]
async fn the_sort_comes_back_with_the_tab(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let (window, _saved) = kept_tab(cx, &server, &dir).await;
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    click_head(cx, window, &server, 2, Modifiers::shift()).await;
    let window = reopened(cx, window, &dir).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, chip(0)), "total descending");
        assert_eq!(label(window, chip(1)), "status ascending");
    });
    let asked = server.asked().len();
    act(cx, window, |window, cx| {
        window.click(("documents-sort-remove", 1usize), cx)
    });
    pause(cx).await;
    assert_eq!(server.asked().len(), asked, "nothing is read on its own");
    let reads = filters(&server).len();
    click(cx, window, "collection-load-button");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_sort(&server), Some(doc! { "total": -1 }));
    assert_eq!(marked(cx, window, TOTAL).as_deref(), Some("descending 1"));
    assert_eq!(ids(cx, window), ["2", "1", "3"]);
}

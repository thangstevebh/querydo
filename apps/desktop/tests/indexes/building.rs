//! An index that takes the server some seconds: followed, stopped, and left alone.

use tokio::sync::{Semaphore, SemaphorePermit};

use super::*;

/// The server has few processors: with more builds than this at once, each takes too long.
static BUILDS: Semaphore = Semaphore::const_new(2);
type Turn = SemaphorePermit<'static>;

/// A collection of places with Properties in front, and the turn to build on it.
async fn places(cx: &mut TestAppContext, name: &'static str) -> (Shop, Turn) {
    places_with(cx, name, Setup::default()).await
}

async fn places_with(cx: &mut TestAppContext, name: &'static str, setup: Setup) -> (Shop, Turn) {
    let turn = CLIENTS.block_on(BUILDS.acquire()).unwrap();
    let shop = Shop::before(cx, name, Vec::new(), setup);
    has_places(&shop);
    shop.show(cx, name).await;
    shop.properties(cx).await;
    (shop, turn)
}

/// Create Index… of `at`, up to its row.
async fn start_building(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "create-index");
    type_key(cx, window, 0, "at");
    pick_order(cx, window, 0, 3);
    click(cx, window, "index-create");
    works(cx, window, "Building").await;
}

/// Waits until a row says so of an index, and says what it says.
async fn works(cx: &mut TestAppContext, window: AnyWindowHandle, what: &str) -> String {
    let mut found = String::new();
    settle(cx, window, what, |window, _| {
        let mut works = (0usize..5).filter_map(|row| window.try_find(("row-work", row)));
        let Some(work) = works.next() else {
            return false;
        };
        found = work.label().unwrap_or_default().to_owned();
        found.contains(what)
    })
    .await;
    found
}

/// The server is building it, by the word of another client.
fn is_building(shop: &Shop) -> bool {
    let mut admin = shop.admin.lock().unwrap();
    let asked = doc! {
        "currentOp": true,
        "command.createIndexes": shop.name,
    };
    let answer = CLIENTS.block_on(admin.run("admin", asked));
    !answer.get_array("inprog").unwrap().is_empty()
}

fn until(what: &str, done: impl Fn() -> bool) {
    let since = Instant::now();
    while !done() {
        assert!(since.elapsed() < Duration::from_secs(60), "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[gpui_kit::test]
async fn its_row_says_how_far_it_is_and_stops_it(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "followed").await;
    let window = shop.window;
    start_building(cx, window).await;
    let row = row_of(cx, window, "at_2dsphere");
    let count = rows(cx, window).len();
    assert_eq!((row, count), (1, 2));
    let far = works(cx, window, "%").await;
    assert!(
        far.starts_with("Building · ") && far.ends_with(" s"),
        "{far}"
    );
    // A second one can't be dropped, and the menu says why.
    menu_of(cx, window, "at_2dsphere").await;
    assert!(is_off(cx, window, "index-menu-drop"));
    press(cx, window, "escape");

    click(cx, window, ("row-stop", row));
    let line = line_starting(cx, window, "Building ").await;
    assert_eq!(
        line,
        "Building at_2dsphere was stopped. No index was created."
    );
    settle(cx, window, "the row to go", |window, cx| {
        let table = view_of(window, cx, |view, _| view.shown_table());
        table.is_some_and(|table| table.read(cx).delegate().row_count() == 1)
    })
    .await;
    assert_eq!(shop.index_names(), ["_id_"]);
    let entry = &recorded(cx, 1).await[0];
    assert_eq!(entry.status, Status::Cancelled);
    shop.end();
}

#[gpui_kit::test]
async fn stop_is_in_sight_beside_long_names_and_after_a_scroll(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "wide").await;
    let window = shop.window;
    click(cx, window, "create-index");
    type_key(cx, window, 0, "at");
    pick_order(cx, window, 0, 3);
    let name = "where_every_one_of_the_shops_of_all_the_cities_is_to_be_found";
    type_in(cx, window, "index-name", name);
    click(cx, window, "index-create");
    works(cx, window, "Building").await;
    let row = row_of(cx, window, name);
    at_each_size(cx, window, |window, _| {
        holds(window, "part-grid", ("row-work", row));
        holds(window, "part-grid", ("row-stop", row));
    });
    cx.simulate_window_resize(window, size(px(720.), px(420.)));
    act(cx, window, |window, cx| {
        let table = view_of(window, cx, |view, _| view.shown_table()).unwrap();
        let scroll = table.read(cx).horizontal_scroll_handle.clone();
        scroll.set_offset(point(px(-150.), px(0.)));
        window.render_frame(cx);
        assert_eq!(scroll.offset().x, px(-150.), "it has more than it shows");
        holds(window, "part-grid", ("row-stop", row));
    });
    click(cx, window, ("row-stop", row));
    line_starting(cx, window, "Building ").await;
    assert_eq!(shop.index_names(), ["_id_"]);
    shop.end();
}

#[gpui_kit::test]
async fn a_closed_tab_leaves_the_server_at_it(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "closed").await;
    let window = shop.window;
    start_building(cx, window).await;
    until("a build", || is_building(&shop));
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(CloseTab), cx)
    });
    frame(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(tab_ix(window, "closed"), None, "it asks nothing");
        assert_eq!(
            label(window, "toast"),
            "The server goes on building at_2dsphere on qd_change_all_test.closed."
        );
        assert_eq!(label(window, "toast-action"), "Stop Building");
    });
    assert!(is_building(&shop));
    click(cx, window, "toast-action");
    label_starting(cx, window, "toast", "Building at_2dsphere was stopped.").await;
    assert_eq!(shop.index_names(), ["_id_"]);
    let entry = &recorded(cx, 1).await[0];
    assert_eq!(entry.status, Status::Cancelled);
    shop.end();
}

#[gpui_kit::test]
async fn an_end_that_is_not_in_view_is_told_by_a_toast(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "unseen").await;
    let window = shop.window;
    start_building(cx, window).await;
    click(cx, window, "page-data");
    shop.is_read(cx).await;
    until("the build to end", || !is_building(&shop));
    label_starting(cx, window, "toast", "Created at_2dsphere in ").await;
    assert_eq!(said(cx, window, "toast-action").unwrap(), "Open Properties");
    click(cx, window, "toast-action");
    line_starting(cx, window, "Created at_2dsphere in ").await;
    assert_eq!(shop.index_names(), ["_id_", "at_2dsphere"]);
    shop.end();
}

/// What the server was at before Properties was read is shown with a Stop of its own. The same
/// user began it: the server names those of others only to an administrator.
#[gpui_kit::test]
async fn one_that_another_client_began_is_found_and_stopped(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "found").await;
    let window = shop.window;
    let index = doc! { "key": { "at": "2dsphere" }, "name": "theirs" };
    let create = doc! { "createIndexes": "found", "indexes": [index] };
    let other = std::thread::spawn(move || {
        CLIENTS.block_on(async {
            let mut admin = server::Server::Main.admin("qd").await;
            admin.ask(SHOP, create).await
        })
    });
    until("a build", || is_building(&shop));
    click(cx, window, "read-again");
    works(cx, window, "Building").await;
    let row = row_of(cx, window, "theirs");
    click(cx, window, ("row-stop", row));
    line_starting(cx, window, "Building theirs was stopped.").await;
    let refused = other.join().unwrap();
    assert!(
        format!("{refused:?}").contains("IndexBuildAborted"),
        "{refused:?}"
    );
    assert_eq!(shop.index_names(), ["_id_"]);
    shop.end();
}

/// Without a connection nothing is known of it, and the row says when it was.
#[gpui_kit::test]
async fn disconnect_leaves_the_server_at_it(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "parted").await;
    let window = shop.window;
    start_building(cx, window).await;
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(DisconnectConnection), cx)
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    // The build has a connection of its own.
    works(cx, window, "Building").await;
    line_starting(cx, window, "Created at_2dsphere in ").await;
    assert_eq!(shop.index_names(), ["_id_", "at_2dsphere"]);
    shop.end();
}

/// The history says that nobody saw how it ended.
#[gpui_kit::test]
async fn quitting_leaves_the_server_at_it(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "quitted").await;
    let window = shop.window;
    start_building(cx, window).await;
    until("a build", || is_building(&shop));
    let store = cx.update(|cx| cx.global::<qd_desktop::history::History>().store().unwrap());
    cx.quit();
    let found = store.search(&qd_store::HistoryQuery::default()).unwrap();
    let mut writes = found.into_iter();
    let entry = writes
        .find(|entry| entry.kind == qd_store::EntryKind::DocumentsWrite)
        .expect("the build is in the history");
    let (command, goes_on) = kept(&entry);
    assert!(command.starts_with("db.quitted.createIndex("), "{command}");
    assert!(goes_on);
    until("the index", || {
        shop.index_names().contains(&"at_2dsphere".to_owned()) && !is_building(&shop)
    });
    shop.end();
}

/// The network drops: the server goes on, and Read Again finds what it is at.
#[gpui_kit::test]
async fn a_lost_connection_leaves_the_server_at_it(cx: &mut TestAppContext) {
    let config = server::Server::Main.config("qd");
    let proxy = CLIENTS.block_on(Proxy::start((config.host.unwrap(), config.port.unwrap())));
    let setup = Setup {
        port: Some(proxy.port()),
        ..Setup::default()
    };
    let (shop, _turn) = places_with(cx, "lost", setup).await;
    let window = shop.window;
    start_building(cx, window).await;
    until("a build", || is_building(&shop));
    proxy.cut();
    let line = line_starting(cx, window, "The connection was lost.").await;
    assert_eq!(
        line,
        "The connection was lost. The server goes on building at_2dsphere."
    );
    let (_, goes_on) = kept(&recorded(cx, 1).await[0]);
    assert!(goes_on);
    let again = cx
        .update_window(window, |_, window, _| {
            line_button(window, "index-read-again")
        })
        .unwrap();
    click(cx, window, again);
    let row = works(cx, window, "%").await;
    assert!(row.starts_with("Building · "), "{row}");
    // Nobody here follows it to its end but the list, which says when it is ready.
    settle(cx, window, "the end", |window, _| {
        (0usize..5).all(|row| window.try_find(("row-work", row)).is_none())
    })
    .await;
    assert_eq!(shop.index_names(), ["_id_", "at_2dsphere"]);
    assert_eq!(rows(cx, window).len(), 2);
    shop.end();
}

/// Two at once have a row each, and one that is stopped leaves the other alone.
#[gpui_kit::test]
async fn two_are_built_at_once(cx: &mut TestAppContext) {
    let (shop, _turn) = places(cx, "both").await;
    let window = shop.window;
    start_building(cx, window).await;
    click(cx, window, "create-index");
    type_key(cx, window, 0, "n");
    click(cx, window, "index-add-key");
    type_key(cx, window, 1, "at");
    pick_order(cx, window, 1, 3);
    click(cx, window, "index-create");
    settle(cx, window, "two rows at work", |window, _| {
        let works = (0usize..5).filter(|row| window.try_find(("row-work", *row)).is_some());
        works.count() == 2
    })
    .await;
    let row = row_of(cx, window, "at_2dsphere");
    click(cx, window, ("row-stop", row));
    line_starting(cx, window, "Building at_2dsphere was stopped.").await;
    until("the other to be built", || !is_building(&shop));
    line_starting(cx, window, "Created n_1_at_2dsphere in ").await;
    assert_eq!(shop.index_names(), ["_id_", "n_1_at_2dsphere"]);
    shop.end();
}

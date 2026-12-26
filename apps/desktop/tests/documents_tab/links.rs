//! Following the ids a key holds: to the collection the user says it points at, and back.

use bson::oid::ObjectId;
use gpui_kit::{ElementId, Modifiers, size};

use super::columns::{add, heads, open_branch, panel_of, place_of};
use super::filter::{ANN, appears, filters, last_filter, said, send, text, to_front};
use super::sort::click_head;
use super::*;

const BOB: &str = "650000000000000000000002";
/// The id of no customer.
const LOST: &str = "650000000000000000000009";

const CUSTOMER: usize = 1;
const COUPONS: usize = 2;
const PARENT: usize = 3;
const TOTAL: usize = 4;

fn id(hex: &str) -> ObjectId {
    ObjectId::parse_str(hex).unwrap()
}

fn sales() -> Vec<Document> {
    let many: Vec<ObjectId> = (0..1_001).map(|_| id(ANN)).collect();
    vec![
        doc! {
            "_id": 1, "customer_id": id(ANN), "coupon_ids": ["SPRING", "WELCOME"],
            "parent_id": Bson::Null, "total": 84.5, "ship": { "customer": id(BOB) },
        },
        doc! {
            "_id": 2, "customer_id": id(BOB), "coupon_ids": [], "parent_id": 1, "total": 400.0,
            "ship": { "customer": id(LOST) },
        },
        doc! {
            "_id": 3, "customer_id": id(LOST), "coupon_ids": many, "parent_id": 2, "total": 12.0,
        },
        doc! { "_id": 4, "customer_id": Bson::Null, "coupon_ids": ["LOST"], "total": 1.0 },
        doc! { "_id": 5, "total": bson::Regex { pattern: bson::cstr!("a").into(), options: bson::cstr!("").into() } },
    ]
}

fn documents_of(database: &str, collection: &str) -> Vec<Document> {
    match (database, collection) {
        ("shop", "sales") => sales(),
        ("shop", "customers") => vec![
            doc! { "_id": id(ANN), "name": "Ann" },
            doc! { "_id": id(BOB), "name": "Bob" },
        ],
        ("shop", "coupons") => vec![
            doc! { "_id": "SPRING", "off": 10 },
            doc! { "_id": "WELCOME", "off": 5 },
            doc! { "_id": "SUMMER", "off": 20 },
        ],
        ("crm", "people") => vec![doc! { "_id": id(ANN), "full": "Ann Kay" }],
        _ => Vec::new(),
    }
}

fn same(one: &Bson, other: &Bson) -> bool {
    let number = |value: &Bson| match value {
        Bson::Int32(number) => Some(f64::from(*number)),
        Bson::Double(number) => Some(*number),
        _ => None,
    };
    one == other || number(one).is_some_and(|one| Some(one) == number(other))
}

/// By `_id`, equal or one of several; other keys by their value.
fn keeps(filter: &Document, document: &Document) -> bool {
    filter.iter().all(|(key, wanted)| {
        let value = document.get(key);
        match wanted.as_document().and_then(|it| it.get_array("$in").ok()) {
            Some(several) => value.is_some_and(|value| several.contains(value)),
            None => value.is_some_and(|value| same(value, wanted)),
        }
    })
}

/// `shop` with `sales`, whose keys point at `customers`, `coupons` and itself, and `crm`, which has
/// people under the ids of the customers. `Server::drop_orders` drops `customers`.
struct Linked {
    server: Server,
    /// `listCollections` is refused.
    closed: Arc<AtomicBool>,
}

fn linked() -> Linked {
    let dropped = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));
    let (gone, shut) = (dropped.clone(), closed.clone());
    let mut shop = Shop::new(3);
    let fake = SERVERS.block_on(serve(move |seen: &Seen| {
        let name = seen.name();
        let of = seen.command.get_str(name).unwrap_or_default();
        let database = seen.command.get_str("$db").unwrap_or_default();
        let gone = gone.load(Ordering::SeqCst);
        let table = |name: &str| doc! { "name": name, "type": "collection", "options": {} };
        match name {
            "listDatabases" => doc! {
                "databases": [{ "name": "admin" }, { "name": "crm" }, { "name": "shop" }],
                "ok": 1.0,
            }
            .into(),
            "listCollections" if shut.load(Ordering::SeqCst) => {
                refused(13, "Unauthorized", "not authorized on shop to list")
            }
            "listCollections" => {
                let names: &[&str] = match database {
                    "shop" if gone => &["coupons", "sales"],
                    "shop" => &["coupons", "customers", "sales"],
                    "crm" => &["people"],
                    _ => &[],
                };
                let mut found: Vec<_> = names.iter().map(|name| table(name)).collect();
                if database == "shop" {
                    found.push(doc! {
                        "name": "paid", "type": "view", "options": { "viewOn": "sales" },
                    });
                }
                list("a.$cmd.listCollections", found)
            }
            "listIndexes" => list("shop.sales", Vec::new()),
            "count" if gone && of == "customers" => doc! { "n": 0, "ok": 1.0 }.into(),
            "count" => {
                let count = documents_of(database, of).len() as i32;
                doc! { "n": count, "ok": 1.0 }.into()
            }
            "find" if gone && of == "customers" => list("shop.customers", Vec::new()),
            "find" => {
                let mut found = documents_of(database, of);
                if let Ok(filter) = seen.command.get_document("filter") {
                    found.retain(|document| keeps(filter, document));
                }
                list("shop.sales", found)
            }
            "aggregate" => {
                let mut found = documents_of(database, of);
                for stage in seen.command.get_array("pipeline").unwrap() {
                    let stage = stage.as_document().unwrap();
                    if let Ok(filter) = stage.get_document("$match") {
                        found.retain(|document| keeps(filter, document));
                    }
                    if stage.contains_key("$group") {
                        found = vec![doc! { "_id": 1, "customer_id": id(ANN) }];
                    }
                }
                list("shop.sales", found)
            }
            _ => shop.answer(seen),
        }
    }));
    let how = Arc::new(AtomicU8::new(ANSWERS));
    Linked {
        server: Server { fake, how, dropped },
        closed,
    }
}

impl std::ops::Deref for Linked {
    type Target = Server;

    fn deref(&self) -> &Server {
        &self.server
    }
}

fn arrow(row: usize, col: usize) -> ElementId {
    ElementId::named_usize(format!("key-arrow-{col}"), row)
}

/// The tab of `sales` in a window in front, with all its documents.
async fn sales_tab(cx: &mut TestAppContext, server: &Server) -> (AnyWindowHandle, Saved) {
    let (window, saved) = tab_of(cx, server, "sales").await;
    to_front(cx, window).await;
    label_starting(cx, window, "result-rows", "5 documents").await;
    (window, saved)
}

/// The same with a key that points somewhere already.
async fn known(
    cx: &mut TestAppContext,
    server: &Server,
    links: &[(&str, &str, &str)],
) -> (AnyWindowHandle, Saved) {
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    for (key, database, collection) in links {
        remember(&saved, key, database, collection);
    }
    let window = open(cx, &saved);
    open_tree(cx, window).await;
    open_shop(cx, window, "sales");
    to_front(cx, window).await;
    label_starting(cx, window, "result-rows", "5 documents").await;
    (window, saved)
}

fn remember(saved: &Saved, key: &str, database: &str, collection: &str) {
    let key = qd_store::LinkedKey {
        collection: qd_core::CollectionName::new("shop", "sales"),
        path: key.split('.').map(str::to_owned).collect(),
    };
    let to = qd_core::CollectionName::new(database, collection);
    let id = saved.list()[0].id;
    saved.store.set_link(id, &key, Some(&to)).unwrap();
}

/// `key -> collection` of the file of the connections, read again.
fn stored(saved: &Saved) -> Vec<String> {
    let connection = saved.list().remove(0);
    let links = connection.links.iter();
    links
        .map(|link| format!("{} -> {}", qd_core::path_name(&link.key.path), link.to))
        .collect()
}

fn to_col(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize) {
    act(cx, window, |window, cx| {
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        table.update(cx, |table, cx| table.scroll_to_col(col + 1, cx));
        window.render_frame(cx);
        window.render_frame(cx);
    });
}

/// `⌘↓` on a cell. A click on the one selected would take its whole row.
fn follow(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) {
    act(cx, window, |window, cx| {
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        if table.read(cx).selected_cell() != Some((row, col + 1)) {
            window.click(cell(row, col + 1), cx);
        }
        keys(window, &["cmd-down"], cx);
        window.render_frame(cx);
    });
}

/// The dialog, once it has the names.
async fn asked(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    appears(cx, window, "link-dialog").await;
    settle(cx, window, "the names", |window, _| {
        !shows(window, "link-said")
    })
    .await;
    rows(cx, window)
}

fn row_id(ix: usize) -> ElementId {
    ("link-row", ix).into()
}

/// The names of the dialog; `>` before the chosen one.
fn rows(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        (0usize..)
            .map_while(|ix| window.try_find(row_id(ix)))
            .map(|row| {
                let mark = if row.selected() == Some(true) {
                    ">"
                } else {
                    ""
                };
                format!("{mark}{}", row.label().unwrap_or_default())
            })
            .collect()
    })
    .unwrap()
}

/// The tab `title` is in front with `found`, and its FILTER is `filter`.
async fn arrived(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    title: &str,
    filter: &str,
    found: &str,
) {
    settle(cx, window, title, |window, cx| {
        front(window) == title
            && shows(window, "documents-bar")
            && documents(window, cx, |view| !view.is_running())
    })
    .await;
    if found.is_empty() {
        appears(cx, window, "documents-not-there").await;
    } else {
        label_starting(cx, window, "result-rows", found).await;
    }
    assert_eq!(text(cx, window), filter);
}

fn front(window: &Window) -> String {
    tabs(window)[active_tab(window)].clone()
}

fn back(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    said(cx, window, "data-back")
}

fn tip(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> String {
    // The arrow comes with the pointer.
    act(cx, window, |window, cx| {
        window.hover(cell(row, col + 1), cx);
        window.render_frame(cx);
        window.hover(arrow(row, col), cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    let tip = said(cx, window, "key-tip").expect("a tooltip");
    let keys = format!(" {}", shown_key("cmd-down"));
    let tip = tip.strip_suffix(&keys).expect("the keys").to_owned();
    act(cx, window, |window, cx| {
        window.hover("documents-filter", cx);
    });
    tip
}

fn has_arrow(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.try_find(arrow(row, col)).is_some()
    })
    .unwrap()
}

/// Follow Link in the menu of a cell: its name, and why it is off.
fn item(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
) -> (String, Option<String>) {
    act(cx, window, |window, cx| {
        window.right_click(cell(row, col + 1), cx);
        window.render_frame(cx);
    });
    let found = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(shows(window, "menu-follow-link"), "at {row}, {col}");
            let item = window.find("menu-follow-link");
            let off = item.disabled() == Some(true);
            let why = item.description().unwrap_or_default().to_owned();
            (label(window, "menu-follow-link"), off.then_some(why))
        })
        .unwrap();
    press(cx, window, "escape");
    found
}

/// The first key of the sort, over the documents.
fn chip() -> ElementId {
    ("documents-sort", 0usize).into()
}

/// The menu of a head, with the menu of Links to … beside it.
fn links_menu(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize) -> String {
    act(cx, window, |window, cx| {
        window.right_click(("column-head", col), cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-links");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        label(window, "menu-links")
    })
    .unwrap()
}

/// The first time the app asks where the key points, and nothing is remembered before Open.
#[gpui_kit::test]
async fn the_first_time_a_key_is_followed_the_app_asks_where_it_points(cx: &mut TestAppContext) {
    let server = linked();
    let (window, saved) = sales_tab(cx, &server).await;
    assert!(
        !has_arrow(cx, window, 0, CUSTOMER),
        "no one said it is a link"
    );
    assert_eq!(
        item(cx, window, 0, CUSTOMER),
        ("Follow Link…".to_owned(), None)
    );
    let before = server.asked().len();

    act(cx, window, |window, cx| {
        window.right_click(cell(0, CUSTOMER + 1), cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-follow-link");
    assert_eq!(
        asked(cx, window).await,
        [">customers, name matches", "coupons", "paid", "sales"]
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, "link-title"), "Where does customer_id point?");
        assert_eq!(
            label(window, "link-hint"),
            "querydo looks for this value in _id, and remembers the collection for shop-dev."
        );
        assert_eq!(label(window, "link-open"), "Open");
        assert!(!shows(window, "link-of"), "the database of the tab");
    });
    assert_eq!(server.asked()[before..], ["listCollections -"]);

    // Cancel, and Esc, leave everything as it was.
    click(cx, window, "link-cancel");
    follow(cx, window, 0, CUSTOMER);
    asked(cx, window).await;
    press(cx, window, "escape");
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "link-dialog"));
        assert_eq!(tabs(window), ["sales"]);
    });
    assert!(stored(&saved).is_empty());
    assert_eq!(filters(&server).len(), 1, "no document was asked for");

    follow(cx, window, 0, CUSTOMER);
    asked(cx, window).await;
    press(cx, window, "enter");
    let filter = format!("{{_id: ObjectId('{ANN}')}}");
    arrived(cx, window, "customers", &filter, "1 document").await;
    assert_eq!(last_filter(&server), doc! { "_id": id(ANN) });
    assert_eq!(filters(&server).len(), 2, "one read for the ids");
    assert_eq!(stored(&saved), ["customer_id -> shop.customers"]);
    assert_eq!(back(cx, window).as_deref(), Some("sales"));
    act(cx, window, |window, _| {
        assert_eq!(cell_text(window, 0, 2), "Ann");
        assert_eq!(window.find("page-data").selected(), Some(true));
    });

    // Back to the cell it was followed from, which now has the arrow; nothing is read again.
    press(cx, window, "cmd-[");
    act(cx, window, |window, cx| {
        assert_eq!(front(window), "sales");
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        assert_eq!(table.read(cx).selected_cell(), Some((0, CUSTOMER + 1)));
    });
    assert_eq!(back(cx, window), None);
    assert!(has_arrow(cx, window, 0, CUSTOMER));
    assert_eq!(filters(&server).len(), 2);
}

/// Once the connection knows the key, its cells look and act as those of a foreign key.
#[gpui_kit::test]
async fn a_known_key_is_followed_without_a_question(cx: &mut TestAppContext) {
    let server = linked();
    let (window, _saved) = known(cx, &server, &[("customer_id", "shop", "customers")]).await;
    assert!(!has_arrow(cx, window, 3, CUSTOMER), "NULL leads nowhere");
    assert!(!has_arrow(cx, window, 0, TOTAL));
    assert_eq!(
        tip(cx, window, 0, CUSTOMER),
        "Open customers where _id = ObjectId('6500…0001')"
    );
    assert_eq!(
        item(cx, window, 0, CUSTOMER),
        ("Follow Link".to_owned(), None)
    );
    act(cx, window, |window, cx| {
        window.hover(cell(0, CUSTOMER + 1), cx);
        window.render_frame(cx);
        window.click(arrow(0, CUSTOMER), cx);
    });
    let ann = format!("{{_id: ObjectId('{ANN}')}}");
    arrived(cx, window, "customers", &ann, "1 document").await;
    let listed = server.count("listCollections");
    assert_eq!(listed, 2, "as for every tab, and not for the link");

    // What the user typed and the sort of the target go for the ids of the next cell.
    send(cx, window, &server, "{name: 'Bob'}").await;
    press(cx, window, "escape");
    click_head(cx, window, &server, 1, Modifiers::none()).await;
    act(cx, window, |window, _| {
        assert!(window.try_find(chip()).is_some())
    });
    click(cx, window, "data-back");
    follow(cx, window, 1, CUSTOMER);
    let bob = format!("{{_id: ObjectId('{BOB}')}}");
    arrived(cx, window, "customers", &bob, "1 document").await;
    let seen = server.fake.seen();
    let last = seen.iter().rfind(|seen| seen.name() == "find").unwrap();
    assert!(!last.command.contains_key("sort"), "{}", last.command);
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["sales", "customers"], "the same tab");
        assert!(window.try_find(chip()).is_none());
    });

    // ⌘Z in the field brings the text back, once, and reads nothing on its own.
    let reads = filters(&server).len();
    click(cx, window, "documents-filter");
    press(cx, window, "cmd-z");
    assert_eq!(text(cx, window).replace(['\n', ' '], ""), "{name:'Bob'}");
    pause(cx).await;
    assert_eq!(filters(&server).len(), reads);

    // Without the tab it came from there is no way back.
    press(cx, window, "escape");
    assert_eq!(back(cx, window).as_deref(), Some("sales"));
    act(cx, window, |window, cx| {
        let ix = tab_ix(window, "sales").unwrap();
        window.click(("close-tab", ix), cx);
    });
    settle(cx, window, "one tab", |window, _| {
        tabs(window) == ["customers"]
    })
    .await;
    assert_eq!(back(cx, window), None);
    press(cx, window, "cmd-[");
    act(cx, window, |window, _| {
        assert_eq!(front(window), "customers")
    });
}

/// Links to … of a head: another collection, or none.
#[gpui_kit::test]
async fn the_menu_of_a_head_changes_and_removes_the_link(cx: &mut TestAppContext) {
    let server = linked();
    let (window, saved) = known(cx, &server, &[("customer_id", "shop", "coupons")]).await;
    act(cx, window, |window, cx| {
        window.right_click(("column-head", TOTAL), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "menu-copy-column"));
        assert!(!shows(window, "menu-links"), "it points nowhere");
    });
    press(cx, window, "escape");

    assert_eq!(links_menu(cx, window, CUSTOMER), "Links to coupons");
    click(cx, window, "menu-change-link");
    assert_eq!(
        asked(cx, window).await,
        ["customers, name matches", ">coupons", "paid", "sales"],
        "where it points now is chosen"
    );
    assert_eq!(said(cx, window, "link-open").as_deref(), Some("Save"));
    assert_eq!(
        said(cx, window, "link-hint").as_deref(),
        Some(
            "querydo looks for the values of this key in _id, and remembers the collection for \
             shop-dev."
        )
    );
    act(cx, window, |window, cx| window.click(row_id(0), cx));
    click(cx, window, "link-open");
    settle(cx, window, "the link", |window, _| {
        !shows(window, "link-dialog")
    })
    .await;
    assert_eq!(stored(&saved), ["customer_id -> shop.customers"]);
    act(cx, window, |window, _| assert_eq!(tabs(window), ["sales"]));
    assert!(tip(cx, window, 0, CUSTOMER).starts_with("Open customers where _id"));

    assert_eq!(links_menu(cx, window, CUSTOMER), "Links to customers");
    click(cx, window, "menu-remove-link");
    settle(cx, window, "no link", |window, _| {
        window.try_find(arrow(0, CUSTOMER)).is_none()
    })
    .await;
    assert!(stored(&saved).is_empty());
    assert_eq!(item(cx, window, 0, CUSTOMER).0, "Follow Link…");
    assert_eq!(filters(&server).len(), 1, "no document was asked for");
}

/// The collection has no document of the id: the link may be the wrong one.
#[gpui_kit::test]
async fn an_id_that_is_not_there_says_the_link_may_be_wrong(cx: &mut TestAppContext) {
    let server = linked();
    let (window, saved) = known(cx, &server, &[("customer_id", "shop", "customers")]).await;
    follow(cx, window, 2, CUSTOMER);
    let filter = format!("{{_id: ObjectId('{LOST}')}}");
    arrived(cx, window, "customers", &filter, "").await;
    assert_eq!(
        said(cx, window, "documents-not-there").as_deref(),
        Some(
            "No document in customers has this _id.\n\
             The link from customer_id may point to another collection."
        )
    );
    assert_eq!(said(cx, window, "link-back").as_deref(), Some("sales"));

    // Change… opens the same id in the collection chosen, with the way back to where it came from.
    click(cx, window, "link-change");
    let names = asked(cx, window).await;
    assert_eq!(names[0], ">customers, name matches");
    act(cx, window, |window, cx| {
        window.double_click(row_id(1), cx);
    });
    arrived(cx, window, "coupons", &filter, "").await;
    assert_eq!(stored(&saved), ["customer_id -> shop.coupons"]);
    click(cx, window, "link-back");
    act(cx, window, |window, _| assert_eq!(front(window), "sales"));

    // Another filter with no documents is only that.
    act(cx, window, |window, cx| {
        let ix = tab_ix(window, "customers").unwrap();
        window.click(tab(ix), cx);
    });
    send(cx, window, &server, "{name: 'Nobody'}").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-not-there"));
    });
}

/// Several ids open every document they are of; a cell that leads nowhere says why.
#[gpui_kit::test]
async fn several_ids_are_followed_at_once(cx: &mut TestAppContext) {
    let server = linked();
    let (window, _saved) = known(cx, &server, &[("coupon_ids", "shop", "coupons")]).await;
    let off = |why: &str| ("Follow Link".to_owned(), Some(why.to_owned()));
    assert_eq!(item(cx, window, 1, COUPONS), off("The array holds no id."));
    let many = "The array holds 1,001 ids. querydo follows at most 1,000.";
    assert_eq!(item(cx, window, 2, COUPONS), off(many));
    assert_eq!(tip(cx, window, 2, COUPONS), many);
    assert_eq!(
        item(cx, window, 4, COUPONS),
        off("This document has no coupon_ids.")
    );
    for (row, col, why) in [
        (3, CUSTOMER, "The value is NULL, so no document matches."),
        (4, CUSTOMER, "This document has no customer_id."),
        (4, TOTAL, "No _id can hold this value."),
    ] {
        let (name, off) = item(cx, window, row, col);
        assert_eq!((name.as_str(), off.as_deref()), ("Follow Link…", Some(why)));
        follow(cx, window, row, col);
    }
    follow(cx, window, 2, COUPONS);
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "link-dialog"));
        assert_eq!(tabs(window), ["sales"]);
    });

    to_col(cx, window, TOTAL + 2);
    let (_, why) = item(cx, window, 0, TOTAL + 2);
    let column = "Show the key as a column to follow it.";
    assert_eq!(why.as_deref(), Some(column), "of the column of other keys");
    to_col(cx, window, 0);

    assert!(tip(cx, window, 0, COUPONS).starts_with("Open coupons where _id is one of 2 values"));
    follow(cx, window, 0, COUPONS);
    let both = "{_id: {$in: ['SPRING', 'WELCOME']}}";
    arrived(cx, window, "coupons", both, "2 documents").await;
    let wanted = doc! { "_id": { "$in": ["SPRING", "WELCOME"] } };
    assert_eq!(last_filter(&server), wanted);
    press(cx, window, "cmd-[");
    follow(cx, window, 3, COUPONS);
    arrived(cx, window, "coupons", "{_id: {$in: ['LOST']}}", "").await;
    let page = said(cx, window, "documents-not-there").unwrap();
    assert!(page.starts_with("No document in coupons has one of these _ids."));
}

/// Stages that only choose documents leave the ids what they were; after $group they may be
/// anything.
#[gpui_kit::test]
async fn at_pipeline_a_key_is_followed_while_documents_stay_as_they_are(cx: &mut TestAppContext) {
    let server = linked();
    let (window, _saved) = known(cx, &server, &[("customer_id", "shop", "customers")]).await;
    click(cx, window, "page-pipeline");
    pipeline::write(
        cx,
        window,
        "[{$group: {_id: '$x', customer_id: {$first: '$y'}}}]",
    );
    press(cx, window, "cmd-enter");
    pipeline::ran(cx, window, &server, 1).await;
    assert!(!has_arrow(cx, window, 0, 1));
    let changed = "The stages changed the documents, so this key may hold something else.";
    assert_eq!(
        item(cx, window, 0, 1),
        ("Follow Link…".to_owned(), Some(changed.to_owned()))
    );

    pipeline::write(cx, window, "[{$match: {total: 400.0}}]");
    press(cx, window, "cmd-enter");
    pipeline::ran(cx, window, &server, 2).await;
    settle(cx, window, "the arrow", |window, _| {
        window.try_find(arrow(0, CUSTOMER)).is_some()
    })
    .await;
    follow(cx, window, 0, CUSTOMER);
    let filter = format!("{{_id: ObjectId('{BOB}')}}");
    arrived(cx, window, "customers", &filter, "1 document").await;
    press(cx, window, "cmd-[");
    act(cx, window, |window, _| {
        assert_eq!(front(window), "sales");
        assert_eq!(window.find("page-pipeline").selected(), Some(true));
    });
}

/// A key to its own collection stays in the tab, whose way back stays the one there was.
#[gpui_kit::test]
async fn a_key_to_its_own_collection_stays_in_the_tab(cx: &mut TestAppContext) {
    let server = linked();
    let (window, _saved) = known(cx, &server, &[("parent_id", "shop", "sales")]).await;
    send(cx, window, &server, "{total: 12.0}").await;
    press(cx, window, "escape");
    follow(cx, window, 0, PARENT);
    arrived(cx, window, "sales", "{_id: 2}", "1 document").await;
    assert_eq!(back(cx, window), None);
    follow(cx, window, 0, PARENT);
    settle(cx, window, "the parent", |window, _| {
        shows(window, "result-rows") && cell_text(window, 0, 1) == "1"
    })
    .await;
    assert_eq!(text(cx, window), "{_id: 1}");
    act(cx, window, |window, _| assert_eq!(tabs(window), ["sales"]));
    // Each step has its own ⌘Z: the text before the last one.
    click(cx, window, "documents-filter");
    press(cx, window, "cmd-z");
    assert_eq!(text(cx, window).replace(['\n', ' '], ""), "{_id:2}");
}

/// Other Database… lists the databases, then the collections of the one chosen.
#[gpui_kit::test]
async fn a_key_may_point_into_another_database(cx: &mut TestAppContext) {
    let server = linked();
    let (window, saved) = sales_tab(cx, &server).await;
    follow(cx, window, 0, CUSTOMER);
    asked(cx, window).await;
    // The filter narrows the list, and what is chosen stays one that shows.
    act(cx, window, |window, cx| type_text(window, "coup", cx));
    assert_eq!(rows(cx, window), [">coupons"]);
    act(cx, window, |window, cx| type_text(window, "x", cx));
    assert_eq!(
        said(cx, window, "link-said").as_deref(),
        Some("No names match \"coupx\".")
    );
    act(cx, window, |window, _| {
        assert_eq!(window.find("link-open").disabled(), Some(true));
    });
    click(cx, window, "link-other");
    assert_eq!(asked(cx, window).await, ["crm", "shop", "admin"]);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "link-of"), "Databases");
        assert_eq!(label(window, "link-open"), "Show Collections");
        assert!(!shows(window, "link-other"));
    });
    press(cx, window, "down");
    assert_eq!(rows(cx, window), [">crm", "shop", "admin"]);
    press(cx, window, "enter");
    assert_eq!(asked(cx, window).await, ["people"], "none is like the key");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "link-of"), "Collections of crm");
        assert_eq!(window.find("link-open").disabled(), Some(true));
    });
    act(cx, window, |window, cx| window.click(row_id(0), cx));
    click(cx, window, "link-open");
    let filter = format!("{{_id: ObjectId('{ANN}')}}");
    arrived(cx, window, "people", &filter, "1 document").await;
    let last = server.fake.seen();
    let last = last.iter().rfind(|seen| seen.name() == "find").unwrap();
    assert_eq!(last.command.get_str("$db").unwrap(), "crm");
    assert_eq!(stored(&saved), ["customer_id -> crm.people"]);
    press(cx, window, "cmd-[");
    assert!(tip(cx, window, 0, CUSTOMER).starts_with("Open crm.people where _id = "));
    assert_eq!(links_menu(cx, window, CUSTOMER), "Links to crm.people");
}

/// The server no longer has the collection a key points at.
#[gpui_kit::test]
async fn a_collection_that_is_gone_is_asked_for_again(cx: &mut TestAppContext) {
    let server = linked();
    let (window, saved) = known(cx, &server, &[("customer_id", "shop", "customers")]).await;
    server.drop_orders();
    // The tab finds out: the read finds nothing, and the collection is not in the list.
    follow(cx, window, 0, CUSTOMER);
    let filter = format!("{{_id: ObjectId('{ANN}')}}");
    arrived(cx, window, "customers", &filter, "").await;
    let page = said(cx, window, "documents-not-there").unwrap();
    assert!(page.contains("customers no longer exists"), "{page}");
    click(cx, window, "link-back");
    let gone = "customers no longer exists. Choose another collection.";
    assert_eq!(tip(cx, window, 0, CUSTOMER), gone);
    assert_eq!(
        item(cx, window, 0, CUSTOMER),
        ("Follow Link…".to_owned(), None)
    );
    follow(cx, window, 0, CUSTOMER);
    assert_eq!(
        asked(cx, window).await,
        ["coupons", "paid", "sales"],
        "the one that is gone is not chosen"
    );
    act(cx, window, |window, cx| window.click(row_id(0), cx));
    click(cx, window, "link-open");
    arrived(cx, window, "coupons", &filter, "").await;
    assert_eq!(stored(&saved), ["customer_id -> shop.coupons"]);
}

/// The app opened again knows the link, and a tab that waits for Load is asked for its documents
/// once an id leads to it.
#[gpui_kit::test]
async fn the_link_is_there_when_the_app_opens_again(cx: &mut TestAppContext) {
    let server = linked();
    let dir = empty_dir();
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    remember(&saved, "customer_id", "shop", "customers");
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    open_tree(cx, window).await;
    open_shop(cx, window, "customers");
    label_starting(cx, window, "result-rows", "2 documents").await;
    open_shop(cx, window, "sales");
    label_starting(cx, window, "result-rows", "5 documents").await;
    let window = sort::reopened(cx, window, &dir).await;
    let reads = filters(&server).len();
    click(cx, window, "collection-load-button");
    label_starting(cx, window, "result-rows", "5 documents").await;
    assert!(has_arrow(cx, window, 0, CUSTOMER));
    follow(cx, window, 1, CUSTOMER);
    let filter = format!("{{_id: ObjectId('{BOB}')}}");
    arrived(cx, window, "customers", &filter, "1 document").await;
    assert_eq!(filters(&server).len(), reads + 2);
}

/// A key inside an object is followed from the column that shows it.
#[gpui_kit::test]
async fn a_key_inside_an_object_is_followed_from_its_column(cx: &mut TestAppContext) {
    let server = linked();
    let (window, saved) = sales_tab(cx, &server).await;
    panel_of(cx, window, 0).await;
    open_branch(cx, window, "ship");
    add(cx, window, "customer ", "ship.customer").await;
    let names = heads(cx, window);
    assert!(names.contains(&"ship.customer".to_owned()), "{names:?}");
    let col = place_of(cx, window, "ship.customer");
    to_col(cx, window, col);
    follow(cx, window, 0, col);
    assert_eq!(asked(cx, window).await[0], ">customers, name matches");
    assert_eq!(
        said(cx, window, "link-title").as_deref(),
        Some("Where does ship.customer point?")
    );
    press(cx, window, "enter");
    let filter = format!("{{_id: ObjectId('{BOB}')}}");
    arrived(cx, window, "customers", &filter, "1 document").await;
    assert_eq!(stored(&saved), ["ship.customer -> shop.customers"]);
    press(cx, window, "cmd-[");
    assert!(has_arrow(cx, window, 0, col));
    assert!(!has_arrow(cx, window, 0, CUSTOMER), "another key");
}

/// After Disconnect the names are not asked for behind the user's back.
#[gpui_kit::test]
async fn after_disconnect_the_app_asks_before_it_lists_the_names(cx: &mut TestAppContext) {
    let server = linked();
    let (window, _saved) = sales_tab(cx, &server).await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-disconnect", cx);
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    let before = server.asked().len();
    follow(cx, window, 0, CUSTOMER);
    assert_eq!(
        said(cx, window, "reconnect-explanation").as_deref(),
        Some("You disconnected from shop-dev. Connect again to list its collections.")
    );
    assert!(said(cx, window, "link-dialog").is_none());
    press(cx, window, "escape");
    pause(cx).await;
    assert_eq!(server.asked().len(), before);
    follow(cx, window, 0, CUSTOMER);
    assert_eq!(said(cx, window, "reconnect").as_deref(), Some("Connect"));
    click(cx, window, "reconnect");
    assert_eq!(asked(cx, window).await.len(), 4);
    press(cx, window, "enter");
    let filter = format!("{{_id: ObjectId('{ANN}')}}");
    arrived(cx, window, "customers", &filter, "1 document").await;
}

/// The server does not say its names: the dialog says why, and nothing can be opened.
#[gpui_kit::test]
async fn names_the_server_refuses_show_its_reason(cx: &mut TestAppContext) {
    let server = linked();
    let (window, saved) = sales_tab(cx, &server).await;
    server.closed.store(true, Ordering::SeqCst);
    follow(cx, window, 0, CUSTOMER);
    appears(cx, window, "link-message").await;
    act(cx, window, |window, _| {
        assert!(label(window, "link-message").contains("not authorized on shop to list"));
        assert_eq!(window.find("link-open").disabled(), Some(true));
    });
    press(cx, window, "enter");
    act(cx, window, |window, _| {
        assert!(shows(window, "link-dialog"))
    });
    server.closed.store(false, Ordering::SeqCst);
    click(cx, window, "link-other");
    assert_eq!(asked(cx, window).await, ["crm", "shop", "admin"]);
    assert!(said(cx, window, "link-message").is_none());
    press(cx, window, "escape");
    assert!(stored(&saved).is_empty());
}

/// The connection is deleted: its documents stay, and lead nowhere.
#[gpui_kit::test]
async fn without_the_connection_no_id_is_followed(cx: &mut TestAppContext) {
    let server = linked();
    let (window, _saved) = known(cx, &server, &[("customer_id", "shop", "customers")]).await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    appears(cx, window, "deleted-notice").await;
    let (_, why) = item(cx, window, 0, CUSTOMER);
    assert!(why.is_some_and(|why| !why.is_empty()));
    follow(cx, window, 0, CUSTOMER);
    pause(cx).await;
    act(cx, window, |window, _| assert_eq!(tabs(window), ["sales"]));
}

/// In the smallest window the buttons of the dialog are in sight, and the list still shows three
/// names, also with the line over it and a message under it.
#[gpui_kit::test]
async fn the_dialog_fits_the_smallest_window(cx: &mut TestAppContext) {
    let server = linked();
    let (window, _saved) = sales_tab(cx, &server).await;
    cx.simulate_window_resize(window, size(px(720.), px(420.)));
    cx.run_until_parked();
    let fits = |cx: &mut TestAppContext, what: &str| {
        act(cx, window, |window, _| {
            let button = window.find("link-open").bounds();
            assert!(button.bottom() <= px(420.), "{what}: {button:?}");
            let list = window.find("link-list").bounds();
            assert!(list.size.height >= px(72.), "{what}: {list:?}");
        });
    };
    follow(cx, window, 0, CUSTOMER);
    asked(cx, window).await;
    fits(cx, "the collections");
    click(cx, window, "link-other");
    asked(cx, window).await;
    fits(cx, "the databases");
    server.closed.store(true, Ordering::SeqCst);
    act(cx, window, |window, cx| window.double_click(row_id(0), cx));
    appears(cx, window, "link-message").await;
    fits(cx, "a message");
}

//! The Visual tab: tables joined by their keys and by hand, columns picked, the statement in the
//! SQL pane and in a new query that does not run, Undo, the canvas kept for next time, and what it
//! says when the schema or its file does not match.

use std::path::{Path, PathBuf};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, InputEvent as _, Modifiers, PinchEvent, Pixels,
    Point, ScrollDelta, ScrollEvent, SharedString, TestAppContext, Window, point, px, size,
};
use qd_desktop::ShowSuggestions;
use qd_desktop::catalogs::Catalogs;
use qd_desktop::history::History;
use qd_desktop::visual::files::CanvasFiles;
use qd_desktop::visual::{Cell, Picked, Visual};
use qd_desktop::workspace::Workspaces;
use qd_sql::visual::SourceId;
use qd_store::HistoryQuery;

#[allow(dead_code)]
mod common;

use common::*;

const SHOP: &str = "
    create table customers (id integer primary key, name text, country text, status text);
    create table products (id integer primary key, name text, category text, price numeric);
    create table orders (id integer primary key,
        customer_id integer not null references customers (id), status text, total numeric);
    create table order_items (id integer primary key,
        order_id integer not null references orders (id),
        product_id integer not null references products (id), quantity integer, price numeric);
    create table payments (id integer primary key, order_id integer references orders (id),
        status text);
    create table notes (id integer primary key, body text);
    insert into customers values (1, 'An', 'VN', 'active');
    insert into orders values (1, 1, 'paid', 10);
    insert into order_items values (1, 1, 1, 2, 5);";

/// A SQLite file with the tables of a small shop.
fn shop() -> (String, Saved) {
    let url = format!("sqlite://{}", sqlite_file("shop.db").display());
    build(&url, SHOP);
    let saved = store(&[("shop", &url)]);
    (url, saved)
}

fn visual(window: &Window, cx: &App) -> Entity<Visual> {
    main_window(window, cx)
        .read(cx)
        .active_table(cx)
        .expect("a table tab in front")
        .read(cx)
        .visual()
        .expect("the tab's Visual")
        .clone()
}

async fn ready(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the canvas", |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        visual.is_ready() && !visual.is_reading()
    })
    .await;
}

/// The Visual page of `table`, opened from the tree.
async fn open_visual(cx: &mut TestAppContext, window: AnyWindowHandle, ns: &str, table: &str) {
    open_data(cx, window, "shop", ns, table).await;
    act(cx, window, |window, cx| window.click("page-visual", cx));
    ready(cx, window).await;
}

fn check<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap()
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    let id = SharedString::from(id.to_owned());
    check(cx, window, |window, cx| window.click(id, cx));
}

fn sql(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        visual.statement().unwrap_or("not complete").to_owned()
    })
}

fn fixes(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    check(cx, window, |window, cx| visual(window, cx).read(cx).fixes())
}

/// Adds `id` of the Add Table list.
async fn add(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    click(cx, window, "visual-add-table");
    let item = SharedString::from(id.to_owned());
    settle(cx, window, id, |window, _| {
        window.try_find(item.clone()).is_some()
    })
    .await;
    click(cx, window, id);
    ready(cx, window).await;
}

fn center(window: &Window, id: &str) -> Point<Pixels> {
    window
        .find(SharedString::from(id.to_owned()))
        .bounds()
        .center()
}

fn drag(cx: &mut TestAppContext, window: AnyWindowHandle, from: &str, to: &str) {
    check(cx, window, |window, cx| {
        let (from, to) = (center(window, from), center(window, to));
        window.drag(from, to, cx);
    });
}

/// A click as it comes from the mouse: what the press changes is drawn before the release.
fn press_and_release(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    let position = check(cx, window, |window, _| center(window, id));
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    check(cx, window, |window, cx| {
        let down = MouseDownEvent {
            position,
            button,
            modifiers,
            click_count: 1,
            first_mouse: false,
        };
        window.dispatch_event(PlatformInput::MouseDown(down), cx);
    });
    check(cx, window, |window, cx| {
        let up = MouseUpEvent {
            position,
            button,
            modifiers,
            click_count: 1,
        };
        window.dispatch_event(PlatformInput::MouseUp(up), cx);
    });
}

fn toggled(window: &Window, id: &str) -> Option<bool> {
    window.find(SharedString::from(id.to_owned())).checked()
}

fn texts(window: &Window, id: &'static str) -> Vec<String> {
    (0..)
        .map_while(|ix| window.try_find((id, ix as usize)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// The canvas opens with the table of the tab; tables join it by their foreign keys, from either
/// side; the columns ticked make the statement, which the SQL pane shows and copies, and Open in
/// Query Editor puts in a new query each time without running it.
#[gpui_kit::test]
async fn tables_join_by_their_keys_and_the_statement_goes_to_a_new_query(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    start(cx, &saved, None);
    let history = empty_dir().join("history.sqlite");
    cx.update(|cx| cx.set_global(History::open(Some(history))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "order_items").await;

    check(cx, window, |window, cx| {
        assert_eq!(window.find("page-visual").selected(), Some(true));
        assert!(shows(window, "visual-box-oi"));
        assert!(
            window.try_find("visual-remove-oi").is_none(),
            "the base table stays"
        );
        assert_eq!(label(window, "visual-result"), "Result, 0 columns");
        assert!(!shows(window, "result-rows"), "no results here");
        assert_eq!(window.find("run").disabled(), Some(true));
        assert_eq!(window.find("run-script").disabled(), Some(true));
        assert_eq!(window.find("visual-undo").disabled(), Some(true));
        assert_eq!(
            visual(window, cx).read(cx).fixes(),
            ["Nothing is shown yet. Tick a column in a table."]
        );
    });

    click(cx, window, "visual-add-table");
    settle(cx, window, "the other tables", |window, _| {
        window.try_find("add-table-main.notes").is_some()
    })
    .await;
    let listed: Vec<SharedString> = check(cx, window, |window, cx| {
        let list = visual(window, cx).read(cx).add_table_list().cloned();
        list.expect("the list").read(cx).listed()
    });
    assert_eq!(
        listed,
        [
            "Linked by foreign key",
            "orders",
            "products",
            "Other tables",
            "customers",
            "notes",
            "order_items",
            "payments",
            "Subquery",
            "New Subquery",
        ]
    );
    click(cx, window, "add-link-oi.order_id → orders.id");
    ready(cx, window).await;
    add(cx, window, "add-link-oi.product_id → products.id").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;

    for column in ["c.country", "p.category", "oi.quantity"] {
        click(cx, window, &format!("visual-column-{column}"));
    }
    let made = "select c.country, p.category, oi.quantity\n\
                from order_items oi\n\
                join orders o on o.id = oi.order_id\n\
                join products p on p.id = oi.product_id\n\
                join customers c on c.id = o.customer_id;";
    assert_eq!(sql(cx, window), made);
    check(cx, window, |window, _| {
        assert_eq!(toggled(window, "visual-column-c.country"), Some(true));
        assert_eq!(toggled(window, "visual-column-c.name"), Some(false));
        assert_eq!(
            texts(window, "visual-row"),
            ["c.country", "p.category", "oi.quantity"]
        );
    });

    click(cx, window, "visual-show-sql");
    check(cx, window, |window, cx| {
        assert!(shows(window, "visual-sql"));
        window.click("visual-copy-sql", cx);
    });
    assert_eq!(clipboard(cx), made);
    click(cx, window, "visual-close-sql");
    check(cx, window, |window, _| {
        assert!(!shows(window, "visual-sql"))
    });

    for name in ["order_items (Visual)", "order_items (Visual) 2"] {
        check(cx, window, |window, cx| show_tab(window, "order_items", cx));
        click(cx, window, "visual-open-editor");
        check(cx, window, |window, cx| {
            let open = tabs(window);
            assert_eq!(open[active_tab(window)], name);
            assert_eq!(editor_text(window, cx), format!("{made}\n"));
            assert!(!shows(window, "result-rows"));
        });
    }
    pause(cx).await;
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    assert!(
        store.search(&HistoryQuery::default()).unwrap().is_empty(),
        "nothing ran"
    );
}

/// Dragging: a column onto a column of another box joins them, or adds a pair to their join; onto
/// the Result box, a row; the rows change places; a box moves. Each is one step of Undo.
#[gpui_kit::test]
async fn columns_and_rows_are_dragged_and_undone(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-table-main.notes").await;
    assert_eq!(
        fixes(cx, window),
        [
            "**notes n** is not joined. Drag one of its columns onto a column of another table.",
            "Nothing is shown yet. Tick a column in a table.",
        ]
    );
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-loose-n"));
    });

    drag(cx, window, "visual-column-n.id", "visual-column-o.id");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "visual-loose-n"));
        assert_eq!(label(window, "visual-join-n"), "orders → notes: Inner");
        let visual = visual(window, cx);
        assert_eq!(visual.read(cx).picked(), Some(Picked::Join(SourceId(2))));
        assert_eq!(
            toggled(window, "visual-column-n.id"),
            Some(false),
            "a drag ticks nothing"
        );
        assert_eq!(toggled(window, "visual-column-o.id"), Some(false));
    });
    drag(cx, window, "visual-column-o.status", "visual-column-n.body");
    drag(cx, window, "visual-column-o.status", "visual-result");
    drag(cx, window, "visual-column-o.total", "visual-result-hint");
    drag(cx, window, "visual-column-n.body", "visual-result-hint");
    assert_eq!(
        sql(cx, window),
        "select o.status, o.total, n.body\n\
         from orders o\n\
         join notes n on n.id = o.id and n.body = o.status;"
    );

    // The last row above the first.
    check(cx, window, |window, cx| {
        let from = window.find(("visual-row", 2usize)).bounds().center();
        let to = window.find(("visual-row", 0usize)).bounds();
        let grip = point(to.left() + px(8.), from.y);
        window.drag(grip, point(grip.x, to.top() + px(4.)), cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(
            texts(window, "visual-row"),
            ["n.body", "o.status", "o.total"]
        );
        assert_eq!(window.find(("visual-row", 0usize)).selected(), Some(true));
    });

    // A press that moves 3 px is still a click.
    check(cx, window, |window, cx| {
        let at = center(window, "visual-column-o.total");
        window.drag(at, at + point(px(3.), px(0.)), cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(texts(window, "visual-row"), ["n.body", "o.status"]);
    });

    let before = check(cx, window, |window, _| {
        window.find("visual-box-n").bounds().origin
    });
    check(cx, window, |window, cx| {
        let head = before + point(px(60.), px(14.));
        window.drag(head, head + point(px(40.), px(30.)), cx);
    });
    check(cx, window, |window, cx| {
        assert_eq!(
            window.find("visual-box-n").bounds().origin,
            before + point(px(40.), px(30.))
        );
        assert_eq!(
            visual(window, cx).read(cx).picked(),
            Some(Picked::Box(SourceId(2)))
        );
    });

    // The move of the box, the click, the order of the rows, the three rows, the two drags that
    // joined, the box.
    let undo = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    };
    undo(cx);
    check(cx, window, |window, _| {
        assert_eq!(window.find("visual-box-n").bounds().origin, before);
    });
    undo(cx);
    undo(cx);
    check(cx, window, |window, _| {
        assert_eq!(
            texts(window, "visual-row"),
            ["o.status", "o.total", "n.body"]
        );
    });
    for _ in 0..4 {
        undo(cx);
    }
    check(cx, window, |window, _| {
        assert!(texts(window, "visual-row").is_empty());
        assert!(shows(window, "visual-join-n"));
    });
    undo(cx);
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-loose-n"))
    });
    click(cx, window, "visual-undo");
    check(cx, window, |window, _| {
        assert!(window.try_find("visual-box-n").is_none());
        assert_eq!(window.find("visual-undo").disabled(), Some(true));
    });
    for _ in 0..9 {
        check(cx, window, |window, cx| {
            window.press(&key("cmd-shift-z"), cx)
        });
    }
    check(cx, window, |window, _| {
        assert_eq!(texts(window, "visual-row"), ["n.body", "o.status"]);
        assert_eq!(window.find("visual-redo").disabled(), Some(true));
        assert_eq!(
            window.find("visual-box-n").bounds().origin,
            before + point(px(40.), px(30.))
        );
    });
}

/// `Esc` while dragging puts everything back, and the release after it is no click.
#[gpui_kit::test]
async fn escape_gives_up_a_drag(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    let before = check(cx, window, |window, _| {
        window.find("visual-box-o").bounds().origin
    });
    for (from, at) in [
        ("visual-box-o", point(px(60.), px(14.))),
        ("visual-column-o.total", point(px(30.), px(8.))),
    ] {
        check(cx, window, |window, cx| {
            let from = window.find(from).bounds().origin + at;
            let to = from + point(px(50.), px(50.));
            window.dispatch_event(
                gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                    position: from,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.render_frame(cx);
            for position in [from + point(px(5.), px(5.)), to] {
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.render_frame(cx);
            }
            window.press("escape", cx);
            window.render_frame(cx);
            window.dispatch_event(
                gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                    position: from,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            );
        });
        check(cx, window, |window, _| {
            assert_eq!(window.find("visual-box-o").bounds().origin, before);
            assert_eq!(toggled(window, "visual-column-o.total"), Some(false));
            assert_eq!(window.find("visual-undo").disabled(), Some(true));
        });
    }
    click(cx, window, "visual-column-o.total");
    check(cx, window, |window, _| {
        assert_eq!(toggled(window, "visual-column-o.total"), Some(true));
    });
}

/// The label of a line opens the join: its kind, the conditions it matches by, a value typed bare,
/// what it keeps; Remove Join leaves the box not joined.
#[gpui_kit::test]
async fn a_join_is_edited_beside_its_line(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    click(cx, window, "visual-column-c.name");
    click(cx, window, "visual-join-c");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "join-box"), "orders → customers");
        assert!(shows(window, "join-from-key"));
        assert_eq!(label(window, "join-condition-0"), "o.customer_id = c.id");
    });
    click(cx, window, "join-left");
    click(cx, window, "join-add");
    settle(cx, window, "the columns", |window, _| {
        window.try_find("column-c.status").is_some()
    })
    .await;
    click(cx, window, "column-c.status");
    check(cx, window, |window, _| {
        assert!(shows(window, "join-problem-1"), "a condition with no value");
    });
    click(cx, window, "join-side-1-value");
    check(cx, window, |window, cx| {
        window.click("join-value-1", cx);
        window.input("active", cx);
    });
    assert_eq!(
        sql(cx, window),
        "select c.name\n\
         from orders o\n\
         left join customers c on c.id = o.customer_id and c.status = 'active';"
    );
    check(cx, window, |window, cx| window.click("join-done", cx));
    check(cx, window, |window, _| {
        assert!(!shows(window, "join-box"));
        assert_eq!(label(window, "visual-join-c"), "orders → customers: Left");
    });

    // What was typed is one step.
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert_eq!(sql(cx, window), "not complete");
    check(cx, window, |window, cx| {
        window.press(&key("cmd-shift-z"), cx)
    });

    click(cx, window, "visual-join-c");
    click(cx, window, "join-remove");
    check(cx, window, |window, _| {
        assert!(!shows(window, "join-box"));
        assert!(window.try_find("visual-join-c").is_none());
        assert!(shows(window, "visual-loose-c"));
    });
    // ⌘Z brings it back, and the keys reach the canvas: Enter opens it, Backspace removes it.
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    click(cx, window, "visual-join-c");
    check(cx, window, |window, cx| window.press("escape", cx));
    check(cx, window, |window, _| assert!(!shows(window, "join-box")));
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, _| assert!(shows(window, "join-box")));
    check(cx, window, |window, cx| window.press("escape", cx));
    check(cx, window, |window, cx| window.press("backspace", cx));
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-loose-c"))
    });
}

/// A short name is typed in the head of its box; one that is taken says so and is not used. The
/// name of a column is typed in its row, and `Tab` goes to the next.
#[gpui_kit::test]
async fn short_names_and_column_names_are_typed_in_place(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    for column in ["c.name", "o.total"] {
        click(cx, window, &format!("visual-column-{column}"));
    }

    let head = |window: &Window, id: &'static str| {
        window.find(id).bounds().origin + point(px(40.), px(14.))
    };
    let edit = |cx: &mut TestAppContext, id: &'static str| {
        check(cx, window, |window, cx| {
            let at = head(window, id);
            let options = gpui_kit::test::ClickOptions::new()
                .with_offset(at - window.find(id).bounds().origin)
                .with_count(2);
            window.click_with_options(id, options, cx);
        });
    };
    edit(cx, "visual-box-c");
    check(cx, window, |window, cx| {
        assert_eq!(window.find("visual-alias").focused(), Some(true));
        window.input("o", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, cx| {
        assert_eq!(
            label(window, "visual-alias-problem-c"),
            "orders already uses the name o."
        );
        window.press("escape", cx);
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "visual-alias"));
        assert!(shows(window, "visual-box-c"));
    });
    edit(cx, "visual-box-c");
    check(cx, window, |window, cx| {
        window.input("cust", cx);
        window.press("enter", cx);
    });
    assert_eq!(
        sql(cx, window),
        "select cust.name, o.total\n\
         from orders o\n\
         join customers cust on cust.id = o.customer_id;"
    );

    check(cx, window, |window, cx| {
        let at = window.find(("visual-name", 0usize)).bounds().center();
        let name = window.find(("visual-name", 0usize));
        assert_eq!(name.value(), Some("name"));
        window.drag(at, at, cx);
    });
    check(cx, window, |window, cx| {
        window.input("customer", cx);
        window.press("tab", cx);
    });
    check(cx, window, |window, cx| {
        window.input("amount", cx);
        window.press("enter", cx);
    });
    assert_eq!(
        sql(cx, window),
        "select cust.name as customer, o.total as amount\n\
         from orders o\n\
         join customers cust on cust.id = o.customer_id;"
    );
    // Each name is a step, whatever was typed on the way.
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, _| {
        assert_eq!(window.find(("visual-name", 0usize)).value(), Some("name"));
        assert_eq!(window.find(("visual-name", 1usize)).value(), Some("total"));
    });
    // Two columns with one name.
    check(cx, window, |window, cx| {
        let at = window.find(("visual-name", 1usize)).bounds().center();
        window.drag(at, at, cx);
    });
    check(cx, window, |window, cx| window.input("name", cx));
    check(cx, window, |window, cx| {
        assert_eq!(
            window.find(("visual-row-problem", 1usize)).label(),
            Some("Another row is named name. Rename one.")
        );
        window.press("escape", cx);
    });
    check(cx, window, |window, _| {
        assert!(window.try_find(("visual-row-problem", 1usize)).is_none());
        assert_eq!(window.find(("visual-name", 1usize)).value(), Some("total"));
    });
}

/// With something to fix, Open in Query Editor opens no tab: the pane lists the places, the first
/// picked, and a click on one goes there.
#[gpui_kit::test]
async fn what_is_to_fix_is_listed_and_found(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    add(cx, window, "add-table-main.notes").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    click(cx, window, "visual-join-c");
    click(cx, window, "join-remove-0");
    click(cx, window, "join-done");
    click(cx, window, "visual-open-editor");
    check(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["orders"]);
        assert_eq!(
            label(window, "visual-fixes-title"),
            "Fix 2 things to make the query"
        );
        assert_eq!(
            texts(window, "visual-fix"),
            [
                "notes n is not joined. Drag one of its columns onto a column of another table.",
                "customers: This join has no condition. Add one, or remove the join.",
            ]
        );
        assert_eq!(window.find(("visual-fix", 0usize)).selected(), Some(true));
        assert_eq!(window.find("visual-copy-sql").disabled(), Some(true));
        assert_eq!(
            visual(window, cx).read(cx).picked(),
            Some(Picked::Box(SourceId(2)))
        );
    });
    check(cx, window, |window, cx| {
        window.click(("visual-fix", 1usize), cx)
    });
    check(cx, window, |window, cx| {
        assert!(shows(window, "join-box"));
        assert_eq!(
            visual(window, cx).read(cx).picked(),
            Some(Picked::Join(SourceId(3)))
        );
        window.click("join-remove", cx);
    });
    // The box added last stands under the one whose note made it taller.
    check(cx, window, |window, _| {
        let (above, below) = (window.find("visual-box-n"), window.find("visual-box-c"));
        assert!(above.bounds().bottom() < below.bounds().top());
    });
    // The pane covers what was on the right.
    click(cx, window, "visual-fit");
    click(cx, window, "visual-remove-c");
    click(cx, window, "visual-remove-n");
    check(cx, window, |window, _| {
        assert!(
            window.try_find("visual-fixes-title").is_none(),
            "{:?}",
            texts(window, "visual-fix")
        );
        assert_ne!(window.find("visual-copy-sql").disabled(), Some(true));
    });
    assert_eq!(sql(cx, window), "select o.total\nfrom orders o;");
}

fn file_of(root: &Path, saved: &Saved) -> PathBuf {
    let id = saved.list()[0].id;
    root.with_file_name("visual").join(format!("{id}.json"))
}

fn restart(cx: &mut TestAppContext, window: AnyWindowHandle, root: &Path) -> AnyWindowHandle {
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        let _ = cx.remove_global::<CanvasFiles>();
        drop(Catalogs::take_all(cx));
        cx.set_global(Workspaces::open(Some(root.to_owned())));
    });
    open_window(cx)
}

async fn waits(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "Load", |window, _| {
        shows(window, "table-load-button")
    })
    .await;
}

/// The canvas comes back as it was left, where it was scrolled to and at its zoom; the tab waits
/// for Load, as Data does. Nothing is written for a canvas only looked at.
#[gpui_kit::test]
async fn the_canvas_is_kept(cx: &mut TestAppContext) {
    let (url, saved) = shop();
    let root = empty_dir().join("workspace");
    start(cx, &saved, Some(Workspaces::open(Some(root.clone()))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "orders").await;
    pause(cx).await;
    check(cx, window, |window, cx| {
        main_window(window, cx).update(cx, |_, _| {})
    });
    assert!(!file_of(&root, &saved).exists(), "looking writes nothing");

    add(cx, window, "add-link-o.customer_id → customers.id").await;
    click(cx, window, "visual-column-c.name");
    click(cx, window, "visual-column-o.total");
    check(cx, window, |window, cx| {
        let at = window.find(("visual-name", 1usize)).bounds().center();
        window.drag(at, at, cx);
        window.render_frame(cx);
        window.input("amount", cx);
    });
    click(cx, window, "visual-zoom-out");
    let (made, view, boxes) = check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        (
            visual.statement().map(str::to_owned),
            visual.view(),
            visual.board().boxes.clone(),
        )
    });
    assert!(made.as_ref().unwrap().contains("o.total as amount"));

    let window = restart(cx, window, &root);
    waits(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(window.find("page-visual").selected(), Some(true));
        assert!(window.try_find("visual-add-table").is_none());
        assert_ne!(window.find("table-load-button").disabled(), Some(true));
        window.press(&key("cmd-enter"), cx);
    });
    ready(cx, window).await;
    check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        assert_eq!(visual.statement().map(str::to_owned), made);
        assert_eq!(visual.view(), view);
        assert_eq!(visual.board().boxes, boxes);
        assert!(!visual.can_undo(), "Undo starts over");
    });

    // A column and a table that went away since. The rest stays, and nothing is taken out of the
    // canvas.
    let window = {
        let window = restart(cx, window, &root);
        build(
            &url,
            "alter table orders rename column total to amount;
             alter table customers rename to buyers;",
        );
        window
    };
    waits(cx, window).await;
    check(cx, window, |window, cx| window.press(&key("cmd-enter"), cx));
    ready(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "visual-drift"),
            "2 parts of this canvas are not in the database any more: table customers and column \
             orders.total. Remove them or pick others to make the query."
        );
        assert!(
            shows(window, "visual-column-o.total"),
            "red, at the end of its box"
        );
        assert!(shows(window, "visual-column-o.amount"));
        assert!(shows(window, "visual-box-c"));
    });
    click(cx, window, "visual-remove-c");
    click(cx, window, "visual-row-remove-0");
    click(cx, window, "visual-column-o.amount");
    check(cx, window, |window, _| {
        assert!(!shows(window, "visual-drift"))
    });
    assert_eq!(sql(cx, window), "select o.amount\nfrom orders o;");
}

/// A file that cannot be read is not written over. The canvas works, says why it is not saved, and
/// once the file is fixed shows what the file has; Undo brings back what was drawn.
#[gpui_kit::test]
async fn a_file_that_cannot_be_read_is_left_alone(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let root = empty_dir().join("workspace");
    start(cx, &saved, Some(Workspaces::open(Some(root.clone()))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.status");
    let window = restart(cx, window, &root);
    let file = file_of(&root, &saved);
    let good = std::fs::read_to_string(&file).unwrap();
    let bad = good.replacen('{', "{ oops", 1);
    std::fs::write(&file, &bad).unwrap();

    waits(cx, window).await;
    check(cx, window, |window, cx| window.press(&key("cmd-enter"), cx));
    ready(cx, window).await;
    check(cx, window, |window, _| {
        let text = label(window, "visual-trouble");
        assert!(
            text.starts_with("The saved canvases of shop cannot be read: "),
            "{text}"
        );
        assert!(texts(window, "visual-row").is_empty());
    });
    click(cx, window, "visual-column-o.total");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    pause(cx).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);

    std::fs::write(&file, &good).unwrap();
    click(cx, window, "page-data");
    click(cx, window, "page-visual");
    settle(cx, window, "the file read again", |window, _| {
        !shows(window, "visual-trouble")
    })
    .await;
    ready(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(texts(window, "visual-row"), ["o.status"]);
        window.click("visual-undo", cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(texts(window, "visual-row"), ["o.total"]);
    });
}

/// Two windows of querydo: the second one draws, and says it does not save.
#[gpui_kit::test]
async fn a_second_app_draws_without_saving(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let root = empty_dir().join("workspace");
    let first = Workspaces::open(Some(root.clone()));
    start(cx, &saved, Some(Workspaces::open(Some(root.clone()))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.status");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "visual-trouble"),
            "Another querydo window keeps the canvases. This canvas is not saved when you close \
             it here."
        );
    });
    assert_eq!(sql(cx, window), "select o.status\nfrom orders o;");
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    assert!(!file_of(&root, &saved).exists());
    drop(first);
}

/// A connection deleted takes its canvases along, the one on the screen too.
#[gpui_kit::test]
async fn a_deleted_connection_takes_its_canvases_along(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let root = empty_dir().join("workspace");
    let file = file_of(&root, &saved);
    start(cx, &saved, Some(Workspaces::open(Some(root.clone()))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.status");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle(cx, window, "the file", |_, _| file.exists()).await;

    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    settle(cx, window, "the notice", |window, _| {
        window.try_find("visual-stale").is_some_and(|found| {
            found
                .label()
                .unwrap_or_default()
                .starts_with("shop was deleted.")
        })
    })
    .await;
    settle(cx, window, "the file to go", |_, _| !file.exists()).await;
    check(cx, window, |window, _| {
        assert_eq!(window.find("visual-add-table").disabled(), Some(true));
        assert_eq!(window.find("visual-undo").disabled(), Some(true));
    });
    click(cx, window, "visual-column-o.total");
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    assert!(!file.exists(), "closing writes it back");
}

/// A table is dragged from the tree to the canvas, over a box too, joined when a foreign key links
/// it. It is dragged only while a canvas of its connection is in front.
#[gpui_kit::test]
async fn a_table_is_dragged_from_the_tree(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    let drop_at = |cx: &mut TestAppContext, table: &str, to: Point<Pixels>| {
        check(cx, window, |window, cx| {
            let ix = place(window, cx, &["shop", "main", table]);
            let id = reveal(window, ix, cx);
            let from = window.find(id).bounds().center();
            window.drag(from, to, cx);
        });
    };
    let on_box = check(cx, window, |window, _| center(window, "visual-box-o"));
    drop_at(cx, "customers", on_box);
    ready(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "visual-join-c"), "orders → customers: Inner");
        assert_eq!(
            window.find("visual-box-c").bounds().origin.x.round(),
            on_box.x.round()
        );
        assert!(!shows(window, "tree-drag"));
        assert_eq!(tabs(window), ["orders"]);
        assert_eq!(
            visual(window, cx).read(cx).picked(),
            Some(Picked::Box(SourceId(2)))
        );
    });
    // Back on the tree: nothing happens, and a press that did not move is a click.
    let on_tree = check(cx, window, |window, _| {
        window.find("connections").bounds().origin + point(px(100.), px(4.))
    });
    drop_at(cx, "notes", on_tree);
    check(cx, window, |window, cx| {
        assert!(window.try_find("visual-box-n").is_none());
        let ix = place(window, cx, &["shop", "main", "notes"]);
        let id = reveal(window, ix, cx);
        window.double_click(id, cx);
    });
    run_ended(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders", "notes"])
    });
    // Data in front takes no table.
    let middle = check(cx, window, |window, _| {
        window.find("table-page").bounds().center()
    });
    drop_at(cx, "products", middle);
    check(cx, window, |window, _| {
        assert!(!shows(window, "tree-drag"));
        assert_eq!(tabs(window), ["orders", "notes"]);
    });
}

/// A long table shows fourteen rows, Find column narrows them, and its used columns come first; the
/// wheel over the list scrolls it, anywhere else the canvas; the zoom keys work.
#[gpui_kit::test]
async fn a_long_table_is_searched_and_the_canvas_scrolls(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("wide.db").display());
    let columns: Vec<String> = (1..=50).map(|ix| format!("col_{ix} text")).collect();
    build(
        &url,
        &format!("create table wide ({});", columns.join(", ")),
    );
    let saved = store(&[("shop", &url)]);
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "wide").await;
    check(cx, window, |window, _| {
        assert!(window.try_find("visual-column-w.col_14").is_some());
        assert!(window.try_find("visual-column-w.col_16").is_none());
    });
    check(cx, window, |window, cx| {
        let at = window.find("visual-find-w").bounds().center();
        window.drag(at, at, cx);
        window.render_frame(cx);
        window.input("_42", cx);
    });
    check(cx, window, |window, cx| {
        assert!(window.try_find("visual-column-w.col_14").is_none());
        window.press("enter", cx);
    });
    check(cx, window, |window, cx| {
        assert_eq!(toggled(window, "visual-column-w.col_42"), Some(true));
        window.press("escape", cx);
    });
    check(cx, window, |window, _| {
        let top = |id: &str| {
            window
                .find(SharedString::from(id.to_owned()))
                .bounds()
                .top()
        };
        assert!(top("visual-column-w.col_42") < top("visual-column-w.col_1"));
    });
    let scroll = |cx: &mut TestAppContext, over: &'static str, by: f32| {
        check(cx, window, |window, cx| {
            window.scroll(over, ScrollDelta::Pixels(point(px(0.), px(by))), cx);
        });
    };
    let view = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| visual(window, cx).read(cx).view())
    };
    let still = view(cx);
    scroll(cx, "visual-column-w.col_4", -220.);
    assert_eq!(view(cx), still);
    check(cx, window, |window, _| {
        assert!(window.try_find("visual-column-w.col_1").is_none());
        assert!(window.try_find("visual-column-w.col_16").is_some());
    });
    // Past the pause that ends a scroll.
    std::thread::sleep(std::time::Duration::from_millis(200));
    scroll(cx, "visual-result", -50.);
    assert_eq!(view(cx).scroll.y, still.scroll.y + 50.);

    for (keys, zoom) in [("cmd-=", 1.1), ("cmd--", 1.), ("cmd--", 0.9), ("cmd-0", 1.)] {
        check(cx, window, |window, cx| {
            let focus = gpui_kit::Focusable::focus_handle(&visual(window, cx), cx);
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press(&key(keys), cx);
        });
        let now = view(cx).zoom;
        assert!((now - zoom).abs() < 0.26, "{keys}: {now}");
    }
    click(cx, window, "visual-fit");
    check(cx, window, |window, _| {
        let room = window.find("visual-canvas").bounds();
        for id in ["visual-box-w", "visual-result"] {
            let found = window.find(id).bounds();
            assert!(
                found.left() >= room.left() && found.bottom() <= room.bottom(),
                "{id}"
            );
        }
    });
}

/// Ctrl and the wheel, or a pinch, zoom without steps around the pointer, over the list of a box
/// too, inside 25–200%; the wheel alone still moves the canvas, and the buttons go on from a zoom
/// between steps.
#[gpui_kit::test]
async fn ctrl_and_the_wheel_or_a_pinch_zoom_at_the_pointer(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("wide_zoom.db").display());
    let columns: Vec<String> = (1..=50).map(|ix| format!("col_{ix} text")).collect();
    build(
        &url,
        &format!("create table wide ({});", columns.join(", ")),
    );
    let saved = store(&[("shop", &url)]);
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "wide").await;
    let view = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| visual(window, cx).read(cx).view())
    };
    let left = |cx: &mut TestAppContext| {
        check(cx, window, |window, _| {
            window.find("visual-box-w").bounds().left()
        })
    };
    let at = check(cx, window, |window, _| {
        let room = window.find("visual-canvas").bounds();
        let item = window.find("visual-box-w").bounds();
        point(item.right() + px(40.), room.center().y)
    });
    let wheel = |cx: &mut TestAppContext, at: Point<Pixels>, by: f32, control: bool| {
        check(cx, window, |window, cx| {
            let event = ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.), px(by))),
                modifiers: Modifiers {
                    control,
                    ..Default::default()
                },
                ..Default::default()
            };
            window.dispatch_event(event.to_platform_input(), cx);
            window.render_frame(cx);
        });
    };
    let near = |a: f32, b: f32, by: f32| (a - b).abs() <= by;

    let (before, box_left) = (view(cx), left(cx));
    assert_eq!(before.zoom, 1.);
    wheel(cx, at, 40., true);
    let zoomed = view(cx);
    let factor = (40f32 * 0.005).exp();
    assert!(near(zoomed.zoom, factor, 0.001), "{}", zoomed.zoom);
    let moved = f32::from(left(cx));
    let kept = f32::from(at.x) - (f32::from(at.x) - f32::from(box_left)) * factor;
    assert!(near(moved, kept, 1.), "the box left {moved}, not {kept}");

    // A zoom between steps: the button goes to the next one.
    click(cx, window, "visual-zoom-in");
    assert_eq!(view(cx).zoom, 1.25);
    click(cx, window, "visual-zoom-out");
    assert_eq!(view(cx).zoom, 1.);

    wheel(cx, at, 2_000., true);
    assert_eq!(view(cx).zoom, 2.);
    wheel(cx, at, -5_000., true);
    assert_eq!(view(cx).zoom, 0.25);
    wheel(cx, at, 277.26, true);
    assert!(near(view(cx).zoom, 1., 0.001), "{}", view(cx).zoom);

    // Over the list of the box: Ctrl zooms the canvas, the list stays.
    let list = check(cx, window, |window, _| {
        window.find("visual-column-w.col_4").bounds().center()
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    wheel(cx, list, -40., true);
    assert!(view(cx).zoom < 1., "{}", view(cx).zoom);
    check(cx, window, |window, _| {
        assert!(window.try_find("visual-column-w.col_1").is_some());
    });

    // A pinch: the same around its center.
    let (before, box_left) = (view(cx), left(cx));
    check(cx, window, |window, cx| {
        let event = PinchEvent {
            position: at,
            delta: 0.5,
            ..Default::default()
        };
        window.dispatch_event(event.to_platform_input(), cx);
        window.render_frame(cx);
    });
    let pinched = view(cx);
    assert!(
        near(pinched.zoom, before.zoom * 1.5, 0.001),
        "{}",
        pinched.zoom
    );
    let moved = f32::from(left(cx));
    let kept = f32::from(at.x) - (f32::from(at.x) - f32::from(box_left)) * 1.5;
    assert!(near(moved, kept, 1.), "the box left {moved}, not {kept}");

    // The wheel alone moves the canvas and keeps the zoom.
    std::thread::sleep(std::time::Duration::from_millis(200));
    wheel(cx, at, -50., false);
    let after = view(cx);
    assert_eq!(after.zoom, pinched.zoom);
    assert_ne!(after.scroll, pinched.scroll);
}

/// An end of a line goes to another column of its box; `Undo` brings it back. Add Table pressed
/// again closes its list, and the line between the canvas and the SQL pane is dragged.
#[gpui_kit::test]
async fn a_line_is_put_on_another_column(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    click(cx, window, "visual-column-c.name");
    let made = "select c.name\nfrom orders o\njoin customers c on c.id = o.customer_id;";
    assert_eq!(sql(cx, window), made);

    check(cx, window, |window, cx| {
        let end = window.find("visual-column-c.id").bounds();
        let box_left = window.find("visual-box-c").bounds().left();
        let to = center(window, "visual-column-c.country");
        window.drag(point(box_left - px(4.), end.center().y), to, cx);
    });
    assert_eq!(
        sql(cx, window),
        "select c.name\nfrom orders o\njoin customers c on c.country = o.customer_id;"
    );
    // Let go over nothing: the line stays.
    check(cx, window, |window, cx| {
        let end = window.find("visual-column-c.country").bounds();
        let at = point(
            window.find("visual-box-c").bounds().left() - px(4.),
            end.center().y,
        );
        let room = window.find("visual-canvas").bounds();
        window.drag(at, room.bottom_right() - point(px(150.), px(60.)), cx);
    });
    assert!(sql(cx, window).contains("c.country = o.customer_id"));
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert_eq!(sql(cx, window), made);

    click(cx, window, "visual-add-table");
    check(cx, window, |window, _| {
        assert!(shows(window, "add-table-list"))
    });
    press_and_release(cx, window, "visual-add-table");
    check(cx, window, |window, _| {
        assert!(!shows(window, "add-table-list"), "pressed again")
    });
    click(cx, window, "visual-add-table");
    check(cx, window, |window, cx| window.press("escape", cx));
    check(cx, window, |window, _| {
        assert!(!shows(window, "add-table-list"))
    });

    click(cx, window, "visual-show-sql");
    let wide = |cx: &mut TestAppContext| {
        check(cx, window, |window, _| {
            window.find("visual-sql").bounds().size.width
        })
    };
    let before = wide(cx);
    check(cx, window, |window, cx| {
        let line = window.find("visual-sql").bounds();
        let at = point(line.left(), line.center().y);
        window.drag(at, at - point(px(80.), px(0.)), cx);
    });
    assert_eq!(wide(cx), before + px(80.));
}

/// A connection edited since: the canvas waits for Read Again and keeps what was drawn. A
/// statement of another tab that changes a table reads the canvas again by itself.
#[gpui_kit::test]
async fn the_canvas_follows_its_connection_and_schema(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");

    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        window.click("field-read-only", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    settle(cx, window, "the notice", |window, _| {
        shows(window, "visual-stale")
    })
    .await;
    click(cx, window, "visual-column-o.status");
    check(cx, window, |window, _| {
        assert_eq!(texts(window, "visual-row"), ["o.total"], "waits");
        assert_eq!(window.find("visual-add-table").disabled(), Some(true));
    });
    click(cx, window, "visual-read-again");
    settle(cx, window, "no notice", |window, _| {
        !shows(window, "visual-stale")
    })
    .await;
    ready(cx, window).await;
    click(cx, window, "visual-column-o.status");
    check(cx, window, |window, _| {
        assert_eq!(texts(window, "visual-row"), ["o.total", "o.status"]);
    });

    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        window.click("field-read-only", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    settle(cx, window, "the notice again", |window, _| {
        shows(window, "visual-stale")
    })
    .await;
    click(cx, window, "visual-read-again");
    ready(cx, window).await;

    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(
            window,
            "alter table orders rename column total to amount",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, cx| show_tab(window, "orders", cx));
    settle(cx, window, "the drift", |window, _| {
        shows(window, "visual-drift")
    })
    .await;
    ready(cx, window).await;
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-column-o.amount"));
        assert_eq!(texts(window, "visual-row"), ["o.total", "o.status"]);
    });
}

fn tree_menu(cx: &mut TestAppContext, window: AnyWindowHandle, item: &'static str) {
    act(cx, window, |window, cx| window.right_click(row(0), cx));
    act(cx, window, |window, cx| window.click(item, cx));
}

/// After Disconnect the canvas reads through the schema cache the connection has now, so Add Table
/// connects again without asking and a Refresh of the tree shows what changed.
#[gpui_kit::test]
async fn the_canvas_reads_again_after_a_disconnect(cx: &mut TestAppContext) {
    let (url, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");

    tree_menu(cx, window, "menu-disconnect");
    settle(cx, window, "not connected", |window, _| {
        label(window, ("connection-mark", 0usize)) == "Not connected"
    })
    .await;
    add(cx, window, "add-table-main.notes").await;
    settle(cx, window, "the box", |window, _| {
        shows(window, "visual-box-n") || shows(window, "visual-failure")
    })
    .await;
    check(cx, window, |window, _| {
        if shows(window, "visual-failure") {
            panic!("{}", label(window, "visual-failure"));
        }
        assert!(shows(window, "visual-box-n"));
    });

    tree_menu(cx, window, "menu-disconnect");
    settle(cx, window, "not connected again", |window, _| {
        label(window, ("connection-mark", 0usize)) == "Not connected"
    })
    .await;
    build(&url, "alter table orders rename column total to amount");
    act(cx, window, |window, cx| {
        window.click(("tree-toggle", 0usize), cx)
    });
    settle(cx, window, "connected", |window, _| {
        label(window, ("connection-mark", 0usize)) == "Connected · schema tree"
    })
    .await;
    tree_menu(cx, window, "menu-refresh");
    settle(cx, window, "the drift", |window, _| {
        shows(window, "visual-drift")
    })
    .await;
    ready(cx, window).await;
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-column-o.amount"));
        assert_eq!(texts(window, "visual-row"), ["o.total"]);
    });
}

/// When the connection cannot open again, Add Table says why, and a later try opens it.
#[gpui_kit::test]
async fn add_table_says_why_it_cannot_connect_again(cx: &mut TestAppContext) {
    let (url, saved) = shop();
    let file = PathBuf::from(url.trim_start_matches("sqlite://"));
    let away = file.with_extension("away");
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    tree_menu(cx, window, "menu-disconnect");
    settle(cx, window, "not connected", |window, _| {
        label(window, ("connection-mark", 0usize)) == "Not connected"
    })
    .await;
    std::fs::rename(&file, &away).unwrap();

    click(cx, window, "visual-add-table");
    let mut notes = Vec::new();
    settle(cx, window, "the note", |window, _| {
        notes = (0..40usize)
            .filter_map(|ix| window.try_find(("chooser-note", ix)))
            .filter_map(|found| found.label().map(str::to_owned))
            .collect();
        notes.iter().any(|note| note.starts_with("The list"))
    })
    .await;
    assert!(
        notes
            .iter()
            .any(|note| note.starts_with("The list of tables cannot be read. ")),
        "{notes:?}"
    );
    let link = "add-link-o.customer_id → customers.id";
    click(cx, window, link);
    settle(cx, window, "the failure", |window, _| {
        shows(window, "visual-failure")
    })
    .await;
    check(cx, window, |window, _| {
        let failure = label(window, "visual-failure");
        assert!(
            failure.starts_with("customers cannot be added. "),
            "{failure}"
        );
        assert!(!shows(window, "visual-box-c"));
    });

    std::fs::rename(&away, &file).unwrap();
    add(cx, window, link).await;
    settle(cx, window, "the box", |window, _| {
        shows(window, "visual-box-c")
    })
    .await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "visual-failure"));
    });
}

/// PostgreSQL: a view has Visual too, a table of another schema is named with it, and a canvas
/// sends no statement of the user's to the server.
#[gpui_kit::test]
async fn views_and_other_schemas_join_on_postgres(cx: &mut TestAppContext) {
    let url = postgres_url();
    build(
        &url,
        "drop schema if exists qd_visual_a cascade;
         drop schema if exists qd_visual_b cascade;
         create schema qd_visual_a;
         create schema qd_visual_b;
         create table qd_visual_b.\"Customers\" (id int primary key, \"Full Name\" text);
         create table qd_visual_a.orders (id int primary key,
             customer_id int references qd_visual_b.\"Customers\" (id), total numeric(10,2));
         create view qd_visual_a.paid as select * from qd_visual_a.orders;",
    );
    let (saved, ..) = saved_with_password("shop", &url);
    let window = open(cx, &saved);
    open_visual(cx, window, "qd_visual_a", "orders").await;
    click(cx, window, "visual-add-table");
    settle(cx, window, "the table of the other schema", |window, cx| {
        let list = visual(window, cx).read(cx).add_table_list().cloned();
        list.is_some_and(|list| {
            let listed = list.read(cx).listed();
            listed.iter().any(|name| name.contains("Customers"))
        })
    })
    .await;
    click(cx, window, "add-link-o.customer_id → Customers.id");
    ready(cx, window).await;
    click(cx, window, "visual-column-c.Full Name");
    click(cx, window, "visual-column-o.total");
    assert_eq!(
        sql(cx, window),
        "select c.\"Full Name\", o.total\n\
         from qd_visual_a.orders o\n\
         join qd_visual_b.\"Customers\" c on c.id = o.customer_id;"
    );
    // A name with capitals goes in quoted, as the statement writes it.
    let add_custom = ("visual-filter-add-condition", "cond-custom-sql");
    add_filter(cx, window, add_custom.0, add_custom.1).await;
    type_in(cx, window, "ful");
    suggests(cx, window, "c.Full Name").await;
    check(cx, window, |window, _| {
        let note = window.find(suggestion(0)).description().map(str::to_owned);
        assert_eq!(note.as_deref(), Some("text · inserts c.\"Full Name\""));
    });
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, window), "c.\"Full Name\" |");
    type_in(cx, window, "is not null");
    click(cx, window, "cond-done");
    assert!(sql(cx, window).ends_with("\nwhere c.\"Full Name\" is not null;"));

    act(cx, window, |window, cx| {
        open_node(window, &["shop", "qd_visual_a", "Views"], cx)
    });
    tree_shows(cx, window, &["shop", "qd_visual_a", "paid"]).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop", "qd_visual_a", "paid"]);
        let id = reveal(window, ix, cx);
        window.double_click(id, cx);
    });
    run_ended(cx, window).await;
    click(cx, window, "page-visual");
    ready(cx, window).await;
    click(cx, window, "visual-column-p.total");
    assert_eq!(sql(cx, window), "select p.total\nfrom qd_visual_a.paid p;");
}

/// Pressing what opened a list closes the list; the release does not open it again.
#[gpui_kit::test]
async fn a_press_on_its_button_closes_a_list(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    act(cx, window, |window, cx| window.click("new-tab", cx));
    press_and_release(cx, window, "connection");
    check(cx, window, |window, _| {
        assert!(shows(window, "connection-picker"))
    });
    press_and_release(cx, window, "connection");
    check(cx, window, |window, _| {
        assert!(!shows(window, "connection-picker"), "the toolbar picker")
    });
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    press_and_release(cx, window, "visual-join-c");
    for (button, list) in [
        ("join-left-0", "join-columns"),
        ("join-right-0", "join-columns"),
        ("join-sign-0", "join-sign-menu"),
    ] {
        press_and_release(cx, window, button);
        check(cx, window, |window, _| {
            assert!(shows(window, list), "{button}")
        });
        press_and_release(cx, window, button);
        check(cx, window, |window, _| {
            assert!(shows(window, "join-box"));
            assert!(!shows(window, list), "{button}")
        });
    }
}

fn value(window: &Window, id: impl Into<gpui_kit::ElementId>) -> String {
    window.find(id).value().unwrap_or_default().to_owned()
}

/// Opens the menu of a cell and picks an item of it.
fn choose(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    cell: (&'static str, usize),
    item: &str,
) {
    check(cx, window, |window, cx| window.click(cell, cx));
    click(cx, window, item);
}

/// Sort ranks the rows in the order they were sorted; a total makes the other shown rows Group by,
/// marked auto; Day, month and year only for dates, Sum and Avg only for numbers; the Filter of a
/// total row goes to `having`; Count if asks its condition in the row.
#[gpui_kit::test]
async fn rows_sort_group_and_filter_in_their_cells(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "order_items").await;
    add(cx, window, "add-link-oi.order_id → orders.id").await;
    add(cx, window, "add-link-oi.product_id → products.id").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    for column in ["c.country", "p.category", "oi.quantity", "o.status"] {
        click(cx, window, &format!("visual-column-{column}"));
    }

    choose(cx, window, ("visual-sort", 2), "sort-descending");
    choose(cx, window, ("visual-sort", 0), "sort-ascending");
    check(cx, window, |window, _| {
        assert_eq!(value(window, ("visual-sort", 2usize)), "Descending · 1");
        assert_eq!(value(window, ("visual-sort", 0usize)), "Ascending · 2");
        assert_eq!(value(window, ("visual-sort", 1usize)), "—");
    });

    check(cx, window, |window, cx| {
        window.click(("visual-group", 0usize), cx)
    });
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-group-menu"));
        for (item, off) in [
            ("group-item-1", false),
            ("group-item-3", true),
            ("group-item-7", false),
            ("group-item-8", true),
            ("group-item-9", true),
            ("group-item-11", false),
        ] {
            assert_eq!(
                window.find(item).disabled().unwrap_or(false),
                off,
                "{item} of a text column"
            );
        }
    });
    check(cx, window, |window, cx| window.press("escape", cx));
    choose(cx, window, ("visual-group", 2), "group-item-8");
    check(cx, window, |window, _| {
        assert_eq!(value(window, ("visual-group", 2usize)), "Sum");
        assert_eq!(value(window, ("visual-group", 0usize)), "Group by auto");
        assert_eq!(
            label(window, "visual-result"),
            "Result, 4 columns · grouped"
        );
    });
    assert_eq!(
        sql(cx, window),
        "select c.country, p.category, sum(oi.quantity) as sum_quantity, o.status\n\
         from order_items oi\n\
         join orders o on o.id = oi.order_id\n\
         join products p on p.id = oi.product_id\n\
         join customers c on c.id = o.customer_id\n\
         group by c.country, p.category, o.status\n\
         order by sum_quantity desc, c.country;"
    );

    check(cx, window, |window, cx| {
        window.click(("visual-filter", 2usize), cx)
    });
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-box"), "Filter: oi.quantity");
        assert!(shows(window, "cond-after-group"));
        assert_eq!(window.find("cond-value-0").focused(), Some(true));
    });
    click(cx, window, "cond-sign-0");
    click(cx, window, "cond-sign-item-4");
    check(cx, window, |window, cx| {
        window.click("cond-value-0", cx);
        window.input("100", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "cond-box"), "Enter after the value is Done");
        assert_eq!(
            value(window, ("visual-filter", 2usize)),
            "> 100 after Group"
        );
    });
    assert!(sql(cx, window).contains("\nhaving sum(oi.quantity) > 100\n"));

    choose(cx, window, ("visual-group", 3), "group-item-7");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-box"), "Count if: o.status");
        assert_eq!(window.find("cond-value-0").focused(), Some(true));
    });
    check(cx, window, |window, cx| {
        window.input("paid", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "cond-box"));
        assert_eq!(value(window, ("visual-group", 3usize)), "Count if = 'paid'");
    });
    let grouped = "select\n  c.country,\n  p.category,\n  sum(oi.quantity) as sum_quantity,\n  \
                   sum(case when o.status = 'paid' then 1 else 0 end) as count_if_status\n\
                   from order_items oi\n\
                   join orders o on o.id = oi.order_id\n\
                   join products p on p.id = oi.product_id\n\
                   join customers c on c.id = o.customer_id\n\
                   group by c.country, p.category\n\
                   having sum(oi.quantity) > 100\n\
                   order by sum_quantity desc, c.country;";
    assert_eq!(sql(cx, window), grouped);

    // Count if and its condition are one step; the value typed is another.
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, _| {
        assert_eq!(value(window, ("visual-group", 3usize)), "Count if =");
    });
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, _| {
        assert_eq!(value(window, ("visual-group", 3usize)), "Group by auto");
    });
    check(cx, window, |window, cx| {
        window.press(&key("cmd-shift-z"), cx)
    });
    check(cx, window, |window, cx| {
        window.press(&key("cmd-shift-z"), cx)
    });
    assert_eq!(sql(cx, window), grouped);

    // A sort taken away moves the later ranks up; a row removed does too.
    choose(cx, window, ("visual-sort", 2), "sort-none");
    check(cx, window, |window, _| {
        assert_eq!(value(window, ("visual-sort", 0usize)), "Ascending · 1");
    });
    choose(cx, window, ("visual-sort", 1), "sort-descending");
    click(cx, window, "visual-row-remove-0");
    check(cx, window, |window, _| {
        assert_eq!(value(window, ("visual-sort", 0usize)), "Descending · 1");
    });
    // No grouping left: the auto rows group no more.
    choose(cx, window, ("visual-group", 1), "group-item-0");
    choose(cx, window, ("visual-group", 2), "group-item-0");
    check(cx, window, |window, _| {
        assert_eq!(value(window, ("visual-group", 0usize)), "—");
        assert_eq!(value(window, ("visual-filter", 1usize)), "> 100");
        assert_eq!(label(window, "visual-result"), "Result, 3 columns");
    });
    assert!(sql(cx, window).contains("\nwhere oi.quantity > 100\n"));
}

/// Distinct rows is dim while the query groups; Limit and Offset take digits only; Offset is dim
/// with no Limit and needs a sort order; an Offset of 0 is none. Each field typed is one step of
/// Undo.
#[gpui_kit::test]
async fn distinct_limit_and_offset_are_in_the_head(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    for column in ["o.status", "o.total"] {
        click(cx, window, &format!("visual-column-{column}"));
    }
    click(cx, window, "visual-distinct");
    assert_eq!(
        sql(cx, window),
        "select distinct o.status, o.total\nfrom orders o;"
    );
    click(cx, window, "visual-distinct");
    choose(cx, window, ("visual-group", 1), "group-item-8");
    check(cx, window, |window, _| {
        assert_eq!(window.find("visual-distinct").disabled(), Some(true));
        assert_eq!(
            window.find("visual-offset").disabled(),
            Some(true),
            "no Limit"
        );
    });
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));

    click(cx, window, "visual-limit");
    check(cx, window, |window, cx| {
        assert_eq!(window.find("visual-limit-field").focused(), Some(true));
        window.input("5x", cx);
        window.input("0", cx);
        window.press("enter", cx);
    });
    assert_eq!(
        sql(cx, window),
        "select o.status, o.total\nfrom orders o\nlimit 50;"
    );
    // Tab and Shift-Tab go between the two.
    click(cx, window, "visual-limit");
    for (pressed, field) in [
        ("tab", "visual-offset-field"),
        ("shift-tab", "visual-limit-field"),
        ("tab", "visual-offset-field"),
    ] {
        check(cx, window, |window, cx| window.press(pressed, cx));
        check(cx, window, |window, _| {
            assert_eq!(window.find(field).focused(), Some(true), "{pressed}");
        });
    }
    check(cx, window, |window, cx| {
        window.input("100", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, ("visual-head-problem", 0usize)),
            "Offset needs a sort order. Pick Sort on a row, or pages may repeat or skip rows."
        );
        assert_eq!(value(window, "visual-offset"), "100");
    });
    assert_eq!(sql(cx, window), "not complete");
    choose(cx, window, ("visual-sort", 1), "sort-descending");
    assert_eq!(
        sql(cx, window),
        "select o.status, o.total\nfrom orders o\norder by o.total desc\nlimit 50 offset 100;"
    );
    check(cx, window, |window, _| {
        assert!(window.try_find(("visual-head-problem", 0usize)).is_none());
    });

    // Offset 0 is none; Limit 0 is a limit.
    for (field, text) in [("visual-offset", "0"), ("visual-limit", "0")] {
        click(cx, window, field);
        check(cx, window, |window, cx| {
            window.press(&key("cmd-a"), cx);
            window.input(text, cx);
            window.press("enter", cx);
        });
    }
    assert_eq!(
        sql(cx, window),
        "select o.status, o.total\nfrom orders o\norder by o.total desc\nlimit 0;"
    );
    check(cx, window, |window, _| {
        assert_eq!(value(window, "visual-offset"), "");
        assert_eq!(value(window, "visual-limit"), "0");
    });
    // Each field is a step; Esc puts back what was there.
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, _| {
        assert_eq!(value(window, "visual-limit"), "50")
    });
    click(cx, window, "visual-limit");
    check(cx, window, |window, cx| {
        window.press(&key("cmd-a"), cx);
        window.input("7", cx);
    });
    assert!(sql(cx, window).ends_with("limit 7;"), "as typed");
    check(cx, window, |window, cx| window.press("escape", cx));
    check(cx, window, |window, _| {
        assert_eq!(value(window, "visual-limit"), "50")
    });
    // No Limit with an Offset says so.
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, _| {
        assert_eq!(value(window, "visual-offset"), "100")
    });
    click(cx, window, "visual-limit");
    check(cx, window, |window, cx| {
        window.press(&key("cmd-a"), cx);
        window.press("backspace", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(value(window, "visual-offset"), "100");
        assert_eq!(
            label(window, ("visual-head-problem", 0usize)),
            "Offset needs a Limit."
        );
    });
}

/// Adds a condition of `column` (or Custom SQL) to the group of the Filter box at `at`.
async fn add_filter(cx: &mut TestAppContext, window: AnyWindowHandle, at: &str, item: &str) {
    click(cx, window, at);
    let item = SharedString::from(item.to_owned());
    settle(cx, window, "Add Condition", |window, _| {
        window.try_find(item.clone()).is_some()
    })
    .await;
    check(cx, window, |window, cx| window.click(item.clone(), cx));
}

/// The Filter box is there from the start, empty but for its Add line. Conditions, `in` with a
/// value each Enter, a group of Any of inside All of, Custom SQL as written; a condition left blank
/// goes at Done; a group is taken away with what is in it.
#[gpui_kit::test]
async fn the_filter_box_holds_groups_and_custom_sql(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    click(cx, window, "visual-column-o.total");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "visual-filter-box"),
            "Filter, rows that match, before grouping"
        );
        assert!(shows(window, "visual-filter-add-condition"));
        assert!(shows(window, "visual-filter-add-group"));
        assert!(
            window.try_find("visual-filter-any").is_none(),
            "no group line yet"
        );
    });

    add_filter(
        cx,
        window,
        "visual-filter-add-condition",
        "column-c.country",
    )
    .await;
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-box"), "Condition");
        assert_eq!(window.find("cond-value-0").focused(), Some(true));
    });
    click(cx, window, "cond-sign-0");
    click(cx, window, "cond-sign-item-9");
    // Each key is its own event, as from the keyboard: Enter comes after what was typed.
    for value in ["VN", "TH"] {
        check(cx, window, |window, cx| window.input(value, cx));
        check(cx, window, |window, cx| window.press("enter", cx));
    }
    check(cx, window, |window, cx| {
        assert!(shows(window, "cond-box"), "Enter adds to the list");
        assert_eq!(label(window, "cond-chip-0-1"), "'TH'");
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "cond-box"), "Enter on nothing typed is Done");
        assert_eq!(
            label(window, "visual-filter-condition-0"),
            "c.country in ('VN', 'TH')"
        );
    });

    click(cx, window, "visual-filter-add-group");
    add_filter(
        cx,
        window,
        "visual-filter-add-condition-1",
        "column-o.status",
    )
    .await;
    check(cx, window, |window, cx| {
        window.input("paid", cx);
        window.press("enter", cx);
    });
    add_filter(
        cx,
        window,
        "visual-filter-add-condition-1",
        "cond-custom-sql",
    )
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "cond-box"), "Custom SQL");
        window.input("o.total > 5", cx);
    });
    click(cx, window, "cond-done");
    assert_eq!(
        sql(cx, window),
        "select o.total\n\
         from orders o\n\
         join customers c on c.id = o.customer_id\n\
         where c.country in ('VN', 'TH')\n  \
         and (o.status = 'paid' or o.total > 5);"
    );
    check(cx, window, |window, _| {
        assert_eq!(value(window, "visual-filter-any"), "All of");
        assert_eq!(value(window, "visual-filter-any-1"), "Any of");
    });
    choose_menu(cx, window, "visual-filter-any", "any-any");
    // Any of inside Any of needs no brackets.
    assert!(
        sql(cx, window)
            .ends_with("where c.country in ('VN', 'TH') or o.status = 'paid' or o.total > 5;")
    );

    // A condition opened again shows as it is; one left blank goes at Done.
    click(cx, window, "visual-filter-condition-1-0");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-condition-0"), "o.status = 'paid'");
    });
    click(cx, window, "cond-done");
    add_filter(cx, window, "visual-filter-add-condition", "column-c.name").await;
    click(cx, window, "cond-done");
    check(cx, window, |window, _| {
        assert!(window.try_find("visual-filter-condition-2").is_none());
    });
    // A wrong value is red where it is, and listed.
    add_filter(cx, window, "visual-filter-add-condition", "column-o.total").await;
    check(cx, window, |window, cx| {
        window.input("1,5", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "visual-filter-problem-2"),
            "Not a number. Use a dot for decimals: 1.5"
        );
    });
    click(cx, window, "visual-filter-remove-2");
    // The group goes with what is in it, and Undo brings them back.
    click(cx, window, "visual-filter-remove-1");
    assert!(sql(cx, window).ends_with("where c.country in ('VN', 'TH');"));
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert!(sql(cx, window).ends_with("or o.status = 'paid' or o.total > 5;"));
    click(cx, window, "visual-filter-add-condition");
    let listed: Vec<SharedString> = check(cx, window, |window, cx| {
        let list = visual(window, cx).read(cx).add_condition_list().cloned();
        list.expect("the list").read(cx).listed()
    });
    assert_eq!(
        listed[..4],
        ["Custom SQL", "Has rows in…", "orders o", "o.id"]
    );
}

/// Opens a menu by its button and picks an item of it.
fn choose_menu(cx: &mut TestAppContext, window: AnyWindowHandle, button: &str, item: &str) {
    click(cx, window, button);
    click(cx, window, item);
}

/// Add Computed Column asks an expression and a name, both needed; the row's text opens it again;
/// Cancel changes nothing.
#[gpui_kit::test]
async fn a_computed_column_is_added_and_changed(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "order_items").await;
    click(cx, window, "visual-column-oi.id");
    click(cx, window, "visual-add-computed");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "computed-box"), "Computed Column");
    });
    check(cx, window, |window, cx| {
        assert_eq!(window.find("computed-add").disabled(), Some(true));
        assert!(
            window.try_find("computed-problem").is_none(),
            "nothing typed"
        );
        window.input("oi.quantity * oi.price", cx)
    });
    // Tab leaves the expression as it is.
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "computed-problem"), "Name the column.");
        assert_eq!(window.find("computed-add").disabled(), Some(true));
        window.press("tab", cx);
    });
    check(cx, window, |window, cx| {
        assert_eq!(window.find("computed-name").focused(), Some(true));
        window.press("enter", cx);
    });
    check(cx, window, |window, cx| {
        assert!(shows(window, "computed-box"), "Enter waits for the name");
        window.input("revenue", cx);
    });
    check(cx, window, |window, _| {
        assert!(window.try_find("computed-problem").is_none());
        assert_ne!(window.find("computed-add").disabled(), Some(true));
    });
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, _| {
        assert!(!shows(window, "computed-box"));
        assert_eq!(
            texts(window, "visual-row"),
            ["oi.id", "oi.quantity * oi.price"]
        );
        assert_eq!(value(window, ("visual-name", 1usize)), "revenue");
    });
    assert_eq!(
        sql(cx, window),
        "select oi.id, oi.quantity * oi.price as revenue\nfrom order_items oi;"
    );

    check(cx, window, |window, cx| {
        window.click(("visual-row-text", 1usize), cx)
    });
    check(cx, window, |window, cx| {
        assert_eq!(window.find("computed-add").label(), Some("Done"));
        window.press(&key("cmd-a"), cx);
        window.input("oi.quantity * 2", cx);
    });
    click(cx, window, "computed-cancel");
    assert!(sql(cx, window).contains("oi.quantity * oi.price as revenue"));
    check(cx, window, |window, cx| {
        window.click(("visual-row-text", 1usize), cx)
    });
    check(cx, window, |window, cx| {
        window.press(&key("cmd-a"), cx);
        window.input("sum(oi.quantity * oi.price)", cx);
    });
    click(cx, window, "computed-add");
    assert_eq!(
        sql(cx, window),
        "select oi.id, sum(oi.quantity * oi.price) as revenue\nfrom order_items oi;"
    );
    // The expression follows a new short name of its box.
    check(cx, window, |window, cx| {
        let head = window.find("visual-box-oi").bounds().origin + point(px(40.), px(14.));
        let options = gpui_kit::test::ClickOptions::new()
            .with_offset(head - window.find("visual-box-oi").bounds().origin)
            .with_count(2);
        window.click_with_options("visual-box-oi", options, cx);
    });
    check(cx, window, |window, cx| {
        window.input("it", cx);
        window.press("enter", cx);
    });
    assert_eq!(
        sql(cx, window),
        "select it.id, sum(it.quantity * it.price) as revenue\nfrom order_items it;"
    );
    // One step each.
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert!(sql(cx, window).contains(" oi.quantity * oi.price as revenue"));
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    check(cx, window, |window, _| {
        assert_eq!(texts(window, "visual-row"), ["oi.id"])
    });
}

/// The SQL being typed in the box open on the canvas, Custom SQL or Computed Column, `|` at its
/// caret.
fn at_caret(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    check(cx, window, |window, cx| {
        let visual = visual(window, cx).read(cx);
        let field = match (visual.join_box(), visual.computed_box()) {
            (Some(join_box), _) => join_box.read(cx).custom().expect("a Custom SQL"),
            (None, Some(computed)) => computed.read(cx).expression(),
            (None, None) => panic!("no box is open"),
        };
        let field = field.read(cx);
        let mut text = field.value().to_string();
        text.insert(field.cursor(), '|');
        text
    })
}

fn menu_open(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    check(cx, window, |window, _| shows(window, "suggest-menu"))
}

fn type_in(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    check(cx, window, |window, cx| type_text(window, text, cx));
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, one: &str) {
    check(cx, window, |window, cx| keys(window, &[one], cx));
}

/// Waits until nothing more can come of what was typed.
async fn nothing_opens(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.background_executor
        .timer(std::time::Duration::from_millis(150))
        .await;
    assert!(!menu_open(cx, window), "the menu stays shut");
}

/// The menu opens under the line even with the menu row of Linux over everything.
fn room_under_the_box(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.simulate_window_resize(window, size(px(1200.), px(900.)));
}

/// A press on the end of the last row of the menu, outside `of`, the box its field is in. Gives
/// what the row says.
fn press_outside(cx: &mut TestAppContext, window: AnyWindowHandle, of: &'static str) -> String {
    let last = check(cx, window, |window, _| suggestions(window)).len() - 1;
    check(cx, window, |window, cx| {
        let row = window.find(suggestion(last));
        let frame = window.find(of).bounds();
        let end = point(row.bounds().right() - px(4.), row.bounds().center().y);
        assert!(!frame.contains(&end), "{end:?} is over the box, {frame:?}");
        let label = row.label().unwrap_or_default().to_owned();
        let options = gpui_kit::test::ClickOptions::new().with_offset(end - row.bounds().origin);
        window.click_with_options(suggestion(last), options, cx);
        label
    })
}

fn press_row(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) {
    let rows = check(cx, window, |window, _| suggestions(window));
    let ix = rows.iter().position(|row| row == label);
    let row = suggestion(ix.unwrap_or_else(|| panic!("no {label} in {rows:?}")));
    check(cx, window, |window, cx| window.click(row, cx));
}

/// Custom SQL is suggested the short names and columns of the boxes on the canvas. A short name
/// goes on to its columns; a column without one goes in with it, and with a space. The menu takes
/// `Tab`, `Enter` and `Esc` first; a press on it leaves the box open.
#[gpui_kit::test]
async fn custom_sql_is_suggested_the_boxes_of_the_canvas(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    room_under_the_box(cx, window);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    click(cx, window, "visual-column-o.total");
    let add_custom = ("visual-filter-add-condition", "cond-custom-sql");
    add_filter(cx, window, add_custom.0, add_custom.1).await;

    type_in(cx, window, "o");
    suggests(cx, window, "o").await;
    let word = press_outside(cx, window, "cond-box").to_lowercase();
    assert_eq!(at_caret(cx, window), format!("{word} |"));
    press(cx, window, "cmd-a");
    press(cx, window, "backspace");

    type_in(cx, window, "o");
    let names = suggests(cx, window, "o").await;
    assert!(names.contains(&"OR".to_owned()), "{names:?}");
    press(cx, window, "enter");
    assert_eq!(at_caret(cx, window), "o.|");
    let columns = ["id", "customer_id", "status", "total"];
    assert_eq!(suggests(cx, window, "id").await, columns);
    type_in(cx, window, "st");
    suggests(cx, window, "status").await;
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, window), "o.status |");
    nothing_opens(cx, window).await;

    type_in(cx, window, "is");
    suggests(cx, window, "IS").await;
    press_row(cx, window, "IS NOT NULL");
    assert_eq!(at_caret(cx, window), "o.status is not null |");
    type_in(cx, window, "and tot");
    suggests(cx, window, "o.total").await;
    press(cx, window, "enter");
    type_in(cx, window, "> 5 and id");
    let ids = suggests(cx, window, "o.id").await;
    assert_eq!(ids[..2], ["o.id", "c.id"], "both boxes have one");
    press(cx, window, "down");
    press(cx, window, "tab");
    let typed = "o.status is not null and o.total > 5 and c.id |";
    assert_eq!(at_caret(cx, window), typed);

    // `Esc` closes the menu, then the box; the condition is kept without the last space.
    type_in(cx, window, "in");
    suggests(cx, window, "IN").await;
    press(cx, window, "escape");
    assert!(!menu_open(cx, window));
    check(cx, window, |window, _| assert!(shows(window, "cond-box")));
    for _ in 0..2 {
        press(cx, window, "backspace");
    }
    type_in(cx, window, "= 1 ");
    press(cx, window, "escape");
    check(cx, window, |window, _| assert!(!shows(window, "cond-box")));
    assert!(
        sql(cx, window).ends_with("where o.status is not null and o.total > 5 and c.id = 1;"),
        "{}",
        sql(cx, window)
    );
}

/// The menu goes under the line being typed, and over it when the window ends too soon.
#[gpui_kit::test]
async fn the_menu_never_covers_the_line_being_typed(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    let add_custom = ("visual-filter-add-condition", "cond-custom-sql");
    add_filter(cx, window, add_custom.0, add_custom.1).await;
    type_in(cx, window, "o");
    suggests(cx, window, "o").await;
    let line_and_menu = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            let field = visual(window, cx)
                .read(cx)
                .join_box()
                .expect("a box is open");
            let field = field.read(cx).custom().expect("a Custom SQL").read(cx);
            let line = field.range_to_bounds(&(0..1)).expect("the line is drawn");
            (line, window.find("suggest-menu").bounds())
        })
    };
    let (line, menu) = line_and_menu(cx);
    assert!(menu.top() >= line.bottom(), "{menu:?} under {line:?}");

    let height = line.bottom() + menu.size.height - px(20.);
    cx.simulate_window_resize(window, size(px(1200.), height));
    let (line, menu) = line_and_menu(cx);
    assert!(menu.top() >= px(0.), "{menu:?} in the window");
    assert!(menu.bottom() <= line.top(), "{menu:?} over {line:?}");
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, window), "o.|");
}

/// Suggestions at the edges of Custom SQL: nothing in a string, after a number or for a name that
/// is no box; `Enter` where a keyword goes makes its line; before a dot a short name takes the
/// place of another; a press beside the menu closes the box as ever.
#[gpui_kit::test]
async fn custom_sql_suggests_only_where_a_name_goes(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    room_under_the_box(cx, window);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    let add_custom = ("visual-filter-add-condition", "cond-custom-sql");
    add_filter(cx, window, add_custom.0, add_custom.1).await;
    let clear = |cx: &mut TestAppContext| {
        press(cx, window, "cmd-a");
        press(cx, window, "backspace");
    };
    for text in ["'o", "x.", "o.total > 5", "o.total -- o"] {
        type_in(cx, window, text);
        nothing_opens(cx, window).await;
        press(cx, window, "escape");
        // With the menu shut, `Esc` closes the box.
        check(cx, window, |window, _| assert!(!shows(window, "cond-box")));
        click(cx, window, "visual-filter-condition-0");
        clear(cx);
    }

    type_in(cx, window, "o.total is");
    suggests(cx, window, "IS").await;
    press(cx, window, "enter");
    assert_eq!(at_caret(cx, window), "o.total is\n|");
    clear(cx);

    // Nothing is typed: only Cmd+I opens it, with every name.
    nothing_opens(cx, window).await;
    let command = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            window.is_action_available(&ShowSuggestions, cx)
        })
    };
    assert!(command(cx), "the menu bar offers it too");
    press(cx, window, "cmd-i");
    let all = suggests(cx, window, "o").await;
    let columns = ["o", "o.id", "o.customer_id", "o.status", "o.total"];
    assert_eq!(all[..5], columns);
    press(cx, window, "escape");
    check(cx, window, |window, _| assert!(shows(window, "cond-box")));

    type_in(cx, window, "o");
    suggests(cx, window, "o").await;
    check(cx, window, |window, cx| {
        let menu = window.find("suggest-menu").bounds();
        let beside = point(menu.right() + px(20.), menu.bottom() - px(4.));
        let frame = window.find("cond-box").bounds();
        assert!(!frame.contains(&beside), "{beside:?} {frame:?}");
        let root = window.find("visual-canvas").bounds();
        assert!(root.contains(&beside), "{beside:?} {root:?}");
        window.click_with_options(
            "visual-canvas",
            gpui_kit::test::ClickOptions::new().with_offset(beside - root.origin),
            cx,
        );
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "cond-box"));
        assert!(!shows(window, "suggest-menu"));
    });
    assert!(!command(cx), "no field has the focus");
}

/// The expression of a computed column is suggested the same names, and gets no space; with the
/// menu shut, `Tab` goes on to the name as before.
#[gpui_kit::test]
async fn an_expression_is_suggested_the_boxes_of_the_canvas(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "order_items").await;
    click(cx, window, "visual-column-oi.id");
    click(cx, window, "visual-add-computed");
    type_in(cx, window, "oi.quantity - o");
    suggests(cx, window, "oi").await;
    let word = press_outside(cx, window, "computed-box").to_lowercase();
    assert_eq!(at_caret(cx, window), format!("oi.quantity - {word}|"));
    press(cx, window, "cmd-a");
    press(cx, window, "backspace");
    type_in(cx, window, "sum(q");
    suggests(cx, window, "oi.quantity").await;
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, window), "sum(oi.quantity|)");
    nothing_opens(cx, window).await;
    type_in(cx, window, " * oi");
    suggests(cx, window, "oi").await;
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, window), "sum(oi.quantity * oi.|)");
    suggests(cx, window, "id").await;
    press_row(cx, window, "price");
    assert_eq!(at_caret(cx, window), "sum(oi.quantity * oi.price|)");
    check(cx, window, |window, _| {
        assert!(shows(window, "computed-box"))
    });
    nothing_opens(cx, window).await;

    press(cx, window, "tab");
    check(cx, window, |window, cx| {
        assert_eq!(window.find("computed-name").focused(), Some(true));
        window.input("revenue", cx);
        window.press("enter", cx);
    });
    assert_eq!(
        sql(cx, window),
        "select oi.id, sum(oi.quantity * oi.price) as revenue\nfrom order_items oi;"
    );

    // `Esc` closes the menu first here too, and the box after it changes nothing.
    check(cx, window, |window, cx| {
        window.click(("visual-row-text", 1usize), cx)
    });
    press(cx, window, "cmd-a");
    type_in(cx, window, "o");
    suggests(cx, window, "oi").await;
    press(cx, window, "escape");
    check(cx, window, |window, _| {
        assert!(shows(window, "computed-box"))
    });
    press(cx, window, "escape");
    check(cx, window, |window, _| {
        assert!(!shows(window, "computed-box"))
    });
    assert!(sql(cx, window).contains("sum(oi.quantity * oi.price) as revenue"));
}

/// A canvas is suggested its own boxes only. Inside a subquery those of the subquery; above it, the
/// subquery is a box, with the columns its Result shows.
#[gpui_kit::test]
async fn a_subquery_is_suggested_by_what_it_shows(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    new_subquery(cx, window, "payments").await;
    click(cx, window, "visual-column-p.order_id");
    let add_custom = ("visual-filter-add-condition", "cond-custom-sql");
    add_filter(cx, window, add_custom.0, add_custom.1).await;
    press(cx, window, "cmd-i");
    let inside = suggests(cx, window, "p").await;
    assert_eq!(inside[..4], ["p", "p.id", "p.order_id", "p.status"]);
    assert!(
        !inside.iter().any(|label| label.starts_with("o.")),
        "{inside:?}"
    );
    type_in(cx, window, "p.status = 'paid'");
    click(cx, window, "cond-done");
    click(cx, window, "visual-back");
    ready(cx, window).await;

    let sub = check(cx, window, |window, cx| {
        let visual = visual(window, cx).read(cx);
        visual.board().query.sources[1].alias.clone()
    });
    add_filter(cx, window, add_custom.0, add_custom.1).await;
    type_in(cx, window, "order");
    let above = suggests(cx, window, &format!("{sub}.order_id")).await;
    assert!(!above.contains(&"p.order_id".to_owned()), "{above:?}");
    check(cx, window, |window, cx| {
        keys(window, &["backspace"; 5], cx);
        type_text(window, &sub, cx);
    });
    suggests(cx, window, &sub).await;
    check(cx, window, |window, _| {
        assert_eq!(window.find(suggestion(0)).description(), Some("subquery"));
    });
    press(cx, window, "tab");
    assert_eq!(suggests(cx, window, "order_id").await, ["order_id"]);
}

/// A Sum of a column whose rows a join repeats says so under its row, in the names of the tables;
/// the statement is still made.
#[gpui_kit::test]
async fn a_total_of_repeated_rows_is_warned(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-order_items.order_id → o.id").await;
    for column in ["o.status", "oi.quantity", "o.total"] {
        click(cx, window, &format!("visual-column-{column}"));
    }
    choose(cx, window, ("visual-group", 1), "group-item-8");
    check(cx, window, |window, _| {
        assert!(window.try_find(("visual-row-warning", 1usize)).is_none());
    });
    choose(cx, window, ("visual-group", 2), "group-item-8");
    check(cx, window, |window, cx| {
        assert_eq!(
            label(window, ("visual-row-warning", 2usize)),
            "Each orders row appears once for each of its order_items rows, so this Sum counts \
             it more than once. Total orders in a subquery instead."
        );
        assert_eq!(visual(window, cx).read(cx).warning_notes().len(), 1);
    });
    assert!(sql(cx, window).contains("sum(o.total) as sum_total"));
    choose(cx, window, ("visual-group", 2), "group-item-5");
    check(cx, window, |window, _| {
        assert!(label(window, ("visual-row-warning", 2usize)).ends_with(
            "so this Count counts it more than once. Use Count distinct, or count orders in a \
             subquery."
        ));
    });
    choose(cx, window, ("visual-group", 2), "group-item-12");
    check(cx, window, |window, _| {
        assert!(
            label(window, ("visual-row-warning", 2usize)).ends_with(
                "so this List has it more than once. List orders in a subquery instead."
            )
        );
    });
    // Count distinct and Max do not change with repeats.
    for item in ["group-item-6", "group-item-11"] {
        choose(cx, window, ("visual-group", 2), item);
        check(cx, window, |window, _| {
            assert!(window.try_find(("visual-row-warning", 2usize)).is_none());
        });
    }
}

/// `Tab` and `⇧Tab` go through the cells of the rows, `Enter` edits the one picked.
#[gpui_kit::test]
async fn keys_go_through_the_cells(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    for column in ["o.status", "o.total"] {
        click(cx, window, &format!("visual-column-{column}"));
    }
    let at = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            let visual = visual(window, cx);
            let visual = visual.read(cx);
            (visual.picked(), visual.cell())
        })
    };
    check(cx, window, |window, cx| {
        let row = window.find(("visual-row", 0usize)).bounds();
        window.drag(
            row.origin + point(px(8.), px(8.)),
            row.origin + point(px(8.), px(8.)),
            cx,
        );
    });
    assert_eq!(at(cx), (Some(Picked::Row(0)), Cell::Name));
    check(cx, window, |window, cx| window.press("tab", cx));
    assert_eq!(at(cx), (Some(Picked::Row(0)), Cell::Sort));
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-sort-menu"))
    });
    check(cx, window, |window, cx| window.press("escape", cx));
    check(cx, window, |window, cx| {
        assert!(!shows(window, "visual-sort-menu"));
        window.press("tab", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-group-menu"))
    });
    check(cx, window, |window, cx| window.press("escape", cx));
    check(cx, window, |window, cx| {
        window.press("tab", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-box"), "Filter: o.status");
    });
    check(cx, window, |window, cx| window.press("escape", cx));
    check(cx, window, |window, cx| window.press("tab", cx));
    assert_eq!(at(cx), (Some(Picked::Row(1)), Cell::Name));
    check(cx, window, |window, cx| window.press("shift-tab", cx));
    assert_eq!(at(cx), (Some(Picked::Row(0)), Cell::Filter));
    check(cx, window, |window, cx| {
        assert!(!shows(window, "cond-box"), "a blank Filter left is none");
        window.press("tab", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(window.find("visual-name").focused(), Some(true));
    });
}

/// 5.4 h: a press on what is to fix goes to it, wherever the canvas stands: the Filter of a row,
/// its Count if, a condition of the Filter box, each opened with its wrong value.
#[gpui_kit::test]
async fn a_fix_opens_the_condition_it_is_about(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    for column in ["o.status", "o.total"] {
        click(cx, window, &format!("visual-column-{column}"));
    }
    check(cx, window, |window, cx| {
        window.click(("visual-filter", 1usize), cx)
    });
    for (value, then) in [("1,5", "enter"), ("", "escape")] {
        check(cx, window, |window, cx| window.input(value, cx));
        check(cx, window, |window, cx| window.press(then, cx));
    }
    choose(cx, window, ("visual-group", 0), "group-item-7");
    check(cx, window, |window, cx| window.press("escape", cx));
    add_filter(cx, window, "visual-filter-add-condition", "column-o.total").await;
    check(cx, window, |window, cx| window.input("2,5", cx));
    check(cx, window, |window, cx| window.press("enter", cx));
    let listed = fixes(cx, window);
    assert_eq!(listed.len(), 3, "{listed:?}");

    click(cx, window, "visual-open-editor");
    let mut seen = Vec::new();
    for (ix, fix) in listed.iter().enumerate() {
        // Far from what is to fix.
        check(cx, window, |window, cx| {
            let far = ScrollDelta::Pixels(point(px(0.), px(3000.)));
            window.scroll("visual-canvas", far, cx);
        });
        check(cx, window, |window, cx| {
            window.click(("visual-fix", ix), cx)
        });
        check(cx, window, |window, _| {
            assert!(shows(window, "cond-box"), "{fix}");
            assert_eq!(window.find(("visual-fix", ix)).selected(), Some(true));
            seen.push(label(window, "cond-box"));
        });
        check(cx, window, |window, cx| window.press("escape", cx));
    }
    seen.sort();
    assert_eq!(seen, ["Condition", "Count if: o.status", "Filter: o.total"]);
}

/// `Enter` in a value field of the join box is the field's: it adds a value to the list of `in` and
/// goes to the second value of `between`; only then is it Done.
#[gpui_kit::test]
async fn enter_in_a_value_keeps_the_join_box_until_it_is_whole(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    click(cx, window, "visual-column-c.name");
    click(cx, window, "visual-join-c");
    click(cx, window, "join-add");
    settle(cx, window, "the columns", |window, _| {
        window.try_find("column-c.status").is_some()
    })
    .await;
    click(cx, window, "column-c.status");
    click(cx, window, "join-side-1-value");
    click(cx, window, "join-sign-1");
    click(cx, window, "join-sign-item-9");
    click(cx, window, "join-value-1");
    for value in ["active", "new"] {
        check(cx, window, |window, cx| window.input(value, cx));
        check(cx, window, |window, cx| window.press("enter", cx));
        check(cx, window, |window, _| assert!(shows(window, "join-box")));
    }
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, _| assert!(!shows(window, "join-box")));
    assert!(sql(cx, window).contains("and c.status in ('active', 'new');"));

    click(cx, window, "visual-join-c");
    click(cx, window, "join-sign-1");
    click(cx, window, "join-sign-item-6");
    click(cx, window, "join-value-1");
    check(cx, window, |window, cx| window.input("a", cx));
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, cx| {
        assert!(shows(window, "join-box"), "the second value is still asked");
        window.input("n", cx);
    });
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, _| assert!(!shows(window, "join-box")));
    assert!(
        sql(cx, window).contains("and c.status between 'a' and 'n';"),
        "{}",
        sql(cx, window)
    );
}

/// The Result and Filter boxes after a restart: sorts, groups, filters, Count if, Distinct, Limit,
/// Offset, a computed column and the Filter box come back as they were, the Filter box where it was
/// dragged. It moves down when the Result box grows over it.
#[gpui_kit::test]
async fn the_result_and_filter_boxes_are_kept(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let root = empty_dir().join("workspace");
    start(cx, &saved, Some(Workspaces::open(Some(root.clone()))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "orders").await;
    let filter_top = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            visual(window, cx).read(cx).board().filter.y
        })
    };
    let below_result = |cx: &mut TestAppContext| {
        check(cx, window, |window, _| {
            window.find("visual-filter-box").bounds().top()
                > window.find("visual-result").bounds().bottom()
        })
    };
    assert!(below_result(cx), "under the Result box from the start");
    let first = filter_top(cx);
    for column in ["o.status", "o.total", "o.id", "o.customer_id"] {
        click(cx, window, &format!("visual-column-{column}"));
    }
    assert!(below_result(cx));
    assert!(filter_top(cx) > first, "down as the Result box grew");

    choose(cx, window, ("visual-sort", 1), "sort-descending");
    choose(cx, window, ("visual-group", 1), "group-item-8");
    choose(cx, window, ("visual-group", 2), "group-item-7");
    check(cx, window, |window, cx| {
        window.input("5", cx);
        window.press("enter", cx);
    });
    check(cx, window, |window, cx| {
        window.click(("visual-filter", 0usize), cx)
    });
    check(cx, window, |window, cx| {
        window.input("paid", cx);
        window.press("enter", cx);
    });
    click(cx, window, "visual-row-remove-3");
    click(cx, window, "visual-limit");
    check(cx, window, |window, cx| {
        window.input("20", cx);
        window.press("enter", cx);
    });
    click(cx, window, "visual-add-computed");
    check(cx, window, |window, cx| window.input("o.total * 2", cx));
    check(cx, window, |window, cx| window.click("computed-name", cx));
    check(cx, window, |window, cx| {
        window.input("twice", cx);
        window.press("enter", cx);
    });
    add_filter(cx, window, "visual-filter-add-condition", "cond-custom-sql").await;
    check(cx, window, |window, cx| window.input("o.id > 0", cx));
    click(cx, window, "cond-done");
    // The Filter box dragged by its head, right of the Result box.
    check(cx, window, |window, cx| {
        let head = window.find("visual-filter-box").bounds().origin + point(px(200.), px(10.));
        let result = window.find("visual-result").bounds();
        // Held 200 px from its left edge.
        let to = point(result.right() + px(260.), result.top() + px(10.));
        window.drag(head, to, cx);
    });
    let (made, board) = check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        (
            visual.statement().map(str::to_owned),
            visual.board().clone(),
        )
    });
    let made = made.expect("a statement");
    assert_eq!(
        made,
        "select\n  o.status,\n  sum(o.total) as sum_total,\n  \
         sum(case when o.id = 5 then 1 else 0 end) as count_if_id,\n  \
         o.total * 2 as twice\n\
         from orders o\n\
         where o.status = 'paid'\n  \
         and o.id > 0\n\
         group by o.status, o.total * 2\n\
         order by sum_total desc\n\
         limit 20;"
    );
    assert!(
        board.filter.x > board.result.x + 920.,
        "right of the Result box"
    );
    assert!(board.filter.y < board.result.y + 20., "and stays there");

    let window = restart(cx, window, &root);
    waits(cx, window).await;
    check(cx, window, |window, cx| window.press(&key("cmd-enter"), cx));
    ready(cx, window).await;
    check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        assert_eq!(visual.statement(), Some(made.as_str()));
        assert_eq!(visual.board(), &board);
    });
}

/// Two clicks as from the mouse on `id`, the second a double click.
fn double_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    let position = check(cx, window, |window, _| center(window, id));
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    for click_count in [1, 2] {
        check(cx, window, |window, cx| {
            let down = MouseDownEvent {
                position,
                button,
                modifiers,
                click_count,
                first_mouse: false,
            };
            window.dispatch_event(PlatformInput::MouseDown(down), cx);
        });
        check(cx, window, |window, cx| {
            let up = MouseUpEvent {
                position,
                button,
                modifiers,
                click_count,
            };
            window.dispatch_event(PlatformInput::MouseUp(up), cx);
        });
    }
}

/// Picks a box by a press on its head.
fn pick_box(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    check(cx, window, |window, cx| {
        let bounds = window.find(SharedString::from(id.to_owned())).bounds();
        let at = point(bounds.left() + px(30.), bounds.top() + px(10.));
        window.drag(at, at, cx);
    });
}

/// New Subquery of Add Table, with `table` as its first table: its canvas shows next.
async fn new_subquery(cx: &mut TestAppContext, window: AnyWindowHandle, table: &str) {
    click(cx, window, "visual-add-table");
    settle(cx, window, "New Subquery", |window, _| {
        window.try_find("add-subquery").is_some()
    })
    .await;
    click(cx, window, "add-subquery");
    let item = SharedString::from(format!("add-table-main.{table}"));
    settle(cx, window, "the tables", |window, _| {
        window.try_find(item.clone()).is_some()
    })
    .await;
    check(cx, window, |window, cx| window.click(item.clone(), cx));
    ready(cx, window).await;
}

fn level(cx: &mut TestAppContext, window: AnyWindowHandle) -> (usize, String) {
    check(cx, window, |window, cx| {
        let level = visual(window, cx).read(cx).level();
        let here = window
            .try_find("visual-crumb-here")
            .map(|found| found.label().unwrap_or_default().to_owned())
            .unwrap_or_default();
        (level, here)
    })
}

/// New Subquery takes a first table and shows the subquery's own canvas, with the way back over it.
/// The box of the subquery lists what its canvas shows, joins and ticks as a table, and writes its
/// statement in `from`. Sort waits for a Limit there. A double click goes in without a tick; Undo
/// of a step made down there goes back down.
#[gpui_kit::test]
async fn a_subquery_is_built_on_its_own_canvas(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    click(cx, window, "visual-add-table");
    settle(cx, window, "New Subquery", |window, _| {
        window.try_find("add-subquery").is_some()
    })
    .await;
    click(cx, window, "add-subquery");
    settle(cx, window, "the tables", |window, _| {
        window.try_find("add-table-main.payments").is_some()
    })
    .await;
    let listed: Vec<SharedString> = check(cx, window, |window, cx| {
        let list = visual(window, cx).read(cx).add_table_list().cloned();
        list.expect("the list").read(cx).listed()
    });
    assert_eq!(
        listed,
        [
            "Tables",
            "customers",
            "notes",
            "order_items",
            "orders",
            "payments",
            "products"
        ]
    );
    click(cx, window, "add-table-main.payments");
    ready(cx, window).await;
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    check(cx, window, |window, _| {
        assert_eq!(label(window, ("visual-crumb", 0usize)), "orders");
        assert_eq!(label(window, "visual-level"), "Subquery · level 1 of 3");
        assert!(shows(window, "visual-box-p"));
        assert!(window.try_find("visual-box-o").is_none());
    });
    assert_eq!(
        fixes(cx, window),
        [
            "**sq** › Nothing is shown yet. Tick a column in a table.",
            "**sq** is not joined. Drag one of its columns onto a column of another table.",
        ]
    );
    click(cx, window, "visual-column-p.order_id");
    click(cx, window, "visual-column-p.status");
    check(cx, window, |window, _| {
        let sort = window.find(("visual-sort", 0usize));
        assert_eq!(sort.value(), Some("Needs a Limit"));
        assert_eq!(sort.disabled(), Some(true));
    });

    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    assert_eq!(level(cx, window), (0, String::new()));
    check(cx, window, |window, _| {
        assert!(window.try_find("visual-crumbs").is_none());
        assert_eq!(label(window, "visual-box-sq"), "sq");
        assert!(shows(window, "visual-column-sq.order_id"));
        assert!(shows(window, "visual-column-sq.status"));
    });
    drag(
        cx,
        window,
        "visual-column-sq.order_id",
        "visual-column-o.id",
    );
    click(cx, window, "visual-column-sq.status");
    assert_eq!(
        sql(cx, window),
        "select o.total, sq.status\n\
         from orders o\n\
         join (select p.order_id, p.status from payments p) sq on sq.order_id = o.id;"
    );

    // A double click on a column goes in; its first click ticks nothing.
    double_click(cx, window, "visual-column-sq.order_id");
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    click(cx, window, "visual-column-p.id");
    click(cx, window, "visual-back");
    assert_eq!(
        sql(cx, window),
        "select o.total, sq.status\n\
         from orders o\n\
         join (select p.order_id, p.status, p.id from payments p) sq on sq.order_id = o.id;"
    );
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    check(cx, window, |window, _| {
        assert_eq!(toggled(window, "visual-column-p.id"), Some(false));
    });
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert_eq!(
        level(cx, window),
        (0, String::new()),
        "sq.status was ticked above"
    );
    assert_eq!(
        sql(cx, window),
        "select o.total\n\
         from orders o\n\
         join (select p.order_id, p.status from payments p) sq on sq.order_id = o.id;"
    );
    check(cx, window, |window, cx| {
        window.press(&key("cmd-shift-z"), cx)
    });
    assert_eq!(level(cx, window), (0, String::new()));
    check(cx, window, |window, cx| {
        window.press(&key("cmd-shift-z"), cx)
    });
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    check(cx, window, |window, _| {
        assert_eq!(toggled(window, "visual-column-p.id"), Some(true));
    });
    check(cx, window, |window, cx| {
        window.click(("visual-crumb", 0usize), cx)
    });
    assert_eq!(level(cx, window), (0, String::new()));
}

/// Subqueries go three levels down. On the third, New Subquery and Has rows in are off and say why.
/// `Enter` on a subquery box picked goes in; short names stay apart over all levels, and the crumbs
/// name each level by its short name.
#[gpui_kit::test]
async fn subqueries_stop_at_the_third_level(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    new_subquery(cx, window, "orders").await;
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-box-o2"), "o is taken above");
    });
    click(cx, window, "visual-column-o2.id");
    new_subquery(cx, window, "customers").await;
    assert_eq!(level(cx, window), (2, "sq2".to_owned()));
    click(cx, window, "visual-column-c.id");
    new_subquery(cx, window, "notes").await;
    assert_eq!(level(cx, window), (3, "sq3".to_owned()));
    check(cx, window, |window, _| {
        assert_eq!(label(window, "visual-level"), "Subquery · level 3 of 3");
        let crumbs: Vec<String> = (0..3usize)
            .map(|at| label(window, ("visual-crumb", at)))
            .collect();
        assert_eq!(crumbs, ["orders", "sq", "sq2"]);
    });
    click(cx, window, "visual-column-n.body");

    click(cx, window, "visual-add-table");
    settle(cx, window, "New Subquery", |window, _| {
        window.try_find("add-subquery").is_some()
    })
    .await;
    check(cx, window, |window, cx| {
        let item = window.find("add-subquery");
        assert_eq!(item.disabled(), Some(true));
        assert_eq!(
            item.description(),
            Some("Open in Query Editor to go deeper")
        );
        window.click("add-subquery", cx);
        assert!(
            shows(window, "add-table-list"),
            "an item that is off does nothing"
        );
        window.press("escape", cx);
    });
    click(cx, window, "visual-filter-add-condition");
    check(cx, window, |window, cx| {
        assert_eq!(window.find("cond-has-rows").disabled(), Some(true));
        window.press("escape", cx);
    });

    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    assert_eq!(level(cx, window), (2, "sq2".to_owned()));
    pick_box(cx, window, "visual-box-sq3");
    check(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(level(cx, window), (3, "sq3".to_owned()));
    check(cx, window, |window, cx| {
        window.click(("visual-crumb", 0usize), cx)
    });
    assert_eq!(level(cx, window), (0, String::new()));
    // What is to fix down there names the way to it, and the box above is red.
    assert_eq!(
        fixes(cx, window),
        [
            "**sq** › **sq2** › **sq3** is not joined. Drag one of its columns onto a column of \
             another table.",
            "**sq** › **sq2** is not joined. Drag one of its columns onto a column of another \
             table.",
            "**sq** is not joined. Drag one of its columns onto a column of another table.",
            "Nothing is shown yet. Tick a column in a table.",
        ]
    );
    check(cx, window, |window, _| {
        assert_eq!(
            window.find("visual-box-sq").description(),
            Some("Something in this subquery needs fixing. Double-click to open it.")
        );
    });
    click(cx, window, "visual-open-editor");
    check(cx, window, |window, cx| {
        window.click(("visual-fix", 0usize), cx)
    });
    assert_eq!(level(cx, window), (2, "sq2".to_owned()));
    check(cx, window, |window, cx| {
        let visual = visual(window, cx).read(cx);
        let sq3 = visual.query().sources[1].id;
        assert_eq!(visual.query().sources[1].alias, "sq3");
        assert_eq!(visual.picked(), Some(Picked::Box(sq3)));
        assert_eq!(window.find("visual-box-sq3").selected(), Some(true));
    });
    drag(cx, window, "visual-column-sq3.body", "visual-column-c.id");
    check(cx, window, |window, cx| {
        window.click(("visual-fix", 0usize), cx)
    });
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    drag(cx, window, "visual-column-sq2.id", "visual-column-o2.id");
    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    drag(cx, window, "visual-column-sq.id", "visual-column-o.id");
    click(cx, window, "visual-column-o.status");
    assert_eq!(
        sql(cx, window),
        "select o.status
from orders o
join (
  select o2.id
  from orders o2
  join (
    select c.id
    from customers c
    join (select n.body from notes n) sq3 on sq3.body = c.id
  ) sq2 on sq2.id = o2.id
) sq on sq.id = o.id;"
    );
    check(cx, window, |window, cx| {
        let mut ids = Vec::new();
        visual(window, cx)
            .read(cx)
            .whole()
            .query
            .each_query(&mut |query| {
                ids.extend(query.sources.iter().map(|source| source.id));
            });
        let count = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), count, "ids differ in the whole statement");
    });

    // A new name for a box above leaves the boxes of the canvases under it alone.
    check(cx, window, |window, cx| {
        let id = "visual-box-sq";
        let at = window.find(id).bounds().origin + point(px(40.), px(14.));
        let options = gpui_kit::test::ClickOptions::new()
            .with_offset(at - window.find(id).bounds().origin)
            .with_count(2);
        window.click_with_options(id, options, cx);
    });
    check(cx, window, |window, cx| {
        window.input("tea", cx);
        window.press("enter", cx);
    });
    assert_eq!(
        sql(cx, window),
        "select o.status
from orders o
join (
  select o2.id
  from orders o2
  join (
    select c.id
    from customers c
    join (select n.body from notes n) sq3 on sq3.body = c.id
  ) sq2 on sq2.id = o2.id
) tea on tea.id = o.id;"
    );
}

/// The canvas of a subquery is kept with the main one, each level with its own zoom and scroll.
/// Removing a subquery box takes its canvas along without asking; Undo brings both back.
#[gpui_kit::test]
async fn a_subquery_canvas_is_kept_and_removed(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let root = empty_dir().join("workspace");
    start(cx, &saved, Some(Workspaces::open(Some(root.clone()))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    new_subquery(cx, window, "payments").await;
    add(cx, window, "add-link-p.order_id → orders.id").await;
    click(cx, window, "visual-column-p.order_id");
    click(cx, window, "visual-column-o2.status");
    click(cx, window, "visual-zoom-out");
    click(cx, window, "visual-zoom-out");
    let inside = check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        (visual.view(), visual.board().boxes.clone())
    });
    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    drag(
        cx,
        window,
        "visual-column-sq.order_id",
        "visual-column-o.id",
    );
    let (made, view) = check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        (visual.statement().map(str::to_owned), visual.view())
    });
    assert_ne!(view, inside.0, "each level has its own zoom");
    assert_eq!(
        made.as_deref(),
        Some(
            "select o.total
from orders o
join (
  select p.order_id, o2.status
  from payments p
  join orders o2 on o2.id = p.order_id
) sq on sq.order_id = o.id;"
        )
    );

    let window = restart(cx, window, &root);
    waits(cx, window).await;
    check(cx, window, |window, cx| window.press(&key("cmd-enter"), cx));
    ready(cx, window).await;
    check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        assert_eq!(visual.statement().map(str::to_owned), made);
        assert_eq!(visual.view(), view);
    });
    double_click(cx, window, "visual-column-sq.order_id");
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        assert_eq!((visual.view(), visual.board().boxes.clone()), inside);
    });

    click(cx, window, "visual-back");
    click(cx, window, "visual-remove-sq");
    check(cx, window, |window, _| {
        assert!(window.try_find("visual-box-sq").is_none());
    });
    assert_eq!(sql(cx, window), "select o.total\nfrom orders o;");
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert_eq!(sql(cx, window), made.unwrap());
    pick_box(cx, window, "visual-box-sq");
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, cx| {
        let visual = visual(window, cx);
        let visual = visual.read(cx);
        assert_eq!(visual.level(), 1);
        assert_eq!(visual.board().boxes, inside.1);
    });
}

fn is_picked(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    check(cx, window, |window, _| {
        window.find(id).selected() == Some(true)
    })
}

/// How wide `name` is on the head of a box.
fn written(window: &Window, name: &str) -> Pixels {
    let style = window.text_style();
    let run = gpui_kit::TextRun {
        len: name.len(),
        font: gpui_kit::Font {
            weight: gpui_kit::FontWeight::SEMIBOLD,
            ..style.font()
        },
        color: style.color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let text = SharedString::from(name.to_owned());
    let line = window
        .text_system()
        .shape_line(text, px(12.5), &[run], None);
    line.width
}

/// A subquery box has Open on its head, also before it shows a column; a table box has not. However
/// its canvas is left, the box is picked on the canvas above and `Enter` goes back in. A double
/// click on the head still edits the short name.
#[gpui_kit::test]
async fn a_subquery_left_is_opened_again_from_its_box(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    new_subquery(cx, window, "payments").await;

    let ways_out: [fn(&mut Window, &mut App); 3] = [
        |window, cx| window.press(&key("cmd-["), cx),
        |window, cx| window.click("visual-back", cx),
        |window, cx| window.click(("visual-crumb", 0usize), cx),
    ];
    for out in ways_out {
        check(cx, window, out);
        assert_eq!(level(cx, window), (0, String::new()));
        assert!(is_picked(cx, window, "visual-box-sq"));
        check(cx, window, |window, cx| window.press("enter", cx));
        assert_eq!(level(cx, window), (1, "sq".to_owned()));
    }

    click(cx, window, "visual-back");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "visual-open-sq"), "Open Subquery");
        assert!(window.try_find("visual-open-o").is_none());
        let (head, open, remove) = (
            window.find("visual-box-sq").bounds(),
            window.find("visual-open-sq").bounds(),
            window.find("visual-remove-sq").bounds(),
        );
        assert!(open.left() > head.left() && open.right() <= remove.left());
        assert!(remove.right() <= head.right(), "the head has room for both");
        let name = window.find("visual-name-sq").bounds().size.width;
        assert!(name >= written(window, "sq"), "and for the name: {name:?}");
    });
    click(cx, window, "visual-open-sq");
    assert_eq!(level(cx, window), (1, "sq".to_owned()));

    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    check(cx, window, |window, cx| {
        let options = gpui_kit::test::ClickOptions::new()
            .with_offset(point(px(30.), px(14.)))
            .with_count(2);
        window.click_with_options("visual-box-sq", options, cx);
    });
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-alias"));
    });
    assert_eq!(level(cx, window), (0, String::new()));
}

/// Past more than one level at once, the box picked is the one that leads back down. Open and Back
/// take the keys from where they were, here a press on the SQL pane.
#[gpui_kit::test]
async fn the_box_picked_leads_back_down(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    new_subquery(cx, window, "payments").await;
    click(cx, window, "visual-column-p.id");
    new_subquery(cx, window, "customers").await;
    assert_eq!(level(cx, window), (2, "sq2".to_owned()));
    check(cx, window, |window, cx| {
        window.click(("visual-crumb", 0usize), cx)
    });
    assert!(is_picked(cx, window, "visual-box-sq"));
    check(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    assert!(!is_picked(cx, window, "visual-box-sq2"), "it was not left");

    click(cx, window, "visual-open-sq2");
    let blur = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            window.blur(cx);
            window.render_frame(cx);
        });
    };
    blur(cx);
    click(cx, window, "visual-back");
    assert!(is_picked(cx, window, "visual-box-sq2"));
    check(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(level(cx, window), (2, "sq2".to_owned()));
    click(cx, window, "visual-back");
    blur(cx);
    click(cx, window, "visual-open-sq2");
    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
}

/// A canvas stays where it was scrolled to when the box left is in sight, and scrolls to the box
/// when it is not.
#[gpui_kit::test]
async fn the_canvas_scrolls_to_the_box_left(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    new_subquery(cx, window, "payments").await;
    click(cx, window, "visual-back");
    let view = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| visual(window, cx).read(cx).view())
    };
    let scroll = |cx: &mut TestAppContext, by: f32| {
        check(cx, window, |window, cx| {
            let by = ScrollDelta::Pixels(point(px(0.), px(by)));
            window.scroll("visual-result", by, cx);
        });
    };
    scroll(cx, -10.);
    let near = view(cx);
    click(cx, window, "visual-open-sq");
    click(cx, window, "visual-back");
    assert_eq!(view(cx), near);

    scroll(cx, -150.);
    let far = view(cx);
    assert!(far.scroll.y > near.scroll.y + 100.);
    check(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    click(cx, window, "visual-back");
    check(cx, window, |window, _| {
        let room = window.find("visual-canvas").bounds();
        let found = window.find("visual-box-sq").bounds();
        assert!(found.top() >= room.top() && found.left() >= room.left());
        assert!(found.right() <= room.right());
    });
}

/// A double click on Open opens once. Its second press does nothing on the canvas that shows by
/// then, whatever of it is under the pointer.
#[gpui_kit::test]
async fn a_double_click_on_open_changes_nothing_inside(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    new_subquery(cx, window, "payments").await;
    let under = check(cx, window, |window, _| {
        center(window, "visual-column-p.status")
    });
    click(cx, window, "visual-back");
    check(cx, window, |window, cx| {
        let open = center(window, "visual-open-sq");
        let head = window.find("visual-box-sq").bounds().origin + point(px(30.), px(14.));
        window.drag(head, head + (under - open), cx);
    });
    let before = check(cx, window, |window, cx| {
        let at = center(window, "visual-open-sq");
        assert!((at.x - under.x).abs() < px(4.) && (at.y - under.y).abs() < px(4.));
        visual(window, cx).read(cx).whole().clone()
    });
    double_click(cx, window, "visual-open-sq");
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    check(cx, window, |window, cx| {
        assert_eq!(toggled(window, "visual-column-p.status"), Some(false));
        assert_eq!(visual(window, cx).read(cx).whole(), before);
    });
    click(cx, window, "visual-column-p.status");
    check(cx, window, |window, _| {
        assert_eq!(toggled(window, "visual-column-p.status"), Some(true));
    });
}

/// Drags `id` by its head, as far as `by`.
fn drag_by(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str, by: Point<Pixels>) {
    check(cx, window, |window, cx| {
        let bounds = window.find(SharedString::from(id.to_owned())).bounds();
        let head = bounds.origin + point(px(60.), px(14.));
        window.drag(head, head + by, cx);
    });
}

/// The name of a join slides along its line out from under a box, the Filter box and the Result box
/// included, and is in the middle when nothing is over it. Its box opens under it wherever it is.
#[gpui_kit::test]
async fn the_name_of_a_join_stays_out_from_under_boxes(cx: &mut TestAppContext) {
    use gpui_kit::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    };
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    add(cx, window, "add-link-o.customer_id → customers.id").await;
    add(cx, window, "add-table-main.notes").await;
    // Room on the line for the name beside what covers its middle.
    drag_by(cx, window, "visual-box-c", point(px(330.), px(0.)));
    let name = |cx: &mut TestAppContext| {
        check(cx, window, |window, _| {
            window.find("visual-join-c").bounds()
        })
    };
    let middle = name(cx);
    let covers = ["visual-box-n", "visual-filter-box", "visual-result"];
    let onto_middle = |window: &Window, cover: &'static str| {
        let (bounds, at) = (window.find(cover).bounds(), middle.center());
        point(at.x - px(10.) - bounds.left(), at.y - bounds.center().y)
    };
    let is_clear = |window: &Window, cover: &'static str| {
        let over = window.find(cover).bounds();
        let moved = window.find("visual-join-c").bounds();
        assert!(over.contains(&middle.center()), "{cover}: {over:?}");
        assert!(!over.intersects(&moved), "{cover}: {over:?} {moved:?}");
    };

    // While it is dragged: a Filter box dropped on another box goes under them all.
    for cover in covers {
        check(cx, window, |window, cx| {
            let head = window.find(cover).bounds().origin + point(px(60.), px(14.));
            let to = head + onto_middle(window, cover);
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: head,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.render_frame(cx);
            for position in [head + point(px(5.), px(5.)), to] {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.render_frame(cx);
            }
            is_clear(window, cover);
            window.press("escape", cx);
            window.render_frame(cx);
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: to,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            );
        });
        assert_eq!(name(cx), middle, "{cover} is back where it was");
    }

    for cover in ["visual-box-n", "visual-result"] {
        let by = check(cx, window, |window, _| onto_middle(window, cover));
        drag_by(cx, window, cover, by);
        let moved = name(cx);
        check(cx, window, |window, _| is_clear(window, cover));
        click(cx, window, "visual-join-c");
        check(cx, window, |window, cx| {
            assert!(window.find("join-box").bounds().top() >= moved.bottom());
            window.press("escape", cx);
        });
        check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
        assert_eq!(name(cx), middle, "{cover} is back where it was");
    }
}

/// Waits for `id` in a list, then picks it.
async fn pick(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    let item = SharedString::from(id.to_owned());
    settle(cx, window, id, |window, _| {
        window.try_find(item.clone()).is_some()
    })
    .await;
    check(cx, window, |window, cx| window.click(item.clone(), cx));
    ready(cx, window).await;
}

/// Has rows in looks in one table, by conditions like a join's; their right side may be a column of
/// the canvas. A table a foreign key links with the canvas fills the first condition, also when it
/// is picked in place of another. Has no rows in turns it round. What is wrong inside is listed
/// with the way to it and opens the box.
#[gpui_kit::test]
async fn has_rows_in_looks_in_one_table(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    click(cx, window, "visual-filter-add-condition");
    click(cx, window, "cond-has-rows");
    settle(cx, window, "the tables", |window, _| {
        window.try_find("add-table-main.notes").is_some()
    })
    .await;
    let listed: Vec<SharedString> = check(cx, window, |window, cx| {
        let list = visual(window, cx).read(cx).add_condition_list().cloned();
        list.expect("the list").read(cx).listed()
    });
    assert_eq!(
        listed,
        [
            "Linked by foreign key",
            "customers",
            "order_items",
            "payments",
            "Other tables",
            "notes",
            "orders",
            "products",
        ]
    );
    pick(cx, window, "add-link-payments.order_id → o.id").await;
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-box"), "Condition");
        assert_eq!(window.find("cond-has-rows").selected(), Some(true));
        assert_eq!(label(window, "cond-exists-table"), "Table: payments");
        assert_eq!(label(window, "cond-exists-alias"), "p");
        assert_eq!(label(window, "cond-condition-0"), "p.order_id = o.id");
        assert_eq!(
            label(window, "cond-exists-note"),
            "Keeps rows of orders that have at least one matching row in payments. Needs more \
             than one table here? Add a subquery instead."
        );
    });
    assert_eq!(
        sql(cx, window),
        "select o.total\n\
         from orders o\n\
         where exists (select 1 from payments p where p.order_id = o.id);"
    );

    click(cx, window, "cond-add");
    pick(cx, window, "column-p.status").await;
    check(cx, window, |window, cx| window.input("paid", cx));
    check(cx, window, |window, cx| window.press("enter", cx));
    check(cx, window, |window, _| {
        assert!(!shows(window, "cond-box"), "Enter in the value is Done");
        assert_eq!(
            label(window, "visual-filter-condition-0"),
            "Has rows in payments p where p.order_id = o.id and p.status = 'paid'"
        );
    });
    assert!(
        sql(cx, window).ends_with(
            "where exists (select 1 from payments p where p.order_id = o.id and p.status = 'paid');"
        ),
        "{}",
        sql(cx, window)
    );

    // A column of the canvas on the right; Has no rows in.
    click(cx, window, "visual-filter-condition-0");
    click(cx, window, "join-side-1-column");
    pick(cx, window, "column-o.status").await;
    click(cx, window, "cond-has-no-rows");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-condition-1"), "p.status = o.status");
        assert!(
            label(window, "cond-exists-note")
                .starts_with("Keeps rows of orders that have no matching row in payments.")
        );
    });
    assert!(sql(cx, window).ends_with(
        "where not exists (select 1 from payments p where p.order_id = o.id and p.status = o.status);"
    ));

    // Another table starts again from what links it.
    click(cx, window, "cond-exists-table");
    pick(cx, window, "add-link-order_items.order_id → o.id").await;
    check(cx, window, |window, _| {
        assert_eq!(label(window, "cond-exists-alias"), "oi");
        assert_eq!(label(window, "cond-condition-0"), "oi.order_id = o.id");
        assert!(window.try_find("cond-condition-1").is_none());
    });
    assert!(
        sql(cx, window)
            .ends_with("where not exists (select 1 from order_items oi where oi.order_id = o.id);")
    );
    click(cx, window, "cond-exists-table");
    pick(cx, window, "add-table-main.notes").await;
    check(cx, window, |window, _| {
        assert!(window.try_find("cond-condition-0").is_none());
        assert!(
            label(window, "cond-exists-note")
                .starts_with("Keeps every row when notes has no rows.")
        );
    });
    assert!(sql(cx, window).ends_with("where not exists (select 1 from notes n);"));
    check(cx, window, |window, cx| window.press(&key("cmd-z"), cx));
    assert!(
        sql(cx, window)
            .ends_with("where not exists (select 1 from order_items oi where oi.order_id = o.id);")
    );

    // What is wrong inside.
    click(cx, window, "visual-filter-condition-0");
    click(cx, window, "cond-add");
    pick(cx, window, "column-oi.quantity").await;
    check(cx, window, |window, cx| window.input("1,5", cx));
    check(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(
        fixes(cx, window),
        [
            "Has no rows in **order_items** › **oi.quantity**: 1,5 is not a number. Use a dot for decimals: 1.5"
        ]
    );
    click(cx, window, "visual-open-editor");
    check(cx, window, |window, cx| {
        window.click(("visual-fix", 0usize), cx)
    });
    check(cx, window, |window, _| {
        assert!(shows(window, "cond-box"));
        assert_eq!(
            label(window, "cond-problem-1"),
            "Not a number. Use a dot for decimals: 1.5"
        );
    });
    click(cx, window, "cond-remove");
    assert_eq!(sql(cx, window), "select o.total\nfrom orders o;");
}

/// A subquery that shows nothing yet says how to build it and cannot be joined; a double click on
/// it goes in. A table gone from under a subquery is named in the band of the main canvas, and the
/// subquery box is red.
#[gpui_kit::test]
async fn an_empty_or_drifted_subquery_says_so(cx: &mut TestAppContext) {
    let (url, saved) = shop();
    let root = empty_dir().join("workspace");
    start(cx, &saved, Some(Workspaces::open(Some(root.clone()))));
    let window = open_window(cx);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    new_subquery(cx, window, "payments").await;
    click(cx, window, "visual-back");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "visual-empty-sq"),
            "Nothing shown yet. Double-click to build it."
        );
        assert_eq!(
            window.find("visual-box-sq").description(),
            Some("Something in this subquery needs fixing. Double-click to open it.")
        );
    });
    double_click(cx, window, "visual-empty-sq");
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    click(cx, window, "visual-column-p.order_id");
    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    check(cx, window, |window, _| {
        assert_eq!(
            window.find("visual-box-sq").description(),
            Some("Double-click to open it.")
        );
    });
    drag(
        cx,
        window,
        "visual-column-sq.order_id",
        "visual-column-o.id",
    );
    assert!(sql(cx, window).contains("join (select p.order_id from payments p) sq"));

    let window = {
        let window = restart(cx, window, &root);
        build(&url, "alter table payments rename to pays;");
        window
    };
    waits(cx, window).await;
    check(cx, window, |window, cx| window.press(&key("cmd-enter"), cx));
    ready(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "visual-drift"),
            "1 part of this canvas is not in the database any more: table payments. Remove it \
             or pick another to make the query."
        );
        assert_eq!(
            window.find("visual-box-sq").description(),
            Some("Something in this subquery needs fixing. Double-click to open it.")
        );
    });
    double_click(cx, window, "visual-column-sq.order_id");
    assert_eq!(level(cx, window), (1, "sq".to_owned()));
    check(cx, window, |window, _| {
        assert!(shows(window, "visual-box-p"));
        assert!(shows(window, "visual-drift"), "the band is on every level");
    });
}

/// Has rows in on the canvas of a subquery matches the boxes of that canvas; its short name is
/// not one the main canvas has.
#[gpui_kit::test]
async fn has_rows_in_works_inside_a_subquery(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_visual(cx, window, "main", "orders").await;
    click(cx, window, "visual-column-o.total");
    new_subquery(cx, window, "customers").await;
    click(cx, window, "visual-column-c.id");
    click(cx, window, "visual-filter-add-condition");
    click(cx, window, "cond-has-rows");
    pick(cx, window, "add-link-orders.customer_id → c.id").await;
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "cond-condition-0"), "o2.customer_id = c.id");
        window.press("enter", cx);
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "cond-box"));
        assert_eq!(
            label(window, "visual-filter-condition-0"),
            "Has rows in orders o2 where o2.customer_id = c.id"
        );
    });
    check(cx, window, |window, cx| window.press(&key("cmd-["), cx));
    drag(
        cx,
        window,
        "visual-column-sq.id",
        "visual-column-o.customer_id",
    );
    assert_eq!(
        sql(cx, window),
        "select o.total
from orders o
join (
  select c.id
  from customers c
  where exists (select 1 from orders o2 where o2.customer_id = c.id)
) sq on sq.id = o.customer_id;"
    );
}

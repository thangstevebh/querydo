//! The columns the user adds for keys inside objects, and Copy for the shell of the database.

use super::filter::{appears, filters, front_tab, open_box, read_after, said, text, typed};
use super::sort::{kept_tab, reopened};
use super::*;

pub fn heads(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        let columns = table.read(cx).delegate().columns();
        columns.iter().map(|column| column.name.clone()).collect()
    })
    .unwrap()
}

pub fn place_of(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) -> usize {
    let heads = heads(cx, window);
    let at = heads.iter().position(|head| head == name);
    at.unwrap_or_else(|| panic!("no {name} in {heads:?}"))
}

/// The texts of a column in the first `rows` rows.
fn values(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    name: &str,
    rows: usize,
) -> Vec<String> {
    let col = place_of(cx, window, name);
    cx.update_window(window, |_, window, cx| {
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        table.update(cx, |table, cx| table.scroll_to_col(col + 1, cx));
        window.render_frame(cx);
        window.render_frame(cx);
        (0..rows)
            .map(|row| cell_text(window, row, col + 1))
            .collect()
    })
    .unwrap()
}

/// The panel, with the document of `row`.
pub async fn panel_of(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) {
    act(cx, window, |window, cx| {
        window.click(cell(row, 1), cx);
        keys(window, &["space"], cx);
    });
    pick_row(cx, window, row).await;
}

pub fn row_of(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> usize {
    let rows = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            document(window, cx)
        })
        .unwrap();
    let at = rows
        .iter()
        .position(|row| row.trim_start_matches([' ', '+', '-']).starts_with(start));
    at.unwrap_or_else(|| panic!("no {start} in {rows:?}"))
}

pub fn open_branch(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) {
    let row = row_of(cx, window, start);
    press_row(cx, window, row);
}

pub fn tree_menu(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) {
    let row = row_of(cx, window, start);
    act(cx, window, |window, cx| {
        window.right_click(("document-row", row), cx);
        window.render_frame(cx);
    });
}

pub async fn add(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str, name: &str) {
    tree_menu(cx, window, start);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "menu-show-column"),
            format!("Show {name} as Column")
        );
    });
    click(cx, window, "menu-show-column");
    settle(cx, window, "the column", |window, cx| {
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        let columns = table.read(cx).delegate().columns();
        columns.iter().any(|column| column.name == name)
    })
    .await;
}

/// The menu of a cell, or of the rows selected, and its item for the shell.
fn copy_typed(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> String {
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into())));
    act(cx, window, |window, cx| {
        window.right_click(cell(row, col), cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-copy-notation");
    cx.run_until_parked();
    clipboard(cx)
}

/// The documents loaded have the values, so the server is not asked, and what is picked stays.
#[gpui_kit::test]
async fn a_key_inside_an_object_becomes_a_column(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "mixed").await;
    let before = heads(cx, window);
    panel_of(cx, window, 0).await;
    let asked = server.asked().len();
    open_branch(cx, window, "address");
    add(cx, window, "city", "address.city").await;
    assert_eq!(values(cx, window, "address.city", 3), ["Hue", "Turin", "—"]);
    act(cx, window, |window, cx| {
        assert!(
            label(window, "value-head").starts_with("Row 1 "),
            "the row stays picked"
        );
        assert!(document(window, cx).contains(&"  city Hue string".to_owned()));
    });
    open_branch(cx, window, "geo");
    add(cx, window, "lat", "address.geo.lat").await;
    assert_eq!(
        values(cx, window, "address.geo.lat", 3),
        ["7.5", "8.5", "—"]
    );

    // Through an array, the values of its items.
    open_branch(cx, window, "items");
    open_branch(cx, window, "0");
    add(cx, window, "sku", "items.sku").await;
    let skus = values(cx, window, "items.sku", 3);
    assert!(skus[0].contains("S1") && skus[0].contains("S2"), "{skus:?}");
    let now = heads(cx, window);
    let address = place_of(cx, window, "address");
    assert_eq!(
        now[address..address + 3],
        ["address", "address.city", "address.geo.lat"]
    );
    let items = place_of(cx, window, "items");
    assert_eq!(now[items + 1], "items.sku");
    assert_eq!(now.last(), before.last(), "`other keys` stays the last");
    assert_eq!(now.len(), before.len() + 3);

    // It is there, so the item is off and says why.
    for (row, column) in [("city", "address.city"), ("address", "address")] {
        tree_menu(cx, window, row);
        act(cx, window, |window, cx| {
            let item = window.find("menu-show-column");
            assert_eq!(item.disabled(), Some(true), "{column}");
            keys(window, &["escape"], cx);
            window.render_frame(cx);
        });
    }
    assert_eq!(
        server.asked().len(),
        asked,
        "nothing of this asked the server"
    );
}

#[gpui_kit::test]
async fn a_column_added_can_be_removed(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "mixed").await;
    let before = heads(cx, window);
    panel_of(cx, window, 0).await;
    open_branch(cx, window, "address");
    add(cx, window, "city", "address.city").await;
    let city = place_of(cx, window, "address.city");
    values(cx, window, "address.city", 1);
    act(cx, window, |window, cx| {
        window.right_click(("column-head", city), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "menu-remove-column"), "Remove Column");
        // The last row, by the keys.
        keys(window, &["end", "enter"], cx);
    });
    assert_eq!(heads(cx, window), before);
    act(cx, window, |window, cx| {
        assert!(label(window, "value-head").starts_with("Row 1 "));
        window.right_click(("column-head", city - 1), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "menu-copy-name"));
        assert!(!shows(window, "menu-remove-column"), "a key of its own");
        keys(window, &["escape"], cx);
    });
    // And added again.
    add(cx, window, "city", "address.city").await;
    assert_eq!(values(cx, window, "address.city", 2), ["Hue", "Turin"]);
}

/// The column sorts and filters as the others do, and comes back after each read.
#[gpui_kit::test]
async fn a_column_added_sorts_and_filters(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    panel_of(cx, window, 0).await;
    open_branch(cx, window, "address");
    add(cx, window, "city", "address.city").await;
    values(cx, window, "address.city", 1);
    let city = place_of(cx, window, "address.city");
    let reads = filters(&server).len();
    act(cx, window, |window, cx| {
        window.click(("column-head", city), cx)
    });
    read_after(cx, window, &server, reads).await;
    let sort = server.fake.last().get_document("sort").unwrap().clone();
    assert_eq!(sort, doc! { "address.city": 1 });
    assert_eq!(place_of(cx, window, "address.city"), city);
    // The columns do not scroll back to the first.
    act(cx, window, |window, _| {
        let cities: Vec<_> = (0..3).map(|row| cell_text(window, row, city + 1)).collect();
        assert_eq!(cities, ["Hue", "Hue", "Turin"]);
        let head = window.find(("column-head", city));
        assert_eq!(head.description(), Some("ascending 1"));
        assert_eq!(
            label(window, ("documents-sort", 0usize)),
            "address.city ascending"
        );
    });
    let reads = filters(&server).len();
    open_box(cx, window, city);
    typed(cx, window, "Hue");
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), "{'address.city': 'Hue'}");
    // Removed, its sort stays, and its chip says so.
    act(cx, window, |window, cx| {
        window.right_click(("column-head", city), cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-remove-column");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, ("documents-sort", 0usize)),
            "address.city ascending"
        );
    });
    assert_eq!(filters(&server).len(), reads + 1, "no read for a column");
}

#[gpui_kit::test]
async fn the_columns_come_back_with_the_tab(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let (window, _saved) = kept_tab(cx, &server, &dir).await;
    panel_of(cx, window, 0).await;
    open_branch(cx, window, "address");
    add(cx, window, "city", "address.city").await;
    let window = reopened(cx, window, &dir).await;
    let reads = filters(&server).len();
    click(cx, window, "collection-load-button");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        values(cx, window, "address.city", 3),
        ["Hue", "Turin", "Hue"]
    );
}

/// The rows that come later have the column, and Find goes through it.
#[gpui_kit::test]
async fn documents_that_come_later_have_the_column(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = front_tab(cx, &server, "orders").await;
    panel_of(cx, window, 2).await;
    // A key of no object is a column as it is.
    tree_menu(cx, window, "n ");
    act(cx, window, |window, cx| {
        assert_eq!(window.find("menu-show-column").disabled(), Some(true));
        keys(window, &["escape"], cx);
    });
    cx.update_window(window, |_, window, cx| {
        let main = main_window(window, cx);
        let view = main.read(cx).active_documents().unwrap().clone();
        view.update(cx, |view, cx| {
            view.add_column(vec!["late".to_owned(), "b".to_owned()], cx)
        });
    })
    .unwrap();
    settle(cx, window, "the column", |window, cx| {
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        table.read(cx).delegate().columns().len() == 4
    })
    .await;
    assert_eq!(heads(cx, window), ["_id", "n", "late.b", "other keys"]);
    assert_eq!(values(cx, window, "late.b", 2), ["—", "—"]);
    for _ in 0..40 {
        scroll_down(cx, window);
        if said(cx, window, "result-rows").as_deref() == Some("1,200 documents") {
            break;
        }
        pause(cx).await;
    }
    assert_eq!(
        said(cx, window, "result-rows").as_deref(),
        Some("1,200 documents")
    );
    click(cx, window, "result-grid");
    press(cx, window, "cmd-f");
    act(cx, window, |window, cx| window.input("1199", cx));
    label_starting(cx, window, "result-find-count", "1 of 2").await;
}

/// The memory of the documents goes with the tab, also when the grid shows them through columns
/// of its own.
#[gpui_kit::test]
async fn closing_the_tab_lets_the_documents_of_an_added_column_go(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "mixed").await;
    panel_of(cx, window, 0).await;
    open_branch(cx, window, "address");
    add(cx, window, "city", "address.city").await;
    let kept = cx
        .update_window(window, |_, window, cx| {
            documents(window, cx, |view| {
                let table = view.shown_table().unwrap();
                let shown = table.read(cx).delegate().buffer().unwrap();
                let loaded = view.loaded().unwrap();
                assert!(!Arc::ptr_eq(&shown, loaded));
                (Arc::downgrade(&shown), Arc::downgrade(loaded))
            })
        })
        .unwrap();
    click(cx, window, "result-grid");
    press(cx, window, "cmd-w");
    settle(cx, window, "the documents to go", |_, _| {
        kept.0.upgrade().is_none() && kept.1.upgrade().is_none()
    })
    .await;
}

/// What the shell reads back: a value for a cell, a line for each of several, and whole documents
/// for rows.
#[gpui_kit::test]
async fn copy_writes_the_notation_of_the_shell(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    assert_eq!(
        copy_typed(cx, window, 0, 2),
        "ObjectId('650000000000000000000001')"
    );
    label_starting(cx, window, "toast", "Copied 1 cell.").await;
    assert_eq!(copy_typed(cx, window, 0, 3), "'paid'");
    act(cx, window, |window, cx| {
        window.click(cell(0, 2), cx);
        window.click_with_modifiers(cell(1, 3), gpui_kit::Modifiers::shift(), cx);
    });
    assert_eq!(
        copy_typed(cx, window, 1, 3),
        "ObjectId('650000000000000000000001')\n'paid'\n\
         ObjectId('650000000000000000000002')\n'open'"
    );
    label_starting(cx, window, "toast", "Copied 4 cells.").await;
    act(cx, window, |window, cx| window.click(cell(0, 0), cx));
    act(cx, window, |window, cx| {
        window.click_with_modifiers(cell(1, 0), gpui_kit::Modifiers::shift(), cx);
    });
    let copied = copy_typed(cx, window, 1, 0);
    let lines: Vec<&str> = copied.lines().collect();
    assert_eq!(lines.len(), 2, "{copied}");
    assert!(
        lines[0].contains("ISODate('2023-11-14T22:13:20"),
        "{copied}"
    );
    assert!(lines[1].contains("coupon: null"), "{copied}");
    label_starting(cx, window, "toast", "Copied 2 rows.").await;
}

/// The copy of a cell without a value leaves the clipboard as it is.
#[gpui_kit::test]
async fn a_missing_key_has_nothing_to_copy(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "mixed").await;
    assert_eq!(copy_typed(cx, window, 1, 3), "null", "a NULL is a value");
    act(cx, window, |window, cx| {
        window.right_click(cell(2, 3), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        let item = window.find("menu-copy-notation");
        assert_eq!(item.disabled(), Some(true));
        keys(window, &["escape"], cx);
        window.render_frame(cx);
        // The address and the items of the third document are missing too.
        let address = 4;
        window.click(cell(2, address), cx);
        window.click_with_modifiers(cell(2, address + 1), gpui_kit::Modifiers::shift(), cx);
    });
    assert_eq!(copy_typed(cx, window, 2, 4), "before");
    label_starting(cx, window, "toast", "Nothing was copied").await;
    // Of a column with some, those there are.
    act(cx, window, |window, cx| {
        window.click(cell(0, 3), cx);
        window.click_with_modifiers(cell(2, 3), gpui_kit::Modifiers::shift(), cx);
    });
    assert_eq!(copy_typed(cx, window, 0, 3), "'WELCOME'\nnull");
    label_starting(cx, window, "toast", "Copied 2 cells.").await;
}

#[gpui_kit::test]
async fn the_panel_copies_a_value_for_the_shell(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "mixed").await;
    panel_of(cx, window, 0).await;
    open_branch(cx, window, "items");
    open_branch(cx, window, "0");
    tree_menu(cx, window, "sku");
    act(cx, window, |window, _| {
        let item = label(window, "menu-copy-notation");
        assert!(item.starts_with("Copy for mongosh"), "{item}");
        for id in ["menu-show-column", "menu-copy-value", "menu-copy-path"] {
            assert_ne!(window.find(id).disabled(), Some(true), "{id}");
        }
    });
    click(cx, window, "menu-copy-notation");
    cx.run_until_parked();
    assert_eq!(clipboard(cx), "'S1'");
    tree_menu(cx, window, "address");
    click(cx, window, "menu-copy-notation");
    cx.run_until_parked();
    assert_eq!(clipboard(cx), "{city: 'Hue', geo: {lat: 7.5}}");

    // A NULL has no text to copy, and is a value for the shell.
    pick_row(cx, window, 1).await;
    tree_menu(cx, window, "coupon");
    act(cx, window, |window, _| {
        assert_eq!(window.find("menu-copy-value").disabled(), Some(true));
        assert_ne!(window.find("menu-copy-notation").disabled(), Some(true));
    });
    click(cx, window, "menu-copy-notation");
    cx.run_until_parked();
    assert_eq!(clipboard(cx), "null");
    appears(cx, window, "document-tree").await;
}

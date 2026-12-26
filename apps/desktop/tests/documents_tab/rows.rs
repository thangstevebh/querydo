//! Adding, copying and deleting documents: the rows the grid shows for them, the commands that
//! save them, and what the server makes of these.

use std::time::Instant;

use qd_store::Environment;

use super::columns::{add, open_branch, panel_of, place_of, tree_menu};
use super::edit::*;
use super::filter::{appears, said, to_front, write as write_filter};
use super::save::{buttons, entries, keep_history, review, save, save_ended};
use super::tree_edit::{
    choose as choose_in_tree, commands, edited, head, rows, type_text, type_value,
};
use super::*;

fn number(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) -> String {
    act(cx, window, |window, cx| window.render_frame(cx));
    cx.update_window(window, |_, window, _| label(window, cell(row, 0)))
        .unwrap()
}

fn texts(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) -> Vec<String> {
    let cols = ID..=ITEMS;
    cols.map(|col| text_at(cx, window, row, col)).collect()
}

fn select(cx: &mut TestAppContext, window: AnyWindowHandle, (row, col): (usize, usize)) {
    act(cx, window, |window, cx| {
        window.click(cell(row, col), cx);
        window.render_frame(cx);
    });
}

/// The panel, open on the document of a row, with the number the grid shows.
async fn panel_on(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, name: &str) {
    select(cx, window, (row, STATUS));
    act(cx, window, |window, cx| keys(window, &["space"], cx));
    select(cx, window, (row, 0));
    label_starting(cx, window, "value-head", &format!("Row {name} ")).await;
}

fn bar(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    said(cx, window, "edit-bar").unwrap_or_default()
}

/// Keeps a text in the cell whose editor is open.
fn keep(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    retype(cx, window, text);
    press(cx, window, "enter");
    frame(cx, window);
}

/// Every order but those of the start.
fn new_orders(books: &Books) -> Vec<Document> {
    let known = |order: &Document| matches!(order.get("_id"), Some(Bson::Int32(1..=3)));
    let orders = books.orders().into_iter();
    orders.filter(|order| !known(order)).collect()
}

fn refused_as(code: i32, message: &str, more: Document) -> Reply {
    let mut error = doc! { "index": 0, "code": code, "errmsg": message };
    error.extend(more);
    doc! { "n": 0, "ok": 1.0, "writeErrors": [error] }.into()
}

fn taken(key: &str, value: impl Into<Bson>) -> Reply {
    let value = value.into();
    let message = format!(
        "E11000 duplicate key error collection: shop.orders index: {key}_1 dup key: {{ {key}: \
         {value} }}"
    );
    let (pattern, value) = (doc! { key: 1 }, doc! { key: value });
    refused_as(
        11000,
        &message,
        doc! { "keyPattern": pattern, "keyValue": value },
    )
}

/// A document has only the keys typed in it. Its id is made by querydo until one is typed.
#[gpui_kit::test]
async fn a_new_row_has_the_keys_typed_in_it(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, TOTAL));
    press(cx, window, "alt-cmd-i");
    frame(cx, window);
    // Past the id, which nobody has to type.
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: string");
    keep(cx, window, "new");
    assert_eq!(number(cx, window, 1), "+1");
    assert_eq!(
        number(cx, window, 2),
        "2",
        "the rows below keep their number"
    );
    let dash = "—";
    assert_eq!(
        texts(cx, window, 1),
        ["auto", "new", dash, dash, dash, dash, dash]
    );
    assert_eq!(bar(cx, window), "1 new document");
    assert_eq!(said(cx, window, "result-rows").unwrap(), "3 documents");

    let text = commands(cx, window);
    assert!(
        text.starts_with("db.orders.insertOne({_id: ObjectId('"),
        "{text}"
    );
    assert!(text.ends_with("'), status: 'new'})"), "{text}");
    review(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "save-explanation"), "1 command on shop-dev.");
    });
    press(cx, window, "enter");
    let notice = save_ended(cx, window).await;
    let done = ": 1 new document. The grid shows what the server stored.";
    assert!(notice.ends_with(done), "{notice}");
    let new = new_orders(&books);
    let id = new[0].get_object_id("_id").unwrap();
    assert_eq!(new, [doc! { "_id": id, "status": "new" }]);
    assert_eq!(books.writes(), ["insert", "commitTransaction"]);
    assert_eq!(text_at(cx, window, 1, ID), id.to_hex(), "the id it has now");
    assert_eq!(number(cx, window, 1), "2", "a saved row is as any other");
    assert_eq!(bar(cx, window), "");
    assert_eq!(said(cx, window, "result-rows").unwrap(), "4 documents");

    // It is edited, and saved, as one that was read.
    type_in(cx, window, (1, STATUS), "paid");
    assert_eq!(bar(cx, window), "1 document changed");
    let text = commands(cx, window);
    let update = format!("db.orders.updateOne(\n  {{_id: ObjectId('{id}'), status: 'new'}}");
    assert!(text.starts_with(&update), "{text}");
    save(cx, window).await;
    assert_eq!(new_orders(&books), [doc! { "_id": id, "status": "paid" }]);
}

#[gpui_kit::test]
async fn an_id_can_be_typed_in_a_new_row_only(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (2, STATUS));
    press(cx, window, "alt-cmd-i");
    keep(cx, window, "new");
    open_cell(cx, window, 3, ID);
    act(cx, window, |window, _| {
        assert!(shows(window, "cell-editor"), "an id can be typed");
    });
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: int");
    keep(cx, window, "7");
    assert_eq!(text_at(cx, window, 3, ID), "7");
    let text = commands(cx, window);
    assert_eq!(text, "db.orders.insertOne({_id: 7, status: 'new'})");
    // Without it, the id is made again.
    choose(cx, window, (3, ID), "menu-revert");
    assert_eq!(text_at(cx, window, 3, ID), "auto");
    press(cx, window, "cmd-z");
    assert_eq!(text_at(cx, window, 3, ID), "7");
    choose(cx, window, (3, ID), "menu-remove-key");
    assert_eq!(text_at(cx, window, 3, ID), "auto");
    type_in(cx, window, (3, ID), "8");
    save(cx, window).await;
    assert_eq!(books.order(8), Some(doc! { "_id": 8, "status": "new" }));
    // From now on it is what finds the document.
    open_cell(cx, window, 3, ID);
    assert_eq!(said(cx, window, "cell-editor"), None);
}

/// Every key but the id is copied, as shown: with the edits, and in the same order.
#[gpui_kit::test]
async fn a_duplicate_has_every_key_but_the_id(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "returned");
    type_in(cx, window, (0, TOTAL), "1.50");
    choose(cx, window, (0, COUPON), "menu-remove-key");
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    let copy = texts(cx, window, 1);
    assert_eq!(copy[..5], ["auto", "returned", "1.50", "1", "—"]);
    assert_eq!(bar(cx, window), "1 new document · 1 document changed");
    save(cx, window).await;
    let (first, copy) = (books.order(1).unwrap(), new_orders(&books));
    let keys: Vec<&str> = copy[0].keys().map(String::as_str).collect();
    let all = ["_id", "status", "total", "number", "address", "items"];
    assert_eq!(keys, all);
    for key in &all[1..] {
        assert_eq!(copy[0].get(key), first.get(key), "{key}");
    }
}

/// Several rows are copied together, each under its own.
#[gpui_kit::test]
async fn the_rows_selected_are_copied_together(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-a");
    frame(cx, window);
    press(cx, window, "cmd-d");
    assert_eq!(bar(cx, window), "3 new documents");
    let numbers: Vec<_> = (0..6).map(|row| number(cx, window, row)).collect();
    assert_eq!(numbers, ["1", "+1", "2", "+2", "3", "+3"]);
    save(cx, window).await;
    let new = new_orders(&books);
    let of = |order: &Document| order.get_i32("number").unwrap();
    assert_eq!(new.iter().map(of).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(!new[2].contains_key("coupon"), "left out where it was");
    assert_eq!(new[1].get("coupon"), Some(&Bson::Null));
}

#[gpui_kit::test]
async fn a_row_to_delete_is_only_marked(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (1, STATUS), "paid");
    select(cx, window, (1, STATUS));
    press(cx, window, "cmd-backspace");
    assert_eq!(number(cx, window, 1), "2, to delete");
    assert_eq!(bar(cx, window), "1 document to delete", "not changed too");
    open_cell(cx, window, 1, NUMBER);
    assert_eq!(said(cx, window, "cell-editor"), None);
    act(cx, window, |window, cx| {
        window.right_click(cell(1, NUMBER), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(label(window, "menu-delete-row"), "Restore Row");
        for off in ["menu-edit-cell", "menu-set-null", "menu-remove-key"] {
            assert_eq!(window.find(off).disabled(), Some(true), "{off}");
        }
    });
    click(cx, window, "menu-delete-row");
    assert_eq!(number(cx, window, 1), "2");
    assert_eq!(text_at(cx, window, 1, STATUS), "paid");
    assert_eq!(bar(cx, window), "1 document changed", "the edit is back");

    // Those picked, by the bar under the grid.
    press(cx, window, "cmd-a");
    frame(cx, window);
    click(cx, window, "selection-delete");
    frame(cx, window);
    assert_eq!(bar(cx, window), "3 documents to delete");
    press(cx, window, "cmd-a");
    frame(cx, window);
    click(cx, window, "selection-restore");
    frame(cx, window);
    assert_eq!(bar(cx, window), "1 document changed");
    assert_eq!(books.writes(), [""; 0]);
}

/// Deletes go first, then changes, then new documents: one that takes the place of one deleted can
/// have its unique values.
#[gpui_kit::test]
async fn one_save_adds_changes_and_deletes(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (2, STATUS));
    press(cx, window, "cmd-d");
    type_in(cx, window, (3, NUMBER), "17");
    type_in(cx, window, (0, STATUS), "sent");
    select(cx, window, (1, STATUS));
    press(cx, window, "cmd-backspace");
    let counts = "1 new document · 1 document changed · 1 document to delete";
    assert_eq!(bar(cx, window), counts);
    let text = commands(cx, window);
    let starts: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("db.orders."))
        .map(|line| line.split('(').next().unwrap())
        .collect();
    assert_eq!(starts, ["deleteOne", "updateOne", "insertOne"], "{text}");
    assert!(text.starts_with("db.orders.deleteOne({_id: 2})"), "{text}");
    review(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "save-explanation"),
            "3 commands on shop-dev, in one transaction: all of them are saved, or none. querydo \
             first reads the 2 documents again; if one changed, nothing is saved."
        );
    });
    press(cx, window, "enter");
    let notice = save_ended(cx, window).await;
    let done = ": 1 new document, 1 document changed, 1 document deleted. The grid shows what \
                the server stored.";
    assert!(notice.ends_with(done), "{notice}");
    let sent = ["delete", "update", "insert", "commitTransaction"];
    assert_eq!(books.writes(), sent);
    assert_eq!(books.order(2), None);
    let numbers: Vec<_> = (0..3).map(|row| number(cx, window, row)).collect();
    assert_eq!(numbers, ["1", "2", "3"], "those left are numbered again");
    assert_eq!(text_at(cx, window, 1, ID), "3");
    assert_eq!(text_at(cx, window, 2, NUMBER), "17");
    assert_eq!(said(cx, window, "result-rows").unwrap(), "3 documents");
    act(cx, window, |window, _| {
        assert!(window.try_find(cell(3, 0)).is_none());
    });
}

/// The server names the key, which the copy has and nobody typed.
#[gpui_kit::test]
async fn a_value_another_document_has_marks_its_cell(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    books.instead("insert", taken("number", 1));
    let text = save(cx, window).await;
    assert_eq!(
        text,
        "Nothing was saved. New row 1: another document already has number: 1 (unique index \
         number_1). Your edits are kept."
    );
    assert_eq!(bar(cx, window), "1 new document");
    let refused = |cx: &mut TestAppContext, col: usize| {
        cx.update_window(window, |_, window, cx| {
            let table = documents(window, cx, |view| view.shown_table().unwrap());
            let grid = table.read(cx).delegate();
            let path = grid.path(col - 1).map(<[String]>::to_vec);
            let row = grid.row_at(1);
            grid.edit.is_refused(row, col - 1, path.as_deref())
        })
        .unwrap()
    };
    assert!(refused(cx, NUMBER));
    assert!(!refused(cx, STATUS) && !refused(cx, ID));
    type_in(cx, window, (1, NUMBER), "4");
    let text = save(cx, window).await;
    assert!(text.starts_with("Saved shop.orders in "), "{text}");
    assert_eq!(new_orders(&books)[0].get("number"), Some(&4.into()));
}

#[gpui_kit::test]
async fn a_key_the_rules_ask_for_is_named(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "alt-cmd-i");
    keep(cx, window, "new");
    let rules = doc! { "errInfo": { "details": {
        "operatorName": "$jsonSchema",
        "schemaRulesNotSatisfied": [{
            "operatorName": "required",
            "specifiedAs": { "required": ["status", "total"] },
            "missingProperties": ["total"],
        }],
    } } };
    let reply = refused_as(121, "Document failed validation", rules);
    books.instead("insert", reply);
    let text = save(cx, window).await;
    assert!(
        text.starts_with("Nothing was saved. New row 1: ") && text.contains("total"),
        "{text}"
    );
    type_in(cx, window, (1, TOTAL), "5");
    save(cx, window).await;
    assert_eq!(new_orders(&books).len(), 1);
}

/// The whole document is compared before it goes: a key nobody looked at may be why it stays.
#[gpui_kit::test]
async fn a_document_that_changed_is_not_deleted(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-backspace");
    books.change(1, "address.zip", Some(9.into()));
    let text = save(cx, window).await;
    assert!(
        text.starts_with("Nothing was saved. Row 1 changed since it was read: address"),
        "{text}"
    );
    assert_eq!(buttons(cx, window), [true, false, true]);
    click(cx, window, "notice-read-again");
    settle(cx, window, "the document again", |window, _| {
        let notice = window.try_find("edit-notice");
        let text = notice.and_then(|notice| notice.label().map(str::to_owned));
        text.is_some_and(|text| text.starts_with("Row 1 is as the server has it now."))
    })
    .await;
    assert!(text_at(cx, window, 0, ADDRESS).contains("9"));
    assert_eq!(number(cx, window, 0), "1, to delete", "the mark stays");
    assert_eq!(bar(cx, window), "1 document to delete");
    let text = save(cx, window).await;
    let done = ": 1 document deleted. The grid shows what the server stored.";
    assert!(text.ends_with(done), "{text}");
    assert_eq!(books.order(1), None);
}

/// Somebody else deleted it first: it is as the user wants it.
#[gpui_kit::test]
async fn a_document_already_gone_counts_as_deleted(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-backspace");
    books.delete(1);
    let text = save(cx, window).await;
    assert!(text.contains(": 1 document deleted."), "{text}");
    assert_eq!(text_at(cx, window, 0, ID), "2");
}

/// The document stays in the grid until the documents are read again, and the line says so.
#[gpui_kit::test]
async fn a_new_document_the_filter_does_not_keep(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    write_filter(cx, window, "{status: 'paid'}");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "1 document").await;
    to_front(cx, window).await;
    press(cx, window, "escape");
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    type_in(cx, window, (1, STATUS), "open");
    let text = save(cx, window).await;
    let outside = ": 1 new document. It does not match the filter, so it leaves the grid at the \
                   next load.";
    assert!(text.ends_with(outside), "{text}");
    assert_eq!(text_at(cx, window, 1, STATUS), "open");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the documents again", |window, cx| {
        !shows(window, "edit-notice") && documents(window, cx, |view| !view.is_running())
    })
    .await;
    assert_eq!(said(cx, window, "result-rows").unwrap(), "1 document");
}

/// A thousand rows can be deleted at once: the history has them as one entry.
#[gpui_kit::test]
async fn the_history_has_one_entry_for_all_that_is_deleted(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    keep_history(cx);
    type_in(cx, window, (0, STATUS), "sent");
    for row in [1, 2] {
        select(cx, window, (row, STATUS));
        press(cx, window, "cmd-backspace");
    }
    save(cx, window).await;
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(10);
    while entries(cx).len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", entries(cx));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
    let found: Vec<_> = entries(cx)
        .into_iter()
        .map(|entry| (entry.sql.unwrap(), entry.row_count))
        .collect();
    assert_eq!(found.len(), 2, "{found:?}");
    let of = |part: &str| found.iter().find(|(text, _)| text.contains(part)).unwrap();
    let (text, rows) = of("deleteOne");
    let deletes = "\ndb.orders.deleteOne({_id: 2})\ndb.orders.deleteOne({_id: 3})";
    assert!(text.ends_with(deletes), "{text}");
    assert_eq!(*rows, Some(2));
    assert_eq!(of("updateOne").1, Some(1));
}

/// Discard takes away what is not saved, and only that.
#[gpui_kit::test]
async fn discard_keeps_the_rows_that_were_saved(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "alt-cmd-i");
    keep(cx, window, "first");
    save(cx, window).await;
    select(cx, window, (1, STATUS));
    press(cx, window, "cmd-d");
    type_in(cx, window, (1, STATUS), "changed");
    select(cx, window, (3, STATUS));
    press(cx, window, "cmd-backspace");
    let counts = "1 new document · 1 document changed · 1 document to delete";
    assert_eq!(bar(cx, window), counts);
    click(cx, window, "discard-edits");
    frame(cx, window);
    assert_eq!(bar(cx, window), "");
    let shown: Vec<_> = (0..4).map(|row| text_at(cx, window, row, STATUS)).collect();
    assert_eq!(shown, ["paid", "first", "sent", "open"]);
    let numbers: Vec<_> = (0..4).map(|row| number(cx, window, row)).collect();
    assert_eq!(numbers, ["1", "2", "3", "4"]);
    // And it can be deleted like the others.
    select(cx, window, (1, STATUS));
    press(cx, window, "cmd-backspace");
    save(cx, window).await;
    assert!(new_orders(&books).is_empty());
    assert_eq!(text_at(cx, window, 1, STATUS), "sent");
}

/// Delete Row takes a new row away, and nothing is left to save.
#[gpui_kit::test]
async fn a_new_row_deleted_is_gone(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    type_in(cx, window, (1, STATUS), "sent");
    select(cx, window, (1, STATUS));
    press(cx, window, "cmd-backspace");
    assert_eq!(bar(cx, window), "");
    assert_eq!(number(cx, window, 1), "2");
    assert_eq!(text_at(cx, window, 1, ID), "2");
    press(cx, window, "cmd-z");
    assert_eq!(bar(cx, window), "", "nothing comes back into no row");
}

/// The panel is the same document, and names it by the number of the grid.
#[gpui_kit::test]
async fn a_new_document_is_edited_in_the_panel_too(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    panel_on(cx, window, 1, "+1").await;
    assert!(
        head(cx, window).starts_with("Row +1 7 keys"),
        "{}",
        head(cx, window)
    );
    let shown = rows(cx, window);
    assert!(shown[0].starts_with("_id auto"), "{shown:?}");
    assert_eq!(edited(cx, window), [""; 0], "every key of it is new");
    open_branch(cx, window, "address");
    type_value(cx, window, "city", "Milan");
    choose_in_tree(cx, window, "city", "menu-add-key");
    type_text(cx, window, "district");
    press(cx, window, "enter");
    type_text(cx, window, "Centro");
    press(cx, window, "enter");
    frame(cx, window);
    let cell = text_at(cx, window, 1, ADDRESS);
    assert_eq!(cell, r#"{"city":"Milan","zip":7,"district":"Centro"}"#);
    assert!(text_at(cx, window, 0, ADDRESS).contains("Hue"));
    type_value(cx, window, "_id", "9");
    assert_eq!(text_at(cx, window, 1, ID), "9");
    save(cx, window).await;
    assert!(
        head(cx, window).starts_with("Row 2 7 keys"),
        "{}",
        head(cx, window)
    );
    let address = doc! { "city": "Milan", "zip": 7, "district": "Centro" };
    let order = books.order(9).unwrap();
    assert_eq!(order.get_document("address").unwrap(), &address);
}

/// The rows after a new one keep their numbers in the panel.
#[gpui_kit::test]
async fn the_panel_names_the_row_as_the_grid_does(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    panel_on(cx, window, 2, "2").await;
    assert_eq!(number(cx, window, 2), "2");
}

/// A column added later shows the key of the new documents too.
#[gpui_kit::test]
async fn a_new_document_shows_in_a_column_added_later(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    type_in(cx, window, (1, STATUS), "copy");
    panel_on(cx, window, 1, "+1").await;
    open_branch(cx, window, "address");
    add(cx, window, "city", "address.city").await;
    let city = place_of(cx, window, "address.city") + 1;
    assert_eq!(text_at(cx, window, 1, city), "Hue");
    assert_eq!(text_at(cx, window, 1, STATUS), "copy");
    type_in(cx, window, (1, city), "Milan");
    save(cx, window).await;
    let address = doc! { "city": "Milan", "zip": 7 };
    let new = new_orders(&books);
    assert_eq!(new[0].get_document("address").unwrap(), &address);
    assert_eq!(text_at(cx, window, 1, city), "Milan");
}

/// With no documents there are no columns to type in but those of the indexes: the keys of the first
/// one go in the panel.
#[gpui_kit::test]
async fn the_first_document_of_a_collection_is_typed_in_the_panel(cx: &mut TestAppContext) {
    let books = Books::open();
    books.holds(Vec::new());
    let of_the_id = doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" };
    books.instead("listIndexes", list("shop.orders", vec![of_the_id]));
    let (window, _saved) = orders_as_empty(cx, &books).await;
    // The keys go to the grid once it is clicked, though it has no cell.
    click(cx, window, "data-empty");
    press(cx, window, "alt-cmd-i");
    cx.run_until_parked();
    frame(cx, window);
    assert_eq!(bar(cx, window), "1 new document");
    assert!(said(cx, window, "document-editor").is_some());
    for text in ["status", "new"] {
        type_text(cx, window, text);
        press(cx, window, "enter");
    }
    frame(cx, window);
    let shown = rows(cx, window);
    assert!(shown[0].starts_with("_id auto"), "{shown:?}");
    assert!(shown[1].starts_with("status new string"), "{shown:?}");
    save(cx, window).await;
    let all = books.orders();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].get_str("status").unwrap(), "new");
}

#[gpui_kit::test]
async fn the_first_document_can_start_with_the_key_of_an_index(cx: &mut TestAppContext) {
    let books = Books::open();
    books.holds(Vec::new());
    let (window, _saved) = orders_as_empty(cx, &books).await;
    // No document has told the type of a key yet.
    let index = |key: &str| (key.to_owned(), "index".to_owned());
    assert_eq!(heads(cx, window)[..2], [index("_id"), index("n")]);
    click(cx, window, "data-empty");
    press(cx, window, "alt-cmd-i");
    frame(cx, window);
    assert!(said(cx, window, "cell-editor").is_some());
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: string");
    keep(cx, window, "one");
    save(cx, window).await;
    assert_eq!(books.orders()[0].get_str("n").unwrap(), "one");
}

async fn orders_as_empty(cx: &mut TestAppContext, books: &Books) -> (AnyWindowHandle, Saved) {
    let (window, saved) = opened(cx, books, WRITABLE, "orders").await;
    appears(cx, window, "data-empty").await;
    to_front(cx, window).await;
    (window, saved)
}

/// The answer of the server got lost: nobody knows whether the new document is there.
#[gpui_kit::test]
async fn a_lost_insert_can_be_asked_about(cx: &mut TestAppContext) {
    for committed in [false, true] {
        let books = Books::open();
        let (window, _saved) = orders(cx, &books).await;
        select(cx, window, (0, STATUS));
        press(cx, window, "cmd-d");
        select(cx, window, (2, STATUS));
        press(cx, window, "cmd-backspace");
        books.dies_at("commitTransaction", committed);
        let text = save(cx, window).await;
        assert!(text.contains("It is not known whether"), "{text}");
        let counts = "1 new document · 1 document to delete";
        assert_eq!(bar(cx, window), counts);
        books.comes_back();
        click(cx, window, "notice-check-again");
        settle(cx, window, "the answer", |window, _| {
            shows(window, "edit-notice") && !shows(window, "notice-check-again")
        })
        .await;
        let left = if committed { "" } else { counts };
        assert_eq!(bar(cx, window), left);
        assert_eq!(new_orders(&books).len(), usize::from(committed));
        assert_eq!(books.order(2).is_none(), committed);
        assert_eq!(text_at(cx, window, 1, ID) == "auto", !committed);
        act(cx, window, |window, _| window.remove_window());
    }
}

#[gpui_kit::test]
async fn deleting_on_production_takes_a_click(cx: &mut TestAppContext) {
    let books = Books::open();
    let [production, ..] = Environment::built_in();
    let setup = Setup {
        environment: Some(production),
        ..WRITABLE
    };
    let (window, _saved) = orders_as(cx, &books, setup, "orders").await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-backspace");
    review(cx, window);
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "save-dialog"), None);
    assert_eq!(books.writes(), [""; 0]);
    review(cx, window);
    click(cx, window, "run-save");
    save_ended(cx, window).await;
    assert_eq!(books.order(1), None);
}

#[gpui_kit::test]
async fn nothing_is_added_or_deleted_where_nothing_can_be_edited(cx: &mut TestAppContext) {
    let books = Books::open();
    let setup = Setup {
        read_only: true,
        ..WRITABLE
    };
    let (window, _saved) = orders_as(cx, &books, setup, "orders").await;
    select(cx, window, (0, STATUS));
    for key in ["alt-cmd-i", "cmd-d", "cmd-backspace"] {
        press(cx, window, key);
        frame(cx, window);
        assert_eq!(bar(cx, window), "", "{key}");
        assert_eq!(number(cx, window, 1), "2", "{key}");
    }
    act(cx, window, |window, cx| {
        window.right_click(cell(0, STATUS), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        for item in ["menu-add-row", "menu-duplicate-row", "menu-delete-row"] {
            assert_eq!(window.find(item).disabled(), Some(true), "{item}");
        }
    });
}

/// The menu of a cell is whole in the smallest window, with two items that say why they are off.
#[gpui_kit::test]
async fn the_menu_of_a_cell_fits_the_smallest_window(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    act(cx, window, |window, cx| {
        window.right_click(cell(2, COUPON), cx);
        window.render_frame(cx);
    });
    at_each_size(cx, window, |window, cx| {
        window.render_frame(cx);
        let room = window.viewport_size();
        for item in ["menu-edit-cell", "menu-add-row", "menu-follow-link"] {
            holds(window, "grid-menu", item);
            let bounds = window.find(item).bounds();
            assert!(
                bounds.top() >= px(0.) && bounds.bottom() <= room.height,
                "{item} at {bounds:?} in {room:?}"
            );
        }
    });
}

/// Copy for the shell, Find and a link take the new documents as the others.
#[gpui_kit::test]
async fn a_new_document_is_copied_and_found(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-d");
    type_in(cx, window, (1, STATUS), "parcel");
    choose(cx, window, (1, STATUS), "menu-copy-notation");
    cx.run_until_parked();
    assert_eq!(clipboard(cx), "'parcel'");
    choose(cx, window, (1, TOTAL), "menu-copy-notation");
    cx.run_until_parked();
    assert_eq!(
        clipboard(cx),
        "NumberDecimal('84.19')",
        "a value copied along"
    );
    act(cx, window, |window, cx| {
        window.right_click(cell(1, ID), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        let item = window.find("menu-follow-link");
        assert_eq!(item.disabled(), Some(true));
        assert_eq!(item.description(), Some("Save the new row first."));
    });
    press(cx, window, "escape");
    press(cx, window, "cmd-f");
    type_text(cx, window, "parcel");
    label_starting(cx, window, "result-find-count", "1 of 1").await;
}

/// The menu of the tree is off over a document marked to delete.
#[gpui_kit::test]
async fn the_panel_of_a_row_to_delete_only_reads(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    panel_of(cx, window, 0).await;
    press(cx, window, "cmd-backspace");
    assert_eq!(bar(cx, window), "1 document to delete");
    tree_menu(cx, window, "status");
    act(cx, window, |window, _| {
        for item in [
            "menu-edit-value",
            "menu-set-null",
            "menu-remove-key",
            "menu-add-key",
        ] {
            assert_eq!(window.find(item).disabled(), Some(true), "{item}");
        }
    });
}

/// With every document loaded gone there is nothing to scroll: the next ones come by themselves.
#[gpui_kit::test]
async fn the_next_documents_come_when_all_loaded_are_deleted(cx: &mut TestAppContext) {
    let books = Books::open();
    let order = |id: i32| doc! { "_id": id, "status": "old" };
    books.holds((1..=250).map(order).collect());
    let (window, _saved) = orders(cx, &books).await;
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-a");
    frame(cx, window);
    press(cx, window, "cmd-backspace");
    assert_eq!(bar(cx, window), "200 documents to delete");
    save(cx, window).await;
    label_starting(cx, window, "result-rows", "50 documents").await;
    assert_eq!(text_at(cx, window, 0, ID), "201");
}

/// Not that the collection has none, when a filter is on.
#[gpui_kit::test]
async fn deleting_all_that_match_leaves_none_that_match(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    write_filter(cx, window, "{status: 'paid'}");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "1 document").await;
    to_front(cx, window).await;
    press(cx, window, "escape");
    select(cx, window, (0, STATUS));
    press(cx, window, "cmd-backspace");
    save(cx, window).await;
    let text = said(cx, window, "data-empty").unwrap();
    assert_eq!(text, "No documents match this filter.");
}

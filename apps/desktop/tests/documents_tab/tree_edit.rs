//! Editing in the tree of the panel: values no cell shows, keys added and removed, and the grid
//! and the panel as two views of one document.

use super::columns::{open_branch, panel_of, row_of, tree_menu};
use super::edit::{
    ADDRESS, Books, COUPON, ITEMS, STATUS, Setup, WRITABLE, frame, open_cell, orders, orders_as,
    retype, text_at, type_in,
};
use super::filter::said;
use super::save::save;
use super::*;

/// The panel with the first order, its `address`, its `items` and the first of these open.
async fn order_open(cx: &mut TestAppContext, books: &Books) -> (AnyWindowHandle, Saved) {
    let (window, saved) = orders(cx, books).await;
    panel_of(cx, window, 0).await;
    for branch in ["address", "items", "0"] {
        open_branch(cx, window, branch);
    }
    (window, saved)
}

pub fn rows(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.run_until_parked();
    let rows = cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        document(window, cx)
    });
    rows.unwrap()
}

/// The rows with an edit.
pub fn edited(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let rows = rows(cx, window).into_iter();
    let marks = [", changed", ", added", ", removed"];
    rows.map(|row| row.trim().to_owned())
        .filter(|row| marks.iter().any(|mark| row.ends_with(mark)))
        .collect()
}

pub fn head(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.run_until_parked();
    said(cx, window, "value-head").unwrap()
}

/// A double-click on the row that starts so.
pub fn open_value(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) {
    cx.run_until_parked();
    let row = row_of(cx, window, start);
    press_row(cx, window, row);
    act(cx, window, |window, cx| {
        window.double_click(("document-row", row), cx);
        window.render_frame(cx);
    });
    frame(cx, window);
}

pub fn type_value(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str, text: &str) {
    open_value(cx, window, start);
    retype(cx, window, text);
    press(cx, window, "enter");
    frame(cx, window);
    cx.run_until_parked();
}

pub fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str, item: &'static str) {
    cx.run_until_parked();
    tree_menu(cx, window, start);
    click(cx, window, item);
    frame(cx, window);
    cx.run_until_parked();
}

pub fn type_text(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| {
        window.input(text, cx);
        window.render_frame(cx);
    });
}

/// Which of Edit Value, Set to NULL, Remove Key, Add Key and Revert are on.
fn on(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    tree_menu(cx, window, start);
    let on = cx.update_window(window, |_, window, _| {
        let items = [
            ("menu-edit-value", 'E'),
            ("menu-set-null", 'N'),
            ("menu-remove-key", 'X'),
            ("menu-add-key", 'A'),
            ("menu-revert", 'R'),
        ];
        let on = items
            .iter()
            .filter(|(item, _)| window.find(*item).disabled() != Some(true));
        on.map(|(_, letter)| *letter).collect()
    });
    press(cx, window, "escape");
    on.unwrap()
}

pub fn commands(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    press(cx, window, "cmd-s");
    frame(cx, window);
    let commands = said(cx, window, "save-commands").expect("the commands");
    press(cx, window, "escape");
    frame(cx, window);
    commands
}

#[gpui_kit::test]
async fn a_value_inside_an_array_is_edited_and_saved(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    assert!(head(cx, window).starts_with("Row 1 7 keys"));
    open_value(cx, window, "quantity");
    assert_eq!(said(cx, window, "document-editor").unwrap(), "quantity");
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: int");
    assert_eq!(said(cx, window, "edit-bar"), None, "nothing is typed yet");
    retype(cx, window, "6");
    press(cx, window, "enter");
    frame(cx, window);
    assert_eq!(said(cx, window, "document-editor"), None);
    assert_eq!(edited(cx, window), ["quantity 6 int, changed"]);
    assert_eq!(head(cx, window), "Row 1 1 change");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
    let cell = text_at(cx, window, 0, ITEMS);
    assert!(cell.starts_with(r#"[{"sku":"S1","quantity":6}"#), "{cell}");

    let text = commands(cx, window);
    assert!(text.contains("{$set: {'items.0.quantity': 6}}"), "{text}");
    let notice = save(cx, window).await;
    assert!(notice.contains("1 document changed"), "{notice}");
    let quantity = |id| {
        let items = books.order(id).unwrap().get_array("items").unwrap().clone();
        items[0].as_document().unwrap().get_i32("quantity").unwrap()
    };
    assert_eq!(quantity(1), 6);
    assert_eq!(edited(cx, window), [""; 0]);
    assert!(head(cx, window).starts_with("Row 1 7 keys"));
    let shown = rows(cx, window);
    assert!(
        shown.contains(&"    quantity 6 int".to_owned()),
        "{shown:?}"
    );
}

/// Two values changed, a key added and one removed are one command with these four only.
#[gpui_kit::test]
async fn the_command_has_only_the_keys_that_changed(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    type_value(cx, window, "city", "Milan");
    choose(cx, window, "city", "menu-add-key");
    type_text(cx, window, "district");
    press(cx, window, "enter");
    type_text(cx, window, "Centro");
    press(cx, window, "enter");
    frame(cx, window);
    type_value(cx, window, "quantity", "6");
    choose(cx, window, "coupon", "menu-remove-key");

    let shown = rows(cx, window);
    let of = |start: &str| {
        let row = shown.iter().position(|row| row.trim().starts_with(start));
        row.unwrap_or_else(|| panic!("no {start} in {shown:?}"))
    };
    assert_eq!(shown[of("coupon")], "coupon WELCOME string, removed");
    assert!(of("coupon") < of("- address"), "where it was");
    assert_eq!(
        shown[of("city")],
        "  city Milan string, changed",
        "{shown:#?}"
    );
    assert_eq!(shown[of("zip")], "  zip 7 int");
    assert_eq!(
        shown[of("zip") + 1],
        "  district Centro string, added",
        "last in its object, where the server puts it"
    );
    assert_eq!(head(cx, window), "Row 1 4 changes");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
    assert_eq!(text_at(cx, window, 0, COUPON), "—");

    let text = commands(cx, window);
    for part in [
        "'address.city': 'Milan'",
        "'address.district': 'Centro'",
        "'items.0.quantity': 6",
        "$unset: {coupon: ''}",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert!(!text.contains("zip"), "{text}");
    save(cx, window).await;
    let order = books.order(1).unwrap();
    let address = doc! { "city": "Milan", "zip": 7, "district": "Centro" };
    assert_eq!(order.get_document("address").unwrap(), &address);
    assert!(!order.contains_key("coupon"));
}

/// What is typed in one of the two shows in the other.
#[gpui_kit::test]
async fn the_grid_and_the_tree_are_one(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    type_value(cx, window, "city", "Milan");
    let cell = text_at(cx, window, 0, ADDRESS);
    assert_eq!(cell, r#"{"city":"Milan","zip":7}"#);
    type_in(cx, window, (0, STATUS), "sent");
    pick_row(cx, window, 0).await;
    assert_eq!(
        edited(cx, window),
        ["status sent string, changed", "city Milan string, changed"]
    );
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");

    // The next document has none of them, and the branches stay open.
    pick_row(cx, window, 1).await;
    assert_eq!(edited(cx, window), [""; 0]);
    let shown = rows(cx, window);
    assert!(
        shown.contains(&"  city Turin string".to_owned()),
        "{shown:?}"
    );
    pick_row(cx, window, 0).await;
    click(cx, window, "discard-edits");
    pick_row(cx, window, 0).await;
    assert_eq!(edited(cx, window), [""; 0]);
}

#[gpui_kit::test]
async fn the_menu_says_what_a_row_takes(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    assert_eq!(on(cx, window, "_id"), "A", "a key can come after it");
    assert_eq!(on(cx, window, "status"), "ENXA");
    assert_eq!(on(cx, window, "address"), "ENXA");
    assert_eq!(on(cx, window, "quantity"), "ENXA");
    assert_eq!(on(cx, window, "0"), "ENA", "an item stays in its array");
    tree_menu(cx, window, "0");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "menu-add-key"), "Add Key");
        let why = "To add or remove an element, edit the whole array.";
        assert_eq!(window.find("menu-remove-key").description(), Some(why));
        assert_eq!(label(window, "menu-revert"), "Revert");
    });
    press(cx, window, "escape");

    choose(cx, window, "zip", "menu-remove-key");
    assert_eq!(on(cx, window, "zip"), "AR", "only back, or a key after it");
    assert_eq!(on(cx, window, "address"), "ENXAR", "with all in it");
    assert_eq!(on(cx, window, "city"), "ENXA");
    // What was read is there to copy.
    choose(cx, window, "zip", "menu-copy-notation");
    assert_eq!(clipboard(cx), "7");
    choose(cx, window, "zip", "menu-revert");
    assert_eq!(edited(cx, window), [""; 0]);
    assert_eq!(said(cx, window, "edit-bar"), None);
}

#[gpui_kit::test]
async fn null_and_no_key_are_two_things_in_the_tree_too(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    choose(cx, window, "zip", "menu-set-null");
    assert_eq!(edited(cx, window), ["zip NULL null, changed"]);
    choose(cx, window, "zip", "menu-remove-key");
    assert_eq!(edited(cx, window), ["zip 7 int, removed"], "as it was read");
    choose(cx, window, "quantity", "menu-set-null");
    let text = commands(cx, window);
    assert!(text.contains("'items.0.quantity': null"), "{text}");
    assert!(text.contains("$unset: {'address.zip': ''}"), "{text}");

    // Back one by one, with the document still in the panel.
    press(cx, window, "cmd-z");
    assert_eq!(edited(cx, window), ["zip 7 int, removed"]);
    press(cx, window, "cmd-z");
    assert_eq!(edited(cx, window), ["zip NULL null, changed"]);
    press(cx, window, "cmd-z");
    assert_eq!(edited(cx, window), [""; 0]);
    assert!(head(cx, window).starts_with("Row 1 7 keys"));

    // A NULL typed over takes the kind the other documents have there.
    choose(cx, window, "zip", "menu-set-null");
    open_value(cx, window, "zip");
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: int");
    press(cx, window, "enter");
    assert_eq!(
        edited(cx, window),
        ["zip NULL null, changed"],
        "nothing typed is no empty text"
    );
}

#[gpui_kit::test]
async fn a_new_key_needs_a_name_that_is_free(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    let before = rows(cx, window);
    choose(cx, window, "city", "menu-add-key");
    act(cx, window, |window, _| {
        let row = |ix: usize| window.find(("document-row", ix)).bounds();
        let editor = window.find("document-editor").bounds();
        let city = before.iter().position(|row| row.starts_with("  city"));
        let city = city.unwrap();
        assert_eq!(editor.top(), row(city).bottom(), "after the key it was for");
        assert_eq!(editor.bottom(), row(city + 1).top());
    });
    // Left with nothing typed, there is no key.
    press(cx, window, "enter");
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "document-editor"), None);
    assert_eq!(rows(cx, window), before);

    choose(cx, window, "city", "menu-add-key");
    press(cx, window, "tab");
    type_text(cx, window, "Centro");
    for (name, why) in [
        ("", "Type a name for the key."),
        ("zip", "There is a key zip in this object already."),
        (
            "a.b",
            "The key a.b has a dot in its name. querydo can't edit it yet.",
        ),
        (
            "$set",
            "The name of the key $set starts with $. querydo can't edit it yet.",
        ),
    ] {
        press(cx, window, "shift-tab");
        press(cx, window, "cmd-a");
        press(cx, window, "backspace");
        if !name.is_empty() {
            type_text(cx, window, name);
        }
        press(cx, window, "enter");
        press(cx, window, "enter");
        assert_eq!(said(cx, window, "cell-problem").as_deref(), Some(why));
        assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
        // The name takes the keys, as it is what has to be another.
        press(cx, window, "tab");
    }
    press(cx, window, "shift-tab");
    press(cx, window, "cmd-a");
    type_text(cx, window, "zip");
    press(cx, window, "tab");
    press(cx, window, "enter");
    press(cx, window, "cmd-a");
    type_text(cx, window, "district");
    press(cx, window, "tab");
    press(cx, window, "enter");
    frame(cx, window);
    cx.run_until_parked();
    assert_eq!(edited(cx, window), ["district Centro string, added"]);
    press(cx, window, "cmd-z");
    choose(cx, window, "city", "menu-add-key");
    type_text(cx, window, "zip");
    press(cx, window, "escape");
    frame(cx, window);
    assert_eq!(said(cx, window, "document-editor"), None);
    assert_eq!(rows(cx, window), before);
    assert_eq!(said(cx, window, "edit-bar"), None);
}

/// Made ready again takes a while for a long document: the tree stays meanwhile, and so does what
/// is typed in it.
#[gpui_kit::test]
async fn the_tree_stays_while_the_edited_one_is_made_ready(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    type_value(cx, window, "city", "Milan");
    let quantity = row_of(cx, window, "quantity");
    act(cx, window, |window, cx| {
        window.double_click(("document-row", quantity), cx);
        window.render_frame(cx);
    });
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(said(cx, window, "value-waiting"), None);
    assert_eq!(said(cx, window, "document-editor").unwrap(), "quantity");
    type_text(cx, window, "6");
    press(cx, window, "enter");
    assert_eq!(
        edited(cx, window),
        ["city Milan string, changed", "quantity 6 int, changed"]
    );
}

/// A text that is no value of its kind keeps its editor, whatever is asked next.
#[gpui_kit::test]
async fn a_wrong_text_keeps_the_panel_with_its_document(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    open_value(cx, window, "quantity");
    retype(cx, window, "two");
    press(cx, window, "enter");
    let why = said(cx, window, "cell-problem").expect("why it can't be kept");
    assert!(why.starts_with("two "), "{why}");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");

    let held = |cx: &mut TestAppContext, what: &str| {
        cx.run_until_parked();
        assert!(head(cx, window).starts_with("Row 1 "), "{what}");
        let editor = said(cx, window, "document-editor");
        assert_eq!(editor.as_deref(), Some("quantity"), "{what}");
        assert!(said(cx, window, "cell-problem").is_some(), "{what}");
    };
    // The save, from the field and from the bar.
    press(cx, window, "cmd-s");
    held(cx, "a save");
    assert_eq!(said(cx, window, "save-dialog"), None);
    click(cx, window, "review-edits");
    held(cx, "the bar");
    assert_eq!(said(cx, window, "save-dialog"), None);
    // Another row of the tree, another document, a cell, another form, and no panel.
    let city = row_of(cx, window, "city");
    press_row(cx, window, city);
    held(cx, "a row of the tree");
    act(cx, window, |window, cx| {
        window.click(cell(1, 0), cx);
        window.render_frame(cx);
    });
    held(cx, "another document");
    open_cell(cx, window, 1, STATUS);
    held(cx, "a cell");
    assert_eq!(said(cx, window, "cell-editor"), None);
    click(cx, window, "value-view-json");
    held(cx, "the JSON");
    click(cx, window, "value-close");
    held(cx, "the panel closes");
    // The keys are still in the field.
    retype(cx, window, "2");
    assert_eq!(said(cx, window, "cell-problem"), None);
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "document-editor"), None);
    assert_eq!(said(cx, window, "edit-bar"), None);
    pick_row(cx, window, 1).await;
}

#[gpui_kit::test]
async fn the_keys_go_from_value_to_value(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    let zip = row_of(cx, window, "zip");
    press_row(cx, window, zip);
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "document-editor").unwrap(), "zip");
    retype(cx, window, "9");
    // Past the array and its item, which have no text of one line.
    press(cx, window, "tab");
    assert_eq!(said(cx, window, "document-editor").unwrap(), "sku");
    retype(cx, window, "S9");
    press(cx, window, "tab");
    assert_eq!(said(cx, window, "document-editor").unwrap(), "quantity");
    press(cx, window, "shift-tab");
    press(cx, window, "shift-tab");
    press(cx, window, "shift-tab");
    assert_eq!(said(cx, window, "document-editor").unwrap(), "city");
    press(cx, window, "alt-down");
    assert!(said(cx, window, "cell-kinds").is_some());
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "document-editor").unwrap(), "city");
    // A save from the field takes what is typed in it.
    retype(cx, window, "Hue 2");
    let text = commands(cx, window);
    for part in [
        "'address.zip': 9",
        "'items.0.sku': 'S9'",
        "'address.city': 'Hue 2'",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    // The last value of the tree has no next one.
    choose(cx, window, "0", "menu-edit-value");
    press(cx, window, "escape");
    open_value(cx, window, "quantity");
    press(cx, window, "tab");
    assert_eq!(said(cx, window, "document-editor"), None);
}

/// An object or an array is typed as a whole in the large editor under its row.
#[gpui_kit::test]
async fn an_object_of_the_tree_opens_on_lines(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    choose(cx, window, "0", "menu-edit-value");
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: object");
    assert_eq!(said(cx, window, "document-editor").unwrap(), "0");
    act(cx, window, |window, _| {
        fits(window, "cell-area", &["area-cancel", "area-apply"]);
    });
    retype(cx, window, "{sku: 'S1', size: {w: 3}}");
    press(cx, window, "cmd-enter");
    frame(cx, window);
    let changed = edited(cx, window);
    assert_eq!(
        changed,
        [
            "- 0 object, changed",
            "quantity 2 int, removed",
            r#"+ size {"w":3} object, added"#,
        ]
    );
    let text = commands(cx, window);
    assert!(
        text.contains("'items.0': {sku: 'S1', size: {w: 3}}"),
        "{text}"
    );
    // The whole item goes back, with what is in it.
    choose(cx, window, "0", "menu-revert");
    assert_eq!(edited(cx, window), [""; 0]);

    // A break makes a text of one line one of two.
    open_value(cx, window, "city");
    press(cx, window, "end");
    press(cx, window, "shift-enter");
    type_text(cx, window, "Vietnam");
    press(cx, window, "cmd-enter");
    frame(cx, window);
    assert_eq!(edited(cx, window), ["city Hue… string, changed"]);
}

/// Add Key of an item puts the key in it, and it opens for that.
#[gpui_kit::test]
async fn a_key_goes_into_an_item(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    choose(cx, window, "1 {", "menu-add-key");
    type_text(cx, window, "gift");
    press(cx, window, "tab");
    press(cx, window, "alt-down");
    for _ in 0..5 {
        press(cx, window, "down");
    }
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: bool");
    type_text(cx, window, "true");
    press(cx, window, "enter");
    frame(cx, window);
    assert_eq!(edited(cx, window), ["gift true bool, added"]);
    // The kind of the key in the other documents comes with its name, unless one was chosen.
    pick_row(cx, window, 2).await;
    choose(cx, window, "status", "menu-add-key");
    type_text(cx, window, "address");
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: object");
    press(cx, window, "escape");
    let text = commands(cx, window);
    assert!(text.contains("{$set: {'items.1.gift': true}}"), "{text}");
    save(cx, window).await;
    let items = books.order(1).unwrap().get_array("items").unwrap().clone();
    let item = doc! { "sku": "S2", "quantity": 1, "gift": true };
    assert_eq!(items[1].as_document().unwrap(), &item);
}

#[gpui_kit::test]
async fn a_tree_that_only_reads_says_why(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    open_value(cx, window, "_id");
    assert_eq!(said(cx, window, "document-editor"), None);
    let why = said(cx, window, "edit-warning").expect("why it can't be edited");
    assert!(why.contains("_id"), "{why}");

    let setup = Setup {
        read_only: true,
        ..WRITABLE
    };
    let (window, _saved) = orders_as(cx, &books, setup, "orders").await;
    panel_of(cx, window, 0).await;
    assert_eq!(on(cx, window, "status"), "");
    open_value(cx, window, "status");
    assert_eq!(said(cx, window, "document-editor"), None);
    act(cx, window, |window, _| {
        assert!(label(window, "edit-state").starts_with("Read-only"));
    });
}

/// The text not yet a value waits in its tab: the panel comes back to it, with the way to it open.
#[gpui_kit::test]
async fn what_is_typed_waits_for_its_tab(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    open_value(cx, window, "quantity");
    retype(cx, window, "two");
    press(cx, window, "cmd-t");
    frame(cx, window);
    assert_eq!(said(cx, window, "document-editor"), None);
    act(cx, window, |window, cx| {
        show_tab(window, "orders", cx);
        window.render_frame(cx);
    });
    cx.run_until_parked();
    assert_eq!(said(cx, window, "document-editor").unwrap(), "quantity");
    assert!(said(cx, window, "cell-problem").is_some());
    // Closing the tab asks, as with every edit not saved.
    press(cx, window, "cmd-w");
    frame(cx, window);
    assert!(said(cx, window, "unsaved-dialog").is_some());
}

/// The editor and its reason stay inside a low window, in the narrowest panel.
#[gpui_kit::test]
async fn the_editor_fits_a_narrow_panel(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    choose(cx, window, "zip", "menu-add-key");
    press(cx, window, "tab");
    type_text(cx, window, "x");
    press(cx, window, "enter");
    act(cx, window, |window, _| {
        assert!(shows(window, "cell-problem"));
    });
    at_each_size(cx, window, |window, cx| {
        // A save that can't go brings the editor back into view.
        keys(window, &["cmd-s"], cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let panel = window.find("value-panel-area").bounds();
        let inside = |id: &'static str| window.find(id).bounds();
        for id in ["tree-name", "tree-value", "cell-kind", "value-copy"] {
            let bounds = inside(id);
            assert!(
                bounds.right() <= panel.right(),
                "{id}: {bounds:?} in {panel:?}"
            );
        }
        assert!(inside("tree-value").size.width >= px(70.), "room to type");
        assert!(inside("tree-name").right() <= inside("tree-value").left());
        let all = window.viewport_size();
        let problem = inside("cell-problem");
        assert!(problem.right() <= all.width && problem.bottom() <= all.height);
    });
}

/// Another program changed the same value of the array: the save stops, and Read Again keeps what
/// was typed over the value of now.
#[gpui_kit::test]
async fn a_value_changed_by_others_is_read_again(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = order_open(cx, &books).await;
    type_value(cx, window, "quantity", "6");
    books.change(1, "items.0.quantity", Some(4.into()));
    let notice = save(cx, window).await;
    assert!(notice.contains("changed"), "{notice}");
    assert_eq!(edited(cx, window), ["quantity 6 int, changed"]);
    click(cx, window, "notice-read-again");
    settle(cx, window, "the document read again", |window, cx| {
        documents(window, cx, |view| view.takes_edits())
    })
    .await;
    assert_eq!(edited(cx, window), ["quantity 6 int, changed"]);
    let row = row_of(cx, window, "quantity");
    act(cx, window, |window, cx| {
        window.hover(("document-row", row), cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx, window, "the two values", |window, _| {
        let tip = window.try_find("changed-tip");
        let said = "Someone changed this from 2 to 4. Yours: 6.";
        tip.is_some_and(|tip| tip.label() == Some(said))
    })
    .await;
    choose(cx, window, "quantity", "menu-revert");
    let shown = rows(cx, window);
    assert!(
        shown.contains(&"    quantity 4 int".to_owned()),
        "{shown:?}"
    );
}

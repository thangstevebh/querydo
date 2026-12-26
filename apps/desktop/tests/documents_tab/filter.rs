//! The filter of a collection of documents.

use bson::oid::ObjectId;
use gpui_kit::component::input::EditorState;
use gpui_kit::{ClipboardItem, ElementId, Entity};
use qd_desktop::document_filter::Op;

use super::*;

pub const ANN: &str = "650000000000000000000001";
const BOB: &str = "650000000000000000000002";

/// Orders whose keys hold what Filter… tells apart: ids, text, numbers, a date, and `code` with
/// numbers and text.
pub fn sales() -> Vec<Document> {
    let id = |hex: &str| ObjectId::parse_str(hex).unwrap();
    let day = |millis| bson::DateTime::from_millis(millis);
    vec![
        doc! {
            "_id": 1, "customer_id": id(ANN), "status": "paid", "total": 84.5, "gift": true,
            "placed_at": day(1_700_000_000_000), "coupon": "WELCOME", "code": 5,
            "address": { "city": "Hue" },
        },
        doc! {
            "_id": 2, "customer_id": id(BOB), "status": "open", "total": 400.0, "gift": false,
            "placed_at": day(1_710_000_000_000), "coupon": Bson::Null, "code": "5",
            "address": { "city": "Turin" },
        },
        doc! {
            "_id": 3, "customer_id": id(ANN), "status": "paid", "total": 12.0, "gift": false,
            "placed_at": day(1_720_000_000_000), "code": "A7", "address": { "city": "Hue" },
        },
    ]
}

/// The tab of `name` in a window in front: the field opens and closes with the focus, which comes
/// and goes only there.
pub async fn front_tab(
    cx: &mut TestAppContext,
    server: &Server,
    name: &str,
) -> (AnyWindowHandle, Saved) {
    let (window, saved) = tab_of(cx, server, name).await;
    to_front(cx, window).await;
    (window, saved)
}

pub async fn to_front(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, _| window.activate_window());
    pause(cx).await;
}

/// What the server makes of a find on `sales`: as a real one, it finds nothing for an id compared
/// with text, names an operator it does not know, and cannot sort by `code` and `gift` at once.
pub fn find_sales(find: &Document) -> Reply {
    let of = |key: &str| find.get_document(key).cloned().unwrap_or_default();
    let (filter, sort) = (of("filter"), of("sort"));
    if filter.to_string().contains("$gtt") {
        return refused(2, "BadValue", "unknown operator: $gtt");
    }
    if sort.contains_key("code") && sort.contains_key("gift") {
        let why = "Executor error during find command :: caused by :: cannot sort with keys that \
                   are parallel arrays";
        return refused(2, "BadValue", why);
    }
    let mut found = match filter.get("customer_id") {
        Some(Bson::String(_)) => Vec::new(),
        Some(Bson::ObjectId(id)) => {
            let of = |sale: &Document| sale.get("customer_id") == Some(&Bson::ObjectId(*id));
            sales().into_iter().filter(of).collect()
        }
        _ => sales(),
    };
    if let Some((key, way)) = sort.iter().next() {
        let value = |sale: &Document| match key.split_once('.') {
            Some((outer, key)) => sale.get_document(outer).unwrap().get(key).cloned(),
            None => sale.get(key).cloned(),
        };
        let text = |sale: &Document| match value(sale) {
            Some(Bson::Double(number)) => format!("{number:09.2}"),
            other => format!("{other:?}"),
        };
        found.sort_by_key(text);
        if *way == Bson::Int32(-1) {
            found.reverse();
        }
    }
    list("shop.sales", found)
}

/// The filter of each read, in the order they came; none for a read of everything.
pub fn filters(server: &Server) -> Vec<Option<Document>> {
    let seen = server.fake.seen();
    only_reads(&seen);
    let finds = seen.iter().filter(|seen| seen.name() == "find");
    finds
        .map(|seen| seen.command.get_document("filter").ok().cloned())
        .map(|filter| filter.filter(|filter| !filter.is_empty()))
        .collect()
}

pub fn last_filter(server: &Server) -> Document {
    filters(server).pop().expect("a read").expect("a filter")
}

fn field(cx: &mut TestAppContext, window: AnyWindowHandle) -> Entity<EditorState> {
    cx.update_window(window, |_, window, cx| {
        documents(window, cx, |view| view.filter_text().editor.clone())
    })
    .unwrap()
}

pub fn text(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let field = field(cx, window);
    cx.update(|cx| field.read(cx).value().to_string())
}

/// Opens the field and puts `marked` in it with the caret at `|`, as a paste would.
pub fn write(cx: &mut TestAppContext, window: AnyWindowHandle, marked: &str) {
    click(cx, window, "documents-filter");
    let field = field(cx, window);
    let caret = marked.find('|');
    let put = marked.replacen('|', "", 1);
    act(cx, window, move |window, cx| {
        field.update(cx, |editor, cx| {
            let all = 0..editor.value().len();
            editor.set_selected_range(all, cx);
            editor.replace(put, window, cx);
            if let Some(caret) = caret {
                editor.set_selected_range(caret..caret, cx);
            }
        });
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "documents-filter-box"));
        assert!(!shows(window, "suggest-menu"), "text put in opens nothing");
    });
}

pub fn typed(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| type_text(window, text, cx));
}

/// Writes the filter, sends it, and waits for its read to end.
pub async fn send(cx: &mut TestAppContext, window: AnyWindowHandle, server: &Server, filter: &str) {
    let reads = filters(server).len();
    write(cx, window, filter);
    press(cx, window, "cmd-enter");
    read_after(cx, window, server, reads).await;
}

pub async fn read_after(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    server: &Server,
    reads: usize,
) {
    settle(cx, window, "the read", |window, cx| {
        filters(server).len() == reads + 1 && documents(window, cx, |view| !view.is_running())
    })
    .await;
}

pub fn said(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> Option<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        shows(window, id).then(|| label(window, id))
    })
    .unwrap()
}

pub async fn appears(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

/// Filter… of the column's menu.
pub fn open_box(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize) {
    act(cx, window, |window, cx| {
        window.right_click(("column-head", col), cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-filter");
    act(cx, window, |window, _| {
        assert!(shows(window, "document-filter-box"))
    });
}

/// Chooses a comparison of the box by its name.
fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    click(cx, window, "document-filter-op");
    act(cx, window, |window, cx| {
        let row = |ix: usize| ElementId::from(("document-filter-op-item", ix));
        let ix = (0usize..)
            .map_while(|ix| window.try_find(row(ix)))
            .position(|item| item.label() == Some(name));
        window.click(row(ix.unwrap_or_else(|| panic!("no {name}"))), cx);
        window.render_frame(cx);
    });
}

fn comparisons(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    click(cx, window, "document-filter-op");
    let names = cx
        .update_window(window, |_, window, _| {
            (0usize..)
                .map_while(|ix| window.try_find(("document-filter-op-item", ix)))
                .map(|item| item.label().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap();
    press(cx, window, "escape");
    names
}

/// The filter goes to the server as it says, and the number of what it keeps comes when asked for:
/// the one the server keeps is of the whole collection.
#[gpui_kit::test]
async fn a_filter_is_sent_and_its_documents_counted_when_asked(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = front_tab(cx, &server, "orders").await;
    label_starting(cx, window, "result-rows", "200 of about 1,200").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "documents-filter"), "FILTER");
        assert!(!shows(window, "documents-count"), "the number is there");
    });
    send(cx, window, &server, "{ n: { $gte: 5 } }").await;
    assert_eq!(last_filter(&server), doc! { "n": { "$gte": 5 } });
    label_starting(
        cx,
        window,
        "result-rows",
        "200 documents loaded · scroll for more",
    )
    .await;
    pause(cx).await;
    assert_eq!(server.count("count"), 1, "only of the whole collection");
    assert_eq!(server.count("aggregate"), 0, "not counted on its own");
    press(cx, window, "escape");
    click(cx, window, "documents-count");
    label_starting(
        cx,
        window,
        "result-rows",
        "200 of 1,200 documents loaded · scroll for more",
    )
    .await;
    let counted = server.fake.last();
    assert_eq!(
        counted.get_array("pipeline").unwrap()[0],
        Bson::Document(doc! { "$match": { "n": { "$gte": 5 } } })
    );
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-count"))
    });
    // The read left open goes on.
    scroll_down(cx, window);
    settle(cx, window, "more documents", |window, _| {
        !label(window, "result-rows").starts_with("200 ")
    })
    .await;
    // Another filter, another number.
    send(cx, window, &server, "{n: {$gte: 6}}").await;
    label_starting(cx, window, "result-rows", "200 documents loaded").await;
    act(cx, window, |window, _| {
        assert!(shows(window, "documents-count"))
    });
    // Without one, the number the server keeps is back.
    send(cx, window, &server, "").await;
    label_starting(cx, window, "result-rows", "200 of about 1,200").await;
    assert_eq!(filters(&server).pop(), Some(None));
}

/// A key goes in with what its values need around them, the caret where the value goes.
#[gpui_kit::test]
async fn the_field_suggests_the_keys_of_the_documents(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    click(cx, window, "documents-filter");
    typed(cx, window, "{");
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"), "no word is typed yet")
    });
    typed(cx, window, "cus");
    act(cx, window, |window, _| {
        assert_eq!(suggestions(window), ["customer_id"]);
        let row = window.find(suggestion(0));
        assert_eq!(row.description(), Some("objectId · index"));
        assert_eq!(label(window, "suggest-footer"), "customer_id: ObjectId('')");
    });
    press(cx, window, "enter");
    assert_eq!(text(cx, window), "{customer_id: ObjectId('')}");
    typed(cx, window, ANN);
    let reads = filters(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    let ann = ObjectId::parse_str(ANN).unwrap();
    assert_eq!(last_filter(&server), doc! { "customer_id": ann });
    label_starting(cx, window, "result-rows", "2 documents").await;

    // A quote opens the menu too, with the keys inside others.
    write(cx, window, "{|}");
    typed(cx, window, "'");
    act(cx, window, |window, _| {
        let offered = suggestions(window);
        assert_eq!(offered[..3], ["_id", "customer_id", "status"]);
    });
    typed(cx, window, "city");
    act(cx, window, |window, _| {
        assert_eq!(suggestions(window), ["address.city"])
    });
    press(cx, window, "tab");
    assert_eq!(text(cx, window), "{'address.city': ''}");
    typed(cx, window, "Hue");
    assert_eq!(text(cx, window), "{'address.city': 'Hue'}");
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"), "a value is not a key")
    });

    // Escape closes the menu, then the box.
    write(cx, window, "{|}");
    typed(cx, window, "st");
    press(cx, window, "escape");
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"));
        assert!(shows(window, "documents-filter-box"));
    });
    press(cx, window, "escape");
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-filter-box"))
    });
}

/// Before any document is read, the field has no key to suggest, and says why when asked.
#[gpui_kit::test]
async fn the_keys_wait_for_the_first_documents(cx: &mut TestAppContext) {
    let server = Server::start(3);
    server.set(REFUSES);
    let (window, _saved) = tree(cx, &server).await;
    open_shop(cx, window, "orders");
    appears(cx, window, "collection-problem").await;
    to_front(cx, window).await;
    write(cx, window, "{|}");
    typed(cx, window, "n");
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"))
    });
    press(cx, window, "cmd-i");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "suggest-footer"),
            "The keys are known once documents are read."
        )
    });
}

/// What cannot be read is marked where it is, once the typing stops, and never sent.
#[gpui_kit::test]
async fn text_that_cannot_be_read_is_not_sent(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let reads = filters(&server).len();
    write(cx, window, "{status: paid}");
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-filter-problem"), "still typing")
    });
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
    let wrong = "paid is not a value. Put text in quotes: 'paid'.";
    assert_eq!(
        said(cx, window, "documents-filter-problem").as_deref(),
        Some(wrong)
    );
    assert_eq!(
        said(cx, window, "documents-filter-box-problem").as_deref(),
        Some(wrong)
    );
    press(cx, window, "cmd-enter");
    pause(cx).await;
    assert_eq!(
        said(cx, window, "documents-filter-problem"),
        Some(format!("{wrong} Nothing was sent."))
    );
    assert_eq!(filters(&server).len(), reads);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 documents", "they stay")
    });

    // A day that is not in the calendar, and a time that does not say its zone.
    for wrong in [
        "{placed_at: ISODate('2026-02-30')}",
        "{placed_at: new Date('2026-12-24T01:02:03')}",
    ] {
        write(cx, window, wrong);
        press(cx, window, "cmd-enter");
        pause(cx).await;
        let line = said(cx, window, "documents-filter-problem").unwrap();
        assert!(line.ends_with(" Nothing was sent."), "{line}");
        assert_eq!(filters(&server).len(), reads, "{wrong}");
    }

    // The next letter takes the line away.
    typed(cx, window, " ");
    assert_eq!(said(cx, window, "documents-filter-problem"), None);
    send(cx, window, &server, "{status: 'paid'}").await;
    assert_eq!(said(cx, window, "documents-filter-problem"), None);
    assert_eq!(last_filter(&server), doc! { "status": "paid" });
}

/// The server says what the app does not check, in its own words, and the documents stay.
#[gpui_kit::test]
async fn what_the_server_refuses_is_said_under_the_field(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    send(cx, window, &server, "{total: {$gtt: 400}}").await;
    let refused = "MongoDB refused the filter: unknown operator: $gtt";
    label_starting(cx, window, "documents-filter-problem", refused).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 documents");
        assert!(!shows(window, "collection-problem"));
        assert_eq!(label(window, "status-session"), "Connected");
    });
    press(cx, window, "escape");
    assert_eq!(
        said(cx, window, "documents-filter-problem").as_deref(),
        Some(refused),
        "closing the field keeps it"
    );
    send(cx, window, &server, "{total: {$gt: 400}}").await;
    assert_eq!(said(cx, window, "documents-filter-problem"), None);
}

/// Another refusal is not of the filter: the line is that of any read.
#[gpui_kit::test]
async fn a_refusal_of_the_user_is_not_the_filters(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    server.set(REFUSES);
    send(cx, window, &server, "{status: 'paid'}").await;
    appears(cx, window, "collection-problem").await;
    assert_eq!(said(cx, window, "documents-filter-problem"), None);
}

/// Filter… writes into the field, which is the only place the filter is kept: a key that has a
/// condition shows it, and Apply takes its place.
#[gpui_kit::test]
async fn filter_of_a_head_writes_into_the_field(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    act(cx, window, |window, cx| {
        window.right_click(("column-head", 3usize), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "menu-filter"));
        assert!(!shows(window, "menu-clear-filter"));
        // The last row, by the keys.
        keys(window, &["end", "enter"], cx);
    });
    assert_eq!(clipboard(cx), "total");
    let head = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            let table = documents(window, cx, |view| view.shown_table().unwrap());
            table.read(cx).col_width(4).unwrap()
        })
        .unwrap()
    };
    let unmarked = head(cx);

    open_box(cx, window, 3);
    act(cx, window, |window, _| {
        assert_eq!(window.find("document-filter-apply").disabled(), Some(true))
    });
    choose(cx, window, "is greater than or equal to");
    typed(cx, window, "40x");
    act(cx, window, |window, _| {
        assert_eq!(window.find("document-filter-apply").disabled(), Some(true));
        assert!(!shows(window, "document-filter-problem"), "still typing");
    });
    press(cx, window, "enter");
    assert_eq!(
        said(cx, window, "document-filter-problem").as_deref(),
        Some("Not a number.")
    );
    act(cx, window, |window, cx| {
        keys(window, &["backspace"], cx);
        window.render_frame(cx);
    });
    typed(cx, window, "0");
    let reads = filters(&server).len();
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), "{total: {$gte: 400}}");
    assert_eq!(last_filter(&server), doc! { "total": { "$gte": 400 } });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "document-filter-box"));
        assert!(!shows(window, "documents-filter-box"), "it stays closed");
        let table = documents(window, cx, |view| view.shown_table().unwrap());
        let grid = table.read(cx).delegate();
        assert_eq!(grid.served.as_ref().unwrap().filtered, [3]);
    });
    assert!(head(cx) > unmarked, "the name has room for the mark");

    // Its own condition, then another column's beside it.
    open_box(cx, window, 3);
    act(cx, window, |window, _| {
        assert_eq!(window.find("document-filter-value-0").value(), Some("400"));
    });
    choose(cx, window, "is between");
    act(cx, window, |window, cx| {
        window.click("document-filter-value-1", cx);
        type_text(window, "5", cx);
        keys(window, &["enter"], cx);
        window.render_frame(cx);
    });
    assert_eq!(
        said(cx, window, "document-filter-problem").as_deref(),
        Some("The first value is over the second.")
    );
    typed(cx, window, "00");
    let reads = filters(&server).len();
    click(cx, window, "document-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), "{total: {$gte: 400, $lte: 500}}");

    open_box(cx, window, 2);
    choose(cx, window, "starts with");
    typed(cx, window, "pa");
    let reads = filters(&server).len();
    click(cx, window, "document-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        text(cx, window),
        "{total: {$gte: 400, $lte: 500}, status: /^pa/i}"
    );
}

/// Each kind of column has its own comparisons, and its values are checked before they are written.
#[gpui_kit::test]
async fn a_column_offers_what_its_values_can_be_asked(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let presence = [
        "is NULL",
        "is missing",
        "is NULL or missing",
        "is not NULL",
        "is not missing",
    ];
    for (col, values) in [
        (1, vec!["equals", "does not equal", "is one of"]),
        (4, vec!["is true", "is false"]),
        (7, vec!["equals", "does not equal", "contains", "is one of"]),
    ] {
        open_box(cx, window, col);
        let offered = comparisons(cx, window);
        assert_eq!(offered, [values, presence.to_vec()].concat(), "{col}");
        press(cx, window, "escape");
        act(cx, window, |window, _| {
            assert!(!shows(window, "document-filter-box"))
        });
    }

    // An id is typed as its digits.
    open_box(cx, window, 1);
    typed(cx, window, "65");
    press(cx, window, "enter");
    assert_eq!(
        said(cx, window, "document-filter-problem").as_deref(),
        Some("Not an ObjectId: 24 digits, 0–9 and a–f.")
    );
    press(cx, window, "cmd-a");
    typed(cx, window, ANN);
    let reads = filters(&server).len();
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        text(cx, window),
        format!("{{customer_id: ObjectId('{ANN}')}}")
    );
    label_starting(cx, window, "result-rows", "2 documents").await;
}

/// What the server does that the words of a comparison do not say.
#[gpui_kit::test]
async fn the_box_says_what_a_comparison_keeps(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let note = "document-filter-note";
    // `coupon`: a key the last document does not have.
    open_box(cx, window, 6);
    assert_eq!(said(cx, window, note), None);
    choose(cx, window, "does not equal");
    assert_eq!(
        said(cx, window, note).as_deref(),
        Some("Includes documents without coupon.")
    );
    choose(cx, window, "is NULL or missing");
    act(cx, window, |window, _| {
        assert!(!shows(window, "document-filter-value-0"));
        assert_ne!(window.find("document-filter-apply").disabled(), Some(true));
    });
    let reads = filters(&server).len();
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_filter(&server), doc! { "coupon": Bson::Null });

    // `code` holds numbers and text: the quotes say which.
    open_box(cx, window, 7);
    assert_eq!(
        said(cx, window, note).as_deref(),
        Some("5 is a number, '5' is text.")
    );
    typed(cx, window, "5");
    let reads = filters(&server).len();
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_filter(&server),
        doc! { "coupon": Bson::Null, "code": 5 }
    );
    open_box(cx, window, 7);
    press(cx, window, "cmd-a");
    typed(cx, window, "'5'");
    let reads = filters(&server).len();
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_filter(&server),
        doc! { "coupon": Bson::Null, "code": "5" }
    );
}

/// Several values, and Match case.
#[gpui_kit::test]
async fn the_box_takes_a_list_and_the_case(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    open_box(cx, window, 2);
    choose(cx, window, "is one of");
    typed(cx, window, "paid");
    click(cx, window, "document-filter-add-value");
    typed(cx, window, "open");
    // One more, left empty.
    click(cx, window, "document-filter-add-value");
    let reads = filters(&server).len();
    click(cx, window, "document-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), "{status: {$in: ['paid', 'open']}}");
    open_box(cx, window, 2);
    act(cx, window, |window, _| {
        assert_eq!(window.find("document-filter-value-1").value(), Some("open"));
        assert!(!shows(window, "document-filter-match-case"));
    });
    choose(cx, window, "contains");
    click(cx, window, "document-filter-match-case");
    let reads = filters(&server).len();
    click(cx, window, "document-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), "{status: /paid/}");
}

/// The column of the keys past the last one has no key of its own, and a filter that cannot be
/// read takes no more conditions.
#[gpui_kit::test]
async fn filter_is_off_where_it_cannot_write(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        window.right_click(("column-head", 2usize), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        let item = window.find("menu-filter");
        assert_eq!(item.disabled(), Some(true));
        keys(window, &["escape"], cx);
    });
    write(cx, window, "{n: }");
    press(cx, window, "escape");
    open_box(cx, window, 1);
    typed(cx, window, "5");
    assert_eq!(
        said(cx, window, "document-filter-problem").as_deref(),
        Some("The text of the filter cannot be read. Correct it first.")
    );
    act(cx, window, |window, _| {
        assert_eq!(window.find("document-filter-apply").disabled(), Some(true))
    });
    assert_eq!(text(cx, window), "{n: }");
}

/// The server finds nothing for an id compared with text, and does not say why. The app does, and
/// puts it right.
#[gpui_kit::test]
async fn an_id_written_as_text_is_put_right(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let filter = format!("{{customer_id: '{ANN}'}}");
    send(cx, window, &server, &filter).await;
    let said_of = label_starting(cx, window, "documents-no-match", "No documents match").await;
    assert_eq!(
        said_of,
        "No documents match this filter.\ncustomer_id holds ObjectId values here, and the filter \
         compares it with text."
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, "documents-use-kind"), "Use ObjectId");
        assert_eq!(label(window, "result-rows"), "0 documents");
        assert!(!shows(window, "documents-count"));
    });
    press(cx, window, "escape");
    let reads = filters(&server).len();
    click(cx, window, "documents-use-kind");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        text(cx, window),
        format!("{{customer_id: ObjectId('{ANN}')}}")
    );
    label_starting(cx, window, "result-rows", "2 documents").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-no-match"));
        assert!(shows(window, "result-grid"));
    });

    // Text that is no id cannot be put right, only explained.
    send(cx, window, &server, "{customer_id: 'ann'}").await;
    label_starting(cx, window, "documents-no-match", "No documents match").await;
    act(cx, window, |window, _| {
        assert!(label(window, "documents-no-match").contains("compares it with text"));
        assert!(!shows(window, "documents-use-kind"));
    });
    press(cx, window, "escape");
    let reads = filters(&server).len();
    click(cx, window, "documents-clear-filter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), "");
    assert_eq!(filters(&server).pop(), Some(None));
    label_starting(cx, window, "result-rows", "3 documents").await;
}

/// A condition a line in the open box, and all of it on one line when it closes, with its comments.
#[gpui_kit::test]
async fn the_field_is_laid_out_when_it_opens(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let long = "{status: 'paid', total: {$gte: 400}, 'address.city': 'Hue', customer_id: ObjectId('650000000000000000000001')}";
    write(cx, window, long);
    press(cx, window, "escape");
    let line = text(cx, window);
    assert_eq!(line.lines().count(), 1);
    click(cx, window, "documents-filter");
    let open = text(cx, window);
    assert!(open.lines().count() >= 4, "{open}");
    typed(cx, window, ", n: 1");
    press(cx, window, "escape");
    assert!(
        text(cx, window).ends_with("n: 1}") || text(cx, window).ends_with("n: 1 }"),
        "the caret of an opened box is in the object: {}",
        text(cx, window)
    );

    let commented = "{\n  // only the paid ones\n  status: 'paid',\n}";
    send(cx, window, &server, commented).await;
    assert_eq!(last_filter(&server), doc! { "status": "paid" });
    press(cx, window, "escape");
    let line = text(cx, window);
    assert!(line.contains("/* only the paid ones */"), "{line}");
    let reads = filters(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_filter(&server), doc! { "status": "paid" });

    // Text that cannot be read stays as it is, on one line unless a comment ends with its line.
    write(cx, window, "{\n  status: paid\n}");
    press(cx, window, "escape");
    assert_eq!(text(cx, window), "{   status: paid }");
    write(cx, window, "{ // x\n  status: paid\n}");
    press(cx, window, "escape");
    assert_eq!(text(cx, window), "{ // x\n  status: paid\n}");
}

/// The filter comes back with the app, and still nothing is read before Load.
#[gpui_kit::test]
async fn the_filter_comes_back_with_the_tab(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    open_tree(cx, window).await;
    open_shop(cx, window, "sales");
    label_starting(cx, window, "result-rows", "3 documents").await;
    to_front(cx, window).await;
    let again = |cx: &mut TestAppContext, window: AnyWindowHandle| {
        act(cx, window, |window, _| window.remove_window());
        cx.run_until_parked();
        cx.update(|cx| {
            drop(cx.remove_global::<Workspaces>());
            cx.set_global(workspace(&dir));
        });
        open_window(cx)
    };
    write(cx, window, "{\n  status: 'paid', // now\n  code: 5\n}");
    let window = again(cx, window);
    tree_shows(cx, window, &["shop-dev"]).await;
    to_front(cx, window).await;
    label_starting(cx, window, "collection-load", "sales is not loaded.").await;
    let kept = text(cx, window);
    assert_eq!(kept.lines().count(), 1, "{kept}");
    assert!(kept.contains("status: 'paid'"), "{kept}");
    let reads = filters(&server).len();
    pause(cx).await;
    assert_eq!(filters(&server).len(), reads, "nothing is read on its own");
    click(cx, window, "collection-load-button");
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_filter(&server), doc! { "status": "paid", "code": 5 });

    // One that was not finished is marked at once, and Load does not send it.
    write(cx, window, "{status: }");
    let window = again(cx, window);
    tree_shows(cx, window, &["shop-dev"]).await;
    appears(cx, window, "documents-filter-problem").await;
    let reads = filters(&server).len();
    click(cx, window, "collection-load-button");
    pause(cx).await;
    let line = said(cx, window, "documents-filter-problem").unwrap();
    assert!(line.ends_with("Nothing was sent."), "{line}");
    assert_eq!(filters(&server).len(), reads);
}

/// A count of a large collection can take long: Cancel ends it, and so does the next read, which
/// would wait for its answer.
#[gpui_kit::test]
async fn a_count_can_be_stopped(cx: &mut TestAppContext) {
    let server = Server::on("aggregate", Shop::new(1_200));
    let (window, _saved) = front_tab(cx, &server, "orders").await;
    send(cx, window, &server, "{n: {$gte: 5}}").await;
    press(cx, window, "escape");
    server.set(HANGS);
    click(cx, window, "documents-count");
    act(cx, window, |window, _| {
        assert_eq!(window.find("documents-count").disabled(), Some(true))
    });
    label_starting(cx, window, "run-progress", "Running · ").await;
    act(cx, window, |window, _| {
        assert_ne!(window.find("cancel").disabled(), Some(true));
        assert_ne!(window.find("run").disabled(), Some(true), "it ends a count");
    });
    press(cx, window, "cmd-.");
    settle(cx, window, "the count to end", |window, _| {
        !shows(window, "run-progress") && window.find("documents-count").disabled() != Some(true)
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "result-rows"),
            "200 documents loaded · scroll for more"
        );
        assert!(!shows(window, "collection-problem"));
        assert!(!shows(window, "documents-cancelled"), "no read stopped");
    });

    click(cx, window, "documents-count");
    settle(cx, window, "the second count", |window, _| {
        server.count("aggregate") == 2 && shows(window, "run-progress")
    })
    .await;
    send(cx, window, &server, "{n: {$gte: 6}}").await;
    assert_eq!(last_filter(&server), doc! { "n": { "$gte": 6 } });
    label_starting(cx, window, "result-rows", "200 documents loaded").await;
    act(cx, window, |window, cx| {
        assert!(!documents(window, cx, |view| view.is_counting()));
        assert!(!shows(window, "collection-problem"));
    });
}

/// A filter applied while a read is with the server takes its place.
#[gpui_kit::test]
async fn a_condition_applied_ends_the_read_before_it(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    server.set(HANGS);
    press(cx, window, "cmd-enter");
    settle(cx, window, "the read", |_, _| server.count("find") == 2).await;
    open_box(cx, window, 2);
    typed(cx, window, "paid");
    server.set(ANSWERS);
    press(cx, window, "enter");
    settle(cx, window, "the read of the filter", |window, cx| {
        server.count("find") == 3 && documents(window, cx, |view| !view.is_running())
    })
    .await;
    assert_eq!(last_filter(&server), doc! { "status": "paid" });
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 documents");
        assert!(!shows(window, "documents-cancelled"));
        assert!(!shows(window, "collection-problem"));
    });
}

/// A deleted connection leaves the documents and takes the field: nothing can be read again.
#[gpui_kit::test]
async fn the_field_goes_with_its_connection(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    act(cx, window, |window, cx| {
        let main = main_window(window, cx);
        let view = main.read(cx).active_documents().unwrap().clone();
        assert!(shows(window, "documents-bar"));
        view.update(cx, |view, cx| view.connection_deleted(cx));
        window.render_frame(cx);
        assert!(!shows(window, "documents-bar"));
        assert_eq!(label(window, "result-rows"), "3 documents");
    });
}

/// Pasted text keeps its lines, opens no menu, and is sent as it is.
#[gpui_kit::test]
async fn a_filter_pasted_from_a_shell_is_read(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let pasted =
        "{\n  \"customer_id\": {\"$oid\": \"650000000000000000000001\"},\n  total: {$gt: 5},\n}";
    click(cx, window, "documents-filter");
    act(cx, window, |_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(pasted.to_owned()))
    });
    press(cx, window, "cmd-v");
    assert_eq!(text(cx, window), pasted);
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"))
    });
    let reads = filters(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    let ann = ObjectId::parse_str(ANN).unwrap();
    assert_eq!(
        last_filter(&server),
        doc! { "customer_id": ann, "total": { "$gt": 5 } }
    );
}

/// The keys of the box and of the menu bar reach the field.
#[gpui_kit::test]
async fn the_keys_of_the_field(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let open = |cx: &mut TestAppContext| said(cx, window, "documents-filter-box").is_some();
    assert!(!open(cx));
    click(cx, window, "documents-filter-expand");
    assert!(open(cx), "the button at its end");
    press(cx, window, "alt-enter");
    assert!(!open(cx));
    click(cx, window, "documents-filter");
    typed(cx, window, "{");
    press(cx, window, "enter");
    typed(cx, window, "status: 'paid'");
    assert!(text(cx, window).lines().count() > 1, "a new line");
    // `cmd-i` opens the menu where no word is typed.
    typed(cx, window, ", ");
    press(cx, window, "cmd-i");
    act(cx, window, |window, _| {
        let offered = suggestions(window);
        assert!(!offered.contains(&"status".to_owned()), "it is there");
        assert!(offered.contains(&"total".to_owned()), "{offered:?}");
    });
    press(cx, window, "escape");
    click(cx, window, "result-rows");
    assert!(!open(cx), "a press outside closes it");
}

#[test]
fn every_comparison_has_a_name() {
    let kinds = [
        qd_core::FilterKind::Text,
        qd_core::FilterKind::Date,
        qd_core::FilterKind::Bool,
    ];
    for op in kinds
        .into_iter()
        .flat_map(|kind| Op::of(kind, Op::first(kind)))
    {
        let name = op.name();
        assert!(!name.is_empty() && !name.contains("filter."), "{name}");
    }
}

/// The number belongs to the documents of the grid, not to a text no one has sent yet; and
/// typing leaves it where it is.
#[gpui_kit::test]
async fn a_count_is_of_the_documents_shown(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = front_tab(cx, &server, "paid").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-count"), "nothing is filtered")
    });
    send(cx, window, &server, "{n: {$gte: 5}}").await;
    write(cx, window, "{n: {$gte: 7}}");
    press(cx, window, "escape");
    click(cx, window, "documents-count");
    let counted = "200 of 1,200 documents loaded · scroll for more";
    label_starting(cx, window, "result-rows", counted).await;
    let command = server.fake.last();
    assert_eq!(command.get_str("aggregate").unwrap(), "paid", "a view too");
    assert_eq!(
        command.get_array("pipeline").unwrap()[0],
        Bson::Document(doc! { "$match": { "n": { "$gte": 5 } } })
    );
    write(cx, window, "{n: }");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), counted)
    });
    assert_eq!(server.count("aggregate"), 1);
}

/// A server that will not count says so, and the documents stay to be counted again.
#[gpui_kit::test]
async fn a_count_refused_is_said(cx: &mut TestAppContext) {
    let server = Server::on("aggregate", Shop::new(1_200));
    let (window, _saved) = front_tab(cx, &server, "orders").await;
    send(cx, window, &server, "{n: {$gte: 5}}").await;
    press(cx, window, "escape");
    server.set(REFUSES);
    click(cx, window, "documents-count");
    appears(cx, window, "collection-problem").await;
    assert_eq!(said(cx, window, "documents-filter-problem"), None);
    server.set(ANSWERS);
    click(cx, window, "documents-count");
    label_starting(cx, window, "result-rows", "200 of 1,200 documents").await;
}

/// A tab that is full under a filter does not advise one, and can still say how many there are.
#[gpui_kit::test]
async fn a_full_tab_under_a_filter_can_be_counted(cx: &mut TestAppContext) {
    let server = Server::start(200_000);
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    let window = open_with_memory_cap(cx, &saved, 40_000);
    open_tree(cx, window).await;
    open_shop(cx, window, "orders");
    appears(cx, window, "result-rows").await;
    to_front(cx, window).await;
    send(cx, window, &server, "{n: {$gte: 5}}").await;
    press(cx, window, "escape");
    for _ in 0..60 {
        scroll_down(cx, window);
        if said(cx, window, "collection-capped").is_some() {
            break;
        }
        pause(cx).await;
    }
    let line = said(cx, window, "collection-capped").expect("a full tab");
    assert!(line.ends_with(" documents loaded."), "{line}");
    click(cx, window, "documents-count");
    settle(cx, window, "the count", |window, _| {
        label(window, "result-rows").ends_with(" of 200,000 documents · memory limit reached")
    })
    .await;
}

/// A range typed with an end left out is not widened by a box that is only opened and applied.
#[gpui_kit::test]
async fn a_range_keeps_the_end_it_leaves_out(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let typed_by_hand = "{total: {$gte: 100, $lt: 500}}";
    send(cx, window, &server, typed_by_hand).await;
    press(cx, window, "escape");
    open_box(cx, window, 3);
    let note = "document-filter-note";
    assert_eq!(
        said(cx, window, note).as_deref(),
        Some("The second value is not included.")
    );
    let reads = filters(&server).len();
    click(cx, window, "document-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), typed_by_hand);

    // Chosen again, it is the one of the menu.
    open_box(cx, window, 3);
    choose(cx, window, "is between");
    assert_eq!(
        said(cx, window, note).as_deref(),
        Some("Both ends included.")
    );
    let reads = filters(&server).len();
    click(cx, window, "document-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(text(cx, window), "{total: {$gte: 100, $lte: 500}}");
}

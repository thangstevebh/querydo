//! Saving the edits of documents: the commands read first, what the server makes of them, and the
//! questions before documents with edits go.

use std::time::Instant;

use qd_desktop::history::History;
use qd_store::{Entry, EntryKind, Environment, HistoryQuery};

use super::edit::*;
use super::filter::{said, to_front};
use super::*;

/// The preview, once `⌘S` asked for it.
pub fn review(cx: &mut TestAppContext, window: AnyWindowHandle) {
    press(cx, window, "cmd-s");
    frame(cx, window);
}

pub async fn save_ended(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    settle(cx, window, "the end of the save", |window, cx| {
        shows(window, "edit-notice") && documents(window, cx, |view| !view.is_writing())
    })
    .await;
    said(cx, window, "edit-notice").unwrap()
}

/// `⌘S`, then the main button.
pub async fn save(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    review(cx, window);
    click(cx, window, "run-save");
    save_ended(cx, window).await
}

pub fn buttons(cx: &mut TestAppContext, window: AnyWindowHandle) -> [bool; 3] {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        ["notice-read-again", "notice-check-again", "notice-discard"].map(|id| shows(window, id))
    })
    .unwrap()
}

fn status(books: &Books, id: i32) -> String {
    let order = books.order(id).unwrap();
    order.get_str("status").unwrap().to_owned()
}

pub fn entries(cx: &mut TestAppContext) -> Vec<Entry> {
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    let found = store.search(&HistoryQuery::default()).unwrap();
    let writes = found.into_iter();
    writes
        .filter(|entry| entry.kind == EntryKind::DocumentsWrite)
        .collect()
}

pub fn keep_history(cx: &mut TestAppContext) {
    let path = empty_dir().join("history.sqlite");
    cx.update(|cx| cx.set_global(History::open(Some(path))));
}

#[gpui_kit::test]
async fn the_commands_are_read_before_they_are_sent(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    keep_history(cx);
    type_in(cx, window, (0, STATUS), "sent");
    type_in(cx, window, (0, TOTAL), "150");
    type_in(cx, window, (1, NUMBER), "20");
    review(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "save-title"), "Save changes to shop.orders?");
        assert_eq!(
            label(window, "save-explanation"),
            "2 commands on shop-dev, in one transaction: all of them are saved, or none. querydo \
             first reads the 2 documents again; if one changed, nothing is saved."
        );
        assert_eq!(label(window, "run-save"), "Run 2 Commands");
        assert!(!shows(window, "save-no-transactions"));
        assert!(!shows(window, "save-production"));
        fits(window, "save-dialog", &["copy-commands", "run-save"]);
    });
    click(cx, window, "copy-commands");
    let commands = clipboard(cx);
    assert_eq!(said(cx, window, "save-commands").unwrap(), commands);
    assert_eq!(
        commands,
        "db.orders.updateOne(\n  {_id: 1, status: 'paid', total: NumberDecimal('84.19')},\n  \
         {$set: {status: 'sent', total: NumberDecimal('150')}})\n\
         db.orders.updateOne(\n  {_id: 2, number: 2},\n  {$set: {number: 20}})"
    );
    assert_eq!(books.writes(), [""; 0]);

    // Cancel sends nothing, and the edits stay.
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "save-dialog"), None);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "2 documents changed");
    assert_eq!(books.writes(), [""; 0]);

    review(cx, window);
    press(cx, window, "enter");
    let text = save_ended(cx, window).await;
    assert!(text.starts_with("Saved shop.orders in "), "{text}");
    let done = ": 2 documents changed. The grid shows what the server stored.";
    assert!(text.ends_with(done), "{text}");
    let sent = ["update", "update", "commitTransaction"];
    assert_eq!(books.writes(), sent);
    let first = books.order(1).unwrap();
    assert_eq!(first.get_str("status").unwrap(), "sent");
    assert_eq!(first.get("total").unwrap().to_string(), "150");
    assert_eq!(books.order(2).unwrap().get("number"), Some(&20.into()));
    act(cx, window, |window, _| {
        assert!(!shows(window, "edit-bar"));
        assert_eq!(cell_text(window, 0, STATUS), "sent");
        assert_eq!(cell_text(window, 1, NUMBER), "20");
    });

    // One entry for each command, of one save.
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(10);
    while entries(cx).len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", entries(cx));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
    let entries = entries(cx);
    let runs: Vec<_> = entries.iter().map(|entry| entry.script_run).collect();
    assert!(runs[0].is_some() && runs[0] == runs[1], "{runs:?}");
    let texts: Vec<_> = entries.iter().filter_map(|it| it.sql.as_deref()).collect();
    assert!(texts.iter().any(|text| text.contains("{number: 20}")));

    // With no edits, ⌘S is not the grid's.
    review(cx, window);
    assert_eq!(said(cx, window, "save-dialog"), None);
}

/// Another program changed the key that is edited: the server is not written to.
#[gpui_kit::test]
async fn read_again_keeps_the_edits_over_the_new_value(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "returned");
    type_in(cx, window, (1, NUMBER), "20");
    books.change(1, "status", Some("sent".into()));
    books.change(1, "coupon", None);
    let text = save(cx, window).await;
    assert_eq!(
        text,
        "Nothing was saved. Row 1 changed since it was read: status is now 'sent'. Your edits are \
         kept."
    );
    assert_eq!(buttons(cx, window), [true, false, true]);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "2 documents changed");

    let finds = books.finds();
    click(cx, window, "notice-read-again");
    settle(cx, window, "the document again", |window, _| {
        let notice = window.try_find("edit-notice");
        let text = notice.and_then(|notice| notice.label().map(str::to_owned));
        text.is_some_and(|text| text.starts_with("Row 1 is as the server has it now."))
    })
    .await;
    assert_eq!(books.finds(), finds + 1, "that document alone");
    assert_eq!(text_at(cx, window, 0, STATUS), "returned");
    assert_eq!(
        text_at(cx, window, 0, COUPON),
        "—",
        "what they changed shows"
    );
    assert_eq!(text_at(cx, window, 1, NUMBER), "20");
    act(cx, window, |window, cx| {
        window.hover(cell(0, STATUS), cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx, window, "the two values", |window, _| {
        let tip = window.try_find("changed-tip");
        let said = "Someone changed this from 'paid' to 'sent'. Yours: 'returned'.";
        tip.is_some_and(|tip| tip.label() == Some(said))
    })
    .await;

    // The next preview says what is written over.
    review(cx, window);
    let commands = said(cx, window, "save-commands").unwrap();
    assert!(
        commands.starts_with(
            "db.orders.updateOne(\n  {_id: 1, status: 'sent'},\n  {$set: {status: 'returned'}})"
        ),
        "{commands}"
    );
    press(cx, window, "enter");
    let text = save_ended(cx, window).await;
    assert!(text.starts_with("Saved shop.orders in "), "{text}");
    assert_eq!(status(&books, 1), "returned");
    assert_eq!(books.order(2).unwrap().get("number"), Some(&20.into()));
}

/// What another program typed too leaves nothing to save.
#[gpui_kit::test]
async fn read_again_drops_an_edit_the_server_has_now(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    books.change(1, "status", Some("sent".into()));
    save(cx, window).await;
    click(cx, window, "notice-read-again");
    settle(cx, window, "no edits", |window, _| {
        !shows(window, "edit-bar")
    })
    .await;
    let text = said(cx, window, "edit-notice").unwrap();
    assert!(text.ends_with("Nothing is left to save there."), "{text}");
    assert_eq!(text_at(cx, window, 0, STATUS), "sent");
}

/// The place of an edit is not in the document any more.
#[gpui_kit::test]
async fn read_again_names_the_edits_that_have_no_place(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    super::columns::panel_of(cx, window, 0).await;
    super::columns::open_branch(cx, window, "address");
    super::columns::add(cx, window, "city", "address.city").await;
    let city = super::columns::place_of(cx, window, "address.city") + 1;
    type_in(cx, window, (0, city), "Hanoi");
    type_in(cx, window, (0, STATUS), "sent");
    books.change(1, "address", Some("Hue".into()));
    let text = save(cx, window).await;
    assert!(
        text.starts_with("Nothing was saved. Row 1 changed"),
        "{text}"
    );
    click(cx, window, "notice-read-again");
    settle(cx, window, "the document again", |window, _| {
        let notice = window.try_find("edit-notice");
        let text = notice.and_then(|notice| notice.label().map(str::to_owned));
        text.is_some_and(|text| {
            text.ends_with("Your edits of address.city can't be made in it any more.")
        })
    })
    .await;
    assert_eq!(text_at(cx, window, 0, STATUS), "sent");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
}

#[gpui_kit::test]
async fn a_document_that_is_gone_can_only_be_let_go(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    books.delete(1);
    let text = save(cx, window).await;
    let gone = "Nothing was saved. Row 1 was deleted by someone else. Your edits are kept.";
    assert_eq!(text, gone);
    assert_eq!(buttons(cx, window), [false, false, true]);
    click(cx, window, "notice-discard");
    frame(cx, window);
    assert_eq!(said(cx, window, "edit-bar"), None);
    assert_eq!(said(cx, window, "edit-notice"), None);
    assert_eq!(text_at(cx, window, 0, STATUS), "paid");
}

fn refused_value() -> Reply {
    let rules = doc! { "details": {
        "operatorName": "$jsonSchema",
        "schemaRulesNotSatisfied": [{
            "operatorName": "properties",
            "propertiesNotSatisfied": [{ "propertyName": "number", "details": [{
                "operatorName": "minimum",
                "specifiedAs": { "minimum": 0 },
                "reason": "comparison failed",
                "consideredValue": -5,
            }] }],
        }],
    } };
    doc! {
        "n": 0, "nModified": 0, "ok": 1.0,
        "writeErrors": [{
            "index": 0, "code": 121, "errmsg": "Document failed validation", "errInfo": rules,
        }],
    }
    .into()
}

#[gpui_kit::test]
async fn a_refused_value_marks_its_cell(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    type_in(cx, window, (1, NUMBER), "-5");
    // The first command is done, and the second refused.
    let done = doc! { "n": 1, "nModified": 1, "ok": 1.0 };
    books.instead("update", done.into());
    books.instead("update", refused_value());
    let text = save(cx, window).await;
    assert_eq!(
        text,
        "Nothing was saved. Row 2: the rules of this collection refuse number: -5, it must be 0 or \
         more. Your edits are kept."
    );
    assert_eq!(books.writes(), ["update", "update", "abortTransaction"]);
    assert_eq!(buttons(cx, window), [false; 3]);
    let marked = |cx: &mut TestAppContext, row: usize, col: usize| {
        cx.update_window(window, |_, window, cx| {
            let table = documents(window, cx, |view| view.shown_table().unwrap());
            let grid = table.read(cx).delegate();
            let path = grid.path(col - 1).map(<[String]>::to_vec);
            grid.edit.is_refused(row, col - 1, path.as_deref())
        })
        .unwrap()
    };
    assert!(marked(cx, 1, NUMBER));
    assert!(!marked(cx, 1, STATUS) && !marked(cx, 0, STATUS));
    // Typing another value takes the message away, and the save goes on.
    type_in(cx, window, (1, NUMBER), "5");
    assert_eq!(said(cx, window, "edit-notice"), None);
    let text = save(cx, window).await;
    assert!(text.starts_with("Saved shop.orders in "), "{text}");
}

/// A server without transactions keeps what was saved before the command it refused.
#[gpui_kit::test]
async fn without_transactions_a_save_can_stop_half_way(cx: &mut TestAppContext) {
    let books = Books::alone();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    review(cx, window);
    // One command is saved or not: there is nothing to say.
    act(cx, window, |window, _| {
        assert!(!shows(window, "save-no-transactions"));
        assert_eq!(label(window, "run-save"), "Run 1 Command");
    });
    press(cx, window, "escape");
    type_in(cx, window, (1, NUMBER), "-5");
    type_in(cx, window, (2, NUMBER), "30");
    review(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "save-explanation"),
            "3 commands on shop-dev, one after another. querydo first reads the 3 documents again; \
             if one changed, nothing is saved."
        );
        assert_eq!(
            label(window, "save-no-transactions"),
            "This server has no transactions. If it refuses one command, the ones before it stay \
             saved."
        );
    });
    let done = doc! { "n": 1, "nModified": 1, "ok": 1.0 };
    books.change(1, "status", Some("paid".into()));
    books.instead("update", done.into());
    books.instead("update", refused_value());
    press(cx, window, "enter");
    let text = save_ended(cx, window).await;
    assert_eq!(
        text,
        "Saved 1 of 3 documents, then stopped. Row 2: the rules of this collection refuse number: \
         -5, it must be 0 or more. Rows 2 and 3 are not saved and keep your edits."
    );
    assert_eq!(books.writes(), ["update", "update"]);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "2 documents changed");
    assert_eq!(text_at(cx, window, 2, NUMBER), "30");
}

/// Nothing written to Production waits for a Commit: the preview is the last stop, and Enter there
/// is Cancel.
#[gpui_kit::test]
async fn production_takes_a_click(cx: &mut TestAppContext) {
    let books = Books::open();
    let [production, ..] = Environment::built_in();
    let setup = Setup {
        environment: Some(production),
        ..WRITABLE
    };
    let (window, _saved) = orders_as(cx, &books, setup, "orders").await;
    type_in(cx, window, (0, STATUS), "sent");
    review(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "save-explanation"),
            "1 command on shop-dev Prod. querydo first reads the document again; if it changed, \
             nothing is saved."
        );
        assert_eq!(
            label(window, "save-production"),
            "This writes to Production at once. MongoDB has no Commit or Rollback to press \
             afterwards."
        );
        assert_eq!(label(window, "run-save"), "Save to Production");
        let cancel = window.within("save-dialog").find("cancel");
        assert_eq!(cancel.focused(), Some(true));
    });
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "save-dialog"), None);
    assert_eq!(books.writes(), [""; 0]);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");

    // By the keys: Tab to the button, then Space.
    review(cx, window);
    press(cx, window, "tab");
    act(cx, window, |window, _| {
        assert_eq!(window.find("run-save").focused(), Some(true));
    });
    press(cx, window, "space");
    let text = save_ended(cx, window).await;
    assert!(text.starts_with("Saved shop.orders in "), "{text}");
    assert_eq!(status(&books, 1), "sent");
}

/// The commands give way in a low window: what the server cannot take back and the buttons are
/// there without a scroll.
#[gpui_kit::test]
async fn the_preview_fits_the_smallest_window(cx: &mut TestAppContext) {
    let [production, _, development] = Environment::built_in();
    let warnings = ["save-no-transactions", "save-production"];
    // With both warnings there is room for one line of the commands, with one for three.
    for (environment, warnings, least) in [
        (production, &warnings[..], 18.),
        (development, &warnings[..1], 54.),
    ] {
        let books = Books::alone();
        let setup = Setup {
            environment: Some(environment),
            ..WRITABLE
        };
        let (window, _saved) = orders_as(cx, &books, setup, "orders").await;
        for row in 0..3 {
            type_in(cx, window, (row, STATUS), "sent back");
            type_in(cx, window, (row, NUMBER), "70");
        }
        review(cx, window);
        at_each_size(cx, window, |window, _| {
            let stay = [
                "save-title",
                "save-explanation",
                "copy-commands",
                "run-save",
            ];
            fits(window, "save-dialog", &stay);
            fits(window, "save-dialog", warnings);
            let commands = window.find("save-commands").bounds();
            assert!(commands.size.height >= px(least), "{commands:?}");
            let below = window.find(warnings[0]).bounds();
            assert!(commands.bottom() < below.top(), "{commands:?}, {below:?}");
        });
    }
}

/// Run reads the documents again, which would take the edits away.
#[gpui_kit::test]
async fn run_and_sort_ask_about_edits_first(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "returned");
    let finds = books.finds();
    press(cx, window, "cmd-enter");
    frame(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "unsaved-title"),
            "Save changes to 1 document of shop.orders?"
        );
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Reading the documents again replaces them. Unsaved edits are lost."
        );
    });
    press(cx, window, "escape");
    assert_eq!(books.finds(), finds);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");

    // Cancel takes the sort back too.
    let order = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window
                .find(("column-head", NUMBER - 1))
                .description()
                .map(str::to_owned)
        })
        .unwrap()
    };
    let before = order(cx);
    act(cx, window, |window, cx| {
        window.click(("column-head", NUMBER - 1), cx);
        window.render_frame(cx);
    });
    settle(cx, window, "the question", |window, _| {
        shows(window, "unsaved-dialog")
    })
    .await;
    press(cx, window, "escape");
    frame(cx, window);
    assert_eq!(order(cx), before);
    assert_eq!(books.finds(), finds);

    // Review & Save… saves, and then the documents are read again.
    press(cx, window, "cmd-enter");
    frame(cx, window);
    press(cx, window, "enter");
    frame(cx, window);
    assert!(said(cx, window, "save-dialog").is_some());
    press(cx, window, "enter");
    settle(cx, window, "the documents again", |window, cx| {
        !shows(window, "edit-notice")
            && !shows(window, "edit-bar")
            && documents(window, cx, |view| !view.is_running())
    })
    .await;
    assert_eq!(status(&books, 1), "returned");
    assert_eq!(text_at(cx, window, 0, STATUS), "returned");

    // Discard Edits reads without a save.
    type_in(cx, window, (0, STATUS), "paid");
    let writes = books.writes().len();
    press(cx, window, "cmd-enter");
    frame(cx, window);
    click(cx, window, "unsaved-discard");
    settle(cx, window, "the documents again", |window, cx| {
        !shows(window, "edit-bar") && documents(window, cx, |view| !view.is_running())
    })
    .await;
    assert_eq!(text_at(cx, window, 0, STATUS), "returned");
    assert_eq!(books.writes().len(), writes);
}

/// A text still in the editor counts, whether it is a value or not.
#[gpui_kit::test]
async fn a_text_being_typed_is_asked_about(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    for text in ["40", "forty"] {
        open_cell(cx, window, 0, NUMBER);
        retype(cx, window, text);
        press(cx, window, "cmd-enter");
        frame(cx, window);
        assert!(said(cx, window, "unsaved-dialog").is_some(), "{text}");
        click(cx, window, "unsaved-discard");
        settle(cx, window, "the documents again", |window, cx| {
            !shows(window, "edit-bar") && documents(window, cx, |view| !view.is_running())
        })
        .await;
        assert_eq!(said(cx, window, "cell-editor"), None);
        assert_eq!(text_at(cx, window, 0, NUMBER), "1");
    }
}

#[gpui_kit::test]
async fn closing_the_tab_asks_and_can_save_first(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(CloseTab), cx)
    });
    frame(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Unsaved edits are lost when the tab closes."
        );
    });
    press(cx, window, "escape");
    act(cx, window, |window, _| assert_eq!(tabs(window), ["orders"]));

    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(CloseTab), cx)
    });
    frame(cx, window);
    press(cx, window, "enter");
    frame(cx, window);
    press(cx, window, "enter");
    settle(cx, window, "the tab to close", |window, _| {
        tabs(window) != ["orders"]
    })
    .await;
    assert_eq!(status(&books, 1), "sent");
}

/// Quit names the tab, and Cancel keeps it. With two tabs edited, each has its line.
#[gpui_kit::test]
async fn quit_asks_about_edits(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    let quit = |cx: &mut TestAppContext| {
        act(cx, window, |window, cx| {
            window.dispatch_action(Box::new(qd_desktop::Quit), cx)
        });
        frame(cx, window);
    };
    type_in(cx, window, (0, STATUS), "sent");
    type_in(cx, window, (1, STATUS), "paid");
    quit(cx);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "quit-title"), "Quit with unsaved edits?");
        assert_eq!(
            label(window, ("quit-documents", 0usize)),
            "orders shop-dev 2 documents not saved"
        );
        assert!(window.try_find(("quit-documents", 1usize)).is_none());
        assert!(shows(window, "quit-only"));
    });
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "quit-dialog"), None);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "2 documents changed");
}

/// The tab closes once the save has ended, and stays when something is left to save.
#[gpui_kit::test]
async fn a_tab_closed_while_it_saves_waits_for_the_end(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    let close = |cx: &mut TestAppContext| {
        act(cx, window, |window, cx| {
            window.dispatch_action(Box::new(CloseTab), cx)
        });
        frame(cx, window);
    };
    type_in(cx, window, (1, NUMBER), "-5");
    books.instead("update", refused_value());
    review(cx, window);
    press(cx, window, "enter");
    close(cx);
    let text = save_ended(cx, window).await;
    assert!(text.starts_with("Nothing was saved. Row 2"), "{text}");
    act(cx, window, |window, _| assert_eq!(tabs(window), ["orders"]));

    type_in(cx, window, (1, NUMBER), "5");
    review(cx, window);
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "unsaved-dialog"), None);
    close(cx);
    settle(cx, window, "the tab to close", |window, _| {
        tabs(window) != ["orders"]
    })
    .await;
    assert_eq!(books.order(2).unwrap().get("number"), Some(&5.into()));
}

/// After a Disconnect the edits stay, and Save connects again once the user agrees.
#[gpui_kit::test]
async fn a_save_connects_again(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(DisconnectConnection), cx)
    });
    settle(cx, window, "the end of the connection", |window, cx| {
        documents(window, cx, |view| !view.is_connected())
    })
    .await;
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
    to_front(cx, window).await;
    click(cx, window, "review-edits");
    frame(cx, window);
    assert!(said(cx, window, "reconnect-dialog").is_some());
    press(cx, window, "enter");
    settle(cx, window, "the preview", |window, _| {
        shows(window, "save-dialog")
    })
    .await;
    press(cx, window, "enter");
    let text = save_ended(cx, window).await;
    assert!(text.starts_with("Saved shop.orders in "), "{text}");
    assert_eq!(status(&books, 1), "sent");
}

/// The connection went while the server committed: nobody knows, until the server is asked.
#[gpui_kit::test]
async fn a_lost_answer_can_be_asked_for_again(cx: &mut TestAppContext) {
    for committed in [false, true] {
        let books = Books::open();
        let (window, _saved) = orders(cx, &books).await;
        type_in(cx, window, (0, STATUS), "sent");
        books.dies_at("commitTransaction", committed);
        let text = save(cx, window).await;
        assert!(text.contains("It is not known whether"), "{text}");
        assert_eq!(buttons(cx, window), [false, true, false]);
        assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
        books.comes_back();
        click(cx, window, "notice-check-again");
        settle(cx, window, "the answer", |window, _| {
            shows(window, "edit-notice") && !shows(window, "notice-check-again")
        })
        .await;
        let text = said(cx, window, "edit-notice").unwrap();
        let asked = match committed {
            true => "read the document again: it was saved.",
            false => {
                "asked the server about the document again: it was not saved. Your edits are kept."
            }
        };
        let lost = "The connection was lost while saving.";
        assert_eq!(text, format!("{lost} querydo {asked}"));
        assert_eq!(said(cx, window, "edit-bar").is_none(), committed);
        assert_eq!(text_at(cx, window, 0, STATUS), "sent");
        act(cx, window, |window, _| window.remove_window());
    }
}

/// `⌘.` while the server is at a command.
#[gpui_kit::test]
async fn cancel_stops_a_save(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    books.instead("update", Reply::Hang);
    review(cx, window);
    press(cx, window, "enter");
    settle(cx, window, "the update", |_, _| {
        books.writes() == ["update"]
    })
    .await;
    act(cx, window, |window, cx| {
        assert_ne!(window.find("cancel").disabled(), Some(true));
        // Nothing is typed over a save.
        window.right_click(cell(1, NUMBER), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("menu-edit-cell").disabled(), Some(true));
        keys(window, &["escape"], cx);
        window.render_frame(cx);
        keys(window, &["cmd-."], cx);
    });
    let text = save_ended(cx, window).await;
    let cancelled = "Nothing was saved: the save was cancelled. Your edits are kept.";
    assert_eq!(text, cancelled);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
}

#[gpui_kit::test]
async fn an_export_and_a_link_say_there_are_edits(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    act(cx, window, |window, cx| {
        window.right_click(cell(0, STATUS), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        let link = window.find("menu-follow-link");
        assert_eq!(link.disabled(), Some(true));
    });
    press(cx, window, "escape");
    click(cx, window, "footer-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-unsaved")
    })
    .await;
}

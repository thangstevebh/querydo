//! A run that is left alone: the tab closes, the app quits, the connection is closed or lost.

use super::*;

/// A run in groups that stands still, and how many documents it is through with.
async fn halted<'a>(cx: &mut TestAppContext, shop: &'a Shop) -> (Held<'a>, usize) {
    shop.filter(cx, "{status: 'open'}").await;
    let held = shop.hold(5_500);
    review(cx, shop.window, "{$set: {status: 'sent'}}").await;
    click(cx, shop.window, "bulk-run");
    let done = stands(cx, shop.window).await;
    (held, done)
}

fn dispatch(cx: &mut TestAppContext, window: AnyWindowHandle, action: impl gpui_kit::Action) {
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(action), cx)
    });
    frame(cx, window);
}

fn thousands(done: usize) -> String {
    format!("{},000", done / 1_000)
}

#[gpui_kit::test]
async fn a_tab_with_a_run_asks_before_it_closes(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "closing", orders(12_000)).await;
    let window = shop.window;
    let (held, done) = halted(cx, &shop).await;
    dispatch(cx, window, CloseTab);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "stop-bulk-title"),
            "Close closing while documents are being updated?"
        );
        assert_eq!(label(window, "stop-bulk"), "Stop and Close");
    });
    // Enter is Cancel.
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "stop-bulk-dialog"), None);
    assert!(said(cx, window, "bulk-bar").is_some());

    dispatch(cx, window, CloseTab);
    click(cx, window, "stop-bulk");
    act(cx, window, |window, _| {
        assert_eq!(tab_ix(window, "closing"), None)
    });
    let entries = recorded(cx, 1).await;
    let entry = &entries[0];
    assert_eq!(entry.status, Status::Cancelled);
    assert_eq!(entry.row_count, Some(done as u64));
    held.let_go();
    assert_eq!(shop.count(doc! { "status": "sent" }), done);
    shop.end();
}

#[gpui_kit::test]
async fn the_question_goes_when_the_run_ends(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "ending", orders(20)).await;
    let window = shop.window;
    for (asks, action) in [
        ("stop-bulk-dialog", &CloseTab as &dyn gpui_kit::Action),
        ("quit-dialog", &Quit),
    ] {
        shop.theirs(doc! {}, doc! { "$set": { "status": "open" } });
        shop.filter(cx, "{status: 'open'}").await;
        let held = shop.hold(15);
        review(cx, window, "{$set: {status: 'sent'}}").await;
        click(cx, window, "bulk-run");
        appears(cx, window, "bulk-bar").await;
        act(cx, window, |window, cx| {
            window.dispatch_action(action.boxed_clone(), cx)
        });
        appears(cx, window, asks).await;
        held.let_go();
        let text = told(cx, window).await;
        assert!(text.starts_with("Updated 20 documents in "), "{text}");
        act(cx, window, |window, _| {
            assert!(window.try_find(asks).is_none(), "{asks}");
            assert!(tab_ix(window, "ending").is_some());
        });
    }
    shop.end();
}

#[gpui_kit::test]
async fn quitting_names_the_runs_and_stops_them(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "quitting", orders(12_000)).await;
    let window = shop.window;
    let (held, done) = halted(cx, &shop).await;
    dispatch(cx, window, Quit);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "quit-title"),
            "Quit while documents are being updated?"
        );
        assert_eq!(
            label(window, "quit-explanation"),
            "The update stops after the group being written. Documents already changed stay \
             changed."
        );
        let row = label(window, ("quit-bulk", 0usize));
        let far = format!("{} of 12,000 documents", thousands(done));
        let place = "Update qd_change_all_test.quitting on shop-dev";
        assert_eq!(row, format!("{place} {far}"));
        assert_eq!(label(window, "quit-only"), "Quit");
    });
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "quit-dialog"), None);
    assert!(said(cx, window, "bulk-bar").is_some());

    // The app waits for the run to stop, so the history has what it did.
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    cx.quit();
    let found = store.search(&HistoryQuery::default()).unwrap();
    let writes = found.into_iter();
    let mut writes = writes.filter(|entry| entry.kind == EntryKind::DocumentsWrite);
    let entry = writes.next().expect("the run is in the history");
    assert_eq!(entry.status, Status::Cancelled);
    assert_eq!(entry.row_count, Some(done as u64));
    held.let_go();
    assert_eq!(shop.count(doc! { "status": "sent" }), done);
    shop.end();
}

/// Disconnect closes what reads; the run has a connection of its own.
#[gpui_kit::test]
async fn disconnect_does_not_stop_a_run(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "disconnected", orders(12_000)).await;
    let window = shop.window;
    let (held, done) = halted(cx, &shop).await;
    dispatch(cx, window, DisconnectConnection);
    label_starting(cx, window, "status-session", "Not connected").await;
    assert!(said(cx, window, "bulk-bar").is_some());
    click(cx, window, "bulk-cancel");
    let text = told(cx, window).await;
    let start = format!("Cancelled. {} of 12,000 documents", thousands(done));
    assert!(text.starts_with(&start), "{text}");
    // The app does not connect by itself to read them again.
    act(cx, window, |window, _| {
        let stale = "The documents below were read before the update. Run Again reads them.";
        assert_eq!(label(window, "message-detail"), stale);
    });
    held.let_go();

    click(cx, window, "bulk-continue");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop-dev. Continue connects again, then changes the documents \
             that are left."
        );
        assert_eq!(label(window, "reconnect"), "Connect and Continue");
    });
    click(cx, window, "reconnect");
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 12,000 documents in "), "{text}");
    assert_eq!(shop.count(doc! { "status": "sent" }), 12_000);
    shop.end();
}

fn through(proxy: &Proxy) -> Setup {
    Setup {
        port: Some(proxy.port()),
        ..Setup::default()
    }
}

fn proxy() -> Proxy {
    let config = Server::Main.config("qd");
    CLIENTS.block_on(Proxy::start((config.host.unwrap(), config.port.unwrap())))
}

/// The network drops: nothing of the group under way is there, and the run can go on.
#[gpui_kit::test]
async fn a_lost_connection_can_go_on(cx: &mut TestAppContext) {
    let proxy = proxy();
    let shop = Shop::with(cx, "lost", orders(12_000), through(&proxy)).await;
    let window = shop.window;
    let (held, done) = halted(cx, &shop).await;
    // One that falls between two tries of the group is not noticed.
    settle(cx, window, "the end of the run", |window, cx| {
        proxy.cut();
        view_of(window, cx, |view, _| view.changing().is_none())
    })
    .await;
    let text = told(cx, window).await;
    let start = "The connection was lost while updating. ";
    assert!(text.starts_with(start), "{text}");
    let far = format!("{} of 12,000 documents were changed.", thousands(done));
    assert!(text.ends_with(&far), "{text}");
    held.let_go();
    assert_eq!(shop.count(doc! { "status": "sent" }), done);
    click(cx, window, "bulk-continue");
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 12,000 documents in "), "{text}");
    assert_eq!(shop.count(doc! { "status": "sent" }), 12_000);
    shop.end();
}

/// Documents are read while others are changed, and the line of the run stays over them.
#[gpui_kit::test]
async fn the_tab_goes_on_reading(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "reading", orders(12_000)).await;
    let window = shop.window;
    let (held, done) = halted(cx, &shop).await;
    shop.type_filter(cx, "{_id: 11999}");
    click(cx, window, "run");
    settle(cx, window, "the other documents", |window, _| {
        window.try_find(cell(0, ID)).is_some() && label(window, cell(0, ID)) == "11999"
    })
    .await;
    let bar = said(cx, window, "bulk-bar").unwrap();
    let place = "Updating qd_change_all_test.reading";
    let far = thousands(done);
    assert_eq!(bar, format!("{place} · {far} of 12,000 documents"));
    held.let_go();
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 12,000 documents in "), "{text}");
    assert_eq!(cell_text(cx, window, 0, STATUS), "sent", "read again");
    shop.end();
}

/// The server does not answer in the middle of a run without a transaction: what is certain, and
/// Check Again once it does.
#[gpui_kit::test]
async fn a_server_that_is_silent_is_asked_once_more(cx: &mut TestAppContext) {
    let proxy = proxy();
    let shop = Shop::before(cx, "silent", Vec::new(), through(&proxy));
    let window = shop.window;
    shop.ask(doc! { "drop": shop.name });
    shop.ask(doc! { "create": shop.name, "capped": true, "size": 64_000_000 });
    for some in orders(40_000).chunks(10_000) {
        shop.ask(doc! { "insert": shop.name, "documents": some.to_vec() });
    }
    shop.show(cx, shop.name).await;
    shop.filter(cx, "{status: 'open'}").await;
    review(cx, window, "{$set: {total: 110}}").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "bulk-place"),
            "on shop-dev, one after another."
        );
        assert_eq!(
            label(window, "bulk-no-transactions"),
            "This collection is capped, and transactions can't write to it. If it stops, the \
             documents changed before that stay changed."
        );
    });
    click(cx, window, "bulk-run");
    // Bytes stop first: a connection that ends tells the run at once.
    let mut frozen = None;
    settle(cx, window, "the end of the run", |window, cx| {
        let at = view_of(window, cx, |view, _| {
            view.changing().map(|it| it.progress.done)
        });
        if frozen.is_none() && at.is_some_and(|done| done > 0) {
            proxy.freeze();
            frozen = Some(Instant::now());
        }
        if frozen.is_some_and(|since| since.elapsed() > Duration::from_millis(300)) {
            proxy.cut();
        }
        at.is_none()
    })
    .await;
    let text = told(cx, window).await;
    let start = "The connection was lost, and shop-dev does not answer. At least ";
    assert!(text.starts_with(start), "{text}");
    let end = "documents were changed. It is not known whether the next 1,000 were.";
    assert!(text.ends_with(end), "{text}");
    act(cx, window, |window, _| {
        assert!(window.try_find("bulk-continue").is_none());
        assert_eq!(label(window, "bulk-check"), "Check Again");
    });
    // Still silent: nothing is known that was not known before.
    click(cx, window, "bulk-check");
    let bar = said(cx, window, "bulk-bar").unwrap();
    let asking = "Asking the server what was changed · ";
    assert!(bar.starts_with(asking), "{bar}");
    assert_eq!(told(cx, window).await, text);

    proxy.thaw();
    click(cx, window, "bulk-check");
    let text = told(cx, window).await;
    let start = "The connection was lost while updating. Between ";
    assert!(text.starts_with(start), "{text}");
    let changed = shop.count(doc! { "total": 110 });
    let (from, to) = (changed / 1_000, changed.div_ceil(1_000));
    let ranges = [(from, to), (from, from + 1), (to.max(1) - 1, to)];
    let said_so = |(from, to): (usize, usize)| {
        text.contains(&format!("{from},000 and {to},000 of 40,000 documents"))
    };
    assert!(ranges.into_iter().any(said_so), "{text} with {changed}");
    act(cx, window, |window, _| {
        assert!(window.try_find("bulk-continue").is_none());
        assert!(window.try_find("bulk-check").is_none());
    });
    click(cx, window, "bulk-close");
    assert_eq!(said(cx, window, "bulk-told"), None);
    shop.end();
}

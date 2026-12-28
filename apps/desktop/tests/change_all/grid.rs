//! The documents of a large grid after a run: ten thousand of them are read again, and the others
//! come back as the grid scrolls to them.

use qd_desktop::ExportResult;

use super::*;

/// Of the grid: the documents in it, and the row at the top.
fn rows(window: &Window, cx: &App) -> (usize, usize) {
    view_of(window, cx, |view, cx| {
        let table = view.shown_table().expect("a grid").read(cx);
        let count = table.delegate().row_count();
        (count, table.visible_range().rows().start)
    })
}

fn scroll_to(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) {
    act(cx, window, |window, cx| {
        let table = view(window, cx).read(cx).shown_table().unwrap().clone();
        table.update(cx, |table, cx| table.scroll_to_row(row, cx));
        window.render_frame(cx);
    });
}

async fn load(cx: &mut TestAppContext, window: AnyWindowHandle, all: usize) {
    loop {
        let (count, _) = cx
            .update_window(window, |_, window, cx| rows(window, cx))
            .unwrap();
        if count >= all {
            return;
        }
        scroll_to(cx, window, count - 1);
        settle(cx, window, "more documents", |window, cx| {
            rows(window, cx).0 > count
        })
        .await;
    }
}

fn state(cx: &mut TestAppContext, window: AnyWindowHandle) -> (usize, usize) {
    frame(cx, window);
    cx.update_window(window, |_, window, cx| rows(window, cx))
        .unwrap()
}

#[gpui_kit::test]
async fn more_than_are_read_again_come_back_with_the_scroll(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "large", orders(13_000)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    load(cx, window, 13_000).await;
    scroll_to(cx, window, 7_000);
    let (_, top) = state(cx, window);
    let first = cell_text(cx, window, top, ID);
    review(cx, window, "{$set: {status: 'sent'}}").await;
    click(cx, window, "bulk-run");
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 13,000 documents in "), "{text}");

    let (count, top) = state(cx, window);
    assert_eq!(count, 10_000);
    assert_eq!(
        cell_text(cx, window, top, ID),
        first,
        "the view did not move"
    );
    assert_eq!(cell_text(cx, window, top, STATUS), "sent");
    let footer = said(cx, window, "result-rows").unwrap();
    assert_eq!(footer, "10,000 documents loaded · scroll for more");

    // A file has all of them, so the server is asked for them again.
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(ExportResult), cx)
    });
    let source = said(cx, window, "export-source").unwrap();
    assert!(source.contains("Export reads every document"), "{source}");
    press(cx, window, "escape");
    dialog_closed(cx, window).await;

    for row in [0, usize::MAX] {
        for _ in 0..4 {
            let (count, _) = state(cx, window);
            scroll_to(cx, window, row.min(count - 1));
            pause(cx).await;
        }
    }
    settle(cx, window, "all of them", |window, cx| {
        rows(window, cx).0 == 13_000
    })
    .await;
    for row in [0, 1_499, 12_999] {
        scroll_to(cx, window, row);
        assert_eq!(cell_text(cx, window, row, ID), row.to_string());
        assert_eq!(cell_text(cx, window, row, STATUS), "sent");
    }
    shop.end();
}

/// The rows left of a delete close up, with the ones in view still in view.
#[gpui_kit::test]
async fn the_rows_left_of_a_delete_stay_in_view(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "thinned", orders(900)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    load(cx, window, 900).await;
    scroll_to(cx, window, 600);
    choose(cx, window, "change-all-delete");
    reviewed(cx, window).await;
    let (_, top) = state(cx, window);
    let even = doc! { "_id": { "$mod": [2, 0] } };
    shop.theirs(even, doc! { "$set": { "status": "kept" } });
    click(cx, window, "bulk-run");
    let text = told(cx, window).await;
    assert!(text.starts_with("Deleted 450 documents in "), "{text}");
    let (count, now) = state(cx, window);
    assert_eq!(count, 450);
    let first: usize = cell_text(cx, window, now, ID).parse().unwrap();
    assert!(first.abs_diff(top) <= 1, "{first} was {top}");
    assert_eq!(cell_text(cx, window, now, STATUS), "kept");
    shop.end();
}

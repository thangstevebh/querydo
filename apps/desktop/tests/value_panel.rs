//! The value panel: `Space` and the button, the selected cell followed, a row picked on its number
//! as JSON, the tab of each kind of value, NULL apart from an empty text, large values, the
//! splitter and the layout kept in `workspace.json`.

use std::fs;
use std::path::Path;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, ElementId, Entity, Pixels, TestAppContext,
    VisualTestContext, Window, WindowBounds, WindowOptions, point, px, size,
};
use qd_desktop::value_format::View;
use qd_desktop::value_panel::ValuePanel;
use qd_desktop::window::MainWindow;
use qd_desktop::workspace::Workspaces;

#[allow(dead_code)]
mod common;

use common::*;

/// One table with a value of each kind; the second row holds the other cases.
const EVENTS: &str = r#"create table events(
         id integer primary key,
         payload json,
         note text,
         avatar blob,
         missing text,
         blank text
     );
     insert into events values
         (1, '{"order_id":10421,"amount":"120.00","total":120.50,"big":123456789012345678901234567890,"tags":["first-order"]}',
          'Leave at the door, gate code 4471.' || char(10) || 'Second floor.',
          x'89504E470D0A1A0A0000000D49484452',
          null,
          ''),
         (2, '[1,2]', '{"not": json', x'00FF', 'x', 'y');
     create table docs(id integer primary key, body json);
     insert into docs values
         (1, '{"customer":{"address":{"city":"Hanoi","geo":{"lat":21.03,"lng":105.85}},"tags":["vip"]}}');"#;

const PAYLOAD: &str = r#"{
  "order_id": 10421,
  "amount": "120.00",
  "total": 120.50,
  "big": 123456789012345678901234567890,
  "tags": ["first-order"]
}"#;

/// Row 1 of `events` picked on its number: the JSON column as JSON, the rest typed.
const ROW_ONE: &str = r#"{
  "id": 1,
  "payload": {
    "order_id": 10421,
    "amount": "120.00",
    "total": 120.50,
    "big": 123456789012345678901234567890,
    "tags": ["first-order"]
  },
  "note": "Leave at the door, gate code 4471.\nSecond floor.",
  "avatar": "\\x89504e470d0a1a0a0000000d49484452",
  "missing": null,
  "blank": ""
}"#;

/// Columns of `events` as the grid counts them: the row numbers are column 0.
const PAYLOAD_COL: usize = 2;
const NOTE_COL: usize = 3;
const AVATAR_COL: usize = 4;
const MISSING_COL: usize = 5;
const BLANK_COL: usize = 6;

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn check<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap()
}

fn panel(window: &Window, cx: &App) -> Entity<ValuePanel> {
    main_window(window, cx).read(cx).value_panel().clone()
}

fn present(window: &Window, id: &'static str) -> bool {
    window.try_find(id).is_some()
}

fn bounds(window: &Window, id: &'static str) -> Bounds<Pixels> {
    window.find(id).bounds()
}

fn width(window: &Window, id: &'static str) -> f32 {
    f32::from(bounds(window, id).size.width)
}

/// What the panel shows once it is ready: the column, the view and the text.
async fn shown(cx: &mut TestAppContext, window: AnyWindowHandle) -> (String, View, String) {
    settle(cx, window, "the value", |window, cx| {
        let panel = panel(window, cx).read(cx);
        panel.is_ready() && panel.cell().is_some()
    })
    .await;
    check(cx, window, |window, cx| {
        let panel = panel(window, cx).read(cx);
        (
            panel.cell().unwrap().column.to_string(),
            panel.view().unwrap(),
            panel.text(cx),
        )
    })
}

/// Selects a cell as Find does, out of sight or not, and waits for the panel to show it.
async fn pick(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
) -> (String, View, String) {
    act(cx, window, |window, cx| {
        let table = main_window(window, cx)
            .read(cx)
            .active_query()
            .unwrap()
            .read(cx)
            .shown_table()
            .unwrap();
        table.update(cx, |table, cx| {
            table.set_selected_cell(row, col, cx);
            table.scroll_to_col(col, cx);
        });
    });
    at(cx, window, row, col).await
}

/// Waits for the panel to show the row, as the grid counts its rows, and gives its text.
async fn row_shown(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) -> String {
    settle(cx, window, "the row", |window, cx| {
        let panel = panel(window, cx).read(cx);
        panel.is_ready() && panel.row() == Some(row)
    })
    .await;
    check(cx, window, |window, cx| panel(window, cx).read(cx).text(cx))
}

/// "Copied the value." is over the panel's Copy until it goes, 4 seconds after.
fn copy(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    toast_gone(cx);
    click(cx, window, "value-copy");
    let copied = clipboard(cx);
    toast_gone(cx);
    copied
}

fn toast_gone(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
}

/// Waits for the panel to show the cell, as the grid counts its columns.
async fn at(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
) -> (String, View, String) {
    settle(cx, window, "the cell", |window, cx| {
        let panel = panel(window, cx).read(cx);
        panel.is_ready()
            && panel
                .cell()
                .is_some_and(|shown| (shown.row, shown.col) == (row, col - 1))
    })
    .await;
    shown(cx, window).await
}

/// The pointer comes from elsewhere, as a hand would.
fn tooltip(cx: &mut TestAppContext, window: AnyWindowHandle, over: &str, tip: &str) -> String {
    let over: ElementId = over.to_owned().into();
    act(cx, window, |window, cx| window.hover("result-rows", cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, cx| window.hover(over, cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    let tip: ElementId = tip.to_owned().into();
    let mut said = String::new();
    act(cx, window, |window, _| said = label(window, tip));
    said
}

fn open_sized(cx: &mut TestAppContext, width: f32) -> AnyWindowHandle {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(width), px(760.)),
        })),
        ..Default::default()
    };
    cx.update(|cx| {
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| MainWindow::new(window, cx))
        })
    })
    .unwrap()
    .0
}

/// A window `width` wide whose tab ran `sql` on a SQLite file with `events`, its footer
/// starting with `rows`. With `root`, the workspace is kept there.
async fn ran_in(
    cx: &mut TestAppContext,
    name: &str,
    sql: &str,
    rows: &str,
    width: f32,
    root: Option<&Path>,
) -> AnyWindowHandle {
    let url = format!("sqlite://{}", sqlite_file(name).display());
    build(&url, EVENTS);
    let saved = store(&[("shop", &url)]);
    start(
        cx,
        &saved,
        root.map(|root| Workspaces::open(Some(root.join("workspace")))),
    );
    let window = open_sized(cx, width);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", rows).await;
    window
}

/// The tab of a window opened again runs `select * from events;`.
async fn select_events(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select * from events;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
}

async fn events(cx: &mut TestAppContext, name: &str) -> AnyWindowHandle {
    ran_in(cx, name, "select * from events;", "2 rows", 1200., None).await
}

/// `Space` in the grid and the button open and close the panel beside the grid, 340 wide, and
/// × closes it. In the editor `Space` types a space.
#[gpui_kit::test]
async fn space_and_the_button_open_the_panel_beside_the_grid(cx: &mut TestAppContext) {
    let window = events(cx, "value-open.sqlite").await;
    click(cx, window, cell(0, PAYLOAD_COL));
    check(cx, window, |window, _| {
        assert!(!present(window, "value-panel"), "closed until asked");
        assert_eq!(label(window, "value-panel-button"), "Value Panel");
    });
    press(cx, window, "space");
    let (column, view, _) = shown(cx, window).await;
    assert_eq!((column.as_str(), view), ("payload", View::Json));
    check(cx, window, |window, _| {
        assert_eq!(width(window, "value-panel-area"), 340.);
        let grid = bounds(window, "result-grid");
        let area = bounds(window, "value-panel-area");
        assert_eq!(area.left(), grid.right(), "right of the grid");
        assert_eq!(area.right(), bounds(window, "results").right());
        let grab = bounds(window, "value-panel-splitter");
        assert_eq!(grab.size.width, px(6.));
        assert_eq!(grab.left(), area.left() - px(2.));
        assert_eq!(label(window, "value-head"), "payload json · row 1 · 111 B");
    });
    press(cx, window, "space");
    check(cx, window, |window, _| {
        assert!(!present(window, "value-panel"))
    });

    click(cx, window, "value-panel-button");
    check(cx, window, |window, _| {
        assert!(present(window, "value-panel"))
    });
    assert_eq!(
        tooltip(cx, window, "value-panel-button", "value-panel-tooltip"),
        "Value Panel Space"
    );
    click(cx, window, "value-close");
    check(cx, window, |window, _| {
        assert!(!present(window, "value-panel"))
    });

    click(cx, window, "editor-area");
    press(cx, window, "space");
    check(cx, window, |window, cx| {
        assert!(!present(window, "value-panel"));
        assert!(
            editor_text(window, cx).ends_with(' '),
            "the editor types it"
        );
    });
}

/// The panel goes with the selected cell, by click, keys and Find; several rows picked on the
/// row numbers show no value; the Messages tab has no panel.
#[gpui_kit::test]
async fn the_panel_follows_the_selected_cell(cx: &mut TestAppContext) {
    let window = events(cx, "value-follow.sqlite").await;
    click(cx, window, cell(0, PAYLOAD_COL));
    press(cx, window, "space");
    assert_eq!(shown(cx, window).await.2, PAYLOAD);

    press(cx, window, "right");
    let (column, view, text) = shown(cx, window).await;
    assert_eq!((column.as_str(), view), ("note", View::Text));
    assert_eq!(text, "Leave at the door, gate code 4471.\nSecond floor.");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "value-count"), "2 lines");
        assert!(present(window, "value-wrap"));
    });

    press(cx, window, "down");
    let (column, _, text) = shown(cx, window).await;
    assert_eq!((column.as_str(), text.as_str()), ("note", "{\"not\": json"));

    press(cx, window, "cmd-f");
    act(cx, window, |window, cx| {
        type_text(window, "first-order", cx)
    });
    let (column, _, text) = at(cx, window, 0, PAYLOAD_COL).await;
    assert_eq!((column.as_str(), text.as_str()), ("payload", PAYLOAD));
    press(cx, window, "escape");

    click(cx, window, cell(1, 0));
    row_shown(cx, window, 1).await;
    act(cx, window, |window, cx| {
        window.click_with_modifiers(cell(0, 0), one_more(), cx)
    });
    settle(cx, window, "no value", |window, _| {
        present(window, "value-select")
    })
    .await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "value-select"),
            "Select a cell or a row to see its value.\nA row picked on its number shows as JSON. \
             Several rows show no value."
        );
        assert_eq!(label(window, "value-head"), "Value");
    });

    click(cx, window, "messages-tab");
    check(cx, window, |window, _| {
        assert!(!present(window, "value-panel"), "no grid, no panel");
        assert!(present(window, "value-panel-button"));
    });
}

/// A row picked on its number shows as JSON: keys in the order of the columns, values typed, the
/// JSON column as JSON; Text and Hex are off and say why; Copy copies it. The tab picked for JSON
/// cells does not hold for a row. `↓` goes to the next row; a cell shows its value again.
#[gpui_kit::test]
async fn a_row_picked_on_its_number_shows_as_json(cx: &mut TestAppContext) {
    let window = events(cx, "value-row.sqlite").await;
    click(cx, window, cell(0, PAYLOAD_COL));
    press(cx, window, "space");
    shown(cx, window).await;
    click(cx, window, "value-view-text");
    assert_eq!(shown(cx, window).await.1, View::Text);

    click(cx, window, cell(0, 0));
    assert_eq!(row_shown(cx, window, 0).await, ROW_ONE);
    let size = ROW_ONE
        .lines()
        .map(|line| line.trim().replace("\": ", "\":"))
        .collect::<String>()
        .len();
    check(cx, window, |window, cx| {
        let panel = panel(window, cx).read(cx);
        assert_eq!(panel.view(), Some(View::Json));
        assert!(panel.cell().is_none());
        assert_eq!(
            label(window, "value-head"),
            format!("Row 1 6 columns · {size} B")
        );
        assert_eq!(label(window, "value-count"), "14 lines");
        assert!(present(window, "value-wrap"));
        assert!(!present(window, "value-edit-hint"));
        assert_eq!(window.find("value-view-text").disabled(), Some(true));
        assert_eq!(window.find("value-view-hex").disabled(), Some(true));
    });
    assert_eq!(
        tooltip(cx, window, "value-view-text", "value-view-text-tooltip"),
        "A row shows as JSON."
    );
    assert_eq!(copy(cx, window), ROW_ONE);

    click(cx, window, cell(0, 0));
    press(cx, window, "down");
    let two = row_shown(cx, window, 1).await;
    assert!(
        two.starts_with(
            "{\n  \"id\": 2,\n  \"payload\": [1, 2],\n  \"note\": \"{\\\"not\\\": json\","
        ),
        "{two}"
    );

    click(cx, window, cell(1, NOTE_COL));
    let (column, view, text) = shown(cx, window).await;
    assert_eq!((column.as_str(), view), ("note", View::Text));
    assert_eq!(text, "{\"not\": json");
}

/// In a row, JSON shows two levels inside its column; deeper objects and arrays are `{…}` and
/// `[…]`. Copy and the cell itself have every level.
#[gpui_kit::test]
async fn a_row_folds_json_deeper_than_two_levels(cx: &mut TestAppContext) {
    let window = ran_in(
        cx,
        "value-row-deep.sqlite",
        "select * from docs;",
        "1 row",
        1200.,
        None,
    )
    .await;
    click(cx, window, cell(0, 1));
    press(cx, window, "space");
    shown(cx, window).await;
    click(cx, window, cell(0, 0));
    assert_eq!(
        row_shown(cx, window, 0).await,
        r#"{
  "id": 1,
  "body": {
    "customer": {
      "address": {
        "city": "Hanoi",
        "geo": {…}
      },
      "tags": ["vip"]
    }
  }
}"#
    );
    let copied = copy(cx, window);
    assert!(
        copied.contains(
            "\"geo\": {\n          \"lat\": 21.03,\n          \"lng\": 105.85\n        }"
        ),
        "{copied}"
    );
    let (_, view, text) = pick(cx, window, 0, 2).await;
    assert_eq!(view, View::Json);
    assert!(text.contains("\"lat\": 21.03"), "{text}");
}

/// JSON opens on JSON, a binary value on Hex, the rest on Text; a tab the value can't take is
/// off and says why; a tab picked holds for the next values of its kind.
#[gpui_kit::test]
async fn a_value_opens_on_the_tab_of_its_kind(cx: &mut TestAppContext) {
    let window = events(cx, "value-tabs.sqlite").await;
    click(cx, window, cell(0, AVATAR_COL));
    press(cx, window, "space");
    let (_, view, text) = shown(cx, window).await;
    assert_eq!(view, View::Hex);
    assert_eq!(
        text,
        "00000000  89 50 4E 47 0D 0A 1A 0A  .PNG....\n00000008  00 00 00 0D 49 48 44 52  ....IHDR"
    );
    check(cx, window, |window, _| {
        assert_eq!(label(window, "value-count"), "16 bytes");
        assert!(!present(window, "value-wrap"), "Hex does not wrap");
    });
    assert_eq!(
        tooltip(cx, window, "value-view-json", "value-view-json-tooltip"),
        "The value is not JSON."
    );

    // ← passes over JSON, which is off, to Text; → goes back to Hex.
    click(cx, window, "value-body");
    press(cx, window, "shift-tab");
    press(cx, window, "left");
    assert_eq!(shown(cx, window).await.1, View::Text);
    press(cx, window, "right");
    assert_eq!(shown(cx, window).await.1, View::Hex);

    let (_, view, text) = pick(cx, window, 0, NOTE_COL).await;
    assert_eq!(view, View::Text);
    assert!(text.starts_with("Leave"));
    assert_eq!(
        tooltip(cx, window, "value-view-hex", "value-view-hex-tooltip"),
        "Only for binary values."
    );
    click(cx, window, "value-view-json");
    pause(cx).await;
    assert_eq!(
        shown(cx, window).await.1,
        View::Text,
        "an off tab does nothing"
    );

    let (_, view, text) = pick(cx, window, 1, NOTE_COL).await;
    assert_eq!(view, View::Text, "text that is not JSON stays text");
    assert_eq!(text, "{\"not\": json");

    let (_, view, _) = pick(cx, window, 0, PAYLOAD_COL).await;
    assert_eq!(view, View::Json);
    click(cx, window, "value-view-text");
    let (_, view, text) = shown(cx, window).await;
    assert_eq!(view, View::Text);
    assert!(
        text.starts_with(r#"{"order_id":10421,"amount""#),
        "as stored"
    );
    let (_, view, text) = pick(cx, window, 1, PAYLOAD_COL).await;
    assert_eq!(
        (view, text.as_str()),
        (View::Text, "[1,2]"),
        "the pick holds for JSON"
    );
    let (_, view, _) = pick(cx, window, 1, AVATAR_COL).await;
    assert_eq!(view, View::Hex, "but not for another kind");
    click(cx, window, "value-view-text");
    assert_eq!(
        shown(cx, window).await.2,
        "\\x00ff",
        "as the grid writes it"
    );

    let (_, view, text) = pick(cx, window, 0, PAYLOAD_COL).await;
    assert_eq!(view, View::Text);
    click(cx, window, "value-view-json");
    assert_eq!(shown(cx, window).await.2, PAYLOAD);
    let (_, view, text2) = pick(cx, window, 1, PAYLOAD_COL).await;
    assert_eq!((view, text2.as_str()), (View::Json, "[1, 2]"));
    assert_ne!(text, text2);
}

/// NULL says it is not an empty text and copies nothing; an empty text copies as one. Copy
/// takes the tab's text: JSON formatted, Hex as one run of digits.
#[gpui_kit::test]
async fn null_and_an_empty_text_differ(cx: &mut TestAppContext) {
    let window = events(cx, "value-null.sqlite").await;
    click(cx, window, cell(0, MISSING_COL));
    press(cx, window, "space");
    settle(cx, window, "NULL", |window, _| {
        present(window, "value-null")
    })
    .await;
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
    let copied = copy(cx, window);
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "value-null"),
            "NULL\nNo value. Not the same as an empty text."
        );
        assert_eq!(label(window, "value-head"), "missing TEXT · row 1");
        assert!(!present(window, "value-count"));
        assert!(!present(window, "value-wrap"));
    });
    assert_eq!(copied, "before", "Copy is off");

    pick(cx, window, 0, BLANK_COL).await;
    settle(cx, window, "the empty text", |window, _| {
        present(window, "value-empty-text")
    })
    .await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "value-empty-text"),
            "Empty text\nThe value is a text with no characters, not NULL."
        );
        assert_eq!(label(window, "value-head"), "blank TEXT · row 1 · 0 B");
    });
    click(cx, window, "value-copy");
    assert_eq!(clipboard(cx), "");
    check(cx, window, |window, _| {
        assert!(
            window
                .find("toast")
                .label()
                .unwrap_or_default()
                .contains("Copied the value.")
        );
    });
    toast_gone(cx);

    pick(cx, window, 0, PAYLOAD_COL).await;
    assert_eq!(copy(cx, window), PAYLOAD);
    pick(cx, window, 0, AVATAR_COL).await;
    assert_eq!(copy(cx, window), "89504E470D0A1A0A0000000D49484452");
}

/// "Copied the value." shows over the Copy just clicked; with the pointer still there it goes after
/// 4 seconds all the same. A pointer that moves onto it holds it.
#[gpui_kit::test]
async fn the_toast_over_copy_goes_while_the_pointer_stays(cx: &mut TestAppContext) {
    let window = events(cx, "value-toast.sqlite").await;
    click(cx, window, cell(0, PAYLOAD_COL));
    press(cx, window, "space");
    shown(cx, window).await;
    click(cx, window, "value-copy");
    check(cx, window, |window, _| {
        let copy = bounds(window, "value-copy");
        assert!(
            bounds(window, "toast").contains(&copy.center()),
            "the toast is over Copy"
        );
    });
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    check(cx, window, |window, _| assert!(present(window, "toast")));
    cx.executor().advance_clock(Duration::from_millis(1500));
    cx.run_until_parked();
    check(cx, window, |window, _| {
        assert!(!present(window, "toast"), "gone with the pointer still")
    });

    click(cx, window, "value-copy");
    act(cx, window, |window, cx| window.hover("toast", cx));
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    check(cx, window, |window, _| {
        assert!(
            present(window, "toast"),
            "held by a pointer that moved onto it"
        )
    });
    act(cx, window, |window, cx| window.hover("value-head", cx));
    cx.executor().advance_clock(Duration::from_millis(4500));
    cx.run_until_parked();
    check(cx, window, |window, _| assert!(!present(window, "toast")));
}

/// A value of 4 MB shows its first 256 KB and copies all of it; JSON over 1 MB is not
/// formatted; a binary value shows its first 64 KB.
#[gpui_kit::test]
async fn a_large_value_is_cut_and_copied_whole(cx: &mut TestAppContext) {
    let sql = "select replace(hex(zeroblob(419430)), '00', 'log line ' || char(10)) as body, \
               '[' || replace(hex(zeroblob(300000)), '00', '1234,') || '0]' as list, \
               zeroblob(100000) as data;";
    let window = ran_in(cx, "value-large.sqlite", sql, "1 row", 1200., None).await;
    click(cx, window, cell(0, 1));
    press(cx, window, "space");
    let (_, view, text) = shown(cx, window).await;
    assert_eq!(view, View::Text);
    assert_eq!(text.len(), 256 * 1024);
    assert!(text.starts_with("log line \nlog line \n"));
    pause(cx).await;
    check(cx, window, |window, _| {
        assert!(
            !present(window, "value-edit-hint"),
            "a result that can't be edited"
        );
        assert_eq!(label(window, "value-head"), "body row 1 · 4 MB");
        assert_eq!(
            label(window, "value-cut"),
            "Showing the first 256 KB of 4 MB. Copy copies all of it."
        );
        assert_eq!(label(window, "value-count"), "419,431 lines");
    });
    assert_eq!(copy(cx, window).len(), 419_430 * 10);

    let (_, view, text) = pick(cx, window, 0, 2).await;
    assert_eq!(view, View::Text, "JSON over 1 MB opens on Text");
    assert!(text.starts_with("[1234,1234,"));
    assert_eq!(
        tooltip(cx, window, "value-view-json", "value-view-json-tooltip"),
        "Too large to format (1.4 MB)."
    );

    let (_, view, text) = pick(cx, window, 0, 3).await;
    assert_eq!(view, View::Hex);
    assert_eq!(text.lines().count(), 64 * 1024 / 8);
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "value-cut"),
            "Showing the first 64 KB of 97.7 KB. Copy copies all of it."
        );
        assert_eq!(label(window, "value-count"), "100,000 bytes");
    });
    assert_eq!(copy(cx, window), "00".repeat(100_000));
}

fn drag_panel(window: &mut Window, by: f32, cx: &mut App) {
    let from = bounds(window, "value-panel-splitter").center();
    window.drag(from, point(from.x + px(by), from.y), cx);
}

/// A window that gets its new size at once, as with a tile or a full screen left: the panel and
/// what follows from its width are right without anything else drawing the window.
#[gpui_kit::test]
async fn the_panel_follows_a_window_that_shrinks_at_once(cx: &mut TestAppContext) {
    let sql = "select * from events;";
    let window = ran_in(cx, "value-size.sqlite", sql, "2 rows", 1600., None).await;
    click(cx, window, cell(0, AVATAR_COL));
    press(cx, window, "space");
    shown(cx, window).await;
    act(cx, window, |window, cx| drag_panel(window, -1000., cx));
    shown(cx, window).await;
    let bytes = check(cx, window, |window, cx| {
        assert!(width(window, "value-panel-area") > 520.);
        panel(window, cx).read(cx).per_line()
    });
    assert_eq!(bytes, 16);
    for wide in [1000., 720.] {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(wide), px(760.)));
        cx.update_window(window, |_, window, cx| {
            let half = width(window, "result-body") / 2.;
            assert_eq!(width(window, "value-panel-area"), half.max(240.));
            assert_eq!(panel(window, cx).read(cx).per_line(), 8);
        })
        .unwrap();
    }
}

/// The splitter takes the panel from 240 to half of the grid and the panel; from 520 Hex has 16
/// bytes a line. The width and the panel kept open are in `workspace.json` after quitting.
#[gpui_kit::test]
async fn the_splitter_and_the_layout_keep_the_panel(cx: &mut TestAppContext) {
    let root = empty_dir();
    let window = ran_in(
        cx,
        "value-split.sqlite",
        "select * from events;",
        "2 rows",
        1400.,
        Some(&root),
    )
    .await;
    click(cx, window, cell(0, AVATAR_COL));
    press(cx, window, "space");
    shown(cx, window).await;
    let body = check(cx, window, |window, _| width(window, "result-body"));
    act(cx, window, |window, cx| drag_panel(window, -1000., cx));
    let (_, _, text) = shown(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(width(window, "value-panel-area"), body / 2., "half at most");
        assert_eq!(panel(window, cx).read(cx).per_line(), 16);
    });
    assert_eq!(
        text,
        "00000000  89 50 4E 47 0D 0A 1A 0A  00 00 00 0D 49 48 44 52  .PNG........IHDR"
    );
    act(cx, window, |window, cx| drag_panel(window, 2000., cx));
    let (_, _, text) = shown(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(width(window, "value-panel-area"), 240.);
        assert_eq!(panel(window, cx).read(cx).per_line(), 8);
    });
    assert_eq!(text.lines().count(), 2);
    act(cx, window, |window, cx| drag_panel(window, -160.5, cx));
    check(cx, window, |window, _| {
        assert_eq!(width(window, "value-panel-area"), 400.5);
    });
    cx.run_until_parked();
    let layout = layout_in(&root);
    assert_eq!(layout["value_panel"], true);
    assert_eq!(layout["value_panel_width"], 400.5);

    let window = reopen(cx, window, &root);
    select_events(cx, window).await;
    click(cx, window, cell(0, NOTE_COL));
    shown(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(width(window, "value-panel-area"), 400.5, "kept");
    });
    press(cx, window, "space");
    cx.run_until_parked();
    assert_eq!(layout_in(&root)["value_panel"], false);
    assert_eq!(layout_in(&root)["value_panel_width"], 400.5);

    // Written once the window is gone: closing it writes the layout.
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    let dir = root.join("workspace");
    let mut index: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    index["layout"]["value_panel"] = serde_json::json!("open");
    index["layout"]["value_panel_width"] = serde_json::json!(-3);
    fs::write(dir.join("workspace.json"), index.to_string()).unwrap();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(Workspaces::open(Some(dir.clone())));
    });
    let window = open_sized(cx, 1400.);
    select_events(cx, window).await;
    click(cx, window, cell(0, NOTE_COL));
    check(cx, window, |window, _| {
        assert!(!present(window, "value-panel"), "unreadable: closed");
    });
    press(cx, window, "space");
    shown(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(width(window, "value-panel-area"), 340.);
    });
}

fn layout_in(root: &Path) -> serde_json::Value {
    let text = fs::read_to_string(root.join("workspace").join("workspace.json")).unwrap();
    let index: serde_json::Value = serde_json::from_str(&text).unwrap();
    index["layout"].clone()
}

fn reopen(cx: &mut TestAppContext, window: AnyWindowHandle, root: &Path) -> AnyWindowHandle {
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(Workspaces::open(Some(root.join("workspace"))));
    });
    let window = open_sized(cx, 1400.);
    cx.executor().allow_parking();
    window
}

/// An editable result says how to change a cell. A cell being edited types `Space`, and the
/// panel shows the edit once it is kept.
#[gpui_kit::test]
async fn an_editable_result_says_how_to_change_a_cell(cx: &mut TestAppContext) {
    let window = events(cx, "value-edit.sqlite").await;
    click(cx, window, cell(1, NOTE_COL));
    press(cx, window, "space");
    shown(cx, window).await;
    settle(cx, window, "the hint", |window, _| {
        present(window, "value-edit-hint")
    })
    .await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "value-edit-hint"),
            format!("To change it, edit the cell ({}).", shown_key("enter"))
        );
    });

    press(cx, window, "enter");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "a", cx);
    });
    press(cx, window, "space");
    act(cx, window, |window, cx| type_text(window, "b", cx));
    check(cx, window, |window, _| {
        assert!(present(window, "value-panel"), "Space went to the cell");
    });
    press(cx, window, "enter");
    let (_, _, text) = shown(cx, window).await;
    settle(cx, window, "the edit", |window, cx| {
        panel(window, cx).read(cx).text(cx) == "a b"
    })
    .await;
    assert_ne!(text, "");
}

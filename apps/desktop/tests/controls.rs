//! The keys of the shared controls: menus, pickers, lists and segmented controls, on the screens
//! that use them; and the date and time picker, on a window of its own until a screen uses it.

use chrono::FixedOffset;
use gpui_kit::test::{TestSupportExt as _, TestWindowExt as _};
use gpui_kit::{
    Action as _, AnyWindowHandle, App, AppContext as _, Context, ElementId, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestAppContext, Window,
    WindowOptions, div, px, size,
};
use qd_desktop::ShowSettings;
use qd_desktop::date_text::{self, Kind};
use qd_desktop::ui::Size;
use qd_desktop::ui::date_picker::{DatePicker, DatePickerEvent};

#[allow(dead_code)]
mod common;

use common::*;

const SCRATCH: &str = "sqlite:///tmp/qd-desktop-scratch.db";

fn visible(window: &Window, id: impl Into<ElementId>) -> bool {
    window.try_find(id).is_some_and(|found| found.visible())
}

/// A window on an empty store, with the connection dialog open once the store is read: its
/// Environment lists Production, Staging and Development.
async fn new_connection(cx: &mut TestAppContext) -> AnyWindowHandle {
    let window = open(cx, &store(&[]));
    settle(cx, window, "the first-run button", |window, _| {
        shows(window, "new-connection")
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["cmd-n"], cx));
    window
}

/// ↑ ↓ Home End move in a right-click menu and pass over the rows that are off; `Enter` chooses,
/// `Esc` closes the menu and nothing else.
#[gpui_kit::test]
async fn the_keys_move_in_a_menu_over_the_rows_that_are_off(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[("scratch", SCRATCH)]));
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        assert_eq!(window.find("menu-disconnect").disabled(), Some(true));
        keys(window, &["escape"], cx);
        assert!(!shows(window, "connection-menu"));

        window.right_click(row(0), cx);
        window.render_frame(cx);
        // Delete, Move to Folder…, Duplicate, Edit.
        keys(window, &["end", "up", "up", "up", "enter"], cx);
        assert!(!shows(window, "connection-menu"));
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "connection-dialog"), "Edit opens the dialog");
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "connection-dialog"));
        assert_eq!(groups(window), ["No Connection"]);
        window.right_click(row(0), cx);
        window.render_frame(cx);
        keys(window, &["end", "home", "enter"], cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(
            groups(window),
            ["scratch", "No Connection"],
            "New Tab is the first row"
        );
        assert_eq!(tabs(window), ["Query 2"]);
    });
}

/// `Enter`, ↓ and `Space` open a picker's menu; `Esc` closes it alone and the focus goes back to
/// the picker. A letter jumps to the first choice that starts with it.
#[gpui_kit::test]
async fn a_picker_opens_from_its_keys_and_takes_the_focus_back(cx: &mut TestAppContext) {
    let window = new_connection(cx).await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "connection-dialog"));
        window.click("field-password", cx);
        keys(window, &["tab"], cx);
        assert_eq!(window.find("field-folder").focused(), Some(true));
        keys(window, &["tab"], cx);
        assert_eq!(window.find("field-environment").focused(), Some(true));
        for key in ["enter", "down", "space"] {
            keys(window, &[key], cx);
            assert!(shows(window, "environment-menu"), "{key} opens the menu");
            keys(window, &["escape"], cx);
            assert!(!shows(window, "environment-menu"), "Esc after {key}");
            assert!(
                shows(window, "connection-dialog"),
                "Esc closes the menu alone"
            );
            assert_eq!(window.find("field-environment").focused(), Some(true));
        }
        keys(window, &["enter", "s", "enter"], cx);
        assert!(!shows(window, "environment-menu"));
        assert_eq!(label(window, "field-environment"), "Staging");
        assert_eq!(window.find("field-environment").focused(), Some(true));
    });
}

/// A click on a picker leaves the focus where it was, as a pop-up button of macOS does: after a
/// choice made with the mouse, `Enter` is the dialog's, and does not open the menu again.
#[gpui_kit::test]
async fn a_click_on_a_picker_leaves_the_focus_where_it_was(cx: &mut TestAppContext) {
    let window = new_connection(cx).await;
    act(cx, window, |window, cx| {
        window.click("field-name", cx);
        window.render_frame(cx);
        window.click("field-environment", cx);
        window.render_frame(cx);
        assert!(shows(window, "environment-menu"));
        window.click(("environment-choice", 1usize), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "field-environment"), "Staging");
        assert_eq!(window.find("field-environment").focused(), Some(false));
        keys(window, &["enter"], cx);
        assert!(!shows(window, "environment-menu"));
    });
}

/// A menu of more than 12 items has a filter. ↓ moves in what it shows, a filter that matches
/// nothing says so, and the first `Esc` clears the filter before the next one closes.
#[gpui_kit::test]
async fn a_long_menu_filters_and_esc_clears_the_filter_first(cx: &mut TestAppContext) {
    let names: Vec<String> = (1..=13).map(|n| format!("db-{n:02}")).collect();
    let connections: Vec<(&str, &str)> =
        names.iter().map(|name| (name.as_str(), SCRATCH)).collect();
    let window = open(cx, &store(&connections));
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(12)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.click("new-tab", cx);
        window.render_frame(cx);
        window.click("connection", cx);
        window.render_frame(cx);
        assert!(shows(window, "connection-picker"));
        assert!(shows(window, "menu-filter"));
        type_text(window, "db-1", cx);
        assert!(!visible(window, ("pick", 0usize)), "db-01 is filtered out");
        assert!(visible(window, ("pick", 9usize)), "db-10 stays");
        assert!(!visible(window, "pick-new"));
        type_text(window, "x", cx);
        assert!(shows(window, "menu-nothing"));
        assert!(label(window, "menu-nothing").contains("db-1x"));
        keys(window, &["escape"], cx);
        assert!(
            shows(window, "connection-picker"),
            "the first Esc clears the filter"
        );
        assert!(visible(window, ("pick", 0usize)));
        keys(window, &["escape"], cx);
        assert!(!shows(window, "connection-picker"));

        window.click("connection", cx);
        window.render_frame(cx);
        type_text(window, "db-1", cx);
    });
    // The menu hears of the text once the update ends, as between two keys of a person.
    act(cx, window, |window, cx| {
        keys(window, &["down", "enter"], cx);
        assert!(!shows(window, "connection-picker"));
    });
    settle(cx, window, "db-11 on the tab", |window, _| {
        label(window, "connection") == "db-11"
    })
    .await;
}

/// ↑ ↓ Home End move in a list, and a letter goes to the next row that starts with it.
#[gpui_kit::test]
async fn the_settings_pages_follow_the_arrows_and_the_letters(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        window.dispatch_action(ShowSettings.boxed_clone(), cx)
    });
    settle(cx, window, "Settings", |window, _| {
        shows(window, "settings-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        let shown = |window: &Window| {
            (0..4usize).find(|ix| window.find(("settings-page", *ix)).selected() == Some(true))
        };
        window.click(("settings-page", 0usize), cx);
        window.render_frame(cx);
        let steps: [(&str, usize); 7] = [
            ("down", 1),
            ("end", 3),
            ("home", 0),
            ("k", 2),
            ("e", 3),
            ("e", 1),
            ("up", 0),
        ];
        for (key, page) in steps {
            keys(window, &[key], cx);
            assert_eq!(shown(window), Some(page), "after {key}");
        }
    });
}

/// ← → move between the choices of a segmented control and stop at its ends.
#[gpui_kit::test]
async fn the_arrows_move_between_the_choices_of_a_segmented_control(cx: &mut TestAppContext) {
    let window = new_connection(cx).await;
    act(cx, window, |window, cx| {
        let on = |window: &Window, id: &'static str| window.find(id).selected() == Some(true);
        window.click("page-ssh", cx);
        window.render_frame(cx);
        window.click("field-ssh", cx);
        window.render_frame(cx);
        window.click("ssh-auth-password", cx);
        window.render_frame(cx);
        assert!(on(window, "ssh-auth-password"));
        keys(window, &["right"], cx);
        assert!(on(window, "ssh-auth-key"));
        keys(window, &["right", "right", "right"], cx);
        assert!(on(window, "ssh-auth-agent"), "→ stops at the last choice");
        keys(window, &["left"], cx);
        assert!(on(window, "ssh-auth-key"));
        keys(window, &["left", "left", "left"], cx);
        assert!(
            on(window, "ssh-auth-password"),
            "← stops at the first choice"
        );
    });
}

/// Three pickers, as a filter would hold them: a date, a timestamp, and a timestamp with time
/// zone whose values are in +07:00, in the small size.
struct Pickers {
    date: Entity<DatePicker>,
    stamp: Entity<DatePicker>,
    zoned: Entity<DatePicker>,
    enters: usize,
    _subscriptions: Vec<Subscription>,
}

impl Pickers {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ict = FixedOffset::east_opt(7 * 3600).unwrap();
        let date = cx.new(|cx| DatePicker::new("date", Kind::Date, Size::Regular, window, cx));
        let stamp =
            cx.new(|cx| DatePicker::new("stamp", Kind::DateTime, Size::Regular, window, cx));
        let zoned =
            cx.new(|cx| DatePicker::new("zoned", Kind::Zoned(ict), Size::Small, window, cx));
        let subscriptions = [&date, &stamp, &zoned]
            .map(|picker| {
                cx.subscribe(picker, |this, _, event: &DatePickerEvent, _| {
                    if matches!(event, DatePickerEvent::Enter) {
                        this.enters += 1;
                    }
                })
            })
            .into();
        Self {
            date,
            stamp,
            zoned,
            enters: 0,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for Pickers {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p(px(24.))
            .flex()
            .gap(px(24.))
            .child(div().w(px(240.)).child(self.date.clone()))
            .child(div().w(px(240.)).child(self.stamp.clone()))
            .child(div().w(px(268.)).child(self.zoned.clone()))
            .child(
                div()
                    .id("elsewhere")
                    .test_support()
                    .w(px(80.))
                    .h(px(40.))
                    .on_click(|_, _, _| {}),
            )
    }
}

fn pickers(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Pickers>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        qd_desktop::theme::init(cx);
        qd_desktop::bind_keys(cx);
    });
    let options = WindowOptions {
        window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds {
            origin: Default::default(),
            size: size(px(1000.), px(600.)),
        })),
        ..Default::default()
    };
    let (window, host) = cx
        .update(|cx| {
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Pickers::new(window, cx))
            })
        })
        .unwrap();
    // A field tells it lost the focus only in the active window.
    act(cx, window, |window, _| window.activate_window());
    cx.run_until_parked();
    (window, host)
}

fn text(pickers: &Entity<Pickers>, which: &str, cx: &App) -> String {
    let pickers = pickers.read(cx);
    let picker = match which {
        "date" => &pickers.date,
        "stamp" => &pickers.stamp,
        _ => &pickers.zoned,
    };
    picker.read(cx).text(cx).to_string()
}

fn day(picker: &str, date: &str) -> ElementId {
    SharedString::from(format!("{picker}-day-{date}")).into()
}

fn id(picker: &str, part: &str) -> ElementId {
    SharedString::from(format!("{picker}-{part}")).into()
}

/// Puts `typed` into the field of `picker` and presses `Enter`. What the field tells its picker
/// arrives when the update ends, so each step is an update of its own.
fn enter(cx: &mut TestAppContext, window: AnyWindowHandle, picker: &str, typed: &str) {
    act(cx, window, |window, cx| {
        window.click(id(picker, "input"), cx);
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, typed, cx);
        keys(window, &["enter"], cx);
    });
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, pressed: &[&str]) {
    act(cx, window, |window, cx| keys(window, pressed, cx));
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, on: impl Into<ElementId>) {
    act(cx, window, |window, cx| {
        window.click(on, cx);
        window.render_frame(cx);
    });
}

/// Replaces the text of the focused field.
fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, typed: &str) {
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, typed, cx);
    });
}

fn problem(window: &Window, picker: &str) -> Option<String> {
    window
        .try_find(id(picker, "problem"))
        .filter(|found| found.visible())
        .and_then(|found| found.label().map(str::to_owned))
}

fn picked(window: &Window, picker: &str, date: &str) -> bool {
    window.find(day(picker, date)).selected() == Some(true)
}

fn is_open(window: &Window, picker: &str) -> bool {
    visible(window, id(picker, "popup"))
}

/// The field reads ISO typed in several forms and writes it back whole; a wrong part is named under
/// the field when the focus leaves it or on `Enter`, followed while it stays wrong, gone once it
/// reads.
#[gpui_kit::test]
async fn a_date_field_reads_iso_and_says_what_is_wrong(cx: &mut TestAppContext) {
    let (window, host) = pickers(cx);
    enter(cx, window, "stamp", "2026-12-4T9:05");
    act(cx, window, |window, cx| {
        assert_eq!(text(&host, "stamp", cx), "2026-12-04 09:05:00");
        assert_eq!(host.read(cx).enters, 1, "Enter is told to the screen");
        assert_eq!(problem(window, "stamp"), None);
    });
    press(cx, window, &["cmd-z"]);
    act(cx, window, |_, cx| {
        assert_eq!(
            text(&host, "stamp", cx),
            "2026-12-4T9:05",
            "the text written back is undone as typing is"
        );
    });

    enter(cx, window, "stamp", "2026-13-04");
    act(cx, window, |window, cx| {
        assert_eq!(
            problem(window, "stamp").as_deref(),
            Some("Not a date: the month is 1 to 12.")
        );
        assert_eq!(text(&host, "stamp", cx), "2026-13-04", "a wrong text stays");
    });
    retype(cx, window, "2026-02-29");
    act(cx, window, |window, _| {
        assert_eq!(
            problem(window, "stamp").as_deref(),
            Some("Not a date: February 2026 has 28 days."),
            "the line follows the text while it is wrong"
        );
    });
    retype(cx, window, "2028-02-29");
    act(cx, window, |window, _| {
        assert_eq!(problem(window, "stamp"), None, "gone once it reads");
    });

    click(cx, window, id("date", "input"));
    act(cx, window, |window, cx| type_text(window, "yesterday", cx));
    act(cx, window, |window, cx| {
        assert_eq!(problem(window, "date"), None, "nothing while typing");
        assert_eq!(
            text(&host, "stamp", cx),
            "2028-02-29 00:00:00",
            "the field left reads whole"
        );
    });
    click(cx, window, id("stamp", "input"));
    act(cx, window, |window, _| {
        assert_eq!(
            problem(window, "date").as_deref(),
            Some("Not a date: write it as YYYY-MM-DD."),
            "the focus left the field"
        );
    });

    enter(cx, window, "date", "2026-12-04 10:00");
    enter(cx, window, "stamp", "2026-12-04 24:00");
    act(cx, window, |window, _| {
        assert_eq!(
            problem(window, "date").as_deref(),
            Some("Not a date: write it as YYYY-MM-DD."),
            "a date takes no time"
        );
        assert_eq!(
            problem(window, "stamp").as_deref(),
            Some("Not a time: the hour is 0 to 23.")
        );
    });
    enter(cx, window, "stamp", "");
    act(cx, window, |window, _| {
        assert_eq!(problem(window, "stamp"), None, "an empty field is no value");
    });
}

/// The calendar opens under the field on the month of the value with its day picked; weeks run
/// Monday to Sunday over the days of the month, the days of the months around in the first and
/// last weeks.
#[gpui_kit::test]
async fn the_calendar_opens_on_the_value_with_weeks_from_monday(cx: &mut TestAppContext) {
    let (window, host) = pickers(cx);
    enter(cx, window, "stamp", "2026-12-04 14:30");
    act(cx, window, |window, _| assert!(!is_open(window, "stamp")));
    click(cx, window, id("stamp", "calendar"));
    act(cx, window, |window, cx| {
        assert!(is_open(window, "stamp"));
        assert_eq!(label(window, id("stamp", "month")), "December 2026");
        assert!(picked(window, "stamp", "2026-12-04"));
        assert!(!picked(window, "stamp", "2026-12-05"));
        assert_eq!(
            label(window, day("stamp", "2026-12-04")),
            "Friday, December 4, 2026"
        );
        let monday = window.find(day("stamp", "2026-11-30"));
        assert_eq!(monday.description(), Some("Another month"));
        let first = window.find(day("stamp", "2026-12-01"));
        assert!(monday.bounds().origin.x < first.bounds().origin.x);
        assert_eq!(monday.bounds().origin.y, first.bounds().origin.y);
        assert!(window.try_find(day("stamp", "2027-01-03")).is_some());
        assert!(
            window.try_find(day("stamp", "2027-01-04")).is_none(),
            "December 2026 takes five weeks"
        );
        let field = window.find(id("stamp", "input")).bounds();
        let popup = window.find(id("stamp", "popup")).bounds();
        assert_eq!(popup.size.width, px(268.));
        assert!(popup.origin.y >= field.origin.y + field.size.height);
        assert_eq!(popup.origin.x, field.origin.x);
        assert_eq!(text(&host, "stamp", cx), "2026-12-04 14:30:00");
    });
    press(cx, window, &["escape"]);
    click(cx, window, id("date", "calendar"));
    act(cx, window, |window, _| {
        let today = date_text::now(Kind::Date).date;
        let shown = today.format("%Y-%m-%d").to_string();
        assert_eq!(
            window.find(day("date", &shown)).description(),
            Some("Today"),
            "an empty field opens on today's month"
        );
        assert!(!picked(window, "date", &shown), "nothing is picked yet");
        assert!(
            window.try_find(id("date", "time")).is_none(),
            "a date has no time row"
        );
    });
}

/// ← → ↑ ↓ move the picked day across months and years; `Enter` writes it, `Esc` drops it; ↓ in
/// the field opens the calendar; the focus is back in the field after either.
#[gpui_kit::test]
async fn the_keys_move_the_day_and_enter_writes_it(cx: &mut TestAppContext) {
    let (window, host) = pickers(cx);
    enter(cx, window, "stamp", "2026-12-30 08:00");
    press(cx, window, &["down"]);
    act(cx, window, |window, _| {
        assert!(is_open(window, "stamp"), "↓ opens the calendar");
        assert_eq!(window.find(id("stamp", "days")).focused(), Some(true));
    });
    press(cx, window, &["right", "right"]);
    act(cx, window, |window, cx| {
        assert_eq!(label(window, id("stamp", "month")), "January 2027");
        assert!(picked(window, "stamp", "2027-01-01"));
        assert_eq!(text(&host, "stamp", cx), "2026-12-30 08:00:00", "a draft");
    });
    press(cx, window, &["enter"]);
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "stamp"));
        assert_eq!(text(&host, "stamp", cx), "2027-01-01 08:00:00");
        assert_eq!(window.find(id("stamp", "input")).focused(), Some(true));
    });

    press(cx, window, &["down", "up", "left"]);
    act(cx, window, |window, _| {
        assert_eq!(label(window, id("stamp", "month")), "December 2026");
        assert!(picked(window, "stamp", "2026-12-24"));
    });
    press(cx, window, &["down"]);
    act(cx, window, |window, _| {
        assert!(picked(window, "stamp", "2026-12-31"));
    });
    press(cx, window, &["escape"]);
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "stamp"));
        assert_eq!(
            text(&host, "stamp", cx),
            "2027-01-01 08:00:00",
            "Esc drops it"
        );
        assert_eq!(window.find(id("stamp", "input")).focused(), Some(true));
    });

    press(cx, window, &["down"]);
    click(cx, window, id("stamp", "next-month"));
    click(cx, window, id("stamp", "next-month"));
    act(cx, window, |window, _| {
        assert_eq!(label(window, id("stamp", "month")), "March 2027");
    });
    for _ in 0..3 {
        click(cx, window, id("stamp", "previous-month"));
    }
    act(cx, window, |window, _| {
        assert_eq!(label(window, id("stamp", "month")), "December 2026");
        assert!(
            picked(window, "stamp", "2027-01-01"),
            "the picked day stays picked"
        );
    });
    press(cx, window, &["escape"]);

    enter(cx, window, "date", "2026-12-04");
    press(cx, window, &["down", "right", "enter"]);
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "date"));
        assert_eq!(text(&host, "date", cx), "2026-12-05");
        assert_eq!(
            host.read(cx).enters,
            2,
            "Enter in the calendar is not the field's"
        );
    });
}

/// A day picked and the time row are a draft until Done; Done is off while no day is picked or a
/// part of the time is wrong. The fraction of a second stays while the time does. A press
/// outside, or on the calendar's button, closes it without writing.
#[gpui_kit::test]
async fn done_writes_the_draft_and_a_press_outside_drops_it(cx: &mut TestAppContext) {
    let (window, host) = pickers(cx);
    click(cx, window, id("stamp", "calendar"));
    act(cx, window, |window, _| {
        assert_eq!(window.find(id("stamp", "done")).disabled(), Some(true));
    });
    press(cx, window, &["escape"]);

    enter(cx, window, "stamp", "2026-12-04");
    click(cx, window, id("stamp", "calendar"));
    click(cx, window, day("stamp", "2026-12-09"));
    act(cx, window, |window, cx| {
        assert!(picked(window, "stamp", "2026-12-09"));
        assert!(is_open(window, "stamp"), "a click picks, Done writes");
        assert_eq!(text(&host, "stamp", cx), "2026-12-04 00:00:00");
    });
    click(cx, window, id("stamp", "hour"));
    retype(cx, window, "25");
    act(cx, window, |window, _| {
        assert_eq!(window.find(id("stamp", "done")).disabled(), Some(true));
    });
    retype(cx, window, "9");
    act(cx, window, |window, _| {
        assert_ne!(window.find(id("stamp", "done")).disabled(), Some(true));
    });
    click(cx, window, id("stamp", "minute"));
    retype(cx, window, "05");
    click(cx, window, id("stamp", "done"));
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "stamp"));
        assert_eq!(text(&host, "stamp", cx), "2026-12-09 09:05:00");
    });

    enter(cx, window, "stamp", "2026-12-04 14:30:00.25");
    press(cx, window, &["down", "right", "enter"]);
    act(cx, window, |_, cx| {
        assert_eq!(text(&host, "stamp", cx), "2026-12-05 14:30:00.25");
    });
    press(cx, window, &["down"]);
    click(cx, window, id("stamp", "second"));
    retype(cx, window, "1");
    press(cx, window, &["enter"]);
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "stamp"), "Enter in the time row is Done");
        assert_eq!(text(&host, "stamp", cx), "2026-12-05 14:30:01");
    });

    press(cx, window, &["down", "right"]);
    click(cx, window, "elsewhere");
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "stamp"), "a press outside closes it");
        assert_eq!(text(&host, "stamp", cx), "2026-12-05 14:30:01");
    });

    click(cx, window, id("stamp", "calendar"));
    act(cx, window, |window, _| assert!(is_open(window, "stamp")));
    click(cx, window, id("stamp", "calendar"));
    act(cx, window, |window, _| {
        assert!(
            !is_open(window, "stamp"),
            "the button closes what it opened"
        );
    });
    click(cx, window, id("stamp", "calendar"));
    act(cx, window, |window, _| {
        assert!(is_open(window, "stamp"), "and opens it again");
    });
}

/// Now shows the time in the draft; Today writes the date; a day of a date picker writes on the
/// click; Clear empties the field.
#[gpui_kit::test]
async fn now_today_and_clear(cx: &mut TestAppContext) {
    let (window, host) = pickers(cx);
    let today = date_text::now(Kind::Date).date;
    let shown = today.format("%Y-%m-%d").to_string();
    let first = today.format("%Y-%m-01").to_string();
    click(cx, window, id("date", "calendar"));
    act(cx, window, |window, _| {
        assert_eq!(label(window, id("date", "now")), "Today");
        assert!(
            window.try_find(id("date", "done")).is_none(),
            "a date has no Done"
        );
    });
    click(cx, window, id("date", "now"));
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "date"));
        assert_eq!(text(&host, "date", cx), shown);
    });

    click(cx, window, id("date", "calendar"));
    act(cx, window, |window, _| {
        assert!(picked(window, "date", &shown))
    });
    click(cx, window, day("date", &first));
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "date"), "a date writes on the click");
        assert_eq!(text(&host, "date", cx), first);
    });

    click(cx, window, id("date", "calendar"));
    click(cx, window, id("date", "clear"));
    act(cx, window, |window, cx| {
        assert!(!is_open(window, "date"));
        assert_eq!(text(&host, "date", cx), "");
    });

    enter(cx, window, "stamp", "2020-01-01 00:00");
    click(cx, window, id("stamp", "calendar"));
    act(cx, window, |window, _| {
        assert_eq!(label(window, id("stamp", "now")), "Now");
    });
    click(cx, window, id("stamp", "now"));
    act(cx, window, |window, cx| {
        assert!(is_open(window, "stamp"), "Now goes into the draft");
        assert!(picked(window, "stamp", &shown));
        assert_eq!(text(&host, "stamp", cx), "2020-01-01 00:00:00");
    });
    click(cx, window, id("stamp", "done"));
    act(cx, window, |_, cx| {
        assert!(text(&host, "stamp", cx).starts_with(&format!("{shown} ")));
    });
}

/// A zoned field shows its offset, takes the column's when none is typed and keeps one typed;
/// the small size is 24 high, the regular 28.
#[gpui_kit::test]
async fn a_zoned_field_keeps_its_offset(cx: &mut TestAppContext) {
    let (window, host) = pickers(cx);
    enter(cx, window, "zoned", "2026-12-04 14:30");
    act(cx, window, |_, cx| {
        assert_eq!(text(&host, "zoned", cx), "2026-12-04 14:30:00 +07:00");
    });
    enter(cx, window, "zoned", "2026-12-04 14:30-03:30");
    act(cx, window, |_, cx| {
        assert_eq!(text(&host, "zoned", cx), "2026-12-04 14:30:00 -03:30");
    });
    press(cx, window, &["down", "right", "enter"]);
    act(cx, window, |_, cx| {
        assert_eq!(
            text(&host, "zoned", cx),
            "2026-12-05 14:30:00 -03:30",
            "the calendar keeps the offset of the value"
        );
    });
    enter(cx, window, "zoned", "2026-12-04 14:30 +16:00");
    act(cx, window, |window, _| {
        assert_eq!(
            problem(window, "zoned").as_deref(),
            Some("Not an offset: write it as +07:00.")
        );
        assert_eq!(
            window.find(id("zoned", "input")).bounds().size.height,
            px(24.)
        );
        assert_eq!(
            window.find(id("stamp", "input")).bounds().size.height,
            px(28.)
        );
    });
}

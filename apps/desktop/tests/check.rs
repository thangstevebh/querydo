//! Statements checked before they run: marks, their tooltips, the status bar and the Settings
//! switch, on the PostgreSQL, MySQL and SQL Server of `docker/compose.yml`.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action as _, AnyWindowHandle, App, Modifiers, Pixels, Point, TestAppContext, VisualTestContext,
    Window, point, px,
};
use qd_core::{ConnectionConfig, Unchecked};
use qd_desktop::ShowSettings;
use qd_desktop::catalogs::Catalogs;
use qd_desktop::check::{self, Mark, Verdict};
use qd_desktop::history::History;
use qd_desktop::settings::{self, AppSettings};
use qd_store::{AddOptions, HistoryQuery, Prompt};

#[allow(dead_code)]
mod common;

use common::*;

fn sqlserver_url() -> String {
    std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned())
}

/// A draft on `url`, saved as `name`. With `dir`, the settings live there; with `history`, runs
/// are recorded there.
async fn draft(
    cx: &mut TestAppContext,
    name: &str,
    url: &str,
    dir: Option<&Path>,
    history: Option<PathBuf>,
) -> AnyWindowHandle {
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    let saved = store(&[]);
    saved
        .store
        .add(
            name,
            &config,
            AddOptions::default(),
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    start(cx, &saved, None);
    cx.update(|cx| {
        if let Some(dir) = dir {
            cx.set_global(AppSettings::open(dir));
        }
        if let Some(history) = history {
            cx.set_global(History::open(Some(history)));
        }
    });
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    window
}

/// Opens the metadata connection, as ⌘I does: statements are checked on it.
async fn connect_tree(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| keys(window, &["cmd-i"], cx));
    settle(cx, window, "the metadata connection", |window, cx| {
        query_tab(window, cx)
            .connection()
            .and_then(|id| Catalogs::get(id, cx))
            .is_some_and(|metadata| metadata.is_connected())
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
}

fn query_tab<'a>(window: &Window, cx: &'a App) -> &'a qd_desktop::tab::QueryTab {
    main_window(window, cx)
        .read(cx)
        .active_query()
        .expect("a query tab")
        .read(cx)
}

/// By where they start.
fn marks(window: &Window, cx: &App) -> Vec<Mark> {
    let mut marks = query_tab(window, cx).checks().marks().to_vec();
    marks.sort_by_key(|mark| mark.range.start);
    marks
}

fn errors(window: &Window, cx: &App) -> Vec<Mark> {
    marks(window, cx)
        .into_iter()
        .filter(|mark| mark.error().is_some())
        .collect()
}

/// The wavy lines and the bars the editor draws.
fn drawn(window: &Window, cx: &App) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    query_tab(window, cx).checks().drawn(cx)
}

fn token(mark: &Mark) -> Option<Range<usize>> {
    mark.error().and_then(|(_, token)| token.cloned())
}

fn reason(mark: &Mark) -> Option<Unchecked> {
    match mark.verdict {
        Verdict::NotChecked { reason, .. } => Some(reason),
        _ => None,
    }
}

/// Waits for `count` marks with errors.
async fn marked(cx: &mut TestAppContext, window: AnyWindowHandle, count: usize) -> Vec<Mark> {
    let mut found = Vec::new();
    settle(cx, window, &format!("{count} marks"), |window, cx| {
        found = errors(window, cx);
        found.len() == count
    })
    .await;
    found
}

/// Waits for the statement at the cursor to be marked Not checked.
async fn not_checked(cx: &mut TestAppContext, window: AnyWindowHandle) -> Unchecked {
    let mut found = None;
    settle(cx, window, "Not checked", |window, cx| {
        found = query_tab(window, cx).mark_at_cursor().and_then(reason);
        found.is_some()
    })
    .await;
    found.unwrap()
}

/// Where the text from `at` is drawn, in the window.
fn bounds_of(window: &Window, range: Range<usize>, cx: &App) -> gpui_kit::Bounds<Pixels> {
    main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .read(cx)
        .range_to_bounds(&range)
        .expect("drawn")
}

fn move_to(cx: &mut TestAppContext, window: AnyWindowHandle, at: Point<Pixels>) {
    VisualTestContext::from_window(window, cx).simulate_mouse_move(at, None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_secs(1));
}

fn tooltip(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    let mut said = None;
    act(cx, window, |window, _| {
        said = window
            .try_find("check-tooltip")
            .and_then(|found| found.label().map(str::to_owned));
    });
    said
}

/// Not connected yet: not checked, and checked once it is. The server says where: a wavy line under
/// the name, its tooltip and the status bar. Nothing goes to Messages, History or the results.
#[gpui_kit::test]
async fn postgres_marks_where_the_server_says(cx: &mut TestAppContext) {
    let history = empty_dir().join("history.sqlite");
    let window = draft(cx, "pg", &postgres_url(), None, Some(history.clone())).await;
    let sql = "select o.amout\n  from (select 1 as amount) o;";
    act(cx, window, |window, cx| type_text(window, sql, cx));
    assert_eq!(not_checked(cx, window).await, Unchecked::NotConnected);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "status-check"), "Not checked");
    });
    act(cx, window, |window, cx| window.hover("status-check", cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "status-check-tooltip"),
            "Not checked: pg is not connected yet. Statements are checked once it is."
        );
    });

    connect_tree(cx, window).await;
    let mark = marked(cx, window, 1).await.remove(0);
    let token = token(&mark).expect("where the server says");
    act(cx, window, |window, cx| {
        assert_eq!(&editor_text(window, cx)[token.clone()], "o.amout");
        assert_eq!(drawn(window, cx), (vec![token.clone()], vec![]));
        assert_eq!(
            label(window, "status-check"),
            "ERROR 42703: column o.amout does not exist."
        );
        let (_, _, note) = check::tooltip_lines(&mark, "PostgreSQL", sql).unwrap();
        assert_eq!(
            note.as_deref(),
            Some("Checked without running · Line 1, column 8")
        );
    });
    // A crowded status bar cuts the error short; the whole of it is a hover away.
    act(cx, window, |window, cx| window.hover("status-check", cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "status-check-tooltip"),
            "ERROR 42703: column o.amout does not exist."
        );
    });

    let at = act_bounds(cx, window, token.clone()).center();
    move_to(cx, window, at);
    let said = tooltip(cx, window).expect("the tooltip of the wavy line");
    assert!(
        said.starts_with("ERROR 42703: column o.amout does not exist.\nHINT: "),
        "{said}"
    );
    let line = act_bounds(cx, window, token.clone());
    move_to(cx, window, point(line.right() + px(80.), line.center().y));
    assert_eq!(tooltip(cx, window), None, "only over the word");

    act(cx, window, |window, cx| window.click("status-check", cx));
    assert_eq!(selected_text(cx, window), "o.amout");

    act(cx, window, |window, _| {
        let lines = message_lines(window);
        assert!(
            lines.iter().all(|line| !line.contains("amout")),
            "{lines:?}"
        );
        assert!(result_tabs(window).is_empty(), "{:?}", result_tabs(window));
    });
    let entries = cx.update(|cx| {
        cx.global::<History>()
            .store()
            .unwrap()
            .search(&HistoryQuery::default())
            .unwrap()
    });
    assert!(entries.is_empty(), "{entries:?}");
}

fn act_bounds(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    range: Range<usize>,
) -> gpui_kit::Bounds<Pixels> {
    let mut bounds = None;
    act(cx, window, |window, cx| {
        bounds = Some(bounds_of(window, range, cx))
    });
    bounds.unwrap()
}

/// Typing in a statement drops its marks at once; the others keep theirs while their text is the
/// same, moved with it. A run's error takes the place of the check's.
#[gpui_kit::test]
async fn typing_drops_only_the_marks_of_its_statement(cx: &mut TestAppContext) {
    let window = draft(cx, "pg", &postgres_url(), None, None).await;
    connect_tree(cx, window).await;
    let first = "select o.amout from (select 1 as amount) o;";
    let second = "select o.totl from (select 1 as total) o;";
    act(cx, window, |window, cx| {
        type_text(window, &format!("{first}\n{second}"), cx)
    });
    marked(cx, window, 1).await;
    act(cx, window, |window, cx| {
        keys(window, &[text_key("cmd-up")], cx)
    });
    let marks = marked(cx, window, 2).await;
    act(cx, window, |window, cx| {
        let text = editor_text(window, cx);
        let words: Vec<_> = marks
            .iter()
            .map(|mark| &text[token(mark).unwrap()])
            .collect();
        assert_eq!(words, ["o.amout", "o.totl"]);
    });

    act(cx, window, |window, cx| {
        keys(window, &[text_key("alt-right")], cx);
        type_text(window, "  ", cx);
    });
    act(cx, window, |window, cx| {
        let text = editor_text(window, cx);
        let marks = errors(window, cx);
        assert_eq!(marks.len(), 1, "the first lost its mark at once");
        let token = token(&marks[0]).unwrap();
        assert_eq!(
            &text[token.clone()],
            "o.totl",
            "the second moved with its text"
        );
        assert_eq!(drawn(window, cx), (vec![token], vec![]));
        assert!(
            !shows(window, "status-check"),
            "nothing for a statement being typed"
        );
    });
    marked(cx, window, 2).await;

    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(cx, window, "messages-notice", "ERROR").await;
    act(cx, window, |window, cx| {
        let marks = errors(window, cx);
        assert_eq!(marks.len(), 2, "{marks:?}");
        assert!(
            marks[0].ran,
            "the run's error took the place of the check's"
        );
        assert!(!marks[1].ran);
        let (_, _, note) =
            check::tooltip_lines(&marks[0], "PostgreSQL", &editor_text(window, cx)).unwrap();
        assert_eq!(note, None, "a run's tooltip says nothing of a check");
    });
}

/// MySQL does not say where a missing table is: a bar in the gutter along the statement, its
/// tooltip over the bar and over any text of the statement, the same bar after a run. `USE` and a
/// password are not checked, and say why.
#[gpui_kit::test]
async fn mysql_marks_the_whole_statement(cx: &mut TestAppContext) {
    let window = draft(cx, "my", &mysql_url(), None, None).await;
    connect_tree(cx, window).await;
    let sql = "select *\n  from qd_check_none;";
    act(cx, window, |window, cx| type_text(window, sql, cx));
    let mark = marked(cx, window, 1).await.remove(0);
    assert_eq!(token(&mark), None);
    let wanted = "ERROR 1146: Table 'qd_test.qd_check_none' doesn't exist.\n\
                  MySQL does not say where in the statement.";
    act(cx, window, |window, cx| {
        assert_eq!(drawn(window, cx), (vec![], vec![mark.range.clone()]));
        assert_eq!(
            label(window, "status-check"),
            "ERROR 1146: Table 'qd_test.qd_check_none' doesn't exist."
        );
    });
    let pane = {
        let mut pane = None;
        act(cx, window, |window, _| {
            pane = Some(window.find("editor-pane").bounds())
        });
        pane.unwrap()
    };
    let second = act_bounds(cx, window, 11..11);
    let mut bar = px(0.);
    act(cx, window, |window, cx| {
        let grab = window.find("sidebar-splitter").bounds();
        let strip = main_window(window, cx)
            .read(cx)
            .active_editor(cx)
            .expect("the tab has an editor")
            .read(cx)
            .input_bounds()
            .left();
        assert!(grab.right() <= strip, "the bar is clear of {grab:?}");
        bar = strip + px(1.);
    });
    move_to(cx, window, point(bar, second.center().y));
    assert_eq!(tooltip(cx, window).as_deref(), Some(wanted), "over the bar");
    move_to(cx, window, point(pane.right() - px(60.), second.center().y));
    assert_eq!(
        tooltip(cx, window).as_deref(),
        Some(wanted),
        "over the line"
    );
    let below = act_bounds(cx, window, sql.len()..sql.len());
    move_to(
        cx,
        window,
        point(pane.left() + px(1.), below.bottom() + px(30.)),
    );
    assert_eq!(tooltip(cx, window), None, "below the statement");

    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(cx, window, "messages-notice", "ERROR 1146").await;
    act(cx, window, |window, cx| {
        let marks = errors(window, cx);
        assert_eq!(marks.len(), 1);
        assert!(marks[0].ran);
        assert_eq!(drawn(window, cx), (vec![], vec![mark.range.clone()]));
    });

    for (sql, why, said) in [
        (
            "\nuse qd_test;",
            Unchecked::NotPreparable,
            "MySQL cannot check USE without running it.",
        ),
        (
            "\ncreate user qd_check_nobody identified by 'not sent';",
            Unchecked::Password,
            "Not checked: the statement contains a password, so it is not sent before it runs.",
        ),
    ] {
        act(cx, window, |window, cx| {
            keys(window, &[text_key("cmd-down")], cx);
            type_text(window, sql, cx);
        });
        assert_eq!(not_checked(cx, window).await, why);
        act(cx, window, |window, cx| window.hover("status-check", cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        act(cx, window, |window, _| {
            assert_eq!(label(window, "status-check"), "Not checked");
            assert_eq!(label(window, "status-check-tooltip"), said);
        });
    }
}

/// SQL Server gives no place: a name once in the statement is underlined; a word twice marks the
/// whole statement.
#[gpui_kit::test]
async fn sqlserver_underlines_a_name_found_once(cx: &mut TestAppContext) {
    let window = draft(cx, "ms", &sqlserver_url(), None, None).await;
    connect_tree(cx, window).await;
    act(cx, window, |window, cx| {
        type_text(window, "select *\n  from dbo.qd_check_none;", cx)
    });
    let mark = marked(cx, window, 1).await.remove(0);
    act(cx, window, |window, cx| {
        let token = token(&mark).expect("the name is there once");
        assert_eq!(&editor_text(window, cx)[token], "dbo.qd_check_none");
        assert_eq!(
            label(window, "status-check"),
            "ERROR 208: Invalid object name 'dbo.qd_check_none'."
        );
    });

    act(cx, window, |window, cx| {
        keys(window, &[text_key("cmd-down")], cx);
        type_text(window, "\nselect * from from t;", cx);
    });
    let marks = marked(cx, window, 2).await;
    act(cx, window, |window, cx| {
        assert_eq!(token(&marks[1]), None, "from is there twice");
        let (lines, bars) = drawn(window, cx);
        assert_eq!(lines.len(), 1);
        assert_eq!(bars, [marks[1].range.clone()]);
    });
}

/// Settings off: the marks of checks go at once, nothing is sent; the key is written only then.
/// Back on, statements are checked again.
#[gpui_kit::test]
async fn the_switch_turns_checks_off_and_on(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = draft(cx, "pg", &postgres_url(), Some(&dir), None).await;
    connect_tree(cx, window).await;
    act(cx, window, |window, cx| {
        type_text(window, "select o.amout from (select 1 as amount) o;", cx)
    });
    marked(cx, window, 1).await;

    act(cx, window, |window, cx| {
        window.dispatch_action(ShowSettings.boxed_clone(), cx)
    });
    settle(cx, window, "Settings", |window, _| {
        shows(window, "settings-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        window.click(("settings-page", 1usize), cx);
        window.render_frame(cx);
        assert_eq!(window.find("check-statements").checked(), Some(true));
        assert_eq!(
            label(window, "check-statements-hint"),
            "About a second after you stop typing, the server checks the statement at the \
             cursor without running it. It sees the statement, and may write those with errors \
             to its log."
        );
        window.click("check-statements", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("check-statements").checked(), Some(false));
        assert!(!settings::get(cx).check_statements);
        assert!(marks(window, cx).is_empty(), "the marks went at once");
        assert_eq!(drawn(window, cx), (vec![], vec![]));
    });
    let file = std::fs::read_to_string(dir.join(settings::FILE_NAME)).unwrap();
    assert!(
        file.contains("[editor]") && file.contains("check_statements = false"),
        "{file}"
    );
    act(cx, window, |window, cx| keys(window, &["escape"], cx));

    act(cx, window, |window, cx| {
        type_text(window, "\nselect o.totl from (select 1 as total) o;", cx)
    });
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_secs(1));
        pause(cx).await;
    }
    act(cx, window, |window, cx| {
        assert!(
            editor_text(window, cx).contains("o.totl"),
            "typed in the editor"
        );
        assert!(marks(window, cx).is_empty());
        assert!(
            query_tab(window, cx).checks().asking.is_none(),
            "nothing sent"
        );
        assert!(!shows(window, "status-check"));
    });

    act(cx, window, |window, cx| {
        window.dispatch_action(ShowSettings.boxed_clone(), cx)
    });
    settle(cx, window, "Settings", |window, _| {
        shows(window, "settings-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        window.click(("settings-page", 1usize), cx);
        window.render_frame(cx);
        window.click("check-statements", cx);
    });
    let file = std::fs::read_to_string(dir.join(settings::FILE_NAME)).unwrap();
    assert!(!file.contains("check_statements"), "{file}");
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
    marked(cx, window, 1).await;
}

/// A temporary table in the tab's session: the metadata connection cannot see it, so names it does
/// not know are no error there; other errors still are.
#[gpui_kit::test]
async fn a_temporary_table_turns_name_errors_off(cx: &mut TestAppContext) {
    let window = draft(cx, "pg", &postgres_url(), None, None).await;
    connect_tree(cx, window).await;
    act(cx, window, |window, cx| {
        type_text(window, "create temporary table qd_check_temp (x int);", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-message", "CREATE TABLE").await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(
            window,
            "select x from qd_check_temp;\nselect x frm qd_check_temp;",
            cx,
        );
    });
    let mark = marked(cx, window, 1).await.remove(0);
    act(cx, window, |window, cx| {
        let text = editor_text(window, cx);
        assert_eq!(&text[token(&mark).unwrap()], "qd_check_temp");
        assert!(mark.range.start > 0, "the syntax error, on the second line");
        keys(window, &[text_key("cmd-up")], cx);
    });
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_secs(1));
        pause(cx).await;
    }
    act(cx, window, |window, cx| {
        assert_eq!(errors(window, cx).len(), 1, "the name is no error");
        assert!(!shows(window, "status-check"));
    });
}

/// From the end of the editor's second to the mark, five times on `url`, against the half second
/// that 1.5 s leaves.
async fn time_checks(
    cx: &mut TestAppContext,
    name: &str,
    url: &str,
    sql: impl Fn(usize) -> String,
) {
    let window = draft(cx, name, url, None, None).await;
    connect_tree(cx, window).await;
    let mut times = Vec::new();
    // The first text's cursor event comes after the test moved the clock: one more second.
    for round in 0..6 {
        act(cx, window, |window, cx| {
            keys(window, &["cmd-a", "backspace"], cx);
            type_text(window, &sql(round), cx);
        });
        cx.executor().advance_clock(qd_desktop::check::CHECK_AFTER);
        let started = std::time::Instant::now();
        marked(cx, window, 1).await;
        if round > 0 {
            times.push(started.elapsed());
        }
    }
    eprintln!("{name}: {times:?}");
    let slowest = times.iter().max().unwrap();
    assert!(*slowest < Duration::from_millis(500), "{name}: {slowest:?}");
}

/// `cargo test --release -p qd-desktop --test check -- --ignored --nocapture --test-threads 1`.
#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn time_a_check_on_postgres(cx: &mut TestAppContext) {
    time_checks(cx, "pg", &postgres_url(), |round| {
        format!("select o.amout, {round} from (select 1 as amount) o;")
    })
    .await;
}

#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn time_a_check_on_mysql(cx: &mut TestAppContext) {
    time_checks(cx, "my", &mysql_url(), |round| {
        format!("select {round} from qd_check_none;")
    })
    .await;
}

#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn time_a_check_on_sqlserver(cx: &mut TestAppContext) {
    time_checks(cx, "ms", &sqlserver_url(), |round| {
        format!("select {round} from dbo.qd_check_none;")
    })
    .await;
}

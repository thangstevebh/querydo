//! Journeys #1 to #4 on each database, the way a user goes through them. #1: a new connection from
//! the dialog, a tab on it, a query at the cursor, the grid loading more as it scrolls, Cancel on a
//! slow query, and an error in the editor. #2: a Production connection on an account that only
//! reads: the read-only flag blocks a write and a dangerous statement, the rows go to CSV and JSON,
//! and without the flag the server refuses the write and the dangerous statement asks first. #3: a
//! cell edited, its statement previewed and saved in auto-commit, then saved in manual commit and
//! kept by Commit or taken back by Rollback. #4: statements run on two connections found again in
//! History by their text, connection and time, and opened in a tab of their own. PostgreSQL, MySQL,
//! MariaDB and SQL Server (#1 only) are those of `docker/compose.yml`; SQLite is a file in the temp
//! directory.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, ElementId, TestAppContext, Window};
use qd_core::{ConnectionConfig, DbKind, Value, value_text};
use qd_desktop::history::History;
use qd_engine::{Engine, Outcome, RunState, Secrets, Settings};
use qd_store::{
    AddOptions, ConnectionStore, Entry, EntryKind, HistoryQuery, HistoryStore, MemorySecrets,
    MySqlProduct, NewEntry, Prompt, Status,
};
use secrecy::ExposeSecret as _;

#[allow(dead_code)]
mod common;

use common::*;

const DIGITS: &str = "(select 0 d union all select 1 union all select 2 union all select 3 \
                      union all select 4 union all select 5 union all select 6 union all select 7 \
                      union all select 8 union all select 9)";

const ERROR_SQL: &str = "select 1;\nselect o.total\n  from (select 1 as id) o;";

struct Database {
    name: &'static str,
    type_id: &'static str,
    /// What the sidebar and the status bar call it.
    product: &'static str,
    fields: Vec<(&'static str, String)>,
    many_rows: String,
    slow: &'static str,
    error_notice: Option<&'static str>,
    /// The name the notice gives for the column that does not exist.
    error_mentions: &'static str,
    /// What Go to Error selects.
    error_at: &'static str,
}

fn mariadb_url() -> String {
    std::env::var("QD_TEST_MARIADB_URL")
        .unwrap_or_else(|_| "mysql://qd:qd_test@127.0.0.1:53307/qd_test".to_owned())
}

fn sqlserver_url() -> String {
    std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned())
}

fn server_fields(name: &'static str, url: &str) -> Vec<(&'static str, String)> {
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    vec![
        ("field-name", name.to_owned()),
        ("field-host", config.host.unwrap()),
        ("field-port", config.port.unwrap().to_string()),
        ("field-database", config.database.unwrap()),
        ("field-user", config.user.unwrap()),
        (
            "field-password",
            password
                .expect("a password in the test URL")
                .expose_secret()
                .to_owned(),
        ),
    ]
}

/// MySQL stops a recursive query at 1,000 rows unless told otherwise: the rows come from a cross
/// join instead.
fn mysql_family(
    name: &'static str,
    type_id: &'static str,
    product: &'static str,
    url: &str,
) -> Database {
    Database {
        name,
        type_id,
        product,
        fields: server_fields(name, url),
        many_rows: format!(
            "select a.d * 1000 + b.d * 100 + c.d * 10 + e.d as n \
             from {DIGITS} a cross join {DIGITS} b cross join {DIGITS} c cross join {DIGITS} e;"
        ),
        slow: "select sleep(30);",
        error_notice: None,
        error_mentions: "o.total",
        error_at: "select o.total\n  from (select 1 as id) o",
    }
}

async fn journey(cx: &mut TestAppContext, database: Database) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        pick_type(window, database.type_id, cx);
        window.render_frame(cx);
        for (field, value) in &database.fields {
            fill(window, field, value, cx);
        }
        window.click("test-connection", cx);
    });
    message_starting(cx, window, "Connected to ").await;
    act(cx, window, |window, cx| window.click("save", cx));
    dialog_closed(cx, window).await;
    settle(cx, window, "the new row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, row(0)), database.name);
        assert_eq!(window.find(row(0)).description(), Some(database.product));
        window.double_click(row(0), cx);
    });

    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 1", "Query 2"]);
        type_text(window, &database.many_rows, cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(
        cx,
        window,
        "result-rows",
        "200 rows loaded · scroll for more",
    )
    .await;
    act(cx, window, |window, cx| {
        let status = label(window, "status-connection");
        let expected = format!("{} {} ", database.name, database.product);
        assert!(status.starts_with(&expected), "{status}");
        assert_eq!(label(window, "status-session"), "Connected");
        let table = main_window(window, cx)
            .read(cx)
            .active_query()
            .unwrap()
            .read(cx)
            .results()
            .shown_slot()
            .and_then(|slot| slot.table.clone())
            .expect("a grid");
        table.update(cx, |table, cx| table.scroll_to_row(199, cx));
    });
    label_starting(
        cx,
        window,
        "result-rows",
        "1,200 rows loaded · scroll for more",
    )
    .await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, database.slow, cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(cx, window, "result-note", "Waiting for the first rows.").await;
    pause(cx).await;
    let pressed = Instant::now();
    act(cx, window, |window, cx| keys(window, &["cmd-."], cx));
    run_ended(cx, window).await;
    let took = pressed.elapsed();
    assert!(took < Duration::from_secs(1), "Cancel took {took:?}");
    act(cx, window, |window, _| {
        let text = label(window, "result-message");
        assert!(text.starts_with("Cancelled after "), "{text}");
    });

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, ERROR_SQL, cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    let notice = label_starting(cx, window, "messages-notice", "ERROR").await;
    if let Some(expected) = database.error_notice {
        assert_eq!(notice, expected);
    }
    assert!(notice.contains(database.error_mentions), "{notice}");
    act(cx, window, |window, cx| window.click("go-to-error", cx));
    assert_eq!(selected_text(cx, window), database.error_at);
}

#[gpui_kit::test]
async fn journey_on_postgres(cx: &mut TestAppContext) {
    let database = Database {
        name: "pg",
        type_id: "type-postgres",
        product: "PostgreSQL",
        fields: server_fields("pg", &postgres_url()),
        many_rows: "select g from generate_series(1, 5000) g;".to_owned(),
        slow: "select pg_sleep(30);",
        error_notice: Some("ERROR 42703: column o.total does not exist. Line 2, column 8."),
        error_mentions: "o.total",
        error_at: "o.total",
    };
    journey(cx, database).await;
}

#[gpui_kit::test]
async fn journey_on_mysql(cx: &mut TestAppContext) {
    journey(cx, mysql_family("my", "type-mysql", "MySQL", &mysql_url())).await;
}

#[gpui_kit::test]
async fn journey_on_mariadb(cx: &mut TestAppContext) {
    journey(
        cx,
        mysql_family("maria", "type-mariadb", "MariaDB", &mariadb_url()),
    )
    .await;
}

/// SQL Server names the column without its table, and gives the line but not the column: Go to
/// Error selects the statement.
#[gpui_kit::test]
async fn journey_on_sqlserver(cx: &mut TestAppContext) {
    let database = Database {
        name: "mssql",
        type_id: "type-sqlserver",
        product: "SQL Server",
        fields: server_fields("mssql", &sqlserver_url()),
        many_rows: "select top 5000 row_number() over (order by (select null)) as n\n\
                    from sys.all_objects a cross join sys.all_objects b;"
            .to_owned(),
        slow: "waitfor delay '00:00:30';",
        error_notice: None,
        error_mentions: "'total'",
        error_at: "select o.total\n  from (select 1 as id) o",
    };
    journey(cx, database).await;
}

#[gpui_kit::test]
async fn journey_on_sqlite(cx: &mut TestAppContext) {
    let file = sqlite_file("journey.sqlite");
    let database = Database {
        name: "lite",
        type_id: "type-sqlite",
        product: "SQLite",
        fields: vec![
            ("field-name", "lite".to_owned()),
            ("field-file", file.display().to_string()),
        ],
        many_rows:
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 5000)\n\
                    select n from c;"
                .to_owned(),
        slow: "with recursive c(n) as (select 1 union all select n + 1 from c)\n\
               select count(*) from c;",
        error_notice: Some("ERROR 1: no such column: o.total. Line 2, column 8."),
        error_mentions: "o.total",
        error_at: "o.total",
    };
    journey(cx, database).await;
}

/// Saved connections with their passwords, as the connection dialog leaves them.
fn saved_with_passwords(connections: &[(&str, &str, Option<MySqlProduct>)]) -> Saved {
    let secrets = Arc::new(MemorySecrets::default());
    let store = ConnectionStore::new(empty_dir(), secrets.clone());
    for (name, url, product) in connections {
        let (config, password) = ConnectionConfig::from_url(url).unwrap();
        store
            .add(
                name,
                &config,
                AddOptions {
                    product: *product,
                    ..AddOptions::default()
                },
                password.as_ref(),
                Prompt::Never,
            )
            .unwrap();
    }
    Saved {
        store: Arc::new(store),
        secrets,
    }
}

fn connection_row(window: &Window, name: &str) -> ElementId {
    let ix = (0..)
        .map_while(|ix| window.try_find(row(ix)))
        .position(|found| found.label() == Some(name))
        .unwrap_or_else(|| panic!("no connection {name:?} in the sidebar"));
    row(ix)
}

fn entry_row(ix: usize) -> ElementId {
    ("history-entry", ix).into()
}

fn listed(window: &Window) -> Vec<String> {
    (0..)
        .map_while(|ix| window.try_find(entry_row(ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

async fn lists(cx: &mut TestAppContext, window: AnyWindowHandle, want: &[&str]) {
    let mut shown = Vec::new();
    settle(cx, window, &format!("the list {want:?}"), |window, _| {
        shown = listed(window);
        shown == want
    })
    .await;
}

/// Recording runs on the engine's threads, after the statement ends.
async fn recorded(cx: &mut TestAppContext, count: usize) -> Vec<Entry> {
    cx.executor().allow_parking();
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let found = store.search(&HistoryQuery::default()).unwrap();
        if found.len() == count {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} entries, there are {}",
            found.len()
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

async fn run_in_tab(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str, rows: &str) {
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, sql, cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(cx, window, "result-rows", rows).await;
}

const FOUND: &str = "select 'journey 4' as found, 42 as answer";
const TWO: &str = "select 1 as n union all select 2";
const ELSEWHERE: &str = "select 'journey 4 elsewhere' as found";
/// Run 40 days ago: only Any time shows it.
const OLD: &str = "select 'journey 4' as found, 41 as answer";

/// `product` is MariaDB's mark on a MySQL connection, as the dialog's MariaDB type saves it.
async fn journey_4(
    cx: &mut TestAppContext,
    name: &str,
    product: &str,
    kind: DbKind,
    url: &str,
    mark: Option<MySqlProduct>,
) {
    let notes = sqlite_file("notes.db");
    let notes_url = format!("sqlite://{}", notes.display());
    let saved = saved_with_passwords(&[(name, url, mark), ("notes", &notes_url, None)]);
    let id = saved
        .list()
        .into_iter()
        .find(|connection| connection.name == name)
        .unwrap()
        .id;
    let path = empty_dir().join("history.sqlite");
    HistoryStore::open(&path)
        .unwrap()
        .record(NewEntry {
            connection_id: id,
            connection_name: name.to_owned(),
            db_kind: kind.into(),
            started_at: SystemTime::now() - Duration::from_secs(40 * 24 * 3600),
            duration: Duration::from_millis(3),
            status: Status::Ok,
            row_count: Some(1),
            error: None,
            sql: OLD.to_owned(),
            script_run: None,
            kind: EntryKind::Statement,
        })
        .unwrap();
    start(cx, &saved, None);
    cx.update(|cx| cx.set_global(History::open(Some(path))));
    let window = open_window(cx);
    settle(cx, window, "the connections", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;

    act(cx, window, |window, cx| {
        let row = connection_row(window, name);
        window.double_click(row, cx);
    });
    run_in_tab(cx, window, FOUND, "1 row").await;
    run_in_tab(cx, window, TWO, "2 rows").await;
    act(cx, window, |window, cx| {
        let row = connection_row(window, "notes");
        window.double_click(row, cx);
    });
    run_in_tab(cx, window, ELSEWHERE, "1 row").await;
    let entries = recorded(cx, 4).await;
    assert!(
        entries[..3].iter().all(|entry| entry.status == Status::Ok),
        "{entries:#?}"
    );
    assert_eq!(entries[1].db_kind, kind);

    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    lists(cx, window, &[ELSEWHERE, TWO, FOUND, OLD]).await;

    act(cx, window, |window, cx| type_text(window, "Journey 4", cx));
    lists(cx, window, &[ELSEWHERE, FOUND, OLD]).await;

    act(cx, window, |window, cx| {
        window.click("history-connection", cx)
    });
    act(cx, window, |window, cx| {
        let pick = (0..)
            .map(|ix: usize| ElementId::from(("filter-saved", ix)))
            .take_while(|id| window.try_find(id.clone()).is_some())
            .find(|id| label(window, id.clone()) == name)
            .unwrap_or_else(|| panic!("no {name:?} in the connection filter"));
        window.click(pick, cx);
    });
    lists(cx, window, &[FOUND, OLD]).await;

    act(cx, window, |window, cx| window.click("history-period", cx));
    act(cx, window, |window, cx| window.click("period-week", cx));
    lists(cx, window, &[FOUND]).await;
    act(cx, window, |window, cx| window.click("history-period", cx));
    act(cx, window, |window, cx| window.click("period-any", cx));
    lists(cx, window, &[FOUND, OLD]).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find(entry_row(0)).selected(), Some(true));
        let detail = label(window, "history-detail");
        let expected = format!("{name} · {product} · Today");
        assert!(detail.starts_with(&expected), "{detail}");
        assert!(detail.contains("1 row"), "{detail}");
    });

    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "history-dialog"));
        assert_eq!(open_group(window), name);
        assert_eq!(tabs(window), ["Query 2", "Query 4"], "the group of {name}");
        assert_eq!(active_tab(window), 1);
        assert_eq!(editor_text(window, cx), FOUND);
        let status = label(window, "status-connection");
        assert!(status.starts_with(&format!("{name} {product}")), "{status}");
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, cell(0, 1)), "journey 4");
        assert_eq!(label(window, cell(0, 2)), "42");
    });
    let entries = recorded(cx, 5).await;
    assert_eq!(entries[0].sql.as_deref(), Some(FOUND));
    assert_eq!(entries[0].connection_id, id);
}

#[gpui_kit::test]
async fn journey_4_on_postgres(cx: &mut TestAppContext) {
    journey_4(
        cx,
        "pg",
        "PostgreSQL",
        DbKind::Postgres,
        &postgres_url(),
        None,
    )
    .await;
}

#[gpui_kit::test]
async fn journey_4_on_mysql(cx: &mut TestAppContext) {
    journey_4(cx, "my", "MySQL", DbKind::MySql, &mysql_url(), None).await;
}

#[gpui_kit::test]
async fn journey_4_on_mariadb(cx: &mut TestAppContext) {
    let mark = Some(MySqlProduct::MariaDb);
    journey_4(cx, "maria", "MariaDB", DbKind::MySql, &mariadb_url(), mark).await;
}

#[gpui_kit::test]
async fn journey_4_on_sqlite(cx: &mut TestAppContext) {
    let file = sqlite_file("journey4.sqlite");
    let url = format!("sqlite://{}", file.display());
    journey_4(cx, "lite", "SQLite", DbKind::Sqlite, &url, None).await;
}

/// The values of `sql`, read on a session of its own.
fn query(url: &str, sql: &str) -> Vec<Vec<String>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let engine = Engine::with_default_drivers(Settings::default());
        let (config, password) = ConnectionConfig::from_url(url).unwrap();
        let session = engine
            .open(
                &config,
                &Secrets::database(password),
                engine.session_options(),
            )
            .await
            .unwrap();
        let mut run = session.run(sql).await.unwrap();
        run.load_all();
        let status = run.finished().await;
        assert_eq!(status.state, RunState::Done, "{sql}");
        assert!(
            matches!(status.outcome, Some(Outcome::Rows { .. })),
            "{sql}"
        );
        let rows = run.buffer().rows(0..run.buffer().len());
        let values = rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|value| match value {
                        Value::Null => "NULL".to_owned(),
                        value => value_text(value, &mut String::new()).to_owned(),
                    })
                    .collect()
            })
            .collect();
        let _ = session.close().await;
        values
    })
}

fn check<T>(cx: &mut TestAppContext, window: AnyWindowHandle, f: impl FnOnce(&Window) -> T) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

/// Types `sql` over the editor's text and runs the statement, without waiting.
fn start_run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, sql, cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
}

async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    start_run(cx, window, sql);
    run_ended(cx, window).await;
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

fn show_messages(window: &mut Window, cx: &mut App) {
    if window.try_find("messages-tab").is_some() && !shows(window, "messages") {
        window.click("messages-tab", cx);
        window.render_frame(cx);
    }
}

/// Waits for the last line of Messages to start with `start`, and gives it.
async fn last_line(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    let mut line = String::new();
    settle(cx, window, start, |window, cx| {
        show_messages(window, cx);
        line = message_lines(window).pop().unwrap_or_default();
        line.starts_with(start)
    })
    .await;
    line
}

/// Waits for the server to refuse `statement`, and gives what the notice of Messages says.
async fn refused(cx: &mut TestAppContext, window: AnyWindowHandle, statement: &str) -> String {
    let mut line = String::new();
    settle(cx, window, statement, |window, cx| {
        show_messages(window, cx);
        line = message_lines(window).pop().unwrap_or_default();
        line.starts_with(statement) && line.contains("ERROR")
    })
    .await;
    run_ended(cx, window).await;
    check(cx, window, |window| label(window, "messages-notice"))
}

/// What the transaction bar says after the server refused a statement; Rollback when one is
/// open. MySQL and MariaDB open none: the refused statement touched no table.
async fn after_refusal(cx: &mut TestAppContext, window: AnyWindowHandle, bar: &str) {
    label_starting(cx, window, "status-transaction", bar).await;
    if bar != NO_TRANSACTION {
        click(cx, window, "status-rollback");
        label_starting(cx, window, "status-transaction", NO_TRANSACTION).await;
        ended(cx, window).await;
    }
}

/// Back from Messages to the last Result tab.
fn to_result(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        let id = result_tab_ids(window).pop().expect("a result tab");
        window.click(id, cx);
    });
}

/// Export… of the footer in `format`; the save panel answers `path`. Gives what Messages says.
async fn export(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    format: &'static str,
    path: &Path,
) -> String {
    to_result(cx, window);
    click(cx, window, "footer-export");
    asks(cx, window, "export-dialog").await;
    click(cx, window, format);
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "All 3 rows are loaded. querydo writes them from memory; the query does not run \
             again."
        );
    });
    press(cx, window, "enter");
    closed(cx, window, "export-dialog").await;
    assert!(cx.did_prompt_for_new_path(), "the save panel opens");
    let path = path.to_owned();
    cx.simulate_new_path_selection(|_| Some(path));
    let text = label_starting(cx, window, "messages-notice", "Exported ").await;
    run_ended(cx, window).await;
    text
}

/// Journey #2 on one database: a Production connection made in the dialog, on an account that only
/// reads (for SQLite a file that can't be written).
struct Production {
    type_id: &'static str,
    fields: Vec<(&'static str, String)>,
    /// Reads the table outside the app.
    url: String,
    /// The start of the server's error for the account's `UPDATE` and `DELETE`.
    update_refused: &'static str,
    delete_refused: &'static str,
    /// The transaction bar after a refusal: PostgreSQL fails the transaction.
    after_refusal: &'static str,
}

const ACCOUNT: &str = "qd_journey_ro";

const TABLE_2: &str = "drop table if exists qd_journey2;
     create table qd_journey2(id int primary key, status varchar(20) not null);
     insert into qd_journey2 values (1, 'paid'), (2, 'pending'), (3, 'shipped');";

const READ_2: &str = "select id, status from qd_journey2 order by id";
const UPDATE_2: &str = "update qd_journey2 set status = 'lost' where id = 1";
const DELETE_2: &str = "delete from qd_journey2";
const CANCELLED: &str = "Cancelled before running: no statement ran.";
const NO_TRANSACTION: &str = "No open transaction";

/// `url` with the account of journey #2 in place of its user.
fn account_url(url: &str) -> String {
    let (config, _) = ConnectionConfig::from_url(url).unwrap();
    let scheme = url.split("://").next().unwrap();
    format!(
        "{scheme}://{ACCOUNT}:{ACCOUNT}@{}:{}/{}",
        config.host.unwrap(),
        config.port.unwrap(),
        config.database.unwrap()
    )
}

async fn journey_2(cx: &mut TestAppContext, database: Production) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    // The dialog lists the environments the store has read by then.
    settle(cx, window, "the first-run button", |window, _| {
        shows(window, "new-connection")
    })
    .await;
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        pick_type(window, database.type_id, cx);
        window.render_frame(cx);
        for (field, value) in &database.fields {
            fill(window, field, value, cx);
        }
        window.click("field-environment", cx);
        window.render_frame(cx);
        window.click(("environment-choice", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "field-environment"), "Production");
        assert_eq!(
            window.find("field-read-only").checked(),
            Some(true),
            "Production's default"
        );
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    settle(cx, window, "the new row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));

    run(cx, window, READ_2).await;
    label_starting(cx, window, "result-rows", "3 rows").await;
    label_starting(cx, window, "edit-state", "Read-only connection").await;
    check(cx, window, |window| {
        assert_eq!(label(window, "toolbar-environment"), "Prod");
        assert_eq!(label(window, "status-read-only"), "Read-only");
        assert_eq!(label(window, "status-mode"), "Manual commit");
        assert_eq!(label(window, cell(2, 2)), "shipped");
    });
    label_starting(
        cx,
        window,
        "status-transaction",
        "Transaction open · 1 statement",
    )
    .await;

    // The read-only flag sends neither statement, and asks nothing about the dangerous one.
    run(cx, window, UPDATE_2).await;
    let text = label_starting(cx, window, "messages-notice", "Read-only connection").await;
    assert_eq!(
        text,
        "Read-only connection: querydo runs only statements that read. Line 1 is an UPDATE, so \
         nothing was sent to the server."
    );
    run(cx, window, DELETE_2).await;
    label_starting(
        cx,
        window,
        "messages-notice",
        "Read-only connection: querydo runs only statements that read. Line 1 is a DELETE, so \
         nothing was sent to the server.",
    )
    .await;
    assert_eq!(
        last_line(cx, window, DELETE_2).await,
        format!("{DELETE_2} Not run")
    );
    check(cx, window, |window| {
        assert!(!shows(window, "confirm-dialog"));
        assert!(label(window, "status-transaction").starts_with("Transaction open · 1 statement"));
    });

    let out = empty_dir();
    let csv = out.join("qd_journey2.csv");
    let text = export(cx, window, "format-csv", &csv).await;
    assert!(
        text.starts_with("Exported 3 rows (1 KB) to qd_journey2.csv in "),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(&csv).unwrap(),
        "id,status\n1,paid\n2,pending\n3,shipped\n"
    );
    let json = out.join("qd_journey2.json");
    let text = export(cx, window, "format-json", &json).await;
    assert!(
        text.starts_with("Exported 3 rows (1 KB) to qd_journey2.json in "),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(&json).unwrap(),
        "[\n{\"id\":1,\"status\":\"paid\"},\n{\"id\":2,\"status\":\"pending\"},\n\
         {\"id\":3,\"status\":\"shipped\"}\n]\n"
    );

    // Without the flag the statements reach the server, which refuses them.
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    asks(cx, window, "connection-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "field-environment"), "Production");
        window.click("field-read-only", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-read-only").checked(), Some(false));
        window.click("save", cx);
    });
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "end-rollback"), "Rollback and Save");
        window.click("end-rollback", cx);
    });
    dialog_closed(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "toolbar-environment"), "Prod");
        assert!(window.try_find("status-read-only").is_none());
    });

    run(cx, window, UPDATE_2).await;
    let text = refused(cx, window, UPDATE_2).await;
    assert!(text.starts_with(database.update_refused), "{text}");
    after_refusal(cx, window, database.after_refusal).await;

    // A dangerous statement asks first, on the same Production connection.
    start_run(cx, window, DELETE_2);
    asks(cx, window, "confirm-dialog").await;
    press(cx, window, "enter");
    closed(cx, window, "confirm-dialog").await;
    assert_eq!(last_line(cx, window, CANCELLED).await, CANCELLED);
    check(cx, window, |window| {
        assert_eq!(label(window, "status-transaction"), NO_TRANSACTION)
    });
    start_run(cx, window, DELETE_2);
    run_anyway(cx, window).await;
    let text = refused(cx, window, DELETE_2).await;
    assert!(text.starts_with(database.delete_refused), "{text}");
    after_refusal(cx, window, database.after_refusal).await;

    assert_eq!(
        query(&database.url, READ_2),
        [["1", "paid"], ["2", "pending"], ["3", "shipped"]]
    );
}

#[gpui_kit::test]
async fn journey_2_on_postgres(cx: &mut TestAppContext) {
    let pg = postgres_url();
    let (config, _) = ConnectionConfig::from_url(&pg).unwrap();
    let database = config.database.unwrap();
    build(
        &pg,
        &format!(
            "{TABLE_2}
             do $$ begin
               if exists (select from pg_roles where rolname = '{ACCOUNT}') then
                 drop owned by {ACCOUNT};
                 drop role {ACCOUNT};
               end if;
             end $$;
             create role {ACCOUNT} login password '{ACCOUNT}';
             grant connect on database {database} to {ACCOUNT};
             grant pg_read_all_data to {ACCOUNT};"
        ),
    );
    let production = Production {
        type_id: "type-postgres",
        fields: server_fields("pg-prod", &account_url(&pg)),
        url: pg.clone(),
        update_refused: "ERROR 42501: permission denied for table qd_journey2.",
        delete_refused: "ERROR 42501: permission denied for table qd_journey2.",
        after_refusal: "Transaction failed",
    };
    journey_2(cx, production).await;
    build(
        &pg,
        &format!("drop table qd_journey2; drop owned by {ACCOUNT}; drop role {ACCOUNT};"),
    );
}

/// The account of the guide for MySQL and MariaDB, made again each run by `root`.
fn mysql_account(root: &str, url: &str) {
    let (config, _) = ConnectionConfig::from_url(url).unwrap();
    let database = config.database.unwrap();
    build(url, TABLE_2);
    build(
        root,
        &format!(
            "drop user if exists '{ACCOUNT}'@'%';
             create user '{ACCOUNT}'@'%' identified by '{ACCOUNT}';
             grant select, show view on {database}.* to '{ACCOUNT}'@'%';"
        ),
    );
}

fn mysql_production(type_id: &'static str, name: &'static str, url: String) -> Production {
    Production {
        type_id,
        fields: server_fields(name, &account_url(&url)),
        url,
        update_refused: "ERROR 1142: UPDATE command denied to user 'qd_journey_ro'@'",
        delete_refused: "ERROR 1142: DELETE command denied to user 'qd_journey_ro'@'",
        after_refusal: NO_TRANSACTION,
    }
}

#[gpui_kit::test]
async fn journey_2_on_mysql(cx: &mut TestAppContext) {
    let root = std::env::var("QD_TEST_MYSQL_ROOT_URL").unwrap_or_else(|_| {
        "mysql://root:qd_test@127.0.0.1:53306/qd_test?get_server_public_key=on".to_owned()
    });
    let my = mysql_url();
    mysql_account(&root, &my);
    // A new caching_sha2_password account logs in once with the server's key: the dialog has no
    // field for it, as a person would do it once with `qd`.
    query(
        &format!("{}?get_server_public_key=on", account_url(&my)),
        "select 1",
    );
    journey_2(cx, mysql_production("type-mysql", "my-prod", my.clone())).await;
    build(&my, "drop table qd_journey2");
    build(&root, &format!("drop user '{ACCOUNT}'@'%'"));
}

#[gpui_kit::test]
async fn journey_2_on_mariadb(cx: &mut TestAppContext) {
    let root = std::env::var("QD_TEST_MARIADB_ROOT_URL")
        .unwrap_or_else(|_| "mysql://root:qd_test@127.0.0.1:53307/qd_test".to_owned());
    let maria = mariadb_url();
    mysql_account(&root, &maria);
    journey_2(
        cx,
        mysql_production("type-mariadb", "maria-prod", maria.clone()),
    )
    .await;
    build(&maria, "drop table qd_journey2");
    build(&root, &format!("drop user '{ACCOUNT}'@'%'"));
}

#[gpui_kit::test]
async fn journey_2_on_sqlite(cx: &mut TestAppContext) {
    let file = sqlite_file("production.sqlite");
    let url = format!("sqlite://{}", file.display());
    build(&url, TABLE_2);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    let production = Production {
        type_id: "type-sqlite",
        fields: vec![
            ("field-name", "lite-prod".to_owned()),
            ("field-file", file.display().to_string()),
        ],
        url,
        update_refused: "ERROR 8: attempt to write a readonly database.",
        delete_refused: "ERROR 8: attempt to write a readonly database.",
        after_refusal: "Transaction open",
    };
    journey_2(cx, production).await;
}

const TABLE_3: &str = "drop table if exists qd_journey3;
     create table qd_journey3(
         id int primary key,
         status varchar(20) not null,
         note varchar(40)
     );
     insert into qd_journey3 values (1, 'paid', null), (2, 'pending', ''), (3, 'paid', 'gift wrap');";

/// Double-clicks a cell, types `text` over what it held, then presses `Enter`.
fn edit(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize, text: &str) {
    act(cx, window, |window, cx| {
        window.double_click(cell(row, col), cx)
    });
    check(cx, window, |window| {
        assert!(
            shows(window, "cell-editor"),
            "the editor opens on {row}, {col}"
        )
    });
    act(cx, window, |window, cx| type_text(window, text, cx));
    press(cx, window, "enter");
}

/// Review & Save…, then the preview's sentence; `Enter` runs the save. Gives the saved line.
async fn save(cx: &mut TestAppContext, window: AnyWindowHandle, explanation: &str) -> String {
    click(cx, window, "review-edits");
    asks(cx, window, "save-dialog").await;
    let sql = check(cx, window, |window| {
        assert_eq!(label(window, "save-explanation"), explanation);
        assert_eq!(label(window, "run-save"), "Run 1 Statement");
        label(window, "save-sql")
    });
    assert_eq!(sql.matches("update ").count(), 1, "{sql}");
    assert!(sql.contains("qd_journey3"), "{sql}");
    press(cx, window, "enter");
    let text = label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;
    text
}

/// Commit or Rollback of the bar has done all it does: the transaction bar can say so before.
async fn ended(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the end of the transaction", |window, cx| {
        let main = main_window(window, cx);
        !main.read(cx).active_query().unwrap().read(cx).is_ending()
    })
    .await;
}

/// Journey #3: a table with a primary key, a cell edited, the statement previewed, saved in
/// auto-commit; then in manual commit, kept by Commit and taken back by Rollback.
async fn journey_3(
    cx: &mut TestAppContext,
    name: &str,
    url: &str,
    mark: Option<MySqlProduct>,
    schema: &str,
) {
    build(url, TABLE_3);
    let table = format!("{schema}.qd_journey3");
    let saved = saved_with_passwords(&[(name, url, mark)]);
    start(cx, &saved, None);
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    run(cx, window, "select * from qd_journey3 order by id").await;
    let footer = label_starting(cx, window, "edit-state", &table).await;
    assert_eq!(footer, format!("{table} · editable"));
    check(cx, window, |window| {
        assert_eq!(label(window, "status-mode"), "Auto-commit");
        assert!(window.try_find("status-transaction").is_none());
    });

    edit(cx, window, 0, 2, "shipped");
    check(cx, window, |window| {
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
        assert_eq!(label(window, cell(0, 2)), "shipped");
    });
    let text = save(
        cx,
        window,
        &format!(
            "1 statement on {name}, in one transaction. The statement must change exactly one \
             row, or nothing is saved."
        ),
    )
    .await;
    assert!(
        text.starts_with(&format!("Saved 1 row of {table} in ")),
        "{text}"
    );
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert!(window.try_find("status-transaction").is_none());
    });
    assert_eq!(
        query(url, "select status from qd_journey3 where id = 1"),
        [["shipped"]]
    );

    // Manual commit: the save waits for Commit.
    click(cx, window, "status-mode");
    click(cx, window, "mode-manual");
    label_starting(cx, window, "status-transaction", NO_TRANSACTION).await;
    let new = format!("1 statement on {name}, in a new transaction. Commit stays yours.");
    edit(cx, window, 1, 2, "paid");
    save(cx, window, &new).await;
    label_starting(cx, window, "status-transaction", "Transaction open").await;
    assert_eq!(
        query(url, "select status from qd_journey3 where id = 2"),
        [["pending"]],
        "not committed yet"
    );
    click(cx, window, "status-commit");
    label_starting(cx, window, "status-transaction", NO_TRANSACTION).await;
    ended(cx, window).await;
    assert_eq!(
        query(url, "select status from qd_journey3 where id = 2"),
        [["paid"]]
    );

    // Rollback takes the save back, and the cell is an edit again.
    edit(cx, window, 2, 3, "no wrap");
    save(cx, window, &new).await;
    label_starting(cx, window, "status-transaction", "Transaction open").await;
    click(cx, window, "status-rollback");
    label_starting(cx, window, "status-transaction", NO_TRANSACTION).await;
    ended(cx, window).await;
    label_starting(cx, window, "edit-bar", "1 row changed · 1 cell").await;
    check(cx, window, |window| {
        assert_eq!(label(window, cell(2, 3)), "no wrap")
    });
    assert_eq!(
        query(url, "select note from qd_journey3 where id = 3"),
        [["gift wrap"]]
    );
    click(cx, window, "discard-edits");
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert_eq!(label(window, cell(2, 3)), "gift wrap");
    });
    build(url, "drop table qd_journey3");
}

#[gpui_kit::test]
async fn journey_3_on_postgres(cx: &mut TestAppContext) {
    journey_3(cx, "pg", &postgres_url(), None, "public").await;
}

#[gpui_kit::test]
async fn journey_3_on_mysql(cx: &mut TestAppContext) {
    journey_3(cx, "my", &mysql_url(), None, "qd_test").await;
}

#[gpui_kit::test]
async fn journey_3_on_mariadb(cx: &mut TestAppContext) {
    let mark = Some(MySqlProduct::MariaDb);
    journey_3(cx, "maria", &mariadb_url(), mark, "qd_test").await;
}

#[gpui_kit::test]
async fn journey_3_on_sqlite(cx: &mut TestAppContext) {
    let file = sqlite_file("journey3.sqlite");
    let url = format!("sqlite://{}", file.display());
    journey_3(cx, "lite", &url, None, "main").await;
}

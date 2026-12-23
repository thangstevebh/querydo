//! Editing cells against the fake driver, on tokio's paused clock: whether a result can be edited,
//! and the statements a save sends.

use std::sync::Arc;
use std::time::Duration;

use qd_core::{
    Column, ColumnInfo, ColumnOrigin, ConnectionConfig, DbError, DbKind, Error, Namespace,
    Relation, RelationColumn, RelationDetails, RelationKind, TransactionStatus, Value,
};
use qd_driver::testing::{
    FakeAnswer, FakeCatalog, FakeDriver, FakeNamespace, FakeRelation, FakeServer,
};
use qd_engine::{
    CloseReason, ColumnEdit, DeletedRow, EditTarget, Editable, EditedRow, Edits, Engine,
    InsertColumn, InsertedRow, KeyColumn, KeyType, Metadata, NewRow, NotEditable, ReadOnlyColumn,
    RunState, SaveError, Secrets, SessionHandle, SessionOptions, Settings, TransactionEnd,
    TransactionState,
};
use tokio::time::{sleep, timeout};

const MINUTE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Default)]
struct Options {
    read_only: bool,
    manual_commit: bool,
    idle_rollback: Option<Duration>,
}

struct Fake {
    engine: Engine,
    config: ConnectionConfig,
    server: Arc<FakeServer>,
}

impl Fake {
    fn new(kind: DbKind, options: Options) -> Self {
        let driver = FakeDriver::new(kind);
        let server = driver.server();
        let engine = Engine::new(vec![Box::new(driver)], Settings::default());
        let mut config = ConnectionConfig::new(kind);
        config.read_only = options.read_only;
        Self {
            engine,
            config,
            server,
        }
    }

    async fn session(&self, options: Options) -> SessionHandle {
        let session_options = SessionOptions {
            idle_close: None,
            confirm: false,
            manual_commit: options.manual_commit,
            idle_rollback: options.idle_rollback,
        };
        self.engine
            .open(&self.config, &Secrets::default(), session_options)
            .await
            .unwrap()
    }

    async fn metadata(&self) -> Metadata {
        let metadata = self.engine.metadata(&self.config);
        metadata.connect(&Secrets::default()).await.unwrap();
        metadata
    }

    /// Statements the sessions sent, without the introspector's.
    fn sent(&self) -> Vec<String> {
        self.server
            .executed()
            .into_iter()
            .filter(|sql| !sql.starts_with("meta "))
            .collect()
    }
}

async fn open(kind: DbKind, options: Options) -> (SessionHandle, Fake) {
    let fake = Fake::new(kind, options);
    let session = fake.session(options).await;
    (session, fake)
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(24 * 60 * MINUTE, future)
        .await
        .expect("waited a day on the paused clock")
}

async fn finish(session: &SessionHandle, sql: &str) -> RunState {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    within(run.finished()).await.state
}

fn tx(session: &SessionHandle) -> TransactionState {
    session.transaction().borrow().clone()
}

fn column(name: &str, type_name: &str) -> Column {
    Column {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: Some(true),
        origin: None,
    }
}

fn namespace(kind: DbKind) -> &'static str {
    if kind == DbKind::MySql {
        "app"
    } else {
        "public"
    }
}

/// `orders (id, status)`, keyed on `id`.
fn orders(kind: DbKind, rows: &[(usize, i64, &str, &str)]) -> Edits {
    Edits {
        target: EditTarget {
            namespace: namespace(kind).to_owned(),
            table: "orders".to_owned(),
            columns: vec![
                ColumnEdit::Editable {
                    column: "id".to_owned(),
                },
                ColumnEdit::Editable {
                    column: "status".to_owned(),
                },
            ],
            key: vec![KeyColumn {
                index: 0,
                column: "id".to_owned(),
            }],
            insert: Vec::new(),
            required: Vec::new(),
            key_types: Vec::new(),
        },
        columns: vec![column("id", "int8"), column("status", "text")],
        rows: rows
            .iter()
            .map(|&(row, id, old, new)| EditedRow {
                row,
                values: vec![Value::Int(id), Value::Text(old.to_owned())],
                cells: vec![(1, Some(new.to_owned()))],
            })
            .collect(),
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    }
}

/// The start of the `UPDATE` that sets `status` to `new`.
fn update(kind: DbKind, new: &str) -> String {
    match kind {
        DbKind::MySql => format!("update `app`.`orders` set `status` = '{new}'"),
        _ => format!("update \"public\".\"orders\" set \"status\" = '{new}'"),
    }
}

/// The `UPDATE` setting `new` matches one row, and row `id` reads back `stored`.
fn returns(server: &FakeServer, id: i64, new: &str, stored: &str) {
    server.answer(&update(DbKind::Postgres, new), FakeAnswer::Affected(1));
    server.answer(
        &format!("select \"status\" from \"public\".\"orders\" where \"id\" = '{id}'"),
        FakeAnswer::Rows {
            columns: vec![column("status", "text")],
            rows: vec![vec![Value::Text(stored.to_owned())]],
        },
    );
}

fn check_violation() -> DbError {
    DbError {
        code: Some("23514".to_owned()),
        message: "new row for relation \"orders\" violates check constraint \"orders_status\""
            .to_owned(),
        detail: None,
        hint: None,
        position: None,
    }
}

#[tokio::test(start_paused = true)]
async fn an_auto_commit_save_commits() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    returns(&fake.server, 10481, "shipped", "shipped");
    returns(&fake.server, 10478, "Paid ", "paid");
    let plan = session
        .prepare_save(&orders(
            pg,
            &[(0, 10481, "paid", "shipped"), (3, 10478, "new", "Paid ")],
        ))
        .unwrap();
    assert!(plan.commits());
    assert_eq!(
        plan.statements().first().map(String::as_str),
        Some("begin;")
    );
    assert_eq!(
        plan.statements().last().map(String::as_str),
        Some("commit;")
    );
    assert!(fake.sent().is_empty(), "a plan sends nothing");

    let saved = within(session.save(plan)).await.unwrap();
    assert!(saved.committed);
    let values: Vec<_> = saved
        .rows
        .iter()
        .map(|row| (row.row, row.values.clone()))
        .collect();
    assert_eq!(
        values,
        [
            (0, vec![(1, Value::Text("shipped".into()))]),
            (3, vec![(1, Value::Text("paid".into()))]),
        ],
        "the values the server stored"
    );
    let sent = fake.sent();
    assert_eq!(sent.len(), 6, "each UPDATE, then its read back: {sent:?}");
    assert_eq!((sent[0].as_str(), sent[5].as_str()), ("BEGIN", "COMMIT"));
    assert!(sent[1].starts_with(&update(pg, "shipped")) && sent[1].ends_with("'paid'"));
    assert!(sent[2].starts_with("select \"status\""), "no RETURNING");
    let state = tx(&session);
    assert_eq!(state.status, TransactionStatus::Idle);
    assert_eq!(
        state.ended,
        Some(TransactionEnd::Committed { statements: 2 })
    );
}

#[tokio::test(start_paused = true)]
async fn a_manual_tab_keeps_the_transaction_open() {
    let pg = DbKind::Postgres;
    let options = Options {
        manual_commit: true,
        idle_rollback: Some(10 * MINUTE),
        ..Options::default()
    };
    let (session, fake) = open(pg, options).await;
    returns(&fake.server, 1, "a", "a");
    returns(&fake.server, 2, "b", "b");
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a"), (1, 2, "x", "b")]))
        .unwrap();
    assert!(plan.leaves_open() && !plan.commits());
    assert_eq!(plan.statements().len(), 3, "begin and two updates");
    let saved = within(session.save(plan)).await.unwrap();
    assert!(!saved.committed);
    assert_eq!(fake.sent().first().map(String::as_str), Some("BEGIN"));
    assert!(!fake.sent().iter().any(|sql| sql == "COMMIT"));
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 2)
    );
    assert!(
        state.rolls_back_at.is_some(),
        "the idle rollback counts from the save"
    );

    within(session.commit()).await.unwrap();
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Committed { statements: 2 })
    );
}

#[tokio::test(start_paused = true)]
async fn inside_a_transaction_a_save_takes_a_savepoint() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    finish(&session, "begin").await;
    finish(&session, "update 1").await;
    returns(&fake.server, 1, "a", "a");
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a")]))
        .unwrap();
    assert!(plan.in_open_transaction());
    assert_eq!(
        plan.statements(),
        [
            "savepoint qd_edit;".to_owned(),
            format!(
                "{}\nwhere \"id\" = '1' and \"status\" = 'x';",
                update(pg, "a")
            ),
            "release savepoint qd_edit;".to_owned(),
        ]
    );
    within(session.save(plan)).await.unwrap();
    let sent = fake.sent();
    assert_eq!(
        sent[2..]
            .iter()
            .map(|sql| &sql[..sql.len().min(9)])
            .collect::<Vec<_>>(),
        ["SAVEPOINT", "update \"p", "select \"s", "RELEASE S"]
    );
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 2)
    );
    assert_eq!(state.ended, None, "the user's transaction stays open");
}

#[tokio::test(start_paused = true)]
async fn a_row_that_changed_rolls_the_save_back() {
    let pg = DbKind::Postgres;
    for matched in [0, 2] {
        let (session, fake) = open(pg, Options::default()).await;
        returns(&fake.server, 1, "a", "a");
        fake.server
            .answer(&update(pg, "b"), FakeAnswer::Affected(matched));
        let plan = session
            .prepare_save(&orders(
                pg,
                &[(0, 1, "x", "a"), (1, 10481, "x", "b"), (2, 3, "x", "c")],
            ))
            .unwrap();
        let error = within(session.save(plan)).await.unwrap_err();
        let said = match matched {
            0 => "changed since it was read: its UPDATE matched 0 rows",
            _ => "matches 2 rows of orders, and querydo can't tell them apart",
        };
        assert_eq!(
            error.to_string(),
            format!("Nothing was saved. Row 2 (id 10481) {said}. Your edits are kept.")
        );
        let sent = fake.sent();
        assert_eq!(sent.len(), 5, "row 3 is never sent: {sent:?}");
        assert_eq!(sent.last().map(String::as_str), Some("ROLLBACK"));
        let state = tx(&session);
        assert_eq!(
            (state.status, &state.ended),
            (TransactionStatus::Idle, &None)
        );
    }

    let (session, fake) = open(pg, Options::default()).await;
    finish(&session, "begin").await;
    finish(&session, "update 1").await;
    fake.server
        .answer(&update(pg, "zz"), FakeAnswer::Affected(0));
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "zz")]))
        .unwrap();
    let error = within(session.save(plan)).await.unwrap_err();
    assert!(matches!(error, SaveError::Changed { matched: 0, .. }));
    assert_eq!(
        fake.sent()[4..],
        ["ROLLBACK TO SAVEPOINT qd_edit", "RELEASE SAVEPOINT qd_edit"]
    );
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 1)
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_error_names_its_row() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    finish(&session, "begin").await;
    finish(&session, "update 1").await;
    returns(&fake.server, 1, "a", "a");
    fake.server
        .answer(&update(pg, "-1"), FakeAnswer::Error(check_violation()));
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a"), (3, 10478, "x", "-1")]))
        .unwrap();
    let error = within(session.save(plan)).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Nothing was saved. Row 4 (id 10478): ERROR 23514: new row for relation \"orders\" \
         violates check constraint \"orders_status\". Your edits are kept."
    );
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 1),
        "back to the savepoint, the failed transaction works again"
    );
    assert_eq!(finish(&session, "update 1").await, RunState::Done);
}

#[tokio::test(start_paused = true)]
async fn two_edits_of_one_row_send_nothing() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    let error = session
        .prepare_save(&orders(
            pg,
            &[(0, 7, "x", "a"), (2, 10479, "x", "b"), (5, 10479, "x", "c")],
        ))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Can't save: rows 3 and 6 are the same row of orders (id 10479). Edit only one of them."
    );
    assert!(fake.sent().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_plan_made_before_the_transaction_changed_is_refused() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a")]))
        .unwrap();
    finish(&session, "begin").await;
    assert_eq!(within(session.save(plan)).await, Err(SaveError::Stale));
    assert_eq!(fake.sent(), ["begin"]);

    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a")]))
        .unwrap();
    within(session.rollback()).await.unwrap();
    assert_eq!(within(session.save(plan)).await, Err(SaveError::Stale));
}

#[tokio::test(start_paused = true)]
async fn a_read_only_connection_saves_nothing() {
    let pg = DbKind::Postgres;
    let read_only = Options {
        read_only: true,
        ..Options::default()
    };
    let (session, fake) = open(pg, read_only).await;
    let refused = session.prepare_save(&orders(pg, &[(0, 1, "x", "a")]));
    assert!(
        matches!(refused, Err(SaveError::Query(Error::ReadOnly { .. }))),
        "{refused:?}"
    );

    let (writable, _) = open(pg, Options::default()).await;
    let plan = writable
        .prepare_save(&orders(pg, &[(0, 1, "x", "a")]))
        .unwrap();
    let refused = within(session.save(plan)).await;
    assert!(
        matches!(refused, Err(SaveError::Query(Error::ReadOnly { .. }))),
        "a plan of another session: {refused:?}"
    );
    assert!(fake.sent().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_cancel_stops_the_save_and_rolls_it_back() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    returns(&fake.server, 1, "a", "a");
    fake.server
        .answer(&update(pg, "slow"), FakeAnswer::Slow(MINUTE));
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a"), (1, 2, "x", "slow")]))
        .unwrap();
    let saving = tokio::spawn({
        let session = session.clone();
        async move { session.save(plan).await }
    });
    within(async {
        while fake.server.running() == 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    within(session.cancel()).await.unwrap();
    let result = within(saving).await.unwrap();
    assert_eq!(result, Err(SaveError::Query(Error::Cancelled)));
    assert_eq!(fake.sent().last().map(String::as_str), Some("ROLLBACK"));
    assert!(fake.server.journal().contains(&"cancel".to_owned()));
    assert_eq!(tx(&session).status, TransactionStatus::Idle);

    // Cancelled while it waits behind a statement: nothing of it is sent.
    let mut sleeping = session.run("sleep 60000").await.unwrap();
    let before = fake.sent().len();
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a")]))
        .unwrap();
    let saving = tokio::spawn({
        let session = session.clone();
        async move { session.save(plan).await }
    });
    sleep(Duration::from_millis(10)).await;
    within(session.cancel()).await.unwrap();
    assert_eq!(
        within(saving).await.unwrap(),
        Err(SaveError::Query(Error::Cancelled))
    );
    within(sleeping.finished()).await;
    assert_eq!(fake.sent().len(), before + 1, "only the sleep");
}

#[tokio::test(start_paused = true)]
async fn a_connection_lost_during_a_save_loses_the_transaction() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    finish(&session, "begin").await;
    finish(&session, "update 1").await;
    fake.server.answer(&update(pg, "a"), FakeAnswer::Lost);
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a")]))
        .unwrap();
    let lost = Error::TransactionLost { statements: 1 };
    assert_eq!(
        within(session.save(plan)).await,
        Err(SaveError::Query(lost.clone()))
    );
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Lost { statements: 1 })
    );
    assert_eq!(session.run("select 1").await.err(), Some(lost.clone()));
    assert_eq!(
        session.prepare_save(&orders(pg, &[(0, 1, "x", "a")])),
        Err(SaveError::Query(lost))
    );
}

#[tokio::test(start_paused = true)]
async fn mysql_reads_the_row_back_and_counts_only_updates() {
    let mysql = DbKind::MySql;
    let options = Options {
        manual_commit: true,
        ..Options::default()
    };
    let (session, fake) = open(mysql, options).await;
    fake.server
        .answer(&update(mysql, "a"), FakeAnswer::Affected(1));
    fake.server
        .answer(&update(mysql, "b"), FakeAnswer::Affected(1));
    fake.server.answer(
        "select `status` from `app`.`orders`",
        FakeAnswer::Rows {
            columns: vec![column("status", "varchar")],
            rows: vec![vec![Value::Text("A".into())]],
        },
    );
    let plan = session
        .prepare_save(&orders(mysql, &[(0, 1, "x", "a"), (1, 2, "x", "b")]))
        .unwrap();
    assert!(
        plan.statements()
            .iter()
            .all(|sql| !sql.starts_with("select")),
        "the read back is not shown"
    );
    let saved = within(session.save(plan)).await.unwrap();
    assert_eq!(saved.rows[0].values, [(1, Value::Text("A".into()))]);
    let sent = fake.sent();
    assert_eq!(
        sent.iter().filter(|sql| sql.starts_with("select")).count(),
        2
    );
    assert_eq!(sent[..2], ["SET autocommit = 0", "BEGIN"]);
    assert!(sent[3].starts_with("select `status` from `app`.`orders`\nwhere `id` = '1'"));
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 2)
    );

    within(session.rollback()).await.unwrap();
    fake.server
        .answer(&update(mysql, "c"), FakeAnswer::Affected(0));
    let before = fake.sent().len();
    let plan = session
        .prepare_save(&orders(mysql, &[(0, 1, "x", "c")]))
        .unwrap();
    assert!(matches!(
        within(session.save(plan)).await,
        Err(SaveError::Changed { matched: 0, .. })
    ));
    assert_eq!(
        fake.sent()[before..],
        [
            "BEGIN".to_owned(),
            format!(
                "{}\nwhere `id` = '1' and cast(`status` as char) collate utf8mb4_bin = 'x'",
                update(mysql, "c")
            ),
            "ROLLBACK".to_owned(),
        ],
        "no read back after a miss"
    );
}

#[tokio::test(start_paused = true)]
async fn a_deadlock_ends_the_users_transaction() {
    let mysql = DbKind::MySql;
    let (session, fake) = open(mysql, Options::default()).await;
    finish(&session, "begin").await;
    finish(&session, "update 1").await;
    let deadlock = DbError {
        code: Some("1213".to_owned()),
        message: "Deadlock found when trying to get lock; try restarting transaction".to_owned(),
        detail: None,
        hint: None,
        position: None,
    };
    fake.server
        .answer(&update(mysql, "a"), FakeAnswer::Error(deadlock));
    let plan = session
        .prepare_save(&orders(mysql, &[(0, 1, "x", "a")]))
        .unwrap();
    assert!(matches!(
        within(session.save(plan)).await,
        Err(SaveError::Database { row: 0, .. })
    ));
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::RolledBack { statements: 1 })
    );
}

#[tokio::test(start_paused = true)]
async fn a_save_closes_the_open_result() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    returns(&fake.server, 1, "a", "a");
    let mut run = session.run("rows 5000").await.unwrap();
    within(run.status().wait_for(|status| status.loaded > 0))
        .await
        .unwrap();
    let plan = session
        .prepare_save(&orders(pg, &[(0, 1, "x", "a")]))
        .unwrap();
    within(session.save(plan)).await.unwrap();
    assert_eq!(
        within(run.finished()).await.state,
        RunState::Closed(CloseReason::NextStatement)
    );
    assert!(!run.buffer().is_empty(), "the loaded rows stay");
}

/// Rows of `orders` to delete, each `(id, status)` as loaded, at rows 0, 1, ….
fn deleting(rows: &[(i64, &str)]) -> Edits {
    let mut edits = orders(DbKind::Postgres, &[]);
    edits.deleted = rows
        .iter()
        .enumerate()
        .map(|(row, (id, status))| DeletedRow {
            row,
            values: vec![Value::Int(*id), Value::Text((*status).to_owned())],
        })
        .collect();
    edits
}

fn found(rows: &[(i64, &str)]) -> FakeAnswer {
    FakeAnswer::Rows {
        columns: vec![column("id", "int8"), column("status", "text")],
        rows: rows
            .iter()
            .map(|(id, status)| vec![Value::Int(*id), Value::Text((*status).to_owned())])
            .collect(),
    }
}

const READ: &str = "select \"id\", \"status\" from \"public\".\"orders\" where \"id\"";
const DELETE: &str = "delete from \"public\".\"orders\" where \"id\"";

fn foreign_key() -> DbError {
    DbError {
        code: Some("23503".to_owned()),
        message: "update or delete on table \"orders\" violates foreign key constraint \
                  \"lines_order\" on table \"lines\""
            .to_owned(),
        detail: None,
        hint: None,
        position: None,
    }
}

/// The rows are read again and compared before the `DELETE`, which is not sent when one changed or
/// is gone.
#[tokio::test(start_paused = true)]
async fn deleted_rows_are_read_again_before_the_delete() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    fake.server.answer(READ, found(&[(2, "x"), (1, "x")]));
    fake.server.answer(DELETE, FakeAnswer::Affected(2));
    let plan = session
        .prepare_save(&deleting(&[(1, "x"), (2, "x")]))
        .unwrap();
    assert_eq!(
        plan.statements()[1],
        "delete from \"public\".\"orders\"\nwhere \"id\" in (1, 2);"
    );
    let saved = within(session.save(plan)).await.unwrap();
    assert_eq!(saved.deleted, 2);
    let sent = fake.sent();
    let starts: Vec<&str> = sent.iter().map(|sql| &sql[..sql.len().min(6)]).collect();
    assert_eq!(starts, ["BEGIN", "select", "delete", "COMMIT"]);
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Committed { statements: 1 })
    );

    for (now, matched) in [(vec![(1, "x"), (2, "y")], 1), (vec![(1, "x")], 0)] {
        let (session, fake) = open(pg, Options::default()).await;
        fake.server.answer(READ, found(&now));
        let plan = session
            .prepare_save(&deleting(&[(1, "x"), (2, "x")]))
            .unwrap();
        let error = within(session.save(plan)).await.unwrap_err();
        assert_eq!(
            error,
            SaveError::Changed {
                row: 1,
                key: "id 2".to_owned(),
                table: "orders".to_owned(),
                matched,
                deleting: true,
            }
        );
        assert_eq!(
            error.to_string(),
            "Nothing was saved. Row 2 (id 2) changed since it was read, so querydo did not \
             delete it. Your edits are kept."
        );
        assert_eq!(fake.sent().len(), 3, "BEGIN, the read, ROLLBACK");
        assert_eq!(fake.sent().last().map(String::as_str), Some("ROLLBACK"));
    }
}

/// The server deleted more rows than marked, or fewer and the others are still there.
#[tokio::test(start_paused = true)]
async fn a_delete_must_delete_the_rows_marked() {
    let pg = DbKind::Postgres;
    for (affected, said) in [(3, "changed 3 rows"), (1, "changed 1 row")] {
        let (session, fake) = open(pg, Options::default()).await;
        fake.server.answer(READ, found(&[(1, "x"), (2, "x")]));
        fake.server.answer(DELETE, FakeAnswer::Affected(affected));
        let plan = session
            .prepare_save(&deleting(&[(1, "x"), (2, "x")]))
            .unwrap();
        let error = within(session.save(plan)).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "Nothing was saved. Deleting 2 rows of orders {said}, so querydo rolled it back. \
                 Your edits are kept."
            )
        );
        assert_eq!(fake.sent().last().map(String::as_str), Some("ROLLBACK"));
    }
}

/// A group refused, the save is rolled back, then halves of the group are deleted again in a
/// transaction of their own, rolled back too, to name the row.
#[tokio::test(start_paused = true)]
async fn a_refused_group_names_its_row() {
    let pg = DbKind::Postgres;
    let rows = [(1, "x"), (2, "x"), (3, "x"), (4, "x")];
    let (session, fake) = open(pg, Options::default()).await;
    fake.server.answer(READ, found(&rows));
    fake.server.answer(
        &format!("{DELETE} in (1, 2, 3, 4)"),
        FakeAnswer::Error(foreign_key()),
    );
    fake.server
        .answer(&format!("{DELETE} in (1, 2)"), FakeAnswer::Affected(2));
    fake.server
        .answer(&format!("{DELETE} = 3"), FakeAnswer::Error(foreign_key()));
    let plan = session.prepare_save(&deleting(&rows)).unwrap();
    let error = within(session.save(plan)).await.unwrap_err();
    assert!(
        matches!(&error, SaveError::Database { row: 2, key, .. } if key == "id 3"),
        "{error:?}"
    );
    assert!(error.to_string().starts_with(
        "Nothing was saved. Row 3 (id 3): ERROR 23503: update or delete on table \"orders\""
    ));
    let sent = fake.sent();
    let sent: Vec<String> = sent.iter().map(|sql| sql.replace('\n', " ")).collect();
    assert_eq!(
        sent[3..],
        [
            "ROLLBACK".to_owned(),
            "BEGIN".to_owned(),
            "SAVEPOINT qd_probe".to_owned(),
            format!("{DELETE} in (1, 2)"),
            "SAVEPOINT qd_probe".to_owned(),
            format!("{DELETE} = 3"),
            "ROLLBACK".to_owned(),
        ]
    );
    let state = tx(&session);
    assert_eq!(
        (state.status, &state.ended),
        (TransactionStatus::Idle, &None)
    );

    // Inside the user's transaction the halves run under its savepoint, which stays open.
    let (session, fake) = open(pg, Options::default()).await;
    finish(&session, "begin").await;
    finish(&session, "update 1").await;
    fake.server.answer(READ, found(&rows));
    fake.server.answer(DELETE, FakeAnswer::Error(foreign_key()));
    let plan = session.prepare_save(&deleting(&rows)).unwrap();
    let error = within(session.save(plan)).await.unwrap_err();
    assert!(
        matches!(error, SaveError::Database { row: 0, .. }),
        "the first half refused, then its first row: {error:?}"
    );
    let probe: Vec<String> = fake.sent()[5..]
        .iter()
        .map(|s| s.replace('\n', " "))
        .collect();
    assert_eq!(
        probe,
        [
            "ROLLBACK TO SAVEPOINT qd_edit".to_owned(),
            "RELEASE SAVEPOINT qd_edit".to_owned(),
            "SAVEPOINT qd_edit".to_owned(),
            "SAVEPOINT qd_probe".to_owned(),
            format!("{DELETE} in (1, 2)"),
            "ROLLBACK TO SAVEPOINT qd_probe".to_owned(),
            "SAVEPOINT qd_probe".to_owned(),
            format!("{DELETE} = 1"),
            "ROLLBACK TO SAVEPOINT qd_edit".to_owned(),
            "RELEASE SAVEPOINT qd_edit".to_owned(),
        ]
    );
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements, &state.ended),
        (TransactionStatus::Active, 1, &None)
    );
}

/// A new row is read back by the key `RETURNING` gave, with the WHERE of the tab.
#[tokio::test(start_paused = true)]
async fn a_new_row_is_read_back_by_its_key() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    fake.server.answer(
        "insert into \"public\".\"orders\"",
        FakeAnswer::Rows {
            columns: vec![column("id", "int8")],
            rows: vec![vec![Value::Int(7)]],
        },
    );
    fake.server.answer(
        "select \"id\", \"status\", case when (status = 'paid'",
        FakeAnswer::Rows {
            columns: vec![
                column("id", "int8"),
                column("status", "text"),
                column("case", "int4"),
            ],
            rows: vec![vec![
                Value::Int(7),
                Value::Text("new".into()),
                Value::Int(0),
            ]],
        },
    );
    let mut edits = orders(pg, &[]);
    edits.inserted = vec![NewRow {
        cells: vec![(1, Some("new ".to_owned()))],
    }];
    edits.filter = Some("status = 'paid'".to_owned());
    let plan = session.prepare_save(&edits).unwrap();
    assert_eq!(
        plan.statements()[1],
        "insert into \"public\".\"orders\" (\"status\")\nvalues ('new ')\nreturning \"id\";"
    );
    let saved = within(session.save(plan)).await.unwrap();
    assert_eq!(
        saved.inserted,
        [InsertedRow {
            values: Some(vec![(0, Value::Int(7)), (1, Value::Text("new".into()))]),
            outside_filter: true,
        }]
    );
    let read = &fake.sent()[2];
    assert!(
        read.ends_with("from \"public\".\"orders\"\nwhere \"id\" = 7"),
        "{read}"
    );
    assert!(read.contains("case when (status = 'paid'"), "{read}");

    let (session, fake) = open(pg, Options::default()).await;
    fake.server.answer(
        "insert into",
        FakeAnswer::Error(DbError {
            code: Some("23502".to_owned()),
            message: "null value in column \"customer_id\" violates not-null constraint".to_owned(),
            detail: None,
            hint: None,
            position: None,
        }),
    );
    let mut edits = orders(pg, &[]);
    edits.inserted = vec![NewRow::default(), NewRow::default()];
    edits.inserted[1].cells = vec![(1, None)];
    fake.server.answer(
        "insert into \"public\".\"orders\" default values",
        FakeAnswer::Rows {
            columns: vec![column("id", "int8")],
            rows: Vec::new(),
        },
    );
    let plan = session.prepare_save(&edits).unwrap();
    let error = within(session.save(plan)).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Nothing was saved. New row 2: ERROR 23502: null value in column \"customer_id\" \
         violates not-null constraint. Your edits are kept."
    );
    assert_eq!(fake.sent().last().map(String::as_str), Some("ROLLBACK"));
}

/// A read-only connection refuses new and deleted rows like edited cells.
#[tokio::test(start_paused = true)]
async fn a_read_only_connection_adds_and_deletes_nothing() {
    let pg = DbKind::Postgres;
    let read_only = Options {
        read_only: true,
        ..Options::default()
    };
    let (session, fake) = open(pg, read_only).await;
    let mut edits = deleting(&[(1, "x")]);
    let refused = session.prepare_save(&edits);
    assert!(
        matches!(refused, Err(SaveError::Query(Error::ReadOnly { .. }))),
        "{refused:?}"
    );
    edits.deleted.clear();
    edits.inserted = vec![NewRow::default()];
    let refused = session.prepare_save(&edits);
    assert!(
        matches!(refused, Err(SaveError::Query(Error::ReadOnly { .. }))),
        "{refused:?}"
    );
    assert!(fake.sent().is_empty());
}

#[tokio::test(start_paused = true)]
async fn rows_without_edits_send_nothing() {
    let pg = DbKind::Postgres;
    let (session, fake) = open(pg, Options::default()).await;
    let mut edits = orders(pg, &[(0, 1, "x", "a")]);
    edits.rows[0].cells.clear();
    let plan = session.prepare_save(&edits).unwrap();
    assert_eq!(plan.updates(), 0);
    let saved = within(session.save(plan)).await.unwrap();
    assert!(saved.rows.is_empty() && !saved.committed);
    assert!(fake.sent().is_empty());
}

fn info(name: &str, primary_key: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        type_name: "text".to_owned(),
        nullable: !primary_key,
        default: None,
        comment: None,
        primary_key,
        ..ColumnInfo::default()
    }
}

fn fake_relation(name: &str, kind: RelationKind, columns: Vec<ColumnInfo>) -> FakeRelation {
    FakeRelation::new(
        Relation {
            name: name.to_owned(),
            kind,
            comment: None,
        },
        RelationDetails {
            columns,
            ..RelationDetails::default()
        },
    )
}

fn catalog(namespace: &str, relations: Vec<FakeRelation>) -> FakeCatalog {
    FakeCatalog {
        namespaces: vec![FakeNamespace {
            namespace: Namespace {
                name: namespace.to_owned(),
                is_default: true,
            },
            relations,
        }],
    }
}

fn named(name: &str, type_name: &str, relation: &str, origin: &str) -> Column {
    Column {
        origin: Some(ColumnOrigin::Named {
            namespace: "app".to_owned(),
            relation: relation.to_owned(),
            column: origin.to_owned(),
        }),
        ..column(name, type_name)
    }
}

#[tokio::test(start_paused = true)]
async fn a_result_of_one_table_with_its_key_is_editable() {
    let fake = Fake::new(DbKind::MySql, Options::default());
    let orders = vec![
        info("id", true),
        info("status", false),
        info("receipt", false),
    ];
    fake.server.set_catalog(catalog(
        "app",
        vec![
            fake_relation("orders", RelationKind::Table, orders.clone()),
            fake_relation("order_totals", RelationKind::View, orders),
            fake_relation(
                "import_rows",
                RelationKind::Table,
                vec![info("line", false)],
            ),
        ],
    ));
    let metadata = fake.metadata().await;
    let columns = vec![
        named("status", "varchar", "orders", "status"),
        column("gross", "decimal"),
        named("receipt", "blob", "orders", "receipt"),
        named("ID", "bigint", "orders", "ID"),
        named("again", "varchar", "orders", "status"),
    ];
    let editable = within(metadata.editable(&columns, "select status, … from orders"))
        .await
        .unwrap();
    assert_eq!(
        editable,
        Editable::Yes(EditTarget {
            namespace: "app".to_owned(),
            table: "orders".to_owned(),
            columns: vec![
                ColumnEdit::Editable {
                    column: "status".to_owned()
                },
                ColumnEdit::ReadOnly(ReadOnlyColumn::Computed),
                ColumnEdit::ReadOnly(ReadOnlyColumn::Binary),
                ColumnEdit::Editable {
                    column: "ID".to_owned()
                },
                ColumnEdit::ReadOnly(ReadOnlyColumn::Repeated),
            ],
            key: vec![KeyColumn {
                index: 3,
                column: "id".to_owned(),
            }],
            insert: vec![
                InsertColumn::Value {
                    column: "status".to_owned()
                },
                InsertColumn::ReadOnly {
                    column: None,
                    reason: ReadOnlyColumn::Computed
                },
                InsertColumn::ReadOnly {
                    column: Some("receipt".to_owned()),
                    reason: ReadOnlyColumn::Binary
                },
                InsertColumn::Value {
                    column: "ID".to_owned()
                },
                InsertColumn::ReadOnly {
                    column: Some("status".to_owned()),
                    reason: ReadOnlyColumn::Repeated
                },
            ],
            required: vec!["id".to_owned()],
            key_types: vec![KeyType {
                type_name: "text".to_owned(),
                collation: None,
            }],
        })
    );

    let no = |reason| Editable::No(reason);
    let cases = [
        (
            vec![named("status", "varchar", "orders", "status")],
            "select status from orders",
            no(NotEditable::MissingKey {
                table: "orders".to_owned(),
                columns: vec!["id".to_owned()],
            }),
        ),
        (
            vec![named("id", "bigint", "order_totals", "id")],
            "select * from order_totals",
            no(NotEditable::NotATable {
                table: "order_totals".to_owned(),
                kind: RelationKind::View,
            }),
        ),
        (
            vec![named("line", "text", "import_rows", "line")],
            "select * from import_rows",
            no(NotEditable::NoPrimaryKey {
                table: "import_rows".to_owned(),
            }),
        ),
        (
            vec![
                named("id", "bigint", "orders", "id"),
                named("line", "text", "import_rows", "line"),
            ],
            "select o.id, i.line from orders o join import_rows i on true",
            no(NotEditable::SeveralTables { count: 2 }),
        ),
        (
            vec![column("n", "bigint")],
            "select count(*) from orders",
            no(NotEditable::NoTableColumn),
        ),
        (
            vec![named("id", "bigint", "orders", "id")],
            "select id from orders union all select id from orders",
            no(NotEditable::SetOperation {
                operator: "UNION".to_owned(),
            }),
        ),
        (
            vec![named("id", "bigint", "orders", "id")],
            "update orders set id = 1",
            no(NotEditable::NotASelect),
        ),
    ];
    for (columns, statement, expected) in cases {
        assert_eq!(
            within(metadata.editable(&columns, statement))
                .await
                .unwrap(),
            expected,
            "{statement}"
        );
    }
}

/// A binary key column is read-only, yet the `WHERE` of a save names it: a MySQL table keyed on a
/// `binary(16)` UUID saves.
#[tokio::test(start_paused = true)]
async fn a_binary_key_is_named_in_the_where() {
    let fake = Fake::new(DbKind::MySql, Options::default());
    fake.server.set_catalog(catalog(
        "app",
        vec![fake_relation(
            "files",
            RelationKind::Table,
            vec![info("hash", true), info("note", false)],
        )],
    ));
    let metadata = fake.metadata().await;
    let session = fake.session(Options::default()).await;
    let columns = vec![
        named("hash", "binary", "files", "hash"),
        named("note", "varchar", "files", "note"),
    ];
    let found = within(metadata.editable(&columns, "select hash, note from files"))
        .await
        .unwrap();
    let Editable::Yes(target) = found else {
        panic!("{found:?}");
    };
    assert_eq!(
        target.columns[0],
        ColumnEdit::ReadOnly(ReadOnlyColumn::Binary)
    );
    let edits = Edits {
        target,
        columns,
        rows: vec![EditedRow {
            row: 0,
            values: vec![Value::Bytes(vec![0x01, 0xAB]), Value::Text("a".to_owned())],
            cells: vec![(1, Some("b".to_owned()))],
        }],
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    };
    let plan = session.prepare_save(&edits).unwrap();
    assert_eq!(
        plan.statements()[1],
        "update `app`.`files` set `note` = 'b'\nwhere `hash` = X'01AB' and cast(`note` as char) \
         collate utf8mb4_bin = 'a';"
    );
}

#[tokio::test(start_paused = true)]
async fn a_table_missing_from_the_cache_is_read_again_once() {
    let fake = Fake::new(DbKind::MySql, Options::default());
    fake.server.set_catalog(catalog("app", Vec::new()));
    let metadata = fake.metadata().await;
    let columns = [named("id", "bigint", "tmp_fix", "id")];
    let reads = |fake: &Fake| fake.server.meta_reads();

    assert_eq!(metadata.relations("app").await.unwrap().len(), 0);
    let found = within(metadata.editable(&columns, "select * from tmp_fix"))
        .await
        .unwrap();
    assert_eq!(
        found,
        Editable::No(NotEditable::TableNotFound {
            table: "tmp_fix".to_owned()
        })
    );
    assert_eq!(found_text(&found), "can't find tmp_fix in the schema");
    assert_eq!(reads(&fake), ["relations app", "relations app"]);

    fake.server.set_catalog(catalog(
        "app",
        vec![fake_relation(
            "tmp_fix",
            RelationKind::Table,
            vec![info("id", true)],
        )],
    ));
    let found = within(metadata.editable(&columns, "select * from tmp_fix"))
        .await
        .unwrap();
    assert!(matches!(found, Editable::Yes(_)), "{found:?}");
    assert_eq!(
        reads(&fake)[2..],
        ["relations app", "columns app tmp_fix"],
        "read again since the cache did not have it"
    );
}

fn found_text(editable: &Editable) -> String {
    match editable {
        Editable::No(reason) => reason.to_string(),
        Editable::Yes(_) => "editable".to_owned(),
    }
}

#[tokio::test(start_paused = true)]
async fn postgres_names_its_columns_through_the_metadata_connection() {
    let fake = Fake::new(DbKind::Postgres, Options::default());
    let origin = |column: &str, kind| RelationColumn {
        namespace: "public".to_owned(),
        relation: "orders".to_owned(),
        kind,
        column: column.to_owned(),
    };
    fake.server.set_origins(
        [
            ((16384, 1), origin("id", RelationKind::Table)),
            ((16384, 2), origin("status", RelationKind::Table)),
        ]
        .into(),
    );
    fake.server.set_catalog(catalog(
        "public",
        vec![fake_relation(
            "orders",
            RelationKind::Table,
            vec![info("id", true), info("status", false)],
        )],
    ));
    let metadata = fake.metadata().await;
    let oid = |name: &str, type_name: &str, table, attnum| Column {
        origin: Some(ColumnOrigin::Oid {
            table,
            column: attnum,
        }),
        ..column(name, type_name)
    };
    let columns = [
        oid("id", "int8", 16384, 1),
        oid("status", "text", 16384, 2),
        oid("receipt", "bytea", 16384, 2),
    ];
    let found = within(metadata.editable(&columns, "select id, status, status from orders"))
        .await
        .unwrap();
    let Editable::Yes(target) = found else {
        panic!("{found:?}");
    };
    assert_eq!(target.key.iter().map(|k| k.index).collect::<Vec<_>>(), [0]);
    assert_eq!(
        target.columns[2],
        ColumnEdit::ReadOnly(ReadOnlyColumn::Binary)
    );
    assert_eq!(
        fake.server.meta_reads(),
        ["origins", "columns public orders"]
    );

    let unseen = [oid("id", "int8", 99999, 1)];
    assert_eq!(
        found_text(
            &within(metadata.editable(&unseen, "select id from t"))
                .await
                .unwrap()
        ),
        "can't find table OID 99999 in the schema"
    );
}

#[tokio::test(start_paused = true)]
async fn mariadb_and_read_only_connections_are_refused_before_any_read() {
    let mut fake = Fake::new(DbKind::MySql, Options::default());
    fake.config
        .options
        .insert("fake.product".to_owned(), "MariaDB".to_owned());
    let metadata = fake.metadata().await;
    let columns = [named("id", "bigint", "c", "id")];
    for (statement, text) in [
        (
            "with c as (select * from orders) select * from c",
            "MariaDB can't tell where columns of a CTE come from",
        ),
        (
            "select * from (select * from orders) c",
            "MariaDB can't tell where columns of a subquery come from",
        ),
    ] {
        let found = within(metadata.editable(&columns, statement))
            .await
            .unwrap();
        assert_eq!(found_text(&found), text);
    }
    assert!(fake.server.meta_reads().is_empty());

    let read_only = Fake::new(
        DbKind::MySql,
        Options {
            read_only: true,
            ..Options::default()
        },
    );
    let metadata = read_only.metadata().await;
    let found = within(metadata.editable(&columns, "select * from c"))
        .await
        .unwrap();
    assert_eq!(found_text(&found), "read-only connection");
}

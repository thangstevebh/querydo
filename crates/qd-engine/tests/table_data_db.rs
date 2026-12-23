//! Table data against the databases of `docker/compose.yml` and a SQLite file: what it reads, what
//! it refuses, how it cancels, and what Filter… writes means to each server.

mod common;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::int;
use common::meta::{Server, Target, exec};
use qd_core::{Column, DbKind, Error, FilterField, Row, TransactionStatus, Value};
use qd_engine::{
    CloseReason, Engine, ExportError, RowSink, Run, RunState, Secrets, SessionHandle,
    SessionOptions, Settings, TransactionEnd,
};
use qd_sql::{
    CellValue, Comparison, TableQuery, TextOp, ValueOp, add_condition, condition, order_text,
    table_select,
};
use tokio::time::{sleep, timeout};

const ALL: [Server; 5] = [
    Server::Postgres,
    Server::MySql,
    Server::MariaDb,
    Server::Sqlite,
    Server::SqlServer2022,
];

const ROWS: i64 = 1_000;

struct Table {
    target: Target,
    name: String,
    /// Sees only what is committed.
    admin: SessionHandle,
}

impl Table {
    /// `name (id, status)` with `ROWS` rows: `status` is `even` or `odd`.
    async fn new(server: Server, name: &str) -> Self {
        let target = Target::new(server, name);
        let admin = target.admin().await;
        let table = Self {
            target,
            name: name.to_owned(),
            admin,
        };
        exec(&table.admin, &format!("drop table if exists {name}")).await;
        exec(
            &table.admin,
            &format!("create table {name} (id int primary key, status varchar(20))"),
        )
        .await;
        let values: Vec<String> = (1..=ROWS)
            .map(|id| format!("({id}, '{}')", if id % 2 == 0 { "even" } else { "odd" }))
            .collect();
        exec(
            &table.admin,
            &format!("insert into {name} values {}", values.join(", ")),
        )
        .await;
        table
    }

    fn query(&self, filter: &str, order: &str) -> TableQuery {
        let namespace = match self.target.server {
            Server::Postgres => "public",
            Server::MySql | Server::MariaDb => "qd_test",
            Server::Sqlite => "main",
            Server::SqlServer2022 => "dbo",
        };
        TableQuery {
            namespace: Some(namespace.to_owned()),
            relation: self.name.clone(),
            filter: filter.to_owned(),
            order: order.to_owned(),
        }
    }

    fn kind(&self) -> DbKind {
        self.target.kind()
    }

    async fn open(&self, options: SessionOptions) -> SessionHandle {
        let (config, secret) = self.target.config(false);
        Engine::with_default_drivers(Settings::default())
            .open(&config, &Secrets::database(secret), options)
            .await
            .unwrap_or_else(|error| panic!("{:?}: {error}", self.target.server))
    }

    async fn committed(&self) -> i64 {
        int(&self.admin, &format!("select count(*) from {}", self.name)).await
    }

    async fn drop(self) {
        exec(&self.admin, &format!("drop table {}", self.name)).await;
        self.admin.close().await.unwrap();
    }
}

fn options() -> SessionOptions {
    SessionOptions {
        idle_close: None,
        confirm: false,
        manual_commit: false,
        idle_rollback: None,
    }
}

fn guarded(kind: DbKind) -> bool {
    matches!(kind, DbKind::Postgres | DbKind::MySql)
}

fn begin(kind: DbKind) -> &'static str {
    match kind {
        DbKind::SqlServer => "begin transaction",
        _ => "begin",
    }
}

async fn read(session: &SessionHandle, query: &TableQuery) -> (RunState, Vec<Vec<Value>>) {
    let mut run = session
        .table_data(query)
        .await
        .unwrap_or_else(|error| panic!("{query:?}: {error}"));
    run.load_all();
    let state = timeout(Duration::from_secs(60), run.finished())
        .await
        .unwrap_or_else(|_| panic!("{query:?} did not end"))
        .state;
    let rows = run.buffer().rows(0..run.buffer().len());
    let rows = (0..rows.len())
        .map(|index| rows.get(index).unwrap().to_vec())
        .collect();
    (state, rows)
}

async fn ids(session: &SessionHandle, query: &TableQuery) -> Vec<i64> {
    let (state, rows) = read(session, query).await;
    assert_eq!(state, RunState::Done, "{query:?}");
    rows.iter()
        .map(|row| match row[0] {
            Value::Int(id) => id,
            ref other => panic!("{other:?}"),
        })
        .collect()
}

/// The first column of every row written.
struct Ids(Arc<Mutex<Vec<i64>>>);

impl RowSink for Ids {
    fn begin(&mut self, _: &[Column]) -> io::Result<()> {
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        let mut ids = self.0.lock().unwrap();
        for row in rows {
            match row[0] {
                Value::Int(id) => ids.push(id),
                ref other => panic!("{other:?}"),
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn export(
    session: &SessionHandle,
    query: &TableQuery,
) -> (Result<u64, ExportError>, Vec<i64>) {
    let ids = Arc::new(Mutex::new(Vec::new()));
    let result = timeout(
        Duration::from_secs(60),
        session.export_table(query, Box::new(Ids(Arc::clone(&ids)))),
    )
    .await
    .unwrap_or_else(|_| panic!("{query:?} did not end"));
    let ids = ids.lock().unwrap().clone();
    (result.map(|summary| summary.rows), ids)
}

async fn reading(run: &Run) {
    let mut status = run.status();
    let status = status
        .wait_for(|status| status.loaded > 0 || status.state.is_final())
        .await
        .unwrap();
    assert_eq!(status.state, RunState::Reading);
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_filters_and_sorts() {
    for server in ALL {
        let table = Table::new(server, "qd_table_reads").await;
        let session = table.open(options()).await;
        let all = ids(&session, &table.query("", "")).await;
        assert_eq!(all.len() as i64, ROWS, "{server:?}");
        assert_eq!(
            ids(
                &session,
                &table.query("status = 'even' and id <= 6", "id desc")
            )
            .await,
            [6, 4, 2],
            "{server:?}"
        );
        assert_eq!(
            ids(
                &session,
                &table.query("id = 1 or id = 3 -- two of them", " id ")
            )
            .await,
            [1, 3],
            "{server:?}"
        );
        assert_eq!(
            ids(
                &session,
                &table.query("id in (select max(id) from qd_table_reads)", "")
            )
            .await,
            [ROWS]
        );
        assert!(ids(&session, &table.query("id < 0", "id")).await.is_empty());
        assert!(!session.transaction().borrow().is_open(), "{server:?}");

        // Written again to a file, the same rows in the same order.
        let filtered = table.query("status = 'even' and id <= 6", "id desc");
        let (written, exported) = export(&session, &filtered).await;
        assert_eq!(written.unwrap(), 3, "{server:?}");
        assert_eq!(exported, [6, 4, 2], "{server:?}");
        let (written, exported) = export(&session, &table.query("", "id")).await;
        assert_eq!(written.unwrap(), ROWS as u64, "{server:?}");
        assert_eq!(exported, (1..=ROWS).collect::<Vec<_>>(), "{server:?}");
        assert!(!session.transaction().borrow().is_open(), "{server:?}");

        // Only part of it is loaded, as for any result; the session goes on.
        let run = session.table_data(&table.query("", "id")).await.unwrap();
        reading(&run).await;
        assert_eq!(run.is_guarded(), guarded(table.kind()), "{server:?}");
        assert_eq!(run.buffer().len(), 200, "{server:?}");
        assert_eq!(int(&session, "select 1").await, 1, "{server:?}");
        assert_eq!(
            run.status().borrow().state,
            RunState::Closed(CloseReason::NextStatement)
        );
        session.close().await.unwrap();
        table.drop().await;
    }
}

/// (a), (c) and (d) are never sent.
#[tokio::test(flavor = "multi_thread")]
async fn text_that_writes_is_refused() {
    for server in ALL {
        let table = Table::new(server, "qd_table_refused").await;
        let session = table.open(options()).await;
        for (filter, order) in [
            ("id = 1; delete from qd_table_refused", ""),
            ("", "id; delete from qd_table_refused"),
            ("", "id for update"),
            ("1 = 1) into outfile '/tmp/x' -- ", ""),
            ("id = 1) delete from qd_table_refused where (1 = 1", ""),
            ("id = 1\ngo\ndelete from qd_table_refused", ""),
        ] {
            let refused = session.table_data(&table.query(filter, order)).await;
            match refused.err() {
                Some(Error::Filter(_)) => {}
                // Elsewhere `go` is a word like another, and the server does not read it.
                None if filter.contains("\ngo\n") => {}
                other => panic!("{server:?} {filter:?} {order:?}: {other:?}"),
            }
        }
        if table.kind() == DbKind::SqlServer {
            for order in [
                "id delete from qd_table_refused",
                "1delete from qd_table_refused",
                "1edelete from qd_table_refused",
                "id, 1.5delete from qd_table_refused",
            ] {
                let refused = session.table_data(&table.query("", order)).await;
                assert!(matches!(refused.err(), Some(Error::Filter(_))), "{order}");
            }
        }
        assert_eq!(int(&session, "select 1").await, 1);
        assert_eq!(table.committed().await, ROWS, "{server:?}");
        session.close().await.unwrap();
        table.drop().await;
    }
}

/// A function of the user's that deletes rows. SQL Server has no such function, nor does SQLite.
#[tokio::test(flavor = "multi_thread")]
async fn a_function_that_writes() {
    for server in [Server::Postgres, Server::MySql, Server::MariaDb] {
        let name = "qd_table_function";
        let function = "qd_table_cleanup";
        let table = Table::new(server, name).await;
        let postgres = table.kind() == DbKind::Postgres;
        let drop_function = match postgres {
            true => format!("drop function if exists {function}()"),
            false => format!("drop function if exists {function}"),
        };
        exec(&table.admin, &drop_function).await;
        let create = match postgres {
            true => format!(
                "create function {function}() returns int language plpgsql as $$ begin \
                 delete from {name} where id = 1; return 1; end $$"
            ),
            false => format!(
                "create function {function}() returns int deterministic modifies sql data \
                 begin delete from {name}_log where id = 1; return 1; end"
            ),
        };
        // MySQL does not let a function change the table its statement reads.
        if !postgres {
            exec(&table.admin, &format!("drop table if exists {name}_log")).await;
            exec(&table.admin, &format!("create table {name}_log (id int)")).await;
            exec(&table.admin, &format!("insert into {name}_log values (1)")).await;
        }
        exec(&table.admin, &create).await;
        let written = match postgres {
            true => format!("select count(*) from {name} where id = 1"),
            false => format!("select count(*) from {name}_log"),
        };
        let code = if postgres { "25006" } else { "1792" };
        let refused = |state: &RunState| {
            matches!(
                state,
                RunState::Failed(Error::TableDataRefused(db)) if db.code.as_deref() == Some(code)
            )
        };
        let filter = format!("{function}() > 0");
        let calls = [
            table.query(&filter, ""),
            table.query("", &format!("{function}()")),
        ];

        let session = table.open(options()).await;
        for call in &calls {
            let (state, _) = read(&session, call).await;
            assert!(refused(&state), "{server:?}: {state:?}");
            assert!(!session.transaction().borrow().is_open(), "{server:?}");
            // An export of it runs it again, refused the same way.
            match export(&session, call).await {
                (Err(ExportError::Query(error)), rows) => {
                    assert!(
                        refused(&RunState::Failed(error.clone())),
                        "{server:?}: {error}"
                    );
                    assert!(rows.is_empty(), "{server:?}");
                }
                other => panic!("{server:?}: {other:?}"),
            }
            assert!(!session.transaction().borrow().is_open(), "{server:?}");
        }
        assert_eq!(int(&table.admin, &written).await, 1, "{server:?}");

        // Tables are read with manual commit on, as on a Production connection, the same way.
        session.set_manual_commit(true).await.unwrap();
        let (state, _) = read(&session, &calls[0]).await;
        assert!(refused(&state), "{server:?}: {state:?}");
        assert!(!session.transaction().borrow().is_open(), "{server:?}");
        session.set_manual_commit(false).await.unwrap();

        // With a transaction open: PostgreSQL refuses it there too; MySQL and MariaDB cannot.
        exec(&session, "begin").await;
        exec(
            &session,
            &format!("insert into {name} values (5000, 'mine')"),
        )
        .await;
        let (state, _) = read(&session, &calls[0]).await;
        if postgres {
            assert!(refused(&state), "{server:?}: {state:?}");
        } else {
            assert_eq!(state, RunState::Done, "{server:?}");
        }
        let status = session.transaction().borrow().status;
        assert_eq!(status, TransactionStatus::Active, "{server:?}");
        session.rollback().await.unwrap();
        assert_eq!(int(&table.admin, &written).await, 1, "{server:?}");
        assert_eq!(table.committed().await, ROWS, "{server:?}");

        // The user's own statements write as ever.
        exec(&session, &format!("select {function}()")).await;
        assert_eq!(int(&table.admin, &written).await, 0, "{server:?}");
        session.close().await.unwrap();
        exec(&table.admin, &drop_function).await;
        if !postgres {
            exec(&table.admin, &format!("drop table {name}_log")).await;
        }
        table.drop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_users_transaction_goes_on() {
    for server in ALL {
        let name = "qd_table_tx";
        let table = Table::new(server, name).await;
        let kind = table.kind();
        let session = table.open(options()).await;
        exec(&session, begin(kind)).await;
        exec(
            &session,
            &format!("insert into {name} values (5001, 'mine')"),
        )
        .await;

        // It sees its own rows.
        assert_eq!(
            ids(&session, &table.query("status = 'mine'", "")).await,
            [5001],
            "{server:?}"
        );
        // A read left half way.
        let run = session.table_data(&table.query("", "id")).await.unwrap();
        reading(&run).await;
        exec(
            &session,
            &format!("insert into {name} values (5002, 'mine')"),
        )
        .await;
        let state = session.transaction().borrow().clone();
        assert_eq!(state.status, TransactionStatus::Active, "{server:?}");
        assert_eq!(state.statements, 4, "{server:?}: two inserts and two reads");

        // A read that fails. SQLite and SQL Server keep the transaction after such an error too.
        let (failed, _) = read(&session, &table.query("no_such_column = 1", "")).await;
        assert!(
            matches!(failed, RunState::Failed(Error::Database(_))),
            "{server:?}: {failed:?}"
        );
        let state = session.transaction().borrow().clone();
        assert_eq!(state.status, TransactionStatus::Active, "{server:?}");
        exec(
            &session,
            &format!("insert into {name} values (5003, 'mine')"),
        )
        .await;
        session.commit().await.unwrap();
        let ended = session.transaction().borrow().ended.clone();
        assert_eq!(
            ended,
            Some(TransactionEnd::Committed { statements: 6 }),
            "{server:?}"
        );
        assert_eq!(table.committed().await, ROWS + 3, "{server:?}");

        // And one rolled back with a read half way.
        exec(&session, begin(kind)).await;
        exec(
            &session,
            &format!("insert into {name} values (5004, 'mine')"),
        )
        .await;
        let run = session.table_data(&table.query("", "id")).await.unwrap();
        reading(&run).await;
        session.rollback().await.unwrap();
        assert!(run.status().borrow().state.is_final(), "{server:?}");
        assert!(!session.transaction().borrow().is_open(), "{server:?}");
        assert_eq!(table.committed().await, ROWS + 3, "{server:?}");
        session.close().await.unwrap();
        table.drop().await;
    }
}

/// The result is what keeps the read transaction: once it closes, writing works again.
#[tokio::test(flavor = "multi_thread")]
async fn the_read_transaction_ends_with_the_result() {
    for server in ALL {
        let name = "qd_table_ends";
        let table = Table::new(server, name).await;
        let idle = SessionOptions {
            idle_close: Some(Duration::from_millis(300)),
            ..options()
        };
        let session = table.open(idle).await;
        let insert = |id: i64| format!("insert into {name} values ({id}, 'new')");

        ids(&session, &table.query("", "")).await;
        exec(&session, &insert(6001)).await;

        let run = session.table_data(&table.query("", "")).await.unwrap();
        reading(&run).await;
        run.close().await.unwrap();
        exec(&session, &insert(6002)).await;

        let run = session.table_data(&table.query("", "")).await.unwrap();
        reading(&run).await;
        exec(&session, &insert(6003)).await;

        let mut run = session.table_data(&table.query("", "")).await.unwrap();
        assert_eq!(
            run.finished().await.state,
            RunState::Closed(CloseReason::IdleTimeout),
            "{server:?}"
        );
        exec(&session, &insert(6004)).await;

        let (state, _) = read(&session, &table.query("no_such_column = 1", "")).await;
        assert!(matches!(state, RunState::Failed(_)), "{server:?}");
        exec(&session, &insert(6005)).await;

        assert!(!session.transaction().borrow().is_open(), "{server:?}");
        assert_eq!(table.committed().await, ROWS + 5, "{server:?}");
        session.close().await.unwrap();
        table.drop().await;
    }
}

/// What the server says of the session while a result is half read and after.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_sees_a_read_only_transaction_that_ends() {
    let table = Table::new(Server::Postgres, "qd_table_activity").await;
    let session = table.open(options()).await;
    let pid = int(&session, "select pg_backend_pid()").await;
    let open = format!(
        "select count(*) from pg_stat_activity where pid = {pid} and xact_start is not null"
    );
    let read_only = table.query("current_setting('transaction_read_only') = 'on'", "id");
    let run = session.table_data(&read_only).await.unwrap();
    reading(&run).await;
    assert_eq!(int(&table.admin, &open).await, 1);
    run.close().await.unwrap();
    assert_eq!(int(&table.admin, &open).await, 0);
    let off = "select count(*) from generate_series(1, 1) \
               where current_setting('transaction_read_only') = 'off'";
    assert_eq!(int(&session, off).await, 1);

    exec(&session, "begin").await;
    assert_eq!(ids(&session, &read_only).await.len() as i64, ROWS);
    assert_eq!(
        int(&session, off).await,
        1,
        "back to writing inside the transaction"
    );
    session.rollback().await.unwrap();
    session.close().await.unwrap();
    table.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_stops_it_within_a_second() {
    for server in ALL {
        let name = "qd_table_cancel";
        let table = Table::new(server, name).await;
        let kind = table.kind();
        let slow = match server {
            Server::Postgres => "pg_sleep(30) is null".to_owned(),
            Server::MySql | Server::MariaDb => "sleep(30) = 1".to_owned(),
            Server::Sqlite => format!(
                "(select count(*) from {name} a, {name} b, {name} c, {name} d \
                 where a.id + b.id + c.id + d.id < 0) > 0"
            ),
            Server::SqlServer2022 => format!(
                "(select count_big(*) from {name} a cross join {name} b cross join {name} c \
                 cross join {name} d where a.id % 7 + b.id % 5 + c.id % 3 + d.id % 2 < 0) > 0"
            ),
        };
        let session = table.open(options()).await;
        for in_transaction in [false, true] {
            if in_transaction {
                exec(&session, begin(kind)).await;
                exec(
                    &session,
                    &format!("insert into {name} values (7000, 'mine')"),
                )
                .await;
            }
            let mut run = session.table_data(&table.query(&slow, "")).await.unwrap();
            sleep(Duration::from_millis(400)).await;
            assert_eq!(run.status().borrow().state, RunState::Running, "{server:?}");
            let started = Instant::now();
            session.cancel().await.unwrap();
            let state = timeout(Duration::from_secs(20), run.finished())
                .await
                .unwrap_or_else(|_| panic!("{server:?}: the cancel did not stop it"))
                .state;
            let took = started.elapsed();
            assert_eq!(state, RunState::Cancelled, "{server:?}");
            assert!(took < Duration::from_secs(1), "{server:?}: {took:?}");
            let open = session.transaction().borrow().is_open();
            assert_eq!(open, in_transaction, "{server:?}");
            assert_eq!(int(&session, "select 1").await, 1, "{server:?}");
        }
        session.commit().await.unwrap();
        assert_eq!(
            table.committed().await,
            ROWS + 1,
            "{server:?}: the insert stayed"
        );
        session.close().await.unwrap();
        table.drop().await;
    }
}

/// Where the server says the error is, in the field the user typed (PostgreSQL).
#[tokio::test(flavor = "multi_thread")]
async fn an_error_points_into_its_field() {
    let table = Table::new(Server::Postgres, "qd_table_position").await;
    let session = table.open(options()).await;
    for (filter, order, field, at) in [
        (
            " status = 'ô' and id >> 'x'::text",
            "",
            FilterField::Where,
            ">>",
        ),
        (
            "status = 'odd' and totl = 1",
            "id",
            FilterField::Where,
            "totl",
        ),
        (
            "status = 'odd'",
            "id, totl desc",
            FilterField::OrderBy,
            "totl",
        ),
    ] {
        let query = table.query(filter, order);
        let (state, _) = read(&session, &query).await;
        let RunState::Failed(Error::Database(error)) = state else {
            panic!("{state:?}");
        };
        let select = table_select(&query, DbKind::Postgres).unwrap();
        let text = if field == FilterField::Where {
            filter
        } else {
            order
        };
        assert_eq!(
            select.field_at(error.position.unwrap()),
            Some((field, text.find(at).unwrap())),
            "{error:?}"
        );
    }
    let query = table.query("status =", "");
    let (state, _) = read(&session, &query).await;
    let RunState::Failed(Error::Database(error)) = state else {
        panic!("{state:?}");
    };
    let select = table_select(&query, DbKind::Postgres).unwrap();
    assert_eq!(
        select.field_at(error.position.unwrap()),
        Some((FilterField::Where, 8))
    );
    session.close().await.unwrap();
    table.drop().await;
}

/// Filter… and a click on a column head mean the same rows on every server.
#[tokio::test(flavor = "multi_thread")]
async fn what_filter_and_sort_write() {
    for server in ALL {
        let name = "qd_table_conditions";
        let table = Table::new(server, name).await;
        let kind = table.kind();
        let odd = "Odd Name";
        let quoted = order_text(odd, false, kind);
        let (float, boolean, moment, yes, no) = match server {
            Server::Postgres => ("real", "boolean", "timestamptz", "true", "false"),
            Server::MySql | Server::MariaDb => ("float", "boolean", "datetime", "true", "false"),
            Server::Sqlite => ("real", "boolean", "text", "1", "0"),
            Server::SqlServer2022 => ("real", "bit", "datetime2", "1", "0"),
        };
        exec(&table.admin, &format!("drop table {name}")).await;
        exec(
            &table.admin,
            &format!(
                "create table {name} (id int primary key, word varchar(40), total decimal(10, 2), \
                 ratio {float}, flag {boolean}, at {moment}, {quoted} varchar(20))"
            ),
        )
        .await;
        let backslash = match kind {
            DbKind::MySql => r"'c:\\x'",
            _ => r"'c:\x'",
        };
        for row in [
            format!("1, 'Paid', 100.00, 0.1, {yes}, '2026-12-01 10:00:00', 'a'"),
            format!("2, 'paid', 100.50, 0.2, {no}, '2026-12-02 10:00:00', 'b'"),
            "3, 'it''s 50% off!', -3, 1.5, null, '2026-12-03 10:00:00', 'c'".to_owned(),
            format!("4, '', null, null, {yes}, null, null"),
            "5, null, 7, 0.1, null, '2026-12-05 10:00:00', 'a'".to_owned(),
            format!("6, {backslash}, 8, 16777216, {no}, null, 'a'"),
            "7, 'a_b [x] *?', 9, 2, null, null, 'a'".to_owned(),
        ] {
            exec(&table.admin, &format!("insert into {name} values ({row})")).await;
        }

        let text = |op, text: &str, match_case| Comparison::Text {
            op,
            text: text.into(),
            match_case,
        };
        let number = |op, text: &str| Comparison::Value {
            op,
            value: CellValue::Number(text.into()),
        };
        let time = |op, text: &str| Comparison::Value {
            op,
            value: CellValue::Text(text.into()),
        };
        use TextOp::{Contains, EndsWith, Equals, NotContains, NotEquals, StartsWith};
        let session = table.open(options()).await;
        let cases: Vec<(&str, &str, Comparison, &[i64])> = vec![
            ("word", "varchar", Comparison::Null, &[5]),
            ("word", "varchar", Comparison::NotNull, &[1, 2, 3, 4, 6, 7]),
            ("word", "varchar", Comparison::Empty, &[4]),
            ("word", "varchar", Comparison::NotEmpty, &[1, 2, 3, 6, 7]),
            ("word", "varchar", text(Equals, "PAID", false), &[1, 2]),
            ("word", "varchar", text(Equals, "paid", true), &[2]),
            (
                "word",
                "varchar",
                text(NotEquals, "paid", false),
                &[3, 4, 6, 7],
            ),
            (
                "word",
                "varchar",
                text(NotEquals, "paid", true),
                &[1, 3, 4, 6, 7],
            ),
            ("word", "varchar", text(Contains, "AI", false), &[1, 2]),
            ("word", "varchar", text(Contains, "Pa", true), &[1]),
            (
                "word",
                "varchar",
                text(NotContains, "ai", false),
                &[3, 4, 6, 7],
            ),
            (
                "word",
                "varchar",
                text(NotContains, "Pa", true),
                &[2, 3, 4, 6, 7],
            ),
            ("word", "varchar", text(StartsWith, "p", false), &[1, 2]),
            ("word", "varchar", text(StartsWith, "p", true), &[2]),
            ("word", "varchar", text(EndsWith, "ID", false), &[1, 2]),
            ("word", "varchar", text(EndsWith, "id", true), &[1, 2]),
            ("word", "varchar", text(Contains, "50%", false), &[3]),
            ("word", "varchar", text(Contains, "0% off!", true), &[3]),
            ("word", "varchar", text(Contains, "%", false), &[3]),
            ("word", "varchar", text(Contains, "_", false), &[7]),
            ("word", "varchar", text(Contains, "'", true), &[3]),
            ("word", "varchar", text(Contains, r":\", false), &[6]),
            ("word", "varchar", text(EndsWith, r"\x", true), &[6]),
            ("word", "varchar", text(Equals, r"c:\x", false), &[6]),
            ("word", "varchar", text(Contains, "[x]", false), &[7]),
            ("word", "varchar", text(Contains, "[x]", true), &[7]),
            ("word", "varchar", text(EndsWith, "*?", true), &[7]),
            ("word", "varchar", text(Contains, "*a", true), &[]),
            (odd, "varchar", text(Equals, "B", false), &[2]),
            ("total", "decimal", number(ValueOp::Equals, "100"), &[1]),
            (
                "total",
                "decimal",
                number(ValueOp::NotEquals, "100.0"),
                &[2, 3, 5, 6, 7],
            ),
            ("total", "decimal", number(ValueOp::Greater, "100"), &[2]),
            ("total", "decimal", number(ValueOp::AtLeast, "1e2"), &[1, 2]),
            ("total", "decimal", number(ValueOp::Less, "-2.5"), &[3]),
            ("total", "decimal", number(ValueOp::AtMost, "7"), &[3, 5]),
            (
                "total",
                "decimal",
                Comparison::Between {
                    low: CellValue::Number("7".into()),
                    high: CellValue::Number("100".into()),
                },
                &[1, 5, 6, 7],
            ),
            ("ratio", float, number(ValueOp::Equals, "0.1"), &[1, 5]),
            (
                "ratio",
                float,
                number(ValueOp::NotEquals, "0.1"),
                &[2, 3, 6, 7],
            ),
            (
                "ratio",
                float,
                number(ValueOp::Greater, "0.1"),
                &[2, 3, 6, 7],
            ),
            ("ratio", float, number(ValueOp::AtMost, "0.1"), &[1, 5]),
            (
                "ratio",
                float,
                number(ValueOp::AtLeast, "0.2"),
                &[2, 3, 6, 7],
            ),
            ("flag", boolean, Comparison::True, &[1, 4]),
            ("flag", boolean, Comparison::False, &[2, 6]),
            (
                "at",
                moment,
                time(ValueOp::Equals, "2026-12-02 10:00:00"),
                &[2],
            ),
            ("at", moment, time(ValueOp::AtLeast, "2026-12-03"), &[3, 5]),
            (
                "at",
                moment,
                Comparison::Between {
                    low: CellValue::Text("2026-12-01".into()),
                    high: CellValue::Text("2026-12-03 00:00:00".into()),
                },
                &[1, 2],
            ),
        ];
        for (column, type_name, comparison, expected) in &cases {
            let filter = condition(column, type_name, comparison, kind);
            assert_eq!(
                ids(&session, &table.query(&filter, "id")).await,
                *expected,
                "{server:?}: {filter}"
            );
            // After what the user typed, whatever binds looser than `and` in it.
            let filter = add_condition("id = 1 or id <= 3 -- some", &filter, kind);
            let some: Vec<i64> = expected.iter().copied().filter(|id| *id <= 3).collect();
            assert_eq!(
                ids(&session, &table.query(&filter, "id")).await,
                some,
                "{server:?}: {filter}"
            );
        }
        let order = qd_sql::add_order(
            &order_text(odd, true, kind),
            &order_text("id", true, kind),
            kind,
        );
        let sorted = ids(&session, &table.query("id in (1, 2, 5, 6)", &order)).await;
        assert_eq!(sorted, [2, 6, 5, 1], "{server:?}");
        session.close().await.unwrap();
        table.drop().await;
    }
}

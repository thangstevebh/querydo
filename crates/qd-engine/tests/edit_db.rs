//! Whether a result can be edited, and saving edited cells, through the engine against the
//! databases of `docker/compose.yml` and a SQLite file.

mod common;

use common::int;
use common::meta::{Server, Target, exec};
use qd_core::{Column, Error, TransactionStatus, Value};
use qd_driver::Outcome;
use qd_engine::{
    ColumnEdit, EditTarget, Editable, EditedRow, Edits, Engine, InsertColumn, KeyColumn, Metadata,
    NotEditable, ReadOnlyColumn, Run, RunState, SaveError, Saved, Secrets, SessionHandle,
    SessionOptions, Settings, TransactionEnd,
};

const ALL: [Server; 5] = [
    Server::Postgres,
    Server::MySql,
    Server::MariaDb,
    Server::Sqlite,
    Server::SqlServer2022,
];
struct Db {
    target: Target,
    engine: Engine,
    /// Each test has its own, as tests run at once.
    namespace: String,
}

impl Db {
    async fn new(server: Server, name: &str) -> Self {
        let target = Target::new(server, name);
        let namespace = format!("qd_{}", name.replace('-', "_"));
        let admin = target.admin().await;
        for sql in target.reset(&namespace) {
            exec(&admin, &sql).await;
        }
        let binary = match server {
            Server::Postgres => "bytea",
            Server::MySql | Server::MariaDb | Server::SqlServer2022 => "varbinary(16)",
            Server::Sqlite => "blob",
        };
        let db = Self {
            target,
            engine: Engine::with_default_drivers(Settings::default()),
            namespace,
        };
        for sql in [
            format!(
                "create table {} (id int primary key, status varchar(20), note varchar(40), \
                 receipt {binary}, amount numeric(12, 2) check (amount >= 0))",
                db.table("orders")
            ),
            format!(
                "create table {} (id int primary key, email varchar(40))",
                db.table("customers")
            ),
            format!(
                "create table {} (line varchar(40))",
                db.table("import_rows")
            ),
            format!(
                "create view {} as select id, amount from {}",
                db.table("order_totals"),
                db.table("orders")
            ),
            format!(
                "insert into {} values (1, 'paid', 'a', null, 10), (2, 'new', 'b', null, 20), \
                 (3, 'new', null, null, 30)",
                db.table("orders")
            ),
            format!(
                "insert into {} values (1, 'x@example.com')",
                db.table("customers")
            ),
        ] {
            exec(&admin, &sql).await;
        }
        admin.close().await.unwrap();
        db
    }

    fn server(&self) -> Server {
        self.target.server
    }

    /// SQLite has the one file; the others a schema or database of the test's own.
    fn table(&self, name: &str) -> String {
        match self.target.server {
            Server::Sqlite => name.to_owned(),
            _ => format!("{}.{name}", self.namespace),
        }
    }

    fn namespace(&self) -> &str {
        match self.target.server {
            Server::Sqlite => "main",
            _ => &self.namespace,
        }
    }

    async fn session(&self, manual_commit: bool) -> SessionHandle {
        let (config, secret) = self.target.config(false);
        let options = SessionOptions {
            manual_commit,
            ..self.engine.session_options()
        };
        self.engine
            .open(&config, &Secrets::database(secret.clone()), options)
            .await
            .unwrap_or_else(|error| panic!("{:?}: {error}", self.server()))
    }

    /// With `exact_floats` off: a MySQL `FLOAT` reads in the server's 6 digits.
    async fn short_floats(&self) -> SessionHandle {
        let (mut config, secret) = self.target.config(false);
        config
            .options
            .insert("exact_floats".to_owned(), "off".to_owned());
        self.engine
            .open(
                &config,
                &Secrets::database(secret.clone()),
                self.engine.session_options(),
            )
            .await
            .unwrap_or_else(|error| panic!("{:?}: {error}", self.server()))
    }

    /// A session that reads what other sessions committed while one of them holds a transaction
    /// open. SQL Server's default READ COMMITTED would wait for that transaction's row locks;
    /// SNAPSHOT reads the last committed rows, as PostgreSQL and MySQL do.
    async fn observer(&self) -> SessionHandle {
        let session = self.session(false).await;
        if matches!(self.server(), Server::SqlServer2022) {
            exec(&session, "set transaction isolation level snapshot").await;
        }
        session
    }

    async fn metadata(&self) -> Metadata {
        let (config, secret) = self.target.config(false);
        let metadata = self.engine.metadata(&config);
        metadata.connect(&Secrets::database(secret)).await.unwrap();
        metadata
    }
}

/// Runs `sql` to its end; its columns, and the run for its rows.
async fn result(session: &SessionHandle, sql: &str) -> (Vec<Column>, Run) {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}");
    match status.outcome {
        Some(Outcome::Rows { columns }) => (columns, run),
        other => panic!("{sql}: {other:?}"),
    }
}

async fn editable(db: &Db, metadata: &Metadata, session: &SessionHandle, sql: &str) -> Editable {
    let (columns, _) = result(session, sql).await;
    metadata
        .editable(&columns, sql)
        .await
        .unwrap_or_else(|error| panic!("{:?} {sql}: {error}", db.server()))
}

fn reason(editable: &Editable) -> String {
    match editable {
        Editable::No(reason) => reason.to_string(),
        Editable::Yes(target) => format!("editable {}.{}", target.namespace, target.table),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_result_says_whether_it_can_be_edited() {
    for server in ALL {
        let db = Db::new(server, "edit-reasons").await;
        let session = db.session(false).await;
        let metadata = db.metadata().await;
        let t = |name| db.table(name);
        let ns = db.namespace().to_owned();

        let found = editable(
            &db,
            &metadata,
            &session,
            &format!(
                "select id, status, amount * 2 as gross, receipt, status as again from {}",
                t("orders")
            ),
        )
        .await;
        let Editable::Yes(found) = found else {
            panic!("{server:?}: {found:?}");
        };
        assert_eq!(
            found.key_types.len(),
            1,
            "{server:?}: {:?}",
            found.key_types
        );
        let value = |column: &str| InsertColumn::Value {
            column: column.to_owned(),
        };
        assert_eq!(
            found,
            EditTarget {
                namespace: ns.clone(),
                table: "orders".to_owned(),
                columns: vec![
                    ColumnEdit::Editable {
                        column: "id".to_owned()
                    },
                    ColumnEdit::Editable {
                        column: "status".to_owned()
                    },
                    ColumnEdit::ReadOnly(ReadOnlyColumn::Computed),
                    ColumnEdit::ReadOnly(ReadOnlyColumn::Binary),
                    ColumnEdit::ReadOnly(ReadOnlyColumn::Repeated),
                ],
                key: vec![KeyColumn {
                    index: 0,
                    column: "id".to_owned(),
                }],
                insert: vec![
                    value("id"),
                    value("status"),
                    InsertColumn::ReadOnly {
                        column: None,
                        reason: ReadOnlyColumn::Computed,
                    },
                    InsertColumn::ReadOnly {
                        column: Some("receipt".to_owned()),
                        reason: ReadOnlyColumn::Binary,
                    },
                    InsertColumn::ReadOnly {
                        column: Some("status".to_owned()),
                        reason: ReadOnlyColumn::Repeated,
                    },
                ],
                // SQLite lets a key that is not `INTEGER PRIMARY KEY` hold NULL.
                required: match server {
                    Server::Sqlite => Vec::new(),
                    _ => vec!["id".to_owned()],
                },
                key_types: found.key_types.clone(),
            },
            "{server:?}"
        );

        let mariadb = matches!(server, Server::MariaDb);
        let editable_orders = format!("editable {ns}.orders");
        let view = match server {
            Server::Sqlite | Server::SqlServer2022 => {
                "columns come from orders, which the statement does not name".to_owned()
            }
            _ => "order_totals is a view".to_owned(),
        };
        let cases = [
            (
                format!(
                    "select o.id, c.email from {} o join {} c on c.id = o.id",
                    t("orders"),
                    t("customers")
                ),
                "columns come from 2 tables".to_owned(),
            ),
            (
                format!("select * from {}", t("import_rows")),
                "import_rows has no primary key".to_owned(),
            ),
            (
                format!("select status, note from {}", t("orders")),
                "add id, the primary key of orders".to_owned(),
            ),
            (format!("select * from {}", t("order_totals")), view),
            (
                format!(
                    "select id from {} union all select id from {}",
                    t("orders"),
                    t("customers")
                ),
                "UNION result".to_owned(),
            ),
            (
                format!("select count(*) as n from {}", t("orders")),
                "no column comes from a table".to_owned(),
            ),
            // SQLite names the first part's table for every row, so a nested UNION counts too.
            (
                format!(
                    "select * from (select id from {} union all select id from {}) u",
                    t("orders"),
                    t("customers")
                ),
                match server {
                    Server::Sqlite => "UNION result",
                    Server::MariaDb => "MariaDB can't tell where columns of a subquery come from",
                    Server::Postgres | Server::MySql | Server::SqlServer2022 => {
                        "no column comes from a table"
                    }
                }
                .to_owned(),
            ),
            (
                format!("with c as (select * from {}) select * from c", t("orders")),
                if mariadb {
                    "MariaDB can't tell where columns of a CTE come from".to_owned()
                } else {
                    editable_orders.clone()
                },
            ),
            (
                format!("select * from (select * from {}) s", t("orders")),
                if mariadb {
                    "MariaDB can't tell where columns of a subquery come from".to_owned()
                } else {
                    editable_orders.clone()
                },
            ),
            (
                format!("select id, status from {} where id > 1", t("orders")),
                editable_orders.clone(),
            ),
        ];
        for (sql, expected) in cases {
            let found = editable(&db, &metadata, &session, &sql).await;
            assert_eq!(reason(&found), expected, "{server:?}: {sql}");
        }

        // The metadata connection does not see a temporary table of the tab's session, except
        // on PostgreSQL: its catalog names it, and the tab's session can write it.
        let (temporary, create) = match server {
            Server::SqlServer2022 => ("#qd_edit_tmp", "create table"),
            _ => ("qd_edit_tmp", "create temporary table"),
        };
        exec(
            &session,
            &format!("{create} {temporary} (id int primary key, v int)"),
        )
        .await;
        exec(&session, &format!("insert into {temporary} values (1, 2)")).await;
        let select = format!("select * from {temporary}");
        let (columns, run) = result(&session, &select).await;
        let found = metadata.editable(&columns, &select).await.unwrap();
        match (server, found) {
            (Server::Postgres, Editable::Yes(target)) => {
                assert!(target.namespace.starts_with("pg_temp_"), "{target:?}");
                let rows = run.buffer().rows(0..1);
                let edits = Edits {
                    target,
                    columns,
                    rows: vec![EditedRow {
                        row: 0,
                        values: rows.get(0).unwrap().clone(),
                        cells: vec![(1, Some("3".to_owned()))],
                    }],
                    inserted: Vec::new(),
                    deleted: Vec::new(),
                    filter: None,
                };
                let plan = session.prepare_save(&edits).unwrap();
                session.save(plan).await.unwrap();
                assert_eq!(int(&session, "select v from qd_edit_tmp").await, 3);
            }
            (Server::SqlServer2022, Editable::No(NotEditable::Untraced { message })) => {
                assert!(message.contains("#qd_edit_tmp"), "{message}");
            }
            (_, Editable::No(NotEditable::TableNotFound { table })) => {
                assert_eq!(table, "qd_edit_tmp", "{server:?}");
            }
            (_, found) => panic!("{server:?}: a temporary table: {found:?}"),
        }

        let (config, _) = db.target.config(false);
        let mut flagged = config.clone();
        flagged.read_only = true;
        let read_only = db.engine.metadata(&flagged);
        let (columns, _) = result(&session, &format!("select * from {}", t("orders"))).await;
        let found = read_only.editable(&columns, "select 1").await.unwrap();
        assert_eq!(found, Editable::No(NotEditable::ReadOnlyConnection));
        session.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// Every row of `run` whose `id` is in `edits`, with `status` set as given.
fn edits(target: EditTarget, columns: Vec<Column>, run: &Run, edits: &[(i64, &str)]) -> Edits {
    let rows = run.buffer().rows(0..run.buffer().len());
    let status = columns
        .iter()
        .position(|column| column.name == "status")
        .unwrap();
    let rows = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let id = match &row[0] {
                Value::Int(n) => *n,
                other => panic!("an id of {other:?}"),
            };
            let (_, new) = edits.iter().find(|(wanted, _)| *wanted == id)?;
            Some(EditedRow {
                row: index,
                values: row.clone(),
                cells: vec![(status, Some((*new).to_owned()))],
            })
        })
        .collect();
    Edits {
        target,
        columns,
        rows,
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    }
}

async fn statuses(db: &Db, session: &SessionHandle) -> Vec<String> {
    let sql = format!("select status from {} order by id", db.table("orders"));
    let (_, run) = result(session, &sql).await;
    run.buffer()
        .rows(0..run.buffer().len())
        .iter()
        .map(|row| match &row[0] {
            Value::Text(text) => text.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

async fn prepare(
    db: &Db,
    session: &SessionHandle,
    metadata: &Metadata,
) -> (EditTarget, Vec<Column>, Run) {
    let sql = format!(
        "select id, status, amount from {} order by id",
        db.table("orders")
    );
    let (columns, run) = result(session, &sql).await;
    let Editable::Yes(target) = metadata.editable(&columns, &sql).await.unwrap() else {
        panic!("{:?}: orders is not editable", db.server());
    };
    (target, columns, run)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_writes_each_row_or_nothing() {
    for server in ALL {
        let db = Db::new(server, "edit-save").await;
        let tab = db.session(false).await;
        let other = db.session(false).await;
        let metadata = db.metadata().await;

        let (target, columns, run) = prepare(&db, &tab, &metadata).await;
        let plan = tab
            .prepare_save(&edits(
                target,
                columns,
                &run,
                &[(1, "shipped"), (3, "it's")],
            ))
            .unwrap();
        assert!(plan.commits(), "{server:?}");
        let saved = tab
            .save(plan)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        assert!(saved.committed);
        assert_eq!(
            saved.rows.iter().map(|row| row.row).collect::<Vec<_>>(),
            [0, 2]
        );
        assert_eq!(
            saved.rows[1].values,
            [(1, Value::Text("it's".to_owned()))],
            "{server:?}: read back"
        );
        assert_eq!(
            statuses(&db, &other).await,
            ["shipped", "new", "it's"],
            "{server:?}: committed"
        );
        assert_eq!(
            tab.transaction().borrow().ended,
            Some(TransactionEnd::Committed { statements: 2 })
        );

        // Another session changed row 2 since it was read: nothing of the save stays.
        let (target, columns, run) = prepare(&db, &tab, &metadata).await;
        exec(
            &other,
            &format!(
                "update {} set status = 'gone' where id = 2",
                db.table("orders")
            ),
        )
        .await;
        let plan = tab
            .prepare_save(&edits(target, columns, &run, &[(1, "one"), (2, "two")]))
            .unwrap();
        let error = tab.save(plan).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Nothing was saved. Row 2 (id 2) changed since it was read: its UPDATE matched 0 \
             rows. Your edits are kept.",
            "{server:?}"
        );
        assert_eq!(statuses(&db, &other).await, ["shipped", "gone", "it's"]);
        assert_eq!(tab.transaction().borrow().status, TransactionStatus::Idle);

        // The same value again still matches its row: MySQL counts it as found.
        let (target, columns, run) = prepare(&db, &tab, &metadata).await;
        let plan = tab
            .prepare_save(&edits(target, columns, &run, &[(1, "shipped")]))
            .unwrap();
        tab.save(plan)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        tab.close().await.unwrap();
        other.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_inside_a_transaction_keeps_it_open() {
    for server in ALL {
        let db = Db::new(server, "edit-savepoint").await;
        let tab = db.session(true).await;
        let other = db.observer().await;
        let metadata = db.metadata().await;
        let orders = db.table("orders");

        // The tab commits by hand, so the save leaves the transaction open. The read opened one; it
        // ends first.
        let (target, columns, run) = prepare(&db, &tab, &metadata).await;
        assert!(tab.transaction().borrow().is_open(), "{server:?}");
        tab.rollback().await.unwrap();
        let plan = tab
            .prepare_save(&edits(target, columns, &run, &[(2, "packed")]))
            .unwrap();
        assert!(plan.leaves_open(), "{server:?}");
        tab.save(plan)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        let state = tab.transaction().borrow().clone();
        assert!(state.is_open(), "{server:?}");
        assert_eq!(
            statuses(&db, &other).await[1],
            "new",
            "{server:?}: not committed"
        );

        // Inside it: a savepoint. A row the server refuses rolls back to it, and the update
        // before the save stays.
        exec(
            &tab,
            &format!("update {orders} set note = 'kept' where id = 1"),
        )
        .await;
        let statements = tab.transaction().borrow().statements;
        let (target, columns, run) = prepare(&db, &tab, &metadata).await;
        let amount = columns.iter().position(|c| c.name == "amount").unwrap();
        let mut edits = edits(target, columns, &run, &[(1, "a"), (3, "c")]);
        edits.rows[1].cells.push((amount, Some("-5".to_owned())));
        let plan = tab.prepare_save(&edits).unwrap();
        assert!(plan.in_open_transaction(), "{server:?}");
        let error = tab.save(plan).await.unwrap_err();
        let SaveError::Database { row: 2, key, .. } = &error else {
            panic!("{server:?}: {error:?}");
        };
        assert_eq!(key, "id 3");
        assert!(
            error
                .to_string()
                .starts_with("Nothing was saved. Row 3 (id 3): ERROR "),
            "{server:?}: {error}"
        );
        let state = tab.transaction().borrow().clone();
        assert!(state.is_open(), "{server:?}: the transaction stays");
        assert_eq!(
            state.statements,
            statements + 1,
            "{server:?}: the read counts"
        );
        assert_ne!(state.status, TransactionStatus::Failed, "{server:?}");
        assert_eq!(
            int(
                &tab,
                &format!("select count(*) from {orders} where note = 'kept'")
            )
            .await,
            1,
            "{server:?}: the update before the save stays"
        );
        assert_eq!(
            statuses(&db, &tab).await,
            ["paid", "packed", "new"],
            "{server:?}"
        );

        tab.commit().await.unwrap();
        assert_eq!(
            statuses(&db, &other).await,
            ["paid", "packed", "new"],
            "{server:?}"
        );
        tab.close().await.unwrap();
        other.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// One cell of the row whose `label` is given, set to `new`, saved.
async fn save_cell(
    session: &SessionHandle,
    metadata: &Metadata,
    sql: &str,
    label: &str,
    column: &str,
    new: &str,
) -> Result<Saved, SaveError> {
    let (columns, run) = result(session, sql).await;
    let Editable::Yes(target) = metadata.editable(&columns, sql).await.unwrap() else {
        panic!("{sql}: not editable");
    };
    let position = |name: &str| columns.iter().position(|c| c.name == name).unwrap();
    let rows = run.buffer().rows(0..run.buffer().len());
    let row = rows
        .iter()
        .position(|row| row[position("label")] == Value::Text(label.to_owned()))
        .unwrap();
    let edits = Edits {
        target,
        columns: columns.clone(),
        rows: vec![EditedRow {
            row,
            values: rows.get(row).unwrap().clone(),
            cells: vec![(position(column), Some(new.to_owned()))],
        }],
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    };
    let plan = session.prepare_save(&edits).unwrap();
    session.save(plan).await
}

/// A MySQL or MariaDB `FLOAT` read in the server's 6 digits (`exact_floats` off): two keys can read
/// the same, and a save on either writes neither. Read in full, each key finds its own row. Any
/// other `FLOAT` key finds its row, and an edited one is read back by its new value.
#[tokio::test(flavor = "multi_thread")]
async fn a_float_key_saves_its_own_row_or_nothing() {
    for server in [Server::MySql, Server::MariaDb] {
        let db = Db::new(server, "edit-float-key").await;
        for exact in [false, true] {
            let table = db.table(if exact { "readings_full" } else { "readings" });
            let admin = db.target.admin().await;
            exec(
                &admin,
                &format!(
                    "create table {table} (at float primary key, label char(1), \
                     status varchar(20))"
                ),
            )
            .await;
            // `a` and `b` differ past the 6 digits; `c` and `d` read as `1e-05` and
            // `1.67772e+07`.
            exec(
                &admin,
                &format!(
                    "insert into {table} values (3.40282e38, 'a', 'new'), \
                     (3.4028234e38, 'b', 'new'), (0.00001, 'c', 'new'), (16777217, 'd', 'new')"
                ),
            )
            .await;
            admin.close().await.unwrap();
            let tab = if exact {
                db.session(false).await
            } else {
                db.short_floats().await
            };
            let metadata = db.metadata().await;
            let sql = format!("select at, label, status from {table} order by label");
            let statuses = async || {
                let (_, run) =
                    result(&tab, &format!("select status from {table} order by label")).await;
                run.buffer()
                    .rows(0..run.buffer().len())
                    .iter()
                    .map(|row| match &row[0] {
                        Value::Text(text) => text.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
            };

            for (row, label) in [(1, "a"), (2, "b")] {
                let saved = save_cell(&tab, &metadata, &sql, label, "status", "x").await;
                if exact {
                    saved.unwrap_or_else(|error| panic!("{server:?} {label}: {error}"));
                    continue;
                }
                let error = saved.unwrap_err();
                assert!(
                    matches!(error, SaveError::Changed { matched: 2, .. }),
                    "{server:?} {label}: {error}"
                );
                assert_eq!(
                    error.to_string(),
                    format!(
                        "Nothing was saved. Row {row} (at 3.40282e+38) matches 2 rows of \
                         readings, and querydo can't tell them apart. Your edits are kept."
                    ),
                    "{server:?}"
                );
            }
            let first = if exact { "x" } else { "new" };
            assert_eq!(
                statuses().await,
                [first, first, "new", "new"],
                "{server:?} exact {exact}"
            );

            for label in ["c", "d"] {
                save_cell(&tab, &metadata, &sql, label, "status", "saved")
                    .await
                    .unwrap_or_else(|error| panic!("{server:?} {label}: {error}"));
            }
            assert_eq!(
                statuses().await,
                [first, first, "saved", "saved"],
                "{server:?} exact {exact}"
            );

            let saved = save_cell(&tab, &metadata, &sql, "c", "at", "0.1234567")
                .await
                .unwrap_or_else(|error| panic!("{server:?}: {error}"));
            let read = if exact { 0.1234567 } else { 0.123457 };
            assert_eq!(
                saved.rows[0].values,
                [(0, Value::Float32(read))],
                "{server:?} exact {exact}: read back by the new key"
            );
            let found = format!(
                "select count(*) from {table} where label = 'c' \
                 and at = cast('0.1234567' as float)"
            );
            assert_eq!(int(&tab, &found).await, 1, "{server:?} exact {exact}");
            tab.close().await.unwrap();
            metadata.close().await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_during_a_save_is_reported() {
    for server in [Server::Postgres, Server::MySql, Server::SqlServer2022] {
        let db = Db::new(server, "edit-lost").await;
        let tab = db.session(true).await;
        let killer = db.session(false).await;
        let metadata = db.metadata().await;
        let (target, columns, run) = prepare(&db, &tab, &metadata).await;
        let id_sql = match server {
            Server::Postgres => "select pg_backend_pid()",
            Server::SqlServer2022 => "select cast(@@spid as int)",
            _ => "select connection_id()",
        };
        let (_, id_run) = result(&tab, id_sql).await;
        let id = match &id_run.buffer().rows(0..1).get(0).unwrap()[0] {
            Value::Int(n) => *n as u64,
            Value::UInt(n) => *n,
            other => panic!("{other:?}"),
        };
        let kill = match server {
            Server::Postgres => format!("select pg_terminate_backend({id})"),
            _ => format!("kill {id}"),
        };
        exec(&killer, &kill).await;
        let plan = tab
            .prepare_save(&edits(target, columns, &run, &[(1, "lost")]))
            .unwrap();
        let error = tab.save(plan).await.unwrap_err();
        assert!(
            matches!(
                error,
                SaveError::Query(Error::ConnectionLost { .. } | Error::TransactionLost { .. })
            ),
            "{server:?}: {error:?}"
        );
        assert!(
            tab.run("select 1").await.is_err(),
            "{server:?}: the session ended"
        );
        killer.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// SQL Server drops a backslash and the line break after it from a string.
#[tokio::test(flavor = "multi_thread")]
async fn a_backslash_before_a_line_break_stays() {
    const TEXTS: [&str; 9] = [
        "C:\\data\\\nnext line",
        "a\\\r\nb",
        "a\\\rb",
        "\\\\\n",
        "\\\n\\\n",
        "\\\r\r\n",
        "\\\n'\\\n",
        "\n\\",
        "\\",
    ];
    for server in ALL {
        let db = Db::new(server, "edit-backslash").await;
        let table = db.table("notes");
        let tab = db.session(false).await;
        exec(
            &tab,
            &format!(
                "create table {table} (id int primary key, label varchar(10), body {})",
                match server {
                    Server::SqlServer2022 => "nvarchar(100)",
                    _ => "varchar(100)",
                }
            ),
        )
        .await;
        let target = qd_sql::InsertTarget {
            schema: Some(db.namespace().to_owned()),
            table: "notes".to_owned(),
            columns: ["id", "label", "body"].map(str::to_owned).to_vec(),
        };
        let imported: Vec<Vec<Option<String>>> = TEXTS
            .iter()
            .enumerate()
            .map(|(id, text)| {
                let id = id.to_string();
                vec![Some(id.clone()), Some(id), Some((*text).to_owned())]
            })
            .collect();
        for insert in qd_sql::insert_statements(&target, &imported, db.target.kind()) {
            exec(&tab, &insert.sql).await;
        }
        let sql = format!("select id, label, body from {table} order by id");
        let (_, run) = result(&tab, &sql).await;
        let rows = run.buffer().rows(0..TEXTS.len());
        for (index, text) in TEXTS.iter().enumerate() {
            assert_eq!(
                rows.get(index).unwrap()[2],
                Value::Text((*text).to_owned()),
                "{server:?}: inserted"
            );
        }

        let metadata = db.metadata().await;
        for (index, text) in TEXTS.iter().enumerate() {
            let new = TEXTS[(index + 1) % TEXTS.len()];
            let saved = save_cell(&tab, &metadata, &sql, &index.to_string(), "body", new)
                .await
                .unwrap_or_else(|error| panic!("{server:?} {text:?}: {error}"));
            assert_eq!(
                saved.rows[0].values,
                [(2, Value::Text(new.to_owned()))],
                "{server:?}: {text:?} saved as {new:?}"
            );
        }
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

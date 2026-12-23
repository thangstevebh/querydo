//! New rows and deleted rows saved through the engine against the databases of `docker/compose.yml`
//! and a SQLite file.

mod common;

use common::meta::{Server, Target, exec};
use qd_core::{Column, Row, TransactionStatus, Value, value_text};
use qd_driver::Outcome;
use qd_engine::{
    DeletedRow, EditTarget, Editable, EditedRow, Edits, Engine, InsertColumn, Metadata, NewRow,
    RunState, SaveError, Saved, Secrets, SessionHandle, SessionOptions, Settings, TransactionEnd,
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
        admin.close().await.unwrap();
        Self {
            target,
            engine: Engine::with_default_drivers(Settings::default()),
            namespace,
        }
    }

    fn server(&self) -> Server {
        self.target.server
    }

    fn table(&self, name: &str) -> String {
        match self.target.server {
            Server::Sqlite => name.to_owned(),
            _ => format!("{}.{name}", self.namespace),
        }
    }

    /// The DDL of `server`: PostgreSQL, MySQL and MariaDB, SQLite, SQL Server.
    fn pick<'a>(
        &self,
        pg: &'a str,
        mysql: &'a str,
        sqlite: &'a str,
        sqlserver: &'a str,
    ) -> &'a str {
        match self.target.server {
            Server::Postgres => pg,
            Server::MySql | Server::MariaDb => mysql,
            Server::Sqlite => sqlite,
            Server::SqlServer2022 => sqlserver,
        }
    }

    async fn session(&self, manual_commit: bool) -> SessionHandle {
        let (config, secret) = self.target.config(false);
        let options = SessionOptions {
            manual_commit,
            ..self.engine.session_options()
        };
        let session = self
            .engine
            .open(&config, &Secrets::database(secret.clone()), options)
            .await
            .unwrap_or_else(|error| panic!("{:?}: {error}", self.server()));
        if matches!(self.server(), Server::Sqlite) {
            exec(&session, "pragma foreign_keys = on").await;
        }
        session
    }

    async fn metadata(&self) -> Metadata {
        let (config, secret) = self.target.config(false);
        let metadata = self.engine.metadata(&config);
        metadata.connect(&Secrets::database(secret)).await.unwrap();
        metadata
    }

    /// Runs each statement in a session of its own.
    async fn setup(&self, statements: &[String]) {
        let session = self.session(false).await;
        for sql in statements {
            exec(&session, sql).await;
        }
        session.close().await.unwrap();
    }

    fn begin(&self) -> &'static str {
        self.pick("begin", "start transaction", "begin", "begin transaction")
    }

    /// As [`Db::setup`], as the admin: MySQL creates a trigger only as `root`.
    async fn admin_setup(&self, statements: &[String]) {
        let session = self.target.admin().await;
        for sql in statements {
            exec(&session, sql).await;
        }
        session.close().await.unwrap();
    }

    async fn count(&self, session: &SessionHandle, table: &str) -> i64 {
        let sql = format!("select count(*) from {}", self.table(table));
        let rows = rows(session, &sql).await;
        match rows[0][0] {
            Value::Int(n) => n,
            ref other => panic!("{:?}: count {other:?}", self.server()),
        }
    }
}

/// Runs `sql` to its end; its columns and rows.
async fn result(session: &SessionHandle, sql: &str) -> (Vec<Column>, Vec<Row>) {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}");
    let columns = match status.outcome {
        Some(Outcome::Rows { columns }) => columns,
        other => panic!("{sql}: {other:?}"),
    };
    let buffer = run.buffer();
    let rows = buffer.rows(0..buffer.len()).iter().cloned().collect();
    (columns, rows)
}

async fn rows(session: &SessionHandle, sql: &str) -> Vec<Row> {
    result(session, sql).await.1
}

/// The editable result of `sql`.
async fn editable(
    db: &Db,
    session: &SessionHandle,
    metadata: &Metadata,
    sql: &str,
) -> (EditTarget, Vec<Column>, Vec<Row>) {
    let (columns, rows) = result(session, sql).await;
    match metadata.editable(&columns, sql).await.unwrap() {
        Editable::Yes(target) => (target, columns, rows),
        Editable::No(reason) => panic!("{:?} {sql}: {reason}", db.server()),
    }
}

fn nothing(target: EditTarget, columns: Vec<Column>) -> Edits {
    Edits {
        target,
        columns,
        rows: Vec::new(),
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    }
}

fn new_row(cells: &[(usize, Option<&str>)]) -> NewRow {
    NewRow {
        cells: cells
            .iter()
            .map(|(column, text)| (*column, text.map(str::to_owned)))
            .collect(),
    }
}

fn id(row: &Row) -> i64 {
    match &row[0] {
        Value::Int(n) => *n,
        other => panic!("an id of {other:?}"),
    }
}

/// The loaded rows whose `id` is in `ids`, to delete.
fn marked(rows: &[Row], ids: impl Fn(i64) -> bool) -> Vec<DeletedRow> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| ids(id(row)))
        .map(|(row, values)| DeletedRow {
            row,
            values: values.clone(),
        })
        .collect()
}

fn text(value: &Value) -> String {
    value_text(value, &mut String::new()).to_owned()
}

async fn save(session: &SessionHandle, edits: &Edits) -> Result<Saved, SaveError> {
    let plan = session.prepare_save(edits)?;
    session.save(plan).await
}

/// A new row takes the cells set, the server fills the rest, and the row is read back with what the
/// server stored.
#[tokio::test(flavor = "multi_thread")]
async fn new_rows_take_defaults_and_read_back() {
    for server in ALL {
        let db = Db::new(server, "rows-new").await;
        let orders = db.table("orders");
        db.setup(&[format!(
            "create table {orders} ({})",
            db.pick(
                "id int generated always as identity primary key, customer_id int not null, \
                 status text not null default 'new', subtotal numeric(10, 2), \
                 total numeric(10, 2) generated always as (subtotal * 2) stored, note text",
                "id int auto_increment primary key, customer_id int not null, \
                 status varchar(20) not null default 'new', subtotal decimal(10, 2), \
                 total decimal(10, 2) generated always as (subtotal * 2) stored, \
                 note varchar(40)",
                "id integer primary key autoincrement, customer_id int not null, \
                 status text not null default 'new', subtotal numeric, \
                 total numeric generated always as (subtotal * 2) stored, note text",
                "id int identity primary key, customer_id int not null, \
                 status nvarchar(20) not null default 'new', subtotal decimal(10, 2), \
                 total as (subtotal * 2) persisted, note nvarchar(40), version rowversion",
            )
        )])
        .await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, customer_id, status, subtotal, total, note from {orders}");
        let (target, columns, _) = editable(&db, &tab, &metadata, &sql).await;
        let typed = matches!(server, Server::MySql | Server::MariaDb | Server::Sqlite);
        assert_eq!(
            target.insert[0],
            InsertColumn::Auto {
                column: "id".into(),
                typed
            },
            "{server:?}"
        );
        assert_eq!(
            target.insert[4],
            InsertColumn::Generated {
                column: "total".into()
            },
            "{server:?}"
        );
        assert_eq!(target.required, ["customer_id"], "{server:?}");

        let mut edits = nothing(target.clone(), columns.clone());
        edits.inserted = vec![
            new_row(&[(1, Some("4")), (3, Some("120"))]),
            new_row(&[(1, Some("5")), (2, Some("paid")), (5, None)]),
        ];
        edits.filter = Some("status = 'paid'".to_owned());
        let plan = tab.prepare_save(&edits).unwrap();
        assert_eq!((plan.inserts(), plan.writes()), (2, 2), "{server:?}");
        let saved = tab
            .save(plan)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        let stored = rows(&tab, &format!("{sql} order by id")).await;
        assert_eq!(stored.len(), 2, "{server:?}");
        for (new, row) in saved.inserted.iter().zip(&stored) {
            let values = new
                .values
                .clone()
                .unwrap_or_else(|| panic!("{server:?}: read back"));
            let read: Vec<String> = values.iter().map(|(_, value)| text(value)).collect();
            let table: Vec<String> = row.iter().map(text).collect();
            assert_eq!(read, table, "{server:?}: what the server stored");
            assert_eq!(
                values.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
                [0, 1, 2, 3, 4, 5]
            );
        }
        assert_eq!(text(&stored[0][2]), "new", "{server:?}: the default");
        assert!(
            text(&stored[0][4]).starts_with("240"),
            "{server:?}: computed"
        );
        assert_eq!(stored[1][5], Value::Null, "{server:?}");
        assert!(saved.inserted[0].outside_filter, "{server:?}: status new");
        assert!(!saved.inserted[1].outside_filter, "{server:?}: status paid");

        // A required column left empty: the server refuses, and nothing is saved.
        let mut edits = nothing(target.clone(), columns.clone());
        edits.inserted = vec![new_row(&[(1, Some("6"))]), new_row(&[(3, Some("1"))])];
        let error = save(&tab, &edits).await.unwrap_err();
        assert!(
            matches!(&error, SaveError::NewRow { new_row: 1, .. }),
            "{server:?}: {error:?}"
        );
        assert!(
            error
                .to_string()
                .starts_with("Nothing was saved. New row 2: "),
            "{server:?}: {error}"
        );
        assert!(
            error.to_string().contains("customer_id"),
            "{server:?}: {error}"
        );
        assert_eq!(db.count(&tab, "orders").await, 2, "{server:?}: rolled back");
        assert_eq!(tab.transaction().borrow().status, TransactionStatus::Idle);

        // A value where the server fills the column is refused before anything is sent.
        let mut edits = nothing(target, columns);
        edits.inserted = vec![new_row(&[(4, Some("9"))])];
        assert_eq!(
            tab.prepare_save(&edits).unwrap_err(),
            SaveError::ReadOnlyColumn { column: 4 }
        );
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// A trigger changes what is stored, and the grid gets what the table holds. An `AFTER` trigger
/// that writes the row again is what `RETURNING` missed on PostgreSQL and SQLite; MySQL can't write
/// the table from its own trigger, so a `BEFORE` one does it there.
#[tokio::test(flavor = "multi_thread")]
async fn values_a_trigger_changes_read_back() {
    for server in ALL {
        let db = Db::new(server, "rows-trigger").await;
        let notes = db.table("notes");
        let ns = &db.namespace;
        let mut setup = vec![format!(
            "create table {notes} (id int primary key, body varchar(40))"
        )];
        setup.extend(match server {
            Server::Postgres => vec![
                format!(
                    "create function {ns}.trim_body() returns trigger language plpgsql as $$ \
                     begin update {notes} set body = trim(body) \
                     where id = new.id and body <> trim(body); return null; end $$"
                ),
                format!(
                    "create trigger trim_body after insert or update on {notes} \
                     for each row execute function {ns}.trim_body()"
                ),
            ],
            Server::MySql | Server::MariaDb => vec![
                format!(
                    "create trigger {ns}.trim_new before insert on {notes} \
                     for each row set new.body = trim(new.body)"
                ),
                format!(
                    "create trigger {ns}.trim_old before update on {notes} \
                     for each row set new.body = trim(new.body)"
                ),
            ],
            Server::Sqlite => vec![
                format!(
                    "create trigger trim_new after insert on {notes} begin \
                     update {notes} set body = trim(body) where id = new.id; end"
                ),
                format!(
                    "create trigger trim_old after update of body on {notes} begin \
                     update {notes} set body = trim(body) where id = new.id; end"
                ),
            ],
            Server::SqlServer2022 => vec![format!(
                "create trigger {ns}.trim_body on {notes} after insert, update as \
                 begin set nocount on; update n set body = ltrim(rtrim(n.body)) \
                 from {notes} n join inserted i on i.id = n.id; end"
            )],
        });
        setup.push(format!("insert into {notes} values (1, 'a')"));
        db.admin_setup(&setup).await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, body from {notes}");
        let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.rows = vec![EditedRow {
            row: 0,
            values: loaded[0].clone(),
            cells: vec![(1, Some("  bob ".to_owned()))],
        }];
        edits.inserted = vec![new_row(&[(0, Some("2")), (1, Some(" kim  "))])];
        let saved = save(&tab, &edits)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        assert_eq!(
            saved.rows[0].values,
            [(1, Value::Text("bob".into()))],
            "{server:?}: after the trigger"
        );
        assert_eq!(
            saved.inserted[0].values,
            Some(vec![(0, Value::Int(2)), (1, Value::Text("kim".into()))]),
            "{server:?}"
        );
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// `items`: `count` rows, `id` 1 to `count`.
async fn items(db: &Db, count: usize) {
    let items = db.table("items");
    let mut setup = vec![format!(
        "create table {items} (id int primary key, label varchar(20))"
    )];
    let target = qd_sql::InsertTarget {
        schema: (!matches!(db.server(), Server::Sqlite)).then(|| db.namespace.clone()),
        table: "items".to_owned(),
        columns: vec!["id".to_owned(), "label".to_owned()],
    };
    let values: Vec<Vec<Option<String>>> = (1..=count)
        .map(|id| vec![Some(id.to_string()), Some(format!("item {id}"))])
        .collect();
    setup.extend(
        qd_sql::insert_statements(&target, &values, db.target.kind())
            .into_iter()
            .map(|insert| insert.sql),
    );
    db.setup(&setup).await;
}

/// 500 rows in one `DELETE`; 501 and 1,000 rows in two.
#[tokio::test(flavor = "multi_thread")]
async fn rows_are_deleted_500_at_a_time() {
    for server in ALL {
        let db = Db::new(server, "rows-groups").await;
        items(&db, 2_100).await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, label from {} order by id", db.table("items"));
        let mut left = 2_100;
        for (count, statements) in [(1, 1), (500, 1), (501, 2), (1_000, 2)] {
            let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
            let mut edits = nothing(target, columns);
            edits.deleted = loaded[..count]
                .iter()
                .enumerate()
                .map(|(row, values)| DeletedRow {
                    row,
                    values: values.clone(),
                })
                .collect();
            let plan = tab.prepare_save(&edits).unwrap();
            assert_eq!((plan.deletes(), plan.writes()), (count, statements));
            let saved = tab
                .save(plan)
                .await
                .unwrap_or_else(|error| panic!("{server:?} {count}: {error}"));
            assert_eq!(saved.deleted, count, "{server:?}");
            left -= count;
            assert_eq!(db.count(&tab, "items").await, left as i64, "{server:?}");
            assert_eq!(
                tab.transaction().borrow().ended,
                Some(TransactionEnd::Committed { statements }),
                "{server:?}"
            );
        }
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// A row another session changed or deleted since it was read is not deleted, nor any other row of
/// the save.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_changed_since_it_was_read_is_not_deleted() {
    for server in ALL {
        let db = Db::new(server, "rows-changed").await;
        items(&db, 600).await;
        let items = db.table("items");
        let tab = db.session(false).await;
        let other = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, label from {items} order by id");
        for (change, row) in [
            (
                format!("update {items} set label = 'other' where id = 550"),
                549,
            ),
            (format!("delete from {items} where id = 3"), 2),
        ] {
            let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
            exec(&other, &change).await;
            let before = db.count(&tab, "items").await;
            let mut edits = nothing(target, columns);
            edits.deleted = marked(&loaded, |_| true);
            let error = save(&tab, &edits).await.unwrap_err();
            assert!(
                matches!(&error, SaveError::Changed { row: r, deleting: true, .. } if *r == row),
                "{server:?}: {error:?}"
            );
            let id = row + 1;
            assert_eq!(
                error.to_string(),
                format!(
                    "Nothing was saved. Row {id} (id {id}) changed since it was read, so \
                     querydo did not delete it. Your edits are kept."
                ),
                "{server:?}"
            );
            assert_eq!(db.count(&tab, "items").await, before, "{server:?}");
        }
        tab.close().await.unwrap();
        other.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// `orders` 1 to `count`, and `lines` pointing at the orders in `lines` with `on delete`.
async fn orders_with_lines(db: &Db, count: usize, lines: &[i64], on_delete: &str) {
    let orders = db.table("orders");
    let table = db.table("lines");
    let mut setup = vec![
        format!("create table {orders} (id int primary key, status varchar(20))"),
        // MySQL ignores `references` written in the column.
        format!(
            "create table {table} (id int primary key, order_id int not null, \
             foreign key (order_id) references {orders} (id) {on_delete})"
        ),
    ];
    let values: Vec<String> = (1..=count).map(|id| format!("({id}, 'new')")).collect();
    for chunk in values.chunks(500) {
        setup.push(format!("insert into {orders} values {}", chunk.join(", ")));
    }
    for (id, order) in lines.iter().enumerate() {
        setup.push(format!("insert into {table} values ({id}, {order})"));
    }
    db.setup(&setup).await;
}

/// A row a foreign key keeps, in the middle of a group: the save is rolled back, and the message
/// names that row. Inside the user's transaction, the transaction stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_key_names_the_row_it_keeps() {
    for server in ALL {
        let db = Db::new(server, "rows-foreign").await;
        orders_with_lines(&db, 600, &[333], "").await;
        let orders = db.table("orders");
        let sql = format!("select id, status from {orders} order by id");
        for inside in [false, true] {
            let tab = db.session(false).await;
            let metadata = db.metadata().await;
            if inside {
                exec(&tab, db.begin()).await;
                exec(
                    &tab,
                    &format!("update {orders} set status = 'x' where id = 600"),
                )
                .await;
            }
            let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
            let mut edits = nothing(target, columns);
            edits.deleted = marked(&loaded, |id| id < 600);
            let before = tab.transaction().borrow().statements;
            let error = save(&tab, &edits).await.unwrap_err();
            let state = tab.transaction().borrow().clone();
            let SaveError::Database { row, key, error } = &error else {
                panic!("{server:?}: {error:?}");
            };
            assert_eq!((*row, key.as_str()), (332, "id 333"), "{server:?}: {error}");
            assert_eq!(db.count(&tab, "orders").await, 600, "{server:?}");
            if inside {
                assert_eq!(
                    (state.status, state.statements),
                    (TransactionStatus::Active, before),
                    "{server:?}: the user's transaction stays"
                );
                let changed =
                    rows(&tab, &format!("select status from {orders} where id = 600")).await;
                assert_eq!(text(&changed[0][0]), "x", "{server:?}");
                exec(&tab, "rollback").await;
            } else {
                assert_eq!(state.status, TransactionStatus::Idle, "{server:?}");
            }
            tab.close().await.unwrap();
            metadata.close().await.unwrap();
        }
    }
}

/// The tables a delete reaches through `ON DELETE CASCADE`; their rows go with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cascade_is_named_and_followed() {
    for server in ALL {
        let db = Db::new(server, "rows-cascade").await;
        orders_with_lines(&db, 10, &[1, 1, 2, 9], "on delete cascade").await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let ns = match server {
            Server::Sqlite => "main",
            _ => db.namespace.as_str(),
        };
        let cascades = metadata.cascades(ns, "orders").await.unwrap();
        let named: Vec<&str> = cascades.iter().map(|r| r.relation.as_str()).collect();
        assert_eq!(named, ["lines"], "{server:?}");
        assert!(metadata.cascades(ns, "lines").await.unwrap().is_empty());
        let sql = format!("select id, status from {} order by id", db.table("orders"));
        let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.deleted = marked(&loaded, |id| id <= 2);
        let saved = save(&tab, &edits)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        assert_eq!(saved.deleted, 2);
        assert_eq!(db.count(&tab, "lines").await, 1, "{server:?}");
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// A table that points at itself. A parent and its child in one `DELETE`: PostgreSQL, SQLite and
/// SQL Server check the key at the end of the statement; MySQL and MariaDB row by row, so the
/// parent is refused and named. With `ON DELETE CASCADE`, a child in a later group is already gone
/// when its group runs, which is no mismatch.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_that_points_at_itself() {
    for server in ALL {
        let db = Db::new(server, "rows-self").await;
        let nodes = db.table("nodes");
        let tree = db.table("tree");
        let mut setup = vec![
            format!(
                "create table {nodes} (id int primary key, parent int, \
                 foreign key (parent) references {nodes} (id))"
            ),
            format!("insert into {nodes} values (1, null)"),
            format!("insert into {nodes} values (2, 1)"),
        ];
        // SQL Server refuses a cascade that may cycle.
        let cascade = !matches!(server, Server::SqlServer2022);
        if cascade {
            setup.push(format!(
                "create table {tree} (id int primary key, parent int, \
                 foreign key (parent) references {tree} (id) on delete cascade)"
            ));
            let values: Vec<String> = (1..=501)
                .map(|id| match id {
                    501 => "(501, 1)".to_owned(),
                    id => format!("({id}, null)"),
                })
                .collect();
            for chunk in values.chunks(250) {
                setup.push(format!("insert into {tree} values {}", chunk.join(", ")));
            }
        }
        db.setup(&setup).await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, parent from {nodes} order by id");
        let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.deleted = marked(&loaded, |_| true);
        let saved = save(&tab, &edits).await;
        match server {
            Server::MySql | Server::MariaDb => {
                let Err(SaveError::Database { row: 0, error, .. }) = &saved else {
                    panic!("{server:?}: {saved:?}");
                };
                assert_eq!(error.code.as_deref(), Some("1451"), "{server:?}");
                assert_eq!(db.count(&tab, "nodes").await, 2);
            }
            _ => {
                let saved = saved.unwrap_or_else(|error| panic!("{server:?}: {error}"));
                assert_eq!(saved.deleted, 2);
                assert_eq!(db.count(&tab, "nodes").await, 0, "{server:?}");
            }
        }
        if cascade {
            let sql = format!("select id, parent from {tree} order by id");
            let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
            let mut edits = nothing(target, columns);
            edits.deleted = marked(&loaded, |_| true);
            let saved = save(&tab, &edits)
                .await
                .unwrap_or_else(|error| panic!("{server:?}: {error}"));
            assert_eq!(saved.deleted, 501, "{server:?}");
            assert_eq!(db.count(&tab, "tree").await, 0, "{server:?}");
        }
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// A key of two columns writes `(…) or (…)`; text keys of any text find their rows.
#[tokio::test(flavor = "multi_thread")]
async fn keys_of_two_columns_and_of_text() {
    for server in ALL {
        let db = Db::new(server, "rows-keys").await;
        let lines = db.table("lines");
        let codes = db.table("codes");
        let text_type = db.pick("text", "varchar(20)", "text", "varchar(20)");
        db.setup(&[
            format!(
                "create table {lines} (order_id int, line int, qty int, \
                 primary key (order_id, line))"
            ),
            format!("insert into {lines} values (1, 1, 5), (1, 2, 6), (2, 1, 7), (2, 2, 8)"),
            format!("create table {codes} (code {text_type} primary key, label varchar(20))"),
            format!(
                "insert into {codes} values ('it''s', 'a'), ('b\\c', 'b'), ('ẁ', 'c'), \
                 ('plain', 'd')"
            ),
        ])
        .await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select order_id, line, qty from {lines} order by order_id, line");
        let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.deleted = vec![
            DeletedRow {
                row: 1,
                values: loaded[1].clone(),
            },
            DeletedRow {
                row: 2,
                values: loaded[2].clone(),
            },
        ];
        let plan = tab.prepare_save(&edits).unwrap();
        assert!(plan.statements()[1].contains(")\nor ("), "{server:?}");
        save(&tab, &edits)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        let left = rows(&tab, &format!("select qty from {lines} order by qty")).await;
        let left: Vec<String> = left.iter().map(|row| text(&row[0])).collect();
        assert_eq!(left, ["5", "8"], "{server:?}");

        let sql = format!("select code, label from {codes} order by label");
        let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.deleted = loaded[..3]
            .iter()
            .enumerate()
            .map(|(row, values)| DeletedRow {
                row,
                values: values.clone(),
            })
            .collect();
        save(&tab, &edits)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        let left = rows(&tab, &format!("select code from {codes}")).await;
        assert_eq!(left, [vec![Value::Text("plain".into())]], "{server:?}");
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// Deleted, edited and new rows in one save; a new row takes the unique value of a row deleted in
/// it. In a tab that commits by hand the transaction stays open; inside the user's transaction the
/// save takes a savepoint.
#[tokio::test(flavor = "multi_thread")]
async fn delete_update_insert_in_one_save() {
    for server in ALL {
        let db = Db::new(server, "rows-three").await;
        let users = db.table("users");
        db.setup(&[
            format!(
                "create table {users} (id int primary key, email varchar(40) not null unique, \
                 name varchar(20))"
            ),
            format!(
                "insert into {users} values (1, 'a@example.com', 'a'), \
                 (2, 'b@example.com', 'b'), (3, 'c@example.com', 'c')"
            ),
        ])
        .await;
        let sql = format!("select id, email, name from {users} order by id");
        for (manual, inside) in [(false, false), (true, false), (false, true)] {
            let tab = db.session(manual).await;
            let metadata = db.metadata().await;
            if inside {
                exec(&tab, db.begin()).await;
            }
            let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
            let first = id(&loaded[0]);
            let email = text(&loaded[0][1]);
            let next = id(loaded.last().unwrap()) + 1;
            let mut edits = nothing(target, columns);
            edits.deleted = marked(&loaded, |id| id == first);
            edits.rows = vec![EditedRow {
                row: 1,
                values: loaded[1].clone(),
                cells: vec![(2, Some(format!("edited {next}")))],
            }];
            let id_text = next.to_string();
            edits.inserted = vec![new_row(&[
                (0, Some(id_text.as_str())),
                (1, Some(email.as_str())),
            ])];
            let plan = tab.prepare_save(&edits).unwrap();
            assert_eq!(plan.commits(), !manual && !inside, "{server:?}");
            // In a tab that commits by hand the SELECT may have opened the transaction.
            assert!(
                !manual || plan.leaves_open() || plan.in_open_transaction(),
                "{server:?}"
            );
            assert!(!inside || plan.in_open_transaction(), "{server:?}");
            let statements = plan.statements();
            let kinds: Vec<&str> = statements
                .iter()
                .map(|sql| sql.split_whitespace().next().unwrap_or(""))
                .filter(|word| matches!(*word, "delete" | "update" | "insert"))
                .collect();
            assert_eq!(kinds, ["delete", "update", "insert"]);
            let saved = tab
                .save(plan)
                .await
                .unwrap_or_else(|error| panic!("{server:?} manual {manual}: {error}"));
            assert_eq!(
                (saved.deleted, saved.rows.len(), saved.inserted.len()),
                (1, 1, 1),
                "{server:?}"
            );
            assert_eq!(
                saved.inserted[0]
                    .values
                    .as_ref()
                    .map(|values| text(&values[1].1)),
                Some(email.clone()),
                "{server:?}"
            );
            let state = tab.transaction().borrow().clone();
            if manual || inside {
                assert_eq!(state.status, TransactionStatus::Active, "{server:?}");
                exec(&tab, "commit").await;
            } else {
                assert_eq!(
                    state.ended,
                    Some(TransactionEnd::Committed { statements: 3 }),
                    "{server:?}"
                );
            }
            let other = db.session(false).await;
            assert_eq!(db.count(&other, "users").await, 3, "{server:?}");
            other.close().await.unwrap();
            tab.close().await.unwrap();
            metadata.close().await.unwrap();
        }
    }
}

/// A key the server makes from a default expression. MySQL has no way to read the row back; the
/// others do.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_from_a_default_expression() {
    for server in [
        Server::Postgres,
        Server::MySql,
        Server::MariaDb,
        Server::SqlServer2022,
    ] {
        let db = Db::new(server, "rows-uuid").await;
        let devices = db.table("devices");
        db.setup(&[format!(
            "create table {devices} ({}, name varchar(20))",
            db.pick(
                "id uuid primary key default gen_random_uuid()",
                "id char(36) primary key default (uuid())",
                "",
                "id uniqueidentifier primary key default newid()",
            )
        )])
        .await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, name from {devices}");
        let (target, columns, _) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.inserted = vec![new_row(&[(1, Some("Kiosk 3"))])];
        let saved = save(&tab, &edits)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        let stored = rows(&tab, &sql).await;
        match server {
            Server::MySql => assert_eq!(saved.inserted[0].values, None, "saved, not read back"),
            _ => assert_eq!(
                saved.inserted[0].values,
                Some(vec![
                    (0, stored[0][0].clone()),
                    (1, Value::Text("Kiosk 3".into()))
                ]),
                "{server:?}"
            ),
        }
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// Two new rows of one key; the server refuses the second, and nothing is saved.
#[tokio::test(flavor = "multi_thread")]
async fn two_new_rows_of_one_key() {
    for server in ALL {
        let db = Db::new(server, "rows-twins").await;
        items(&db, 1).await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, label from {}", db.table("items"));
        let (target, columns, _) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.inserted = vec![
            new_row(&[(0, Some("7")), (1, Some("a"))]),
            new_row(&[(0, Some("7")), (1, Some("b"))]),
        ];
        let error = save(&tab, &edits).await.unwrap_err();
        assert!(
            matches!(error, SaveError::NewRow { new_row: 1, .. }),
            "{server:?}: {error:?}"
        );
        assert_eq!(db.count(&tab, "items").await, 1, "{server:?}");
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// A key typed into a counter column. MySQL, MariaDB and SQLite move their counter past it; a
/// PostgreSQL sequence stays, so the next row the server numbers takes the typed key and is
/// refused. SQL Server takes no typed identity.
#[tokio::test(flavor = "multi_thread")]
async fn a_typed_key_and_the_counter() {
    for server in [
        Server::Postgres,
        Server::MySql,
        Server::MariaDb,
        Server::Sqlite,
    ] {
        let db = Db::new(server, "rows-counter").await;
        let tickets = db.table("tickets");
        db.setup(&[format!(
            "create table {tickets} ({}, title varchar(20))",
            db.pick(
                "id serial primary key",
                "id int auto_increment primary key",
                "id integer primary key autoincrement",
                "",
            )
        )])
        .await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, title from {tickets}");
        let (target, columns, _) = editable(&db, &tab, &metadata, &sql).await;
        assert_eq!(
            target.insert[0],
            InsertColumn::Auto {
                column: "id".into(),
                typed: true
            },
            "{server:?}"
        );
        let mut edits = nothing(target.clone(), columns.clone());
        edits.inserted = vec![new_row(&[(0, Some("1")), (1, Some("typed"))])];
        save(&tab, &edits)
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));

        let mut edits = nothing(target, columns);
        edits.inserted = vec![new_row(&[(1, Some("numbered"))])];
        let saved = save(&tab, &edits).await;
        match server {
            Server::Postgres => {
                let error = saved.unwrap_err();
                assert!(
                    matches!(error, SaveError::NewRow { new_row: 0, .. }),
                    "{error:?}"
                );
                assert_eq!(db.count(&tab, "tickets").await, 1);
            }
            _ => {
                let saved = saved.unwrap_or_else(|error| panic!("{server:?}: {error}"));
                let values = saved.inserted[0].values.clone().unwrap();
                assert_eq!(values[0], (0, Value::Int(2)), "{server:?}");
            }
        }
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// A Cancel during the save: the server stops, nothing is kept. SQLite has nothing that waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_rolls_the_save_back() {
    for server in [
        Server::Postgres,
        Server::MySql,
        Server::MariaDb,
        Server::SqlServer2022,
    ] {
        let db = Db::new(server, "rows-cancel").await;
        items(&db, 10).await;
        let items = db.table("items");
        let ns = &db.namespace;
        let slow = match server {
            Server::Postgres => vec![
                format!(
                    "create function {ns}.slow() returns trigger language plpgsql as $$ \
                     begin perform pg_sleep(30); return new; end $$"
                ),
                format!(
                    "create trigger slow before insert on {items} \
                     for each row execute function {ns}.slow()"
                ),
            ],
            // A trigger runs as its definer, and `qd` may stop only its own statements.
            Server::MySql | Server::MariaDb => vec![format!(
                "create definer = 'qd'@'%' trigger {ns}.slow before insert on {items} \
                 for each row set new.label = (select sleep(30))"
            )],
            _ => vec![format!(
                "create trigger {ns}.slow on {items} after insert as \
                 begin waitfor delay '00:00:30'; end"
            )],
        };
        db.admin_setup(&slow).await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, label from {items} order by id");
        let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
        let mut edits = nothing(target, columns);
        edits.deleted = marked(&loaded, |id| id <= 3);
        edits.inserted = vec![new_row(&[(0, Some("11"))])];
        let plan = tab.prepare_save(&edits).unwrap();
        let saving = tokio::spawn({
            let tab = tab.clone();
            async move { tab.save(plan).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        tab.cancel().await.unwrap();
        let started = std::time::Instant::now();
        let result = saving.await.unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{server:?}"
        );
        assert_eq!(
            result,
            Err(SaveError::Query(qd_core::Error::Cancelled)),
            "{server:?}"
        );
        assert_eq!(db.count(&tab, "items").await, 10, "{server:?}: rolled back");
        assert_eq!(tab.transaction().borrow().status, TransactionStatus::Idle);
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

/// A read-only connection refuses new and deleted rows.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_connection_adds_and_deletes_nothing() {
    for server in ALL {
        let db = Db::new(server, "rows-read-only").await;
        items(&db, 3).await;
        let tab = db.session(false).await;
        let metadata = db.metadata().await;
        let sql = format!("select id, label from {} order by id", db.table("items"));
        let (target, columns, loaded) = editable(&db, &tab, &metadata, &sql).await;
        let (mut config, secret) = db.target.config(false);
        config.read_only = true;
        let read_only = db
            .engine
            .open(
                &config,
                &Secrets::database(secret),
                db.engine.session_options(),
            )
            .await
            .unwrap();
        let mut edits = nothing(target, columns);
        edits.deleted = marked(&loaded, |id| id == 1);
        let refused = read_only.prepare_save(&edits);
        assert!(
            matches!(
                refused,
                Err(SaveError::Query(qd_core::Error::ReadOnly { .. }))
            ),
            "{server:?}: {refused:?}"
        );
        edits.deleted.clear();
        edits.inserted = vec![new_row(&[(0, Some("9"))])];
        let refused = read_only.prepare_save(&edits);
        assert!(
            matches!(
                refused,
                Err(SaveError::Query(qd_core::Error::ReadOnly { .. }))
            ),
            "{server:?}: {refused:?}"
        );
        let plan = tab.prepare_save(&edits).unwrap();
        assert!(matches!(
            read_only.save(plan).await,
            Err(SaveError::Query(qd_core::Error::ReadOnly { .. }))
        ));
        assert_eq!(db.count(&tab, "items").await, 3);
        read_only.close().await.unwrap();
        tab.close().await.unwrap();
        metadata.close().await.unwrap();
    }
}

//! Read-only sessions, transaction status and column origins, and read-only accounts. A driver that
//! does not do a part yet describes nothing for it, and its case checks the defaults instead:
//! `read_only` refused with `Unsupported`, no transaction status, no column origins. A database
//! without accounts (SQLite) describes no read-only account.

use qd_core::{ColumnOrigin, ConnectionConfig, Error, RelationKind, Row, TransactionStatus, Value};
use secrecy::SecretString;

use super::{Target, connect, integer, read_all};
use crate::{Outcome, Session};

/// The statements of the read-only cases, for one server.
pub struct ReadOnly {
    /// Run on a session without the flag before the case, and `teardown` after it: the tables
    /// `writes` and `write` touch.
    pub setup: Vec<String>,
    pub teardown: Vec<String>,
    /// Reads the server's read-only setting. `None` where SQL cannot read it (SQLite: the
    /// file is opened read-only).
    pub probe: Option<Probe>,
    /// Run on a read-only session; each must succeed.
    pub reads: Vec<String>,
    /// Each refused by the server with a database error, the session usable after it.
    pub writes: Vec<String>,
    /// Statements that turn read-only mode off for the session, on a fresh session each: the
    /// last one turns it off, the ones before it must succeed.
    pub turns_off: Vec<Vec<String>>,
    /// Whether the server reports `turns_off`, so the driver closes the session (PostgreSQL 13 does
    /// not). When it does not, the session stays open; `qd-sql` blocks those statements.
    pub closes_when_turned_off: bool,
    /// Statements that turn read-only mode off for one transaction, which no server reports, on a
    /// fresh session each: the session stays open, and `qd-sql` blocks them. `rollback` ends each.
    pub turns_off_unreported: Vec<Vec<String>>,
    /// A write after `turns_off`, and a statement counting from another session what it wrote:
    /// the driver closed the session first, so the count stays 0.
    pub write: String,
    pub count_written: String,
}

/// An account with only the grants to read, and the statements of the read-only account case.
pub struct ReadOnlyAccount {
    /// A user that may create databases and accounts (PostgreSQL: the test superuser; MySQL,
    /// MariaDB: `root`).
    pub admin: (ConnectionConfig, Option<SecretString>),
    /// Run as `admin` on its own database: the case's database and the account, as the guide
    /// makes them. `drop` runs there after the case.
    pub create: Vec<String>,
    pub drop: Vec<String>,
    /// Run as `admin` on the case's database: the grants the guide gives there, and what the
    /// statements touch.
    pub fixture: Vec<String>,
    /// The account, signed in to the case's database.
    pub account: (ConnectionConfig, Option<SecretString>),
    /// Relations of `namespace` the account reads through the introspector: listed, with their
    /// columns and DDL.
    pub namespace: String,
    pub relations: Vec<String>,
    /// Each succeeds as the account.
    pub reads: Vec<String>,
    /// Each refused by the server with an error whose code is one of `refused`, the session
    /// usable after it.
    pub writes: Vec<String>,
    pub refused: Vec<String>,
    /// Each succeeds as the account and leaves the case's table as it was: a temporary table
    /// on PostgreSQL, `SELECT … FOR UPDATE` on MariaDB.
    pub harmless: Vec<String>,
    /// Run as `admin` after `writes`: a grant the guide warns against (MySQL, MariaDB:
    /// `EXECUTE`).
    pub widen: Vec<String>,
    /// How the guide finds the holes: run as `admin` on the case's database, a cell of its
    /// rows holds `finds`, and none does once `close_holes` ran.
    pub find_holes: String,
    pub finds: String,
    /// Text no row of `find_holes` holds: what is not a hole (PostgreSQL: a `SECURITY INVOKER`
    /// function the account may run).
    pub ignores: Vec<String>,
    /// Holes the guide warns about, each adding one row to the case's table as the account.
    /// Kept to learn when a server changes.
    pub still_writes: Vec<String>,
    /// Run as `admin`: the guide's way to close the holes. `still_writes` are refused after it.
    pub close_holes: Vec<String>,
    /// Run as `admin` on the case's database: the number of rows in the case's table.
    pub count: String,
}

/// One row, one value: the server's read-only setting, `on` while it holds.
pub struct Probe {
    pub sql: String,
    pub on: Value,
}

/// The statements of the transaction status case.
pub struct Transactions {
    pub begin: String,
    pub commit: String,
    pub rollback: String,
    pub savepoint: String,
    pub rollback_to_savepoint: String,
    /// After a statement fails in a transaction: `Failed` where the server then refuses every
    /// statement but `ROLLBACK` (PostgreSQL), `Active` elsewhere.
    pub after_error: TransactionStatus,
}

/// A table with columns `id` and `name`, and a query of both and one expression.
pub struct Origins {
    /// Run on the session before the query; `teardown` after it.
    pub setup: Vec<String>,
    pub teardown: Vec<String>,
    pub namespace: String,
    pub relation: String,
    /// `id`, `name` and an expression, in that order.
    pub query: String,
}

/// With the flag, the server's read-only mode is on, reads run, writes are refused with an error
/// the driver knows ([`Driver::refused_write`](crate::Driver::refused_write)), and turning the
/// mode off closes the session before anything else runs.
pub async fn read_only_sessions(target: &dyn Target) {
    let mut admin = connect(target).await;
    let Some(cases) = target.read_only(admin.server()) else {
        admin.close().await.expect("close");
        let config = ConnectionConfig {
            read_only: true,
            ..target.config()
        };
        let secret = target.secret();
        if target.read_only_by_statement() {
            let mut session = connect_read_only(target).await;
            run(session.as_mut(), &target.select_rows(1))
                .await
                .expect("a read on a session with the flag");
            session.close().await.expect("close");
            return;
        }
        match target.driver().connect(&config, secret.as_ref()).await {
            Err(Error::Unsupported(_)) => {}
            Err(other) => {
                panic!("a driver without read-only sessions must say Unsupported: {other}")
            }
            Ok(_) => panic!("a driver without read-only sessions must refuse `read_only`"),
        }
        return;
    };
    for sql in &cases.setup {
        read_all(admin.as_mut(), sql).await;
    }

    let driver = target.driver();
    let mut session = connect_read_only(target).await;
    assert_on(session.as_mut(), &cases, "read-only mode is not on").await;
    for sql in &cases.reads {
        run(session.as_mut(), sql)
            .await
            .unwrap_or_else(|error| panic!("a read failed on a read-only session: {sql}: {error}"));
    }
    for sql in &cases.writes {
        match run(session.as_mut(), sql).await {
            Err(Error::Database(error)) => assert!(
                driver.refused_write(&error),
                "{sql}: the driver does not know the refusal: {error}"
            ),
            Err(other) => panic!("{sql}: expected a database error, got {other}"),
            Ok(()) => panic!("a read-only session ran a write: {sql}"),
        }
        assert_on(session.as_mut(), &cases, &format!("after {sql}")).await;
    }
    match run(session.as_mut(), &target.syntax_error()).await {
        Err(Error::Database(error)) => {
            assert!(!driver.refused_write(&error), "not a refusal: {error}");
        }
        other => panic!("a syntax error must be a database error: {other:?}"),
    }
    session.close().await.expect("close");

    for statements in &cases.turns_off {
        let (last, before) = statements
            .split_last()
            .expect("a statement that turns it off");
        let mut session = connect_read_only(target).await;
        for sql in before {
            run(session.as_mut(), sql)
                .await
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        let turned = run(session.as_mut(), last).await;
        if cases.closes_when_turned_off {
            if let Err(error) = &turned {
                assert!(
                    matches!(error, Error::ConnectionLost { .. }),
                    "{last}: expected the session to close, got {error}"
                );
            }
            match run(session.as_mut(), &cases.write).await {
                Err(Error::ConnectionLost { .. }) => {}
                other => panic!("after {last}, a write must find the session closed: {other:?}"),
            }
        } else {
            turned.unwrap_or_else(|error| panic!("{last}: {error}"));
            let probe = cases
                .probe
                .as_ref()
                .expect("a server that does not report turning it off needs a probe");
            assert_ne!(
                read_probe(session.as_mut(), probe).await,
                probe.on,
                "{last} left read-only mode on: the server may report it now"
            );
        }
        session.close().await.expect("close");
    }
    let written = read_all(admin.as_mut(), &cases.count_written).await;
    assert_eq!(
        written.iter().map(integer).collect::<Vec<_>>(),
        [0],
        "a write ran after read-only mode was turned off"
    );

    for statements in &cases.turns_off_unreported {
        let mut session = connect_read_only(target).await;
        for sql in statements {
            run(session.as_mut(), sql)
                .await
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        let sql = statements.join("; ");
        run(session.as_mut(), "select 1")
            .await
            .unwrap_or_else(|error| panic!("after {sql}, the session must stay open: {error}"));
        run(session.as_mut(), "rollback")
            .await
            .unwrap_or_else(|error| panic!("rollback after {sql}: {error}"));
        assert_on(session.as_mut(), &cases, &format!("after {sql}")).await;
        session.close().await.expect("close");
    }

    for sql in &cases.teardown {
        read_all(admin.as_mut(), sql).await;
    }
    admin.close().await.expect("close");
}

/// An account with only the guide's grants reads what querydo reads, the server refuses its
/// writes, and the holes the guide warns about write until the guide's fix closes them.
pub async fn read_only_accounts(target: &dyn Target) {
    let session = connect(target).await;
    let server = session.server().clone();
    session.close().await.expect("close");
    let Some(case) = target.read_only_account(&server) else {
        return;
    };
    let driver = target.driver();
    let (admin_config, admin_secret) = &case.admin;
    let mut admin = sign_in(target, admin_config, admin_secret, "the admin user").await;
    for sql in &case.create {
        must(admin.as_mut(), sql).await;
    }
    let (account_config, account_secret) = &case.account;
    let owner_config = ConnectionConfig {
        database: account_config.database.clone(),
        ..admin_config.clone()
    };
    let mut owner = sign_in(target, &owner_config, admin_secret, "the admin user").await;
    for sql in &case.fixture {
        must(owner.as_mut(), sql).await;
    }

    let mut account = sign_in(target, account_config, account_secret, "the account").await;
    for sql in &case.reads {
        run(account.as_mut(), sql)
            .await
            .unwrap_or_else(|error| panic!("the account could not read: {sql}: {error}"));
    }
    let introspector = driver.introspector();
    let listed = introspector
        .relations(account.as_mut(), &case.namespace)
        .await
        .expect("relations");
    let names: Vec<&str> = case.relations.iter().map(String::as_str).collect();
    let columns = introspector
        .columns(account.as_mut(), &case.namespace, &names)
        .await
        .expect("columns");
    for name in &case.relations {
        assert!(
            listed.iter().any(|relation| &relation.name == name),
            "the account does not see {name}: {listed:?}"
        );
        assert!(
            columns.get(name).is_some_and(|columns| !columns.is_empty()),
            "the account reads no columns of {name}"
        );
        let ddl = introspector
            .ddl(account.as_mut(), &case.namespace, name)
            .await
            .unwrap_or_else(|error| panic!("the account cannot read the DDL of {name}: {error}"));
        assert!(
            ddl.is_some_and(|ddl| !ddl.is_empty()),
            "no DDL of {name} for the account"
        );
    }

    for sql in &case.writes {
        refused(account.as_mut(), &case.refused, sql).await;
    }
    for sql in &case.harmless {
        run(account.as_mut(), sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    assert_eq!(
        count(owner.as_mut(), &case.count).await,
        0,
        "the account wrote"
    );

    for sql in &case.widen {
        must(owner.as_mut(), sql).await;
    }
    let holes = read_all(owner.as_mut(), &case.find_holes).await;
    assert!(
        mentions(&holes, &case.finds),
        "{} does not find {}: {holes:?}",
        case.find_holes,
        case.finds
    );
    for text in &case.ignores {
        assert!(
            !mentions(&holes, text),
            "{} finds {text}, which is not a hole: {holes:?}",
            case.find_holes
        );
    }
    for sql in &case.still_writes {
        run(account.as_mut(), sql).await.unwrap_or_else(|error| {
            panic!("{sql} no longer writes, so the server changed; update the guide: {error}")
        });
    }
    assert_eq!(
        count(owner.as_mut(), &case.count).await,
        case.still_writes.len() as i64,
        "each hole writes one row"
    );
    for sql in &case.close_holes {
        must(owner.as_mut(), sql).await;
    }
    let holes = read_all(owner.as_mut(), &case.find_holes).await;
    assert!(
        !mentions(&holes, &case.finds),
        "{} still finds {} once closed: {holes:?}",
        case.find_holes,
        case.finds
    );
    for sql in &case.still_writes {
        refused(account.as_mut(), &case.refused, sql).await;
    }

    account.close().await.expect("close");
    owner.close().await.expect("close");
    for sql in &case.drop {
        must(admin.as_mut(), sql).await;
    }
    admin.close().await.expect("close");
}

/// The status follows `BEGIN`, a failed statement, savepoints, `COMMIT` and `ROLLBACK`.
pub async fn transaction_status_follows_statements(target: &dyn Target) {
    let mut session = connect(target).await;
    let Some(tx) = target.transactions() else {
        let sql = target.select_rows(1);
        run(session.as_mut(), &sql).await.expect("select");
        assert_eq!(session.transaction_status(), None);
        session.close().await.expect("close");
        return;
    };
    use TransactionStatus::{Active, Idle};
    let syntax_error = target.syntax_error();
    let steps: [(&str, TransactionStatus); 13] = [
        ("select 1", Idle),
        (&tx.begin, Active),
        ("select 1", Active),
        (&syntax_error, tx.after_error),
        (&tx.rollback, Idle),
        (&tx.begin, Active),
        (&tx.savepoint, Active),
        (&syntax_error, tx.after_error),
        (&tx.rollback_to_savepoint, Active),
        ("select 1", Active),
        (&tx.commit, Idle),
        (&syntax_error, Idle),
        ("select 1", Idle),
    ];
    for (index, (sql, expected)) in steps.into_iter().enumerate() {
        let _ = run(session.as_mut(), sql).await;
        assert_eq!(
            session.transaction_status(),
            Some(expected),
            "step {}: after {sql}",
            index + 1
        );
    }
    session.close().await.expect("close");
}

/// Columns read from a table name it, in the result or through
/// [`Introspector::query_origins`](crate::Introspector::query_origins); an expression names
/// nothing.
pub async fn columns_report_their_origin(target: &dyn Target) {
    let mut session = connect(target).await;
    let Some(origins) = target.origins() else {
        let sql = target.select_rows(1);
        let execution = session.execute(&sql).await.expect("execute");
        if let Outcome::Rows { columns } = execution.outcome() {
            assert!(columns.iter().all(|column| column.origin.is_none()));
        }
        drop(execution);
        session.close().await.expect("close");
        return;
    };
    for sql in &origins.setup {
        read_all(session.as_mut(), sql).await;
    }
    let columns = {
        let mut execution = session.execute(&origins.query).await.expect("execute");
        let columns = match execution.outcome() {
            Outcome::Rows { columns } => columns.clone(),
            other => panic!("expected rows, got {other:?}"),
        };
        execution.close().await.expect("close");
        columns
    };
    assert_eq!(columns.len(), 3, "id, name and an expression");
    assert_eq!(columns[2].origin, None, "an expression has no origin");
    let named: Vec<(String, String, String)> = match (&columns[0].origin, &columns[1].origin) {
        (Some(ColumnOrigin::Oid { .. }), Some(ColumnOrigin::Oid { .. })) => {
            let pairs: Vec<(u32, i16)> = columns[..2]
                .iter()
                .map(|column| match column.origin {
                    Some(ColumnOrigin::Oid { table, column }) => (table, column),
                    _ => unreachable!(),
                })
                .collect();
            let introspector = target.driver().introspector();
            let found = introspector
                .origins(session.as_mut(), &pairs)
                .await
                .expect("origins");
            found
                .into_iter()
                .map(|found| {
                    let found = found.expect("the table column behind an origin");
                    assert_eq!(found.kind, RelationKind::Table);
                    (found.namespace, found.relation, found.column)
                })
                .collect()
        }
        (
            Some(ColumnOrigin::Named {
                namespace,
                relation,
                column,
            }),
            Some(ColumnOrigin::Named {
                namespace: second_namespace,
                relation: second_relation,
                column: second,
            }),
        ) => vec![
            (namespace.clone(), relation.clone(), column.clone()),
            (
                second_namespace.clone(),
                second_relation.clone(),
                second.clone(),
            ),
        ],
        // The driver reads them from the server for the query (SQL Server).
        (None, None) => {
            let introspector = target.driver().introspector();
            let found = introspector
                .query_origins(session.as_mut(), &origins.query)
                .await
                .expect("query origins");
            assert_eq!(found.len(), 3, "one origin per column: {found:?}");
            assert_eq!(found[2], None, "an expression has no origin");
            found
                .into_iter()
                .take(2)
                .map(|found| {
                    let found = found.expect("the table column behind a column");
                    assert_eq!(found.kind, RelationKind::Table);
                    (found.namespace, found.relation, found.column)
                })
                .collect()
        }
        other => panic!("id and name must have origins of one kind, got {other:?}"),
    };
    let expected = |column: &str| {
        (
            origins.namespace.clone(),
            origins.relation.clone(),
            column.to_owned(),
        )
    };
    assert_eq!(named, [expected("id"), expected("name")]);
    for sql in &origins.teardown {
        read_all(session.as_mut(), sql).await;
    }
    session.close().await.expect("close");
}

async fn connect_read_only(target: &dyn Target) -> Box<dyn Session> {
    let config = ConnectionConfig {
        read_only: true,
        ..target.config()
    };
    let secret = target.secret();
    target
        .driver()
        .connect(&config, secret.as_ref())
        .await
        .unwrap_or_else(|error| panic!("connect read-only: {error}"))
}

async fn sign_in(
    target: &dyn Target,
    config: &ConnectionConfig,
    secret: &Option<SecretString>,
    who: &str,
) -> Box<dyn Session> {
    target
        .driver()
        .connect(config, secret.as_ref())
        .await
        .unwrap_or_else(|error| panic!("connect as {who}: {error}"))
}

async fn must(session: &mut dyn Session, sql: &str) {
    run(session, sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The server refuses `sql` with one of the `codes`, and the session runs the next statement.
async fn refused(session: &mut dyn Session, codes: &[String], sql: &str) {
    match run(session, sql).await {
        Err(Error::Database(error))
            if error.code.as_ref().is_some_and(|code| codes.contains(code)) => {}
        Err(other) => panic!("{sql}: expected a refusal coded {codes:?}, got {other:?}"),
        Ok(()) => panic!("the server let the read-only account run {sql}"),
    }
    run(session, "select 1")
        .await
        .unwrap_or_else(|error| panic!("after {sql}, the session must stay usable: {error}"));
}

fn mentions(rows: &[Row], text: &str) -> bool {
    rows.iter().flatten().any(|cell| match cell {
        Value::Text(cell) => cell.contains(text),
        _ => false,
    })
}

async fn count(session: &mut dyn Session, sql: &str) -> i64 {
    match read_all(session, sql).await.as_slice() {
        [row] => integer(row),
        other => panic!("{sql}: expected one row, got {other:?}"),
    }
}

/// Runs one statement to the end, keeping the error.
async fn run(session: &mut dyn Session, sql: &str) -> qd_core::Result<()> {
    let mut execution = session.execute(sql).await?;
    let read = loop {
        match execution.next_batch(1_000).await {
            Ok(batch) if batch.is_empty() => break Ok(()),
            Ok(_) => {}
            Err(error) => break Err(error),
        }
    };
    let closed = execution.close().await;
    read.and(closed)
}

async fn assert_on(session: &mut dyn Session, cases: &ReadOnly, what: &str) {
    if let Some(probe) = &cases.probe {
        assert_eq!(read_probe(session, probe).await, probe.on, "{what}");
    }
}

async fn read_probe(session: &mut dyn Session, probe: &Probe) -> Value {
    let rows = read_all(session, &probe.sql).await;
    match rows.as_slice() {
        [row] if row.len() == 1 => row[0].clone(),
        other => panic!("the probe must return one value, got {other:?}"),
    }
}

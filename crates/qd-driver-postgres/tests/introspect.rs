//! What only PostgreSQL has: DDL built from the catalog, literals under both string settings,
//! checks not validated or not enforced, table sizes next to a locked table, and the 1,000-table
//! timings (`--ignored`).

mod common;

use std::time::{Duration, Instant};

use common::{DDL_RELATIONS, PostgresTarget, connect, database_code, int, run};
use qd_core::{DbKind, KeyKind, Value};
use qd_driver::conformance::meta::prepare;
use qd_driver::conformance::{Target, scale, wide};

#[tokio::test]
async fn ddl_matches_snapshots() {
    let target = PostgresTarget::from_env();
    prepare(&target).await;
    let introspector = target.driver().introspector();
    let mut session = connect().await;
    for name in DDL_RELATIONS {
        let text = common::ddl(introspector.as_ref(), session.as_mut(), name).await;
        let slug: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        insta::assert_snapshot!(format!("ddl_{slug}"), text, name);
    }
    session.close().await.unwrap();
}

/// The DDL of every fixture relation, run into a fresh namespace of the same name, builds
/// relations whose DDL reads back the same.
#[tokio::test]
async fn ddl_recreates_each_relation() {
    common::ddl_round_trip(&PostgresTarget::from_env()).await;
}

/// Each text comes back from the server unchanged, with `standard_conforming_strings` on (the
/// default) and off, where `\` in a plain literal is an escape.
#[tokio::test]
async fn literals_reach_the_server_intact() {
    let texts = [
        "",
        "it's",
        r"a\b",
        r"ends with \",
        r"\'; select 1; --",
        "two\nlines",
        "Říz káva 注文 🧾",
    ];
    let mut session = connect().await;
    for setting in ["on", "off"] {
        run(
            session.as_mut(),
            &format!("set standard_conforming_strings = {setting}"),
        )
        .await
        .unwrap();
        for text in texts {
            let sql = format!(
                "select {}::text",
                qd_sql::quote_literal(text, DbKind::Postgres)
            );
            let rows = run(session.as_mut(), &sql).await.expect(&sql).1;
            assert_eq!(
                rows,
                [vec![Value::Text(text.to_owned())]],
                "{setting}: {sql}"
            );
        }
    }
    session.close().await.unwrap();
}

/// A check added `NOT VALID` is enforced but not validated; from PostgreSQL 18 one added
/// `NOT ENFORCED` is neither. In a schema of its own, dropped afterwards.
#[tokio::test]
async fn checks_not_validated_or_not_enforced() {
    let ns = "qd_meta_checks";
    let mut session = connect().await;
    let major = int(
        session.as_mut(),
        "select current_setting('server_version_num')::int8",
    )
    .await
        / 10_000;
    let mut statements = vec![
        format!("drop schema if exists {ns} cascade"),
        format!("create schema {ns}"),
        format!("create table {ns}.t (n int, m int, constraint t_plain check (n > 0))"),
        format!("insert into {ns}.t values (500, -1)"),
        format!("alter table {ns}.t add constraint t_late check (n < 100) not valid"),
    ];
    let mut expected = vec![(Some("t_late"), Some(true), Some(false))];
    if major >= 18 {
        statements.push(format!(
            "alter table {ns}.t add constraint t_off check (m > 0) not enforced"
        ));
        expected.push((Some("t_off"), Some(false), Some(false)));
    }
    expected.push((Some("t_plain"), Some(true), Some(true)));
    for sql in &statements {
        run(session.as_mut(), sql).await.expect(sql);
    }
    let details = PostgresTarget::from_env()
        .driver()
        .introspector()
        .details(session.as_mut(), ns, "t")
        .await
        .unwrap()
        .expect("t exists");
    let marks: Vec<_> = details
        .keys
        .iter()
        .filter_map(|key| match &key.kind {
            KeyKind::Check {
                enforced,
                validated,
                ..
            } => Some((key.name.as_deref(), *enforced, *validated)),
            _ => None,
        })
        .collect();
    assert_eq!(marks, expected, "PostgreSQL {major}");
    run(session.as_mut(), &format!("drop schema {ns} cascade"))
        .await
        .unwrap();
    session.close().await.unwrap();
}

/// `cargo test -p qd-driver-postgres --test introspect -- --ignored --nocapture`. Builds
/// `qd_meta_scale` the first time (about a minute), then prints the timings.
#[tokio::test]
#[ignore = "1,000-table timings"]
async fn scale_timings() {
    scale::measure(&PostgresTarget::from_env()).await;
}

/// `cargo test --release -p qd-driver-postgres --test introspect wide -- --ignored --nocapture`:
/// the four reads of the Properties tab on a 101-column table with 21 foreign keys, and the
/// references of a table 300 others point at.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "wide table timings"]
async fn wide_timings() {
    wide::measure(&PostgresTarget::from_env()).await;
}

const LOCKS: &str = "qd_sizes_lock";

async fn lock_timeout(session: &mut dyn qd_driver::Session) -> Value {
    let (_, mut rows) = run(session, "show lock_timeout").await.unwrap();
    rows.pop().unwrap().pop().unwrap()
}

/// A table that another session holds under an exclusive lock, itself or through one of its
/// indexes, has no size and holds nothing up; the others have theirs.
#[tokio::test]
async fn sizes_leave_out_a_locked_table() {
    let mut setup = connect().await;
    for sql in [
        format!("drop schema if exists {LOCKS} cascade"),
        format!("create schema {LOCKS}"),
        format!("create table {LOCKS}.free (id int primary key)"),
        format!("create table {LOCKS}.held (id int primary key)"),
        format!("create table {LOCKS}.reindexed (id int primary key)"),
    ] {
        run(setup.as_mut(), &sql).await.unwrap();
    }
    let introspector = PostgresTarget::from_env().driver().introspector();
    let mut reader = connect().await;
    let before = lock_timeout(reader.as_mut()).await;
    let all = introspector
        .table_sizes(reader.as_mut(), LOCKS)
        .await
        .unwrap();
    assert_eq!(
        all.keys().map(String::as_str).collect::<Vec<_>>(),
        ["free", "held", "reindexed"]
    );

    for sql in [
        "begin".to_owned(),
        format!("lock table {LOCKS}.held in access exclusive mode"),
        format!("reindex index {LOCKS}.reindexed_pkey"),
    ] {
        run(setup.as_mut(), &sql).await.unwrap();
    }
    let started = Instant::now();
    let sizes = introspector
        .table_sizes(reader.as_mut(), LOCKS)
        .await
        .unwrap();
    let took = started.elapsed();
    assert_eq!(
        sizes.keys().map(String::as_str).collect::<Vec<_>>(),
        ["free"]
    );
    assert_eq!(sizes["free"], all["free"]);
    assert!(took < Duration::from_millis(500), "waited {took:?}");
    assert_eq!(lock_timeout(reader.as_mut()).await, before);

    run(setup.as_mut(), "rollback").await.unwrap();
    let after = introspector
        .table_sizes(reader.as_mut(), LOCKS)
        .await
        .unwrap();
    assert_eq!(after, all);
    reader.close().await.unwrap();
    setup.close().await.unwrap();
}

/// A lock the read cannot see coming (here on the index of a partition) makes it fail after the
/// lock timeout of one second, not after the timeout of the request, and leaves the session's own
/// lock timeout as it was.
#[tokio::test]
async fn sizes_give_up_on_a_lock_after_a_second() {
    let ns = "qd_sizes_lock_parted";
    let mut setup = connect().await;
    for sql in [
        format!("drop schema if exists {ns} cascade"),
        format!("create schema {ns}"),
        format!("create table {ns}.parted (id int primary key) partition by range (id)"),
        format!("create table {ns}.parted_1 partition of {ns}.parted for values from (0) to (10)"),
    ] {
        run(setup.as_mut(), &sql).await.unwrap();
    }
    let introspector = PostgresTarget::from_env().driver().introspector();
    let mut reader = connect().await;
    let before = lock_timeout(reader.as_mut()).await;
    let all = introspector.table_sizes(reader.as_mut(), ns).await.unwrap();
    assert_eq!(
        all.keys().map(String::as_str).collect::<Vec<_>>(),
        ["parted"]
    );

    run(setup.as_mut(), "begin").await.unwrap();
    run(setup.as_mut(), &format!("reindex index {ns}.parted_1_pkey"))
        .await
        .unwrap();
    let started = Instant::now();
    let error = introspector
        .table_sizes(reader.as_mut(), ns)
        .await
        .expect_err("the lock is not seen before the read");
    let took = started.elapsed();
    assert_eq!(database_code(&error), Some("55P03"), "{error}");
    assert!(
        took >= Duration::from_millis(900) && took < Duration::from_secs(3),
        "gave up after {took:?}"
    );
    assert_eq!(lock_timeout(reader.as_mut()).await, before);

    run(setup.as_mut(), "rollback").await.unwrap();
    let after = introspector.table_sizes(reader.as_mut(), ns).await.unwrap();
    assert_eq!(after, all);
    reader.close().await.unwrap();
    setup.close().await.unwrap();
}

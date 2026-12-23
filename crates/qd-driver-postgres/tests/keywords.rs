//! The keyword and reserved lists of `qd-sql` against PostgreSQL 18.

mod common;

use std::collections::BTreeSet;

use common::{ODD_NAMES, connect, quoting_differences, run};
use qd_core::{DbKind, Value};

#[tokio::test]
async fn the_keyword_list_matches_the_server() {
    let mut session = connect().await;
    let (_, rows) = run(
        session.as_mut(),
        "select upper(word) from pg_get_keywords()",
    )
    .await
    .unwrap();
    let live: BTreeSet<String> = rows
        .into_iter()
        .map(|row| match &row[..] {
            [Value::Text(word)] => word.clone(),
            other => panic!("expected one Text, got {other:?}"),
        })
        .collect();
    let ours: BTreeSet<String> = qd_sql::keywords(DbKind::Postgres)
        .iter()
        .map(|word| (*word).to_owned())
        .collect();
    assert!(
        live == ours,
        "update KEYWORDS in crates/qd-sql/src/keywords/postgres.rs; new: {:?}, gone: {:?}",
        live.difference(&ours).collect::<Vec<_>>(),
        ours.difference(&live).collect::<Vec<_>>()
    );
}

/// `quote_identifier` writes every keyword and odd name as the server's `quote_ident` does.
#[tokio::test]
async fn quoting_matches_quote_ident() {
    let mut session = connect().await;
    let differences = quoting_differences(session.as_mut(), &ODD_NAMES).await;
    assert!(
        differences.is_empty(),
        "update RESERVED in crates/qd-sql/src/keywords/postgres.rs; (name, server, ours): \
         {differences:?}"
    );
}

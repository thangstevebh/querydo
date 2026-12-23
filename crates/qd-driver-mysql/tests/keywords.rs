//! The keyword lists of `qd-sql` against MySQL 8.4 and MariaDB 11.8, each server with its own, and
//! the reserved list against both together.

mod common;

use std::collections::BTreeSet;

use common::{Server, exec, is_word, reserved_words, run};
use qd_core::{DbKind, Value};
use qd_driver::Outcome;
use qd_sql::Dialect;

fn dialect(server: Server) -> (Dialect, &'static str) {
    match server {
        Server::MySql => (Dialect::MySql, "mysql.rs"),
        Server::MariaDb => (Dialect::MariaDb, "mariadb.rs"),
        other => panic!("no keyword list for {}", other.name()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_servers_keyword_list_matches_it() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let (_, rows) = run(
            session.as_mut(),
            "select upper(word) from information_schema.keywords",
        )
        .await
        .unwrap();
        session.close().await.unwrap();
        let mut live = BTreeSet::new();
        for row in rows {
            match &row[..] {
                [Value::Text(word)] if is_word(word) => {
                    live.insert(word.clone());
                }
                [Value::Text(_)] => {}
                other => panic!("{}: expected one Text, got {other:?}", server.name()),
            }
        }
        let (dialect, file) = dialect(server);
        let ours: BTreeSet<String> = dialect
            .keywords()
            .iter()
            .map(|word| (*word).to_owned())
            .collect();
        assert!(
            live == ours,
            "{}: update KEYWORDS in crates/qd-sql/src/keywords/{file}; new: {:?}, gone: {:?}",
            server.name(),
            live.difference(&ours).collect::<Vec<_>>(),
            ours.difference(&live).collect::<Vec<_>>()
        );
    }
}

/// Reserved on MySQL 8.0 only, which the version matrix runs.
const MYSQL_80_ONLY: [&str; 2] = ["MASTER_BIND", "MASTER_SSL_VERIFY_SERVER_CERT"];

#[tokio::test(flavor = "multi_thread")]
async fn the_reserved_list_matches_the_servers() {
    let mut live = BTreeSet::new();
    for server in Server::ALL {
        let mut session = server.connect().await;
        live.extend(reserved_words(session.as_mut()).await);
        session.close().await.unwrap();
    }
    let ours: BTreeSet<String> = qd_sql::reserved(DbKind::MySql)
        .iter()
        .map(|word| (*word).to_owned())
        .collect();
    let new: Vec<_> = live.difference(&ours).collect();
    let gone: Vec<_> = ours
        .difference(&live)
        .filter(|word| !MYSQL_80_ONLY.contains(&word.as_str()))
        .collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "update RESERVED in crates/qd-sql/src/keywords/mysql.rs; new: {new:?}, gone: {gone:?}"
    );
}

const ODD_NAMES: [&str; 18] = [
    "Orders",
    "_x1",
    "x$",
    "1x",
    "1e3",
    "0x1f",
    "123",
    "$x",
    "é",
    "říz_káva",
    "名前",
    "with space",
    "say `hi`",
    "say \"hi\"",
    "it's",
    "a.b",
    "x-y",
    r"a\b",
];

/// Every keyword and odd name, quoted by `quote_identifier`, names a column that reads back as itself.
#[tokio::test(flavor = "multi_thread")]
async fn quoted_names_read_back_as_written() {
    let names: Vec<&str> = qd_sql::keywords(DbKind::MySql)
        .iter()
        .copied()
        .chain(ODD_NAMES)
        .collect();
    for server in Server::ALL {
        let mut session = server.connect().await;
        // InnoDB takes at most 1017 columns.
        for (index, chunk) in names.chunks(400).enumerate() {
            let columns: Vec<String> = chunk
                .iter()
                .map(|name| format!("{} int", qd_sql::quote_identifier(name, DbKind::MySql)))
                .collect();
            let table = format!("qd_quoted_{index}");
            exec(
                session.as_mut(),
                &format!("create temporary table {table} ({})", columns.join(", ")),
            )
            .await;
            let (outcome, _) = run(session.as_mut(), &format!("select * from {table}"))
                .await
                .unwrap();
            let Outcome::Rows { columns } = outcome else {
                panic!("{}: no columns", server.name());
            };
            let read: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
            assert_eq!(read, chunk, "{}", server.name());
            exec(session.as_mut(), &format!("drop temporary table {table}")).await;
        }
        session.close().await.unwrap();
    }
}

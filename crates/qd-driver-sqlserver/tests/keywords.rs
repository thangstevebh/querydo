//! The reserved list of `qd-sql` for SQL Server against the server, word by word: SQL Server keeps
//! no list of its own.

mod common;

use common::{Server, exec, refused, reserved_words_are_refused, run};
use qd_core::DbKind;
use qd_driver::Outcome;

#[tokio::test(flavor = "multi_thread")]
async fn every_reserved_word_is_refused_unquoted() {
    reserved_words_are_refused(Server::SqlServer2022).await;
}

/// Words that look like keywords but are not reserved: `quote_identifier` leaves them bare.
const NOT_RESERVED: [&str; 12] = [
    "name", "type", "date", "value", "level", "text", "status", "data", "go", "max", "year",
    "action",
];

#[tokio::test(flavor = "multi_thread")]
async fn near_keywords_need_no_quotes() {
    let mut session = Server::SqlServer2022.connect().await;
    for word in NOT_RESERVED {
        assert!(!qd_sql::is_reserved(word, DbKind::SqlServer), "{word}");
        assert_eq!(qd_sql::quote_identifier(word, DbKind::SqlServer), word);
        assert!(!refused(session.as_mut(), word).await, "{word}");
    }
    session.close().await.unwrap();
}

const ODD_NAMES: [&str; 20] = [
    "Orders",
    "_x1",
    "x$",
    "1x",
    "123",
    "$x",
    "@x",
    "#x",
    "é",
    "říz_káva",
    "名前",
    "with space",
    "say [hi]",
    "say ]hi[",
    "]]",
    "say \"hi\"",
    "it's",
    "a.b",
    "x-y",
    r"a\b",
];

/// Every reserved word and odd name, quoted by `quote_identifier`, names a column that reads
/// back as itself.
#[tokio::test(flavor = "multi_thread")]
async fn quoted_names_read_back_as_written() {
    let names: Vec<&str> = qd_sql::reserved(DbKind::SqlServer)
        .iter()
        .copied()
        .chain(ODD_NAMES)
        .collect();
    let mut session = Server::SqlServer2022.connect().await;
    let columns: Vec<String> = names
        .iter()
        .map(|name| format!("{} int", qd_sql::quote_identifier(name, DbKind::SqlServer)))
        .collect();
    exec(
        session.as_mut(),
        &format!("create table #qd_quoted ({})", columns.join(", ")),
    )
    .await;
    let (outcome, _) = run(session.as_mut(), "select * from #qd_quoted")
        .await
        .unwrap();
    let Outcome::Rows { columns } = outcome else {
        panic!("no columns");
    };
    let read: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(read, names);
    session.close().await.unwrap();
}

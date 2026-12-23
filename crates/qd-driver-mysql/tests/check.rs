//! `Session::check` on MySQL and MariaDB: `COM_STMT_PREPARE`, then `COM_STMT_CLOSE` at once. The
//! cases shared with every driver are in the conformance suite.

mod common;

use common::{Server, connect_with, parse, run};
use qd_core::{Checked, Value};
use qd_driver::Session;

/// A counter of `SHOW SESSION STATUS`.
async fn status(session: &mut dyn Session, name: &str) -> i64 {
    let sql = format!("show session status like '{name}'");
    let (_, rows) = run(session, &sql).await.expect(&sql);
    match rows.as_slice() {
        [row] => match &row[1] {
            Value::Text(text) => text.parse().expect(text),
            other => panic!("{name}: {other:?}"),
        },
        other => panic!("{name}: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_checked_statement_is_closed() {
    for server in Server::ALL {
        let name = server.name();
        let mut session = server.connect().await;
        let prepared = status(session.as_mut(), "Com_stmt_prepare").await;
        let closed = status(session.as_mut(), "Com_stmt_close").await;
        for sql in ["select 1", "select 2", "selec 3", "select nope from dual"] {
            session.check(sql).await.expect(sql);
        }
        assert_eq!(
            status(session.as_mut(), "Com_stmt_prepare").await - prepared,
            4,
            "{name}: one prepare per check"
        );
        assert_eq!(
            status(session.as_mut(), "Com_stmt_close").await - closed,
            2,
            "{name}: the two statements prepared are closed; the two refused never opened"
        );
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_session_refuses_a_write_as_it_reads_it() {
    for server in Server::ALL {
        let (mut config, secret) = parse(&server.url());
        config.read_only = true;
        let mut session = connect_with(&config, secret.as_ref()).await;
        let checked = session
            .check("insert into qd_nope_table values (1)")
            .await
            .unwrap();
        match checked {
            Checked::Problem {
                error,
                missing_name: false,
            } => assert_eq!(error.code.as_deref(), Some("1792"), "{}", server.name()),
            other => panic!("{}: {other:?}", server.name()),
        }
        assert_eq!(
            session.check("select 1").await.unwrap(),
            Checked::Fine,
            "{}",
            server.name()
        );
        session.close().await.unwrap();
    }
}

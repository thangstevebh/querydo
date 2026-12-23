//! A server that holds as many prepared statements as it allows (1461) still runs the statement,
//! over the text protocol, and checks nothing. Alone in its file: the limit is the server's, and
//! the tests of one file run at the same time.

mod common;

use common::{Server, exec, run};
use qd_core::{Checked, Unchecked, Value};

#[tokio::test(flavor = "multi_thread")]
async fn no_room_for_a_prepared_statement_reads_over_text() {
    for server in Server::ALL {
        let mut root = server.connect_root().await;
        let (_, before) = run(root.as_mut(), "select @@global.max_prepared_stmt_count")
            .await
            .unwrap();
        exec(root.as_mut(), "set global max_prepared_stmt_count = 0").await;
        let mut session = server.connect().await;
        let read = run(session.as_mut(), "select cast(16777216 as float)").await;
        let checked = session.check("select 1").await;
        let restore = format!(
            "set global max_prepared_stmt_count = {}",
            match &before[0][0] {
                Value::UInt(n) => n.to_string(),
                Value::Int(n) => n.to_string(),
                other => panic!("{other:?}"),
            }
        );
        exec(root.as_mut(), &restore).await;
        assert_eq!(
            read.unwrap().1,
            vec![vec![Value::Float32(16_777_200.0)]],
            "{}",
            server.name()
        );
        assert_eq!(
            checked.unwrap(),
            Checked::Unchecked(Unchecked::Failed),
            "{}",
            server.name()
        );
        session.close().await.unwrap();
        root.close().await.unwrap();
    }
}

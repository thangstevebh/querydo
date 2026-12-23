//! Result sets of an `EXEC`, batches split by `GO` and the refused `GO n` through the engine,
//! against SQL Server 2022 of `docker/compose.yml`.

mod common;

use common::int;
use common::meta::{Server, Target};
use qd_core::Error;
use qd_engine::{OnError, Run, RunState, RunStatus, SessionHandle};

async fn open() -> SessionHandle {
    Target::new(Server::SqlServer2022, "sqlserver")
        .admin()
        .await
}

/// 10,000 rows: digit tables crossed with each other.
const TEN_THOUSAND: &str = "select a.d * 1000 + b.d * 100 + c.d * 10 + e.d as n \
    from (values (0), (1), (2), (3), (4), (5), (6), (7), (8), (9)) a (d) \
    cross join (values (0), (1), (2), (3), (4), (5), (6), (7), (8), (9)) b (d) \
    cross join (values (0), (1), (2), (3), (4), (5), (6), (7), (8), (9)) c (d) \
    cross join (values (0), (1), (2), (3), (4), (5), (6), (7), (8), (9)) e (d)";

/// A procedure returning three result sets of 2, 10,000 and 1 rows; dropped when dropped.
struct Procedure {
    name: String,
    session: SessionHandle,
}

impl Procedure {
    async fn create(session: &SessionHandle, test: &str, body: &str) -> Self {
        let name = format!("dbo.qd_engine_{test}_{}", std::process::id());
        done(session, &format!("drop procedure if exists {name}")).await;
        done(
            session,
            &format!("create procedure {name} as begin set nocount on; {body} end"),
        )
        .await;
        Self {
            name,
            session: session.clone(),
        }
    }

    async fn three_sets(session: &SessionHandle, test: &str) -> Self {
        let body = format!("select 1 as a union all select 2; {TEN_THOUSAND}; select 'x' as b;");
        Self::create(session, test, &body).await
    }

    fn exec(&self) -> String {
        format!("exec {}", self.name)
    }

    async fn drop(self) {
        done(&self.session, &format!("drop procedure {}", self.name)).await;
    }
}

async fn done(session: &SessionHandle, sql: &str) -> RunStatus {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}: {status:?}");
    status
}

fn column_names(run: &Run) -> Vec<String> {
    run.buffer()
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect()
}

/// Each set: its number, its columns, the rows read and how it ended.
async fn every_set(mut run: Run) -> Vec<(usize, Vec<String>, usize, RunState)> {
    let mut seen = Vec::new();
    loop {
        run.load_all();
        let status = run.finished().await;
        seen.push((
            run.set_number(),
            column_names(&run),
            status.loaded,
            status.state,
        ));
        match run.next_set().await {
            Some(next) => run = next,
            None => return seen,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_set_of_an_exec() {
    let session = open().await;
    let procedure = Procedure::three_sets(&session, "every_set").await;
    let run = session.run(&procedure.exec()).await.unwrap();
    assert_eq!(
        every_set(run).await,
        [
            (1, vec!["a".to_owned()], 2, RunState::Done),
            (2, vec!["n".to_owned()], 10_000, RunState::Done),
            (3, vec!["b".to_owned()], 1, RunState::Done),
        ]
    );
    assert_eq!(done(&session, "select 7").await.loaded, 1);
    procedure.drop().await;
    session.close().await.unwrap();
}

/// The server sends the columns of a failing `SELECT` before its error: that set ends failed
/// and is the last one. A statement's error does not stop the batch, so the server runs the
/// rest of the procedure; the driver reads its sets away unseen.
#[tokio::test(flavor = "multi_thread")]
async fn a_procedure_that_fails_after_a_select() {
    let session = open().await;
    done(&session, "drop table if exists dbo.qd_engine_after").await;
    done(&session, "create table dbo.qd_engine_after (n int)").await;
    let procedure = Procedure::create(
        &session,
        "fails",
        "select 1 as a; select 1 / 0 as b; insert into dbo.qd_engine_after values (3); \
         select 3 as c;",
    )
    .await;
    let run = session.run(&procedure.exec()).await.unwrap();
    let seen = every_set(run).await;
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0], (1, vec!["a".to_owned()], 1, RunState::Done));
    let (number, columns, loaded, RunState::Failed(Error::Database(error))) = &seen[1] else {
        panic!("{seen:?}");
    };
    assert_eq!(
        (*number, columns.as_slice(), *loaded),
        (2, ["b".to_owned()].as_slice(), 0)
    );
    assert_eq!(error.code.as_deref(), Some("8134"), "divide by zero");
    assert_eq!(
        int(&session, "select count(*) from dbo.qd_engine_after").await,
        1,
        "the server ran on"
    );
    procedure.drop().await;
    done(&session, "drop table dbo.qd_engine_after").await;
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_gives_every_set_then_the_next_batch() {
    let session = open().await;
    let procedure = Procedure::three_sets(&session, "script").await;
    let text = format!("{}\nGO\nselect 9 as z\ngo", procedure.exec());
    let mut script = session.script(&text, OnError::Stop);
    let mut seen = Vec::new();
    while let Some(run) = script.next().await {
        let mut run = run.unwrap();
        run.load_all();
        let status = run.finished().await;
        assert_eq!(status.state, RunState::Done);
        seen.push((script.started(), run.set_number(), status.loaded));
    }
    assert_eq!(seen, [(1, 1, 2), (1, 2, 10_000), (1, 3, 1), (2, 1, 1)]);
    procedure.drop().await;
    session.close().await.unwrap();
}

/// `GO 2` would insert twice: nothing of the text reaches the server.
#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_batch_runs_nothing() {
    let session = open().await;
    done(&session, "drop table if exists dbo.qd_engine_go").await;
    done(&session, "create table dbo.qd_engine_go (n int)").await;
    let text = "insert into dbo.qd_engine_go values (1)\nGO\n\
                insert into dbo.qd_engine_go values (2)\nGO 2";
    let Err(Error::Unsupported(message)) = session.run(text).await else {
        panic!("expected the refusal");
    };
    assert!(
        message.starts_with("`GO 2` on line 4 repeats a batch"),
        "{message}"
    );
    let mut script = session.script(text, OnError::Continue);
    assert!(matches!(
        script.next().await,
        Some(Err(Error::Unsupported(_)))
    ));
    assert!(script.next().await.is_none());
    assert_eq!(
        int(&session, "select count(*) from dbo.qd_engine_go").await,
        0
    );
    done(&session, "drop table dbo.qd_engine_go").await;
    session.close().await.unwrap();
}

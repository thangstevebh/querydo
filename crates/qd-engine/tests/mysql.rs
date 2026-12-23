//! Result sets of a `CALL` through the engine, against MySQL 8.4 and MariaDB 11.8 of
//! `docker/compose.yml`.

use std::env;

use qd_core::ConnectionConfig;
use qd_engine::{
    CloseReason, Engine, OnError, Run, RunState, RunStatus, Secrets, SessionHandle, Settings,
};

#[derive(Debug, Clone, Copy)]
enum Server {
    MySql,
    MariaDb,
}

const SERVERS: [Server; 2] = [Server::MySql, Server::MariaDb];

impl Server {
    /// Test-only defaults of `docker/compose.yml`.
    fn url(self) -> String {
        let (var, port) = match self {
            Self::MySql => ("QD_TEST_MYSQL_URL", 53306),
            Self::MariaDb => ("QD_TEST_MARIADB_URL", 53307),
        };
        env::var(var).unwrap_or_else(|_| format!("mysql://qd:qd_test@127.0.0.1:{port}/qd_test"))
    }

    async fn open(self) -> SessionHandle {
        let (config, secret) = ConnectionConfig::from_url(&self.url()).expect("a test URL");
        let engine = Engine::with_default_drivers(Settings::default());
        engine
            .open(
                &config,
                &Secrets::database(secret.clone()),
                engine.session_options(),
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "cannot reach the test {self:?} ({error}); start it with \
                     `docker compose -f docker/compose.yml up -d --wait`"
                )
            })
    }
}

/// 10,000 rows: digit tables crossed with each other.
const TEN_THOUSAND: &str = "select a.d * 1000 + b.d * 100 + c.d * 10 + e.d as n \
    from (select 0 d union all select 1 union all select 2 union all select 3 union all \
          select 4 union all select 5 union all select 6 union all select 7 union all \
          select 8 union all select 9) a \
    cross join (select 0 d union all select 1 union all select 2 union all select 3 union all \
          select 4 union all select 5 union all select 6 union all select 7 union all \
          select 8 union all select 9) b \
    cross join (select 0 d union all select 1 union all select 2 union all select 3 union all \
          select 4 union all select 5 union all select 6 union all select 7 union all \
          select 8 union all select 9) c \
    cross join (select 0 d union all select 1 union all select 2 union all select 3 union all \
          select 4 union all select 5 union all select 6 union all select 7 union all \
          select 8 union all select 9) e";

/// A procedure returning three result sets of 2, 10,000 and 1 rows; dropped when dropped.
struct Procedure {
    name: String,
    session: SessionHandle,
}

impl Procedure {
    async fn create(session: &SessionHandle, test: &str) -> Self {
        let name = format!("qd_engine_{test}_{}", std::process::id());
        done(session, &format!("drop procedure if exists {name}")).await;
        done(
            session,
            &format!(
                "create procedure {name}() begin \
                 select 1 as a union all select 2; {TEN_THOUSAND}; select 'x' as b; end"
            ),
        )
        .await;
        Self {
            name,
            session: session.clone(),
        }
    }

    fn call(&self) -> String {
        format!("call {}()", self.name)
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

#[tokio::test(flavor = "multi_thread")]
async fn every_set_of_a_call() {
    for server in SERVERS {
        let session = server.open().await;
        let procedure = Procedure::create(&session, "every_set").await;
        let mut run = session.run(&procedure.call()).await.unwrap();
        let mut seen = Vec::new();
        loop {
            run.load_all();
            let status = run.finished().await;
            assert_eq!(status.state, RunState::Done, "{server:?}");
            seen.push((run.set_number(), column_names(&run), status.loaded));
            match run.next_set().await {
                Some(next) => run = next,
                None => break,
            }
        }
        assert_eq!(
            seen,
            [
                (1, vec!["a".to_owned()], 2),
                (2, vec!["n".to_owned()], 10_000),
                (3, vec!["b".to_owned()], 1),
            ],
            "{server:?}"
        );
        assert!(!run.status().borrow().more_sets, "{server:?}");
        assert_eq!(done(&session, "select 7").await.loaded, 1, "{server:?}");
        procedure.drop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partly_read_set_is_read_away_to_reach_the_next() {
    for server in SERVERS {
        let session = server.open().await;
        let procedure = Procedure::create(&session, "partly_read").await;
        let mut first = session.run(&procedure.call()).await.unwrap();
        assert!(first.finished().await.more_sets, "{server:?}");
        let mut second = first.next_set().await.unwrap();
        let status = second
            .status()
            .wait_for(|status| status.state == RunState::Reading)
            .await
            .unwrap()
            .clone();
        assert!(status.more_sets, "{server:?}: a CALL may have more");
        let mut third = second.next_set().await.unwrap();
        let status = second.finished().await;
        assert_eq!(
            status.state,
            RunState::Closed(CloseReason::NextResultSet),
            "{server:?}"
        );
        assert_eq!(status.loaded, 200, "{server:?}");
        assert_eq!(third.finished().await.loaded, 1, "{server:?}");
        assert_eq!(column_names(&third), ["b"], "{server:?}");
        assert!(third.next_set().await.is_none(), "{server:?}");
        procedure.drop().await;
    }
}

/// A `SELECT` cannot have a second set: its open result is not read away to find out.
#[tokio::test(flavor = "multi_thread")]
async fn a_select_keeps_its_result_open() {
    for server in SERVERS {
        let session = server.open().await;
        let run = session.run(TEN_THOUSAND).await.unwrap();
        let status = run
            .status()
            .wait_for(|status| status.state == RunState::Reading)
            .await
            .unwrap()
            .clone();
        assert!(!status.more_sets, "{server:?}");
        assert!(run.next_set().await.is_none(), "{server:?}");
        assert_eq!(run.status().borrow().state, RunState::Reading, "{server:?}");
        assert_eq!(done(&session, "select 1").await.loaded, 1, "{server:?}");
        assert_eq!(
            run.status().borrow().state,
            RunState::Closed(CloseReason::NextStatement),
            "{server:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_gives_every_set_then_the_next_statement() {
    for server in SERVERS {
        let session = server.open().await;
        let procedure = Procedure::create(&session, "script").await;
        let text = format!("{};\nselect 9 as z", procedure.call());
        let mut script = session.script(&text, OnError::Stop);
        let mut seen = Vec::new();
        while let Some(run) = script.next().await {
            let mut run = run.unwrap();
            run.load_all();
            let status = run.finished().await;
            assert_eq!(status.state, RunState::Done, "{server:?}");
            seen.push((script.started(), run.set_number(), status.loaded));
        }
        assert_eq!(
            seen,
            [(1, 1, 2), (1, 2, 10_000), (1, 3, 1), (2, 1, 1)],
            "{server:?}"
        );
        procedure.drop().await;
    }
}

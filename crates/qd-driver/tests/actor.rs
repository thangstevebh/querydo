//! The engine's planned use of the trait: an actor task owns the session, keeps the `Execution`
//! across `FetchMore` messages, and a cancel goes around it.

use std::time::{Duration, Instant};

use qd_core::{ConnectionConfig, DbKind, Error, Result, Row, Value};
use qd_driver::testing::FakeDriver;
use qd_driver::{Driver, Session};
use tokio::sync::{mpsc, oneshot};

enum Command {
    Execute(String, oneshot::Sender<Result<Vec<Row>>>),
    FetchMore(oneshot::Sender<Result<Vec<Row>>>),
    Close(oneshot::Sender<Result<()>>),
}

const BATCH: usize = 2;

async fn actor(mut session: Box<dyn Session>, mut commands: mpsc::Receiver<Command>) {
    while let Some(command) = commands.recv().await {
        let Command::Execute(sql, reply) = command else {
            continue;
        };
        let mut execution = match session.execute(&sql).await {
            Ok(execution) => execution,
            Err(error) => {
                let _ = reply.send(Err(error));
                continue;
            }
        };
        let _ = reply.send(execution.next_batch(BATCH).await);
        while let Some(command) = commands.recv().await {
            match command {
                Command::FetchMore(reply) => {
                    let _ = reply.send(execution.next_batch(BATCH).await);
                }
                Command::Close(reply) => {
                    let _ = reply.send(execution.close().await);
                    break;
                }
                Command::Execute(_, reply) => {
                    let _ = reply.send(Err(Error::Unsupported(
                        "close the running statement first".into(),
                    )));
                }
            }
        }
    }
}

fn ints(rows: Vec<Row>) -> Vec<i64> {
    rows.into_iter()
        .map(|row| match row.as_slice() {
            [Value::Int(n)] => *n,
            other => panic!("expected one Int, got {other:?}"),
        })
        .collect()
}

async fn ask<T>(
    commands: &mpsc::Sender<Command>,
    make: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> T {
    let (reply, answer) = oneshot::channel();
    commands.send(make(reply)).await.unwrap();
    answer.await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn execution_lives_across_fetch_more_in_a_spawned_actor() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let session = driver
        .connect(&ConnectionConfig::new(DbKind::Postgres), None)
        .await
        .unwrap();
    let canceller = session.canceller();
    let (commands, inbox) = mpsc::channel(8);
    let actor = tokio::spawn(actor(session, inbox));

    let first = ask(&commands, |reply| Command::Execute("rows 5".into(), reply)).await;
    assert_eq!(ints(first.unwrap()), [1, 2]);
    assert_eq!(
        ints(ask(&commands, Command::FetchMore).await.unwrap()),
        [3, 4]
    );
    assert_eq!(ints(ask(&commands, Command::FetchMore).await.unwrap()), [5]);
    assert!(ask(&commands, Command::FetchMore).await.unwrap().is_empty());
    ask(&commands, Command::Close).await.unwrap();

    let started = Instant::now();
    let pending = {
        let commands = commands.clone();
        tokio::spawn(async move {
            ask(&commands, |reply| {
                Command::Execute("sleep 30000".into(), reply)
            })
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    canceller.cancel().await.unwrap();
    assert!(matches!(pending.await.unwrap(), Err(Error::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(1));
    ask(&commands, Command::Close).await.unwrap();

    let next = ask(&commands, |reply| Command::Execute("rows 1".into(), reply)).await;
    assert_eq!(ints(next.unwrap()), [1]);
    ask(&commands, Command::Close).await.unwrap();

    drop(commands);
    actor.await.unwrap();
    assert_eq!(driver.server().open_sessions(), 0);
}

//! The engine against PostgreSQL 18 of `docker/compose.yml`.

mod common;

use std::time::{Duration, Instant};

use qd_core::Value;
use qd_engine::{CloseReason, RunState};

#[tokio::test]
async fn scrolls_then_loads_everything() {
    let session = common::open(None).await;
    let mut run = session
        .run("select n from generate_series(1, 25000) n")
        .await
        .unwrap();
    let status = run
        .status()
        .wait_for(|status| status.state == RunState::Reading)
        .await
        .unwrap()
        .clone();
    assert_eq!(status.loaded, 200);

    run.want_rows(1_000);
    run.status()
        .wait_for(|status| status.loaded >= 1_000)
        .await
        .unwrap();
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert_eq!(status.loaded, 25_000);
    let rows = run.buffer().rows(0..25_000);
    assert!(
        rows.iter()
            .zip(1..)
            .all(|(row, n)| row[..] == [Value::Int(n)])
    );
}

#[tokio::test]
async fn cancel_stops_a_running_statement() {
    let session = common::open(None).await;
    let mut run = session
        .run("select pg_sleep(30) /* qd-engine cancel test */")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = Instant::now();
    session.cancel().await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Cancelled);
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(common::int(&session, "select 1::int8").await, 1);
}

#[tokio::test]
async fn cancel_during_a_read_drops_the_late_rows() {
    let session = common::open(None).await;
    let mut run = session
        .run("select n, pg_sleep(0.001) from generate_series(1, 100000) n")
        .await
        .unwrap();
    run.status()
        .wait_for(|status| status.state == RunState::Reading)
        .await
        .unwrap();
    run.load_all();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = Instant::now();
    session.cancel().await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Cancelled);
    assert_eq!(status.loaded, 200);
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(common::int(&session, "select 2::int8").await, 2);
}

#[tokio::test]
async fn idle_limit_closes_the_result_on_the_server() {
    const OPEN: &str = "select count(*) from pg_stat_activity \
        where query like '%qd-engine idle test%' and state <> 'idle' and pid <> pg_backend_pid()";
    let session = common::open(Some(Duration::from_secs(1))).await;
    let watcher = common::open(None).await;
    let mut run = session
        .run("select n from generate_series(1, 100000) n /* qd-engine idle test */")
        .await
        .unwrap();
    run.status()
        .wait_for(|status| status.state == RunState::Reading)
        .await
        .unwrap();
    assert_eq!(common::int(&watcher, OPEN).await, 1);

    let status = run.finished().await;
    assert_eq!(status.state, RunState::Closed(CloseReason::IdleTimeout));
    assert_eq!(status.loaded, 200);
    assert_eq!(common::int(&watcher, OPEN).await, 0);
    assert_eq!(common::int(&session, "select 3::int8").await, 3);
}

/// On a real server and clock, the time of a result leaves out the wait for the grid.
#[tokio::test]
async fn elapsed_leaves_out_the_wait_for_more_rows() {
    let session = common::open(None).await;
    let run = session
        .run("select n from generate_series(1, 25000) n")
        .await
        .unwrap();
    let first = run
        .status()
        .wait_for(|status| status.state == RunState::Reading)
        .await
        .unwrap()
        .clone();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    run.want_rows(1_000);
    let more = run
        .status()
        .wait_for(|status| status.loaded == 1_200)
        .await
        .unwrap()
        .clone();
    assert!(more.elapsed >= first.elapsed, "{first:?} {more:?}");
    assert!(more.elapsed < Duration::from_millis(1_000), "{more:?}");
    run.close().await.unwrap();
}

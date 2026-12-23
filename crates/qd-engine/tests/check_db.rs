//! [`Metadata::check`] against PostgreSQL 18 of `docker/compose.yml`: a check the server makes wait
//! is cancelled at the limit, and a tab's temporary table stops the check from reporting names.

mod common;

use std::time::{Duration, Instant};

use common::meta::{Server, Target, exec};
use qd_core::{Checked, Unchecked};
use qd_engine::{CHECK_TIMEOUT, Engine, Metadata, Secrets, Settings};

async fn connected(engine: &Engine, target: &Target) -> Metadata {
    let (config, secret) = target.config(false);
    let metadata = engine.metadata(&config);
    metadata.connect(&Secrets::database(secret)).await.unwrap();
    metadata
}

/// Parse takes a lock on the table it names, so it waits for a session that holds the table
/// locked.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_kept_waiting_is_cancelled_and_the_connection_stays() {
    let target = Target::new(Server::Postgres, "check-lock");
    let admin = target.admin().await;
    exec(&admin, "drop table if exists qd_check_lock").await;
    exec(&admin, "create table qd_check_lock (n int)").await;
    let engine = Engine::with_default_drivers(Settings::default());
    let metadata = connected(&engine, &target).await;

    exec(&admin, "begin").await;
    exec(&admin, "lock table qd_check_lock in access exclusive mode").await;
    let started = Instant::now();
    let checked = metadata.check(1, "select n from qd_check_lock", true).await;
    let took = started.elapsed();
    admin.rollback().await.unwrap();

    assert_eq!(checked, Checked::Unchecked(Unchecked::TimedOut));
    assert!(
        took >= CHECK_TIMEOUT && took < CHECK_TIMEOUT + Duration::from_secs(1),
        "{took:?}"
    );
    assert!(metadata.is_connected());
    assert_eq!(
        metadata.check(1, "select n from qd_check_lock", true).await,
        Checked::Fine
    );
    assert!(!metadata.namespaces().await.unwrap().is_empty());
    exec(&admin, "drop table qd_check_lock").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tabs_temporary_table_is_not_a_missing_name() {
    let target = Target::new(Server::Postgres, "check-temp");
    let (config, secret) = target.config(false);
    let engine = Engine::with_default_drivers(Settings::default());
    let metadata = connected(&engine, &target).await;
    let tab = engine
        .open(
            &config,
            &Secrets::database(secret.clone()),
            engine.session_options(),
        )
        .await
        .unwrap();
    let sql = "select n from qd_check_tab_temp";
    assert!(matches!(
        metadata.check(1, sql, tab.check_names()).await,
        Checked::Problem {
            missing_name: true,
            ..
        }
    ));
    exec(&tab, "create temp table qd_check_tab_temp (n int)").await;
    assert!(!tab.check_names());
    assert_eq!(
        metadata.check(1, sql, tab.check_names()).await,
        Checked::Fine
    );
    assert!(matches!(
        metadata
            .check(1, "selec n from qd_check_tab_temp", tab.check_names())
            .await,
        Checked::Problem {
            missing_name: false,
            ..
        }
    ));
}

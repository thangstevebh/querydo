//! A cancel that comes as soon as a statement runs, on SQLite: its statement reaches the thread of
//! the session within microseconds, so a cancel can come before, between and after the steps.

use std::time::Duration;

use qd_core::ConnectionConfig;
use qd_engine::{Engine, RunState, Secrets, Settings};

const ENDLESS: &str =
    "with recursive c(x) as (select 1 union all select x + 1 from c) select count(*) from c";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_as_soon_as_the_statement_runs_is_not_lost() {
    let file = std::env::temp_dir().join(format!("qd-engine-cancel-{}.sqlite", std::process::id()));
    std::fs::write(&file, "").unwrap();
    let url = format!("sqlite://{}", file.display());
    let (config, _) = ConnectionConfig::from_url(&url).unwrap();
    let engine = Engine::with_default_drivers(Settings::default());
    let options = engine.session_options();
    let secrets = Secrets::database(None);
    let session = engine.open(&config, &secrets, options).await.unwrap();
    for attempt in 0..3_000 {
        let mut run = session.run(ENDLESS).await.unwrap();
        let status = run.status();
        // A task that sleeps wakes too late to come in between.
        while status.borrow().state == RunState::Queued {
            std::hint::spin_loop();
        }
        session.cancel().await.unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(5), run.finished()).await;
        let ended = ended.unwrap_or_else(|_| panic!("attempt {attempt} runs on"));
        assert_eq!(ended.state, RunState::Cancelled);
    }
    session.close().await.unwrap();
    std::fs::remove_file(&file).unwrap();
}

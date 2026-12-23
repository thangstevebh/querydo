//! Qdrant read through the engine: one [`PointsHandle`] per connection, reads filling a [`Run`] as
//! a statement's rows do, the next request closing the read before it, export and cancel; against
//! the Qdrant 1.20 of `docker/compose.yml`, directly and through the SSH server.

#[path = "common/qdrant.rs"]
mod setup;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qd_core::{
    Column, Condition, ConnectionConfig, Database, DbKind, Error, FilterKey, FilterOp, FormFilter,
    IndexKind, PointFilter, PointId, PointOrder, PointQuery, Range, Row, SshAuth, Value, ValueKind,
};
use qd_engine::{
    CloseReason, Engine, ExportError, PointsHandle, RowSink, Run, RunState, RunStatus, Secrets,
    Settings,
};
use qd_tunnel::testing::{self, TempDir};
use secrecy::SecretString;
use setup::{NAME, POINTS, ensure, settings};
use tokio::sync::{Notify, OnceCell};

async fn open(engine: &Engine) -> PointsHandle {
    let (config, secrets) = settings();
    engine
        .open_points(&config, &secrets)
        .await
        .unwrap_or_else(|error| panic!("{error}; start Qdrant with docker compose"))
}

/// A handle on the collection the tests read, made once per run.
async fn ready() -> (Engine, PointsHandle) {
    static MADE: OnceCell<()> = OnceCell::const_new();
    let engine = Engine::with_default_drivers(Settings::default());
    let handle = open(&engine).await;
    MADE.get_or_init(|| ensure(&handle)).await;
    (engine, handle)
}

fn under(n: u64) -> PointFilter {
    PointFilter::Form(FormFilter {
        any: false,
        conditions: vec![Condition {
            key: FilterKey::Payload {
                path: vec!["n".into()],
                kind: ValueKind::Integer,
            },
            op: FilterOp::Range(Range {
                lt: Some(n.to_string()),
                ..Range::default()
            }),
        }],
    })
}

/// Waits for `rows` loaded or a final state.
async fn loaded(run: &Run, rows: usize) -> RunStatus {
    let mut status = run.status();
    tokio::time::timeout(
        Duration::from_secs(20),
        status.wait_for(|status| status.loaded >= rows || status.state.is_final()),
    )
    .await
    .expect("the read did not load the rows in time")
    .unwrap()
    .clone()
}

async fn finished(run: &mut Run) -> RunStatus {
    tokio::time::timeout(Duration::from_secs(20), run.finished())
        .await
        .expect("the read did not end in time")
}

fn ids(run: &Run) -> Vec<u64> {
    let rows = run.buffer().rows(0..run.buffer().len());
    rows.iter()
        .map(|row| match &row[0] {
            Value::UInt(id) => *id,
            other => panic!("an id is {other:?}"),
        })
        .collect()
}

#[derive(Default)]
struct Collect {
    columns: Vec<Column>,
    rows: Vec<Row>,
    finished: bool,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Collect>>);

impl RowSink for Shared {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.0.lock().unwrap().columns = columns.to_vec();
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        self.0.lock().unwrap().rows.extend_from_slice(rows);
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        self.0.lock().unwrap().finished = true;
        Ok(())
    }
}

#[tokio::test]
async fn the_default_engine_reads_qdrant_and_an_engine_without_the_driver_does_not() {
    let (config, secrets) = settings();
    let engine = Engine::with_default_drivers(Settings::default());
    assert!(engine.has_driver(Database::Qdrant));

    let bare = Engine::new(Vec::new(), Settings::default());
    assert!(!bare.has_driver(Database::Qdrant));
    let none = bare.open_points(&config, &secrets).await.err().unwrap();
    assert_eq!(none.to_string(), "not supported: no driver for Qdrant");

    let postgres = ConnectionConfig::new(DbKind::Postgres);
    for refused in [
        engine.open_points(&postgres, &secrets).await.err(),
        engine.open_points_alone(&postgres, &secrets).await.err(),
    ] {
        let refused = refused.unwrap();
        assert!(matches!(refused, Error::Unsupported(_)), "{refused:?}");
        assert_eq!(
            refused.to_string(),
            "not supported: PostgreSQL is read with SQL, not as points"
        );
    }
}

#[tokio::test]
async fn a_handle_answers_about_the_server_and_its_collections() {
    let (_engine, handle) = ready().await;
    let server = handle.server();
    assert_eq!(server.product, "Qdrant");
    assert!(server.version.starts_with("1.20."), "{}", server.version);
    assert!(server.tls.as_ref().unwrap().verified);

    assert!(handle.collections().await.unwrap().contains(&NAME.into()));
    let info = handle.collection(NAME).await.unwrap();
    assert_eq!(info.points, Some(POINTS));
    assert_eq!(info.index("n").unwrap().kind, IndexKind::Integer);
    assert_eq!(handle.count(NAME, None).await.unwrap(), POINTS);
    assert_eq!(handle.count(NAME, Some(under(101))).await.unwrap(), 100);

    let seven = handle
        .point(NAME, PointId::Number(7), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seven.id, PointId::Number(7));
    assert_eq!(seven.keys, 2);
    assert!(seven.payload.contains("point 7 word7"), "{}", seven.payload);
    assert_eq!(seven.vectors.len(), 1);
    let bare = handle
        .point(NAME, PointId::Number(7), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((&bare.payload, bare.keys), (&seven.payload, 2));
    assert!(bare.vectors.is_empty());
    assert_eq!(
        handle.point(NAME, PointId::Number(99_999), true).await,
        Ok(None)
    );
    assert_eq!(
        handle.point(NAME, PointId::Number(99_999), false).await,
        Ok(None)
    );

    let missing = handle.collection("qd_nope").await.err().unwrap();
    assert!(
        missing
            .to_string()
            .contains("Collection `qd_nope` doesn't exist"),
        "{missing}"
    );
    assert_eq!(
        handle.collections().await.map(|names| names.is_empty()),
        Ok(false),
        "an answer with an error leaves the handle working"
    );
}

#[tokio::test]
async fn a_read_fills_the_run_as_the_grid_asks() {
    let (engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();
    let mut run = handle.read(info, PointQuery::default());

    let first = loaded(&run, 200).await;
    assert_eq!(first.state, RunState::Reading);
    assert_eq!(first.loaded, 200, "the first batch of Settings");
    let columns: Vec<_> = run
        .buffer()
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect();
    assert_eq!(columns, ["id", "n", "name", "setup", "other keys"]);
    assert!(handle.memory_used() > 0);
    assert!(engine.memory_used() >= handle.memory_used());

    run.want_rows(700);
    let more = loaded(&run, 700).await;
    assert_eq!(more.state, RunState::Reading);
    assert!(more.loaded < POINTS as usize, "{}", more.loaded);

    run.load_all();
    let done = finished(&mut run).await;
    assert_eq!(done.state, RunState::Done);
    assert_eq!(done.loaded, POINTS as usize);
    assert!(!done.more_sets);
    assert_eq!(ids(&run), (1..=POINTS).collect::<Vec<_>>());
    assert!(run.next_set().await.is_none());
}

#[tokio::test]
async fn the_next_request_closes_the_read_before_it_and_keeps_its_rows() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();
    let mut run = handle.read(info.clone(), PointQuery::default());
    loaded(&run, 200).await;

    assert_eq!(handle.count(NAME, None).await.unwrap(), POINTS);
    let closed = finished(&mut run).await;
    assert_eq!(closed.state, RunState::Closed(CloseReason::NextStatement));
    assert_eq!(run.buffer().len(), 200);

    let mut next = handle.read(info, PointQuery::default());
    let mut sorted = handle.read(
        handle.collection(NAME).await.unwrap(),
        PointQuery {
            order: Some(PointOrder {
                key: "n".into(),
                descending: true,
            }),
            ..PointQuery::default()
        },
    );
    assert_eq!(
        finished(&mut next).await.state,
        RunState::Closed(CloseReason::NextStatement),
        "a read is a request too"
    );
    assert_eq!(loaded(&sorted, 200).await.loaded, 200);
    assert_eq!(ids(&sorted)[..3], [POINTS, POINTS - 1, POINTS - 2]);
    sorted.close().await.unwrap();
    assert_eq!(
        finished(&mut sorted).await.state,
        RunState::Closed(CloseReason::ByUser)
    );
}

#[tokio::test]
async fn a_read_that_cannot_start_fails_its_run() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();
    let mut by_name = handle.read(
        info.clone(),
        PointQuery {
            order: Some(PointOrder {
                key: "name".into(),
                descending: false,
            }),
            ..PointQuery::default()
        },
    );
    match finished(&mut by_name).await.state {
        RunState::Failed(Error::Unsupported(why)) => assert_eq!(
            why,
            "sorting by `name`: Qdrant sorts by a key with an integer, float or datetime index \
             only"
        ),
        other => panic!("{other:?}"),
    }

    let mut bad = handle.read(
        info,
        PointQuery {
            filter: Some(PointFilter::Json("{\"must\": [".into())),
            ..PointQuery::default()
        },
    );
    match finished(&mut bad).await.state {
        RunState::Failed(Error::FilterJson(_)) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(handle.count(NAME, None).await.unwrap(), POINTS);
}

#[tokio::test]
async fn a_cancel_before_the_read_starts_or_while_it_waits_ends_it() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();

    let mut queued = handle.read(info.clone(), PointQuery::default());
    handle.cancel().await.unwrap();
    assert_eq!(finished(&mut queued).await.state, RunState::Cancelled);
    assert_eq!(queued.buffer().len(), 0);

    let mut open = handle.read(info, PointQuery::default());
    loaded(&open, 200).await;
    handle.cancel().await.unwrap();
    assert_eq!(
        finished(&mut open).await.state,
        RunState::Closed(CloseReason::ByUser),
        "with no request on its way, as an open SQL result"
    );
    assert_eq!(open.buffer().len(), 200);
    assert_eq!(
        handle.count(NAME, None).await.unwrap(),
        POINTS,
        "a cancel with nothing on its way does not stop the next request"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_under_a_request_ends_the_read_within_a_second() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();
    let words: Vec<String> = (0..400)
        .map(|n| format!(r#"{{"key":"name","match":{{"text":"nothing{n}"}}}}"#))
        .collect();
    let heavy = PointFilter::Json(format!(r#"{{"should":[{}]}}"#, words.join(",")));
    let mut run = handle.read(
        info,
        PointQuery {
            filter: Some(heavy),
            ..PointQuery::default()
        },
    );
    let mut status = run.status();
    status
        .wait_for(|status| status.state != RunState::Queued)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let at = Instant::now();
    handle.cancel().await.unwrap();
    let ended = finished(&mut run).await;
    assert_eq!(
        ended.state,
        RunState::Cancelled,
        "the read took under 100 ms"
    );
    assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
    assert_eq!(handle.count(NAME, None).await.unwrap(), POINTS);
}

#[tokio::test]
async fn export_reads_from_the_first_point_into_the_sink() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();
    let mut open = handle.read(info.clone(), PointQuery::default());
    loaded(&open, 200).await;
    let held = handle.memory_used();

    let sink = Shared::default();
    let query = PointQuery {
        order: Some(PointOrder {
            key: "n".into(),
            descending: true,
        }),
        filter: Some(under(5_001)),
        ..PointQuery::default()
    };
    let summary = handle
        .export(info.clone(), query, Box::new(sink.clone()))
        .await
        .unwrap();
    assert_eq!(summary.rows, 5_000);
    assert!(summary.warnings.is_empty());
    assert_eq!(
        finished(&mut open).await.state,
        RunState::Closed(CloseReason::NextStatement)
    );
    {
        let collected = sink.0.lock().unwrap();
        assert!(collected.finished);
        assert_eq!(collected.columns[0].name, "id");
        assert_eq!(collected.rows.len(), 5_000);
        assert_eq!(collected.rows[0][0], Value::UInt(5_000));
        assert_eq!(collected.rows[4_999][0], Value::UInt(1));
    }
    assert_eq!(
        handle.memory_used(),
        held,
        "nothing of the export entered a buffer"
    );

    let refused = handle
        .export(
            info,
            PointQuery {
                order: Some(PointOrder {
                    key: "name".into(),
                    descending: false,
                }),
                ..PointQuery::default()
            },
            Box::new(Shared::default()),
        )
        .await
        .err()
        .unwrap();
    assert!(
        refused.to_string().contains("sorting by `name`"),
        "{refused}"
    );
}

/// Holds the writer in its first rows until the test lets it go, as a slow disk would.
struct Slow {
    reached: Arc<Notify>,
    go: std::sync::mpsc::Receiver<()>,
    into: Shared,
}

impl RowSink for Slow {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.into.begin(columns)
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        if self.into.0.lock().unwrap().rows.is_empty() {
            self.reached.notify_one();
            let _ = self.go.recv();
        }
        self.into.rows(rows)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.into.finish()
    }
}

#[tokio::test]
async fn a_cancel_ends_an_export_while_only_the_file_is_busy_or_before_it_starts() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();

    let (reached, into) = (Arc::new(Notify::new()), Shared::default());
    let (let_go, go) = std::sync::mpsc::channel();
    let sink = Slow {
        reached: Arc::clone(&reached),
        go,
        into: into.clone(),
    };
    let export = tokio::spawn({
        let (handle, info) = (handle.clone(), info.clone());
        async move {
            handle
                .export(info, PointQuery::default(), Box::new(sink))
                .await
        }
    });
    reached.notified().await;
    // By now the pages the writer has not taken fill the channel: no request is on its way.
    tokio::time::sleep(Duration::from_millis(300)).await;
    handle.cancel().await.unwrap();
    let_go.send(()).unwrap();
    let ended = export.await.unwrap().expect_err("the export went on");
    assert!(
        matches!(ended, ExportError::Query(Error::Cancelled)),
        "{ended:?}"
    );
    {
        let written = into.0.lock().unwrap();
        assert!(!written.finished);
        assert!(written.rows.len() < POINTS as usize);
    }

    let untouched = Shared::default();
    let queued = handle.export(
        info.clone(),
        PointQuery::default(),
        Box::new(untouched.clone()),
    );
    let (ended, cancelled) = tokio::join!(queued, handle.cancel());
    cancelled.unwrap();
    let ended = ended.expect_err("the queued export ran");
    assert!(
        matches!(ended, ExportError::Query(Error::Cancelled)),
        "{ended:?}"
    );
    assert!(untouched.0.lock().unwrap().columns.is_empty());
    assert_eq!(handle.count(NAME, None).await.unwrap(), POINTS);
}

#[tokio::test]
async fn a_closed_handle_refuses_what_comes_after() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(NAME).await.unwrap();
    let mut open = handle.read(info.clone(), PointQuery::default());
    loaded(&open, 200).await;
    let clone = handle.clone();
    handle.close().await.unwrap();
    assert_eq!(
        finished(&mut open).await.state,
        RunState::Closed(CloseReason::ByUser)
    );
    assert!(clone.collections().await.is_err());
    let mut after = clone.read(info, PointQuery::default());
    assert!(matches!(
        finished(&mut after).await.state,
        RunState::Failed(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_qdrant_behind_the_ssh_server_opens_through_a_tunnel() {
    let (_engine, ready) = ready().await;
    drop(ready);
    let dir = TempDir::new("qdrant-points");
    let engine = Engine::with_default_drivers(Settings::default())
        .with_known_hosts(testing::known_hosts(dir.path()));
    let (mut config, secrets) = settings();
    config.host = Some("qdrant".into());
    config.port = Some(6333);
    config.ssh = Some(testing::config(testing::USER, SshAuth::Password).into());
    let secrets = Secrets {
        ssh: Some(testing::password()),
        ..secrets
    };
    let handle = engine.open_points(&config, &secrets).await.unwrap();
    assert_eq!(engine.open_ssh_sessions(), 1);
    assert!(handle.server().tls.as_ref().unwrap().verified);
    assert_eq!(handle.count(NAME, None).await.unwrap(), POINTS);
    let mut run = handle.read(
        handle.collection(NAME).await.unwrap(),
        PointQuery {
            filter: Some(under(1_001)),
            ..PointQuery::default()
        },
    );
    run.load_all();
    assert_eq!(finished(&mut run).await.loaded, 1_000);

    let alone = engine.open_points_alone(&config, &secrets).await.unwrap();
    assert_eq!(
        engine.open_ssh_sessions(),
        1,
        "an SSH session of its own is not shared, so not counted"
    );
    assert_eq!(alone.count(NAME, Some(under(11))).await.unwrap(), 10);
    alone.close().await.unwrap();
    handle.close().await.unwrap();

    let wrong = Secrets {
        database: Some(SecretString::from("nope")),
        ..secrets
    };
    let refused = engine.open_points(&config, &wrong).await.err().unwrap();
    assert_eq!(
        refused.to_string(),
        "authentication failed: Qdrant did not accept the API key"
    );
}

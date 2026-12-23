//! The export of many tables against the fake driver. A paused clock does not move while a writer
//! waits on its thread, so tables that take time run on the real one.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{Column, ConnectionConfig, DbError, DbKind, Error, Row, Value};
use qd_driver::testing::{FakeAnswer, FakeDriver, FakeServer};
use qd_engine::{
    Engine, ExportError, MoreConnections, RowSink, Secrets, SessionHandle, SessionOptions,
    Settings, TableOutput, TableOutputs, TableState, TablesEnd, TablesExport, TablesSummary,
    Written,
};
use qd_sql::TableQuery;
use tokio::time::{Instant, sleep};

struct Fixture {
    engine: Engine,
    server: Arc<FakeServer>,
    config: ConnectionConfig,
    options: SessionOptions,
    session: SessionHandle,
    outputs: Arc<Memory>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    /// Its turn has not come.
    None,
    Open,
    Whole {
        rows: usize,
    },
    GivenUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Open,
    Rows,
    Finish,
}

/// Outputs in memory; a table can be told to fail at one point.
struct Memory {
    outputs: Arc<Mutex<Vec<Output>>>,
    fails: Mutex<Vec<(usize, Fail)>>,
}

impl TableOutputs for Memory {
    fn open(&self, index: usize, written: Arc<Written>) -> io::Result<Box<dyn TableOutput>> {
        let fails: Vec<_> = {
            let fails = self.fails.lock().unwrap();
            let own = fails.iter().filter(|(table, _)| *table == index);
            own.map(|(_, fail)| *fail).collect()
        };
        failed(&fails, At::Open)?;
        self.outputs.lock().unwrap()[index] = Output::Open;
        written.add_file();
        Ok(Box::new(MemoryOutput {
            index,
            outputs: Arc::clone(&self.outputs),
            rows: Arc::default(),
            written,
            fails,
            whole: false,
        }))
    }
}

type Fail = (At, fn() -> io::Error);
type Fails = Vec<Fail>;

fn failed(fails: &Fails, at: At) -> io::Result<()> {
    match fails.iter().find(|(point, _)| *point == at) {
        Some((_, error)) => Err(error()),
        None => Ok(()),
    }
}

struct MemoryOutput {
    index: usize,
    outputs: Arc<Mutex<Vec<Output>>>,
    rows: Arc<Mutex<usize>>,
    written: Arc<Written>,
    fails: Fails,
    whole: bool,
}

impl TableOutput for MemoryOutput {
    fn sink(&mut self) -> io::Result<Box<dyn RowSink>> {
        Ok(Box::new(MemorySink {
            rows: Arc::clone(&self.rows),
            written: Arc::clone(&self.written),
            fails: self.fails.clone(),
        }))
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        failed(&self.fails, At::Finish)?;
        self.whole = true;
        Ok(())
    }
}

impl Drop for MemoryOutput {
    fn drop(&mut self) {
        self.outputs.lock().unwrap()[self.index] = match self.whole {
            true => Output::Whole {
                rows: *self.rows.lock().unwrap(),
            },
            false => Output::GivenUp,
        };
    }
}

struct MemorySink {
    rows: Arc<Mutex<usize>>,
    written: Arc<Written>,
    fails: Fails,
}

impl RowSink for MemorySink {
    fn begin(&mut self, _: &[Column]) -> io::Result<()> {
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        failed(&self.fails, At::Rows)?;
        *self.rows.lock().unwrap() += rows.len();
        self.written.add_bytes(rows.len() as u64 * 10);
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn disk_full() -> io::Error {
    io::ErrorKind::StorageFull.into()
}

fn refusal() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "two columns are named a")
}

fn folder() -> io::Error {
    io::Error::new(io::ErrorKind::IsADirectory, "t1.csv is a folder")
}

fn select(table: usize) -> String {
    format!("select * from \"s\".\"t{table}\"")
}

impl Fixture {
    /// Tables `t0`, `t1`…, each with as many rows as given.
    async fn new(rows: &[usize]) -> (Self, TablesExport) {
        let driver = FakeDriver::new(DbKind::Postgres);
        let server = driver.server();
        let engine = Engine::new(vec![Box::new(driver)], Settings::default());
        for (table, rows) in rows.iter().enumerate() {
            server.answer(
                &select(table),
                FakeAnswer::Rows {
                    columns: vec![Column {
                        name: "n".to_owned(),
                        type_name: "int8".to_owned(),
                        nullable: None,
                        origin: None,
                    }],
                    rows: (0..*rows).map(|n| vec![Value::Int(n as i64)]).collect(),
                },
            );
        }
        let config = ConnectionConfig::new(DbKind::Postgres);
        let options = engine.session_options();
        let session = engine
            .open(&config, &Secrets::default(), options.clone())
            .await
            .unwrap();
        let outputs = Arc::new(Memory {
            outputs: Arc::new(Mutex::new(vec![Output::None; rows.len()])),
            fails: Mutex::default(),
        });
        let export = TablesExport::new(
            (0..rows.len())
                .map(|table| TableQuery {
                    namespace: Some("s".to_owned()),
                    relation: format!("t{table}"),
                    ..TableQuery::default()
                })
                .collect(),
        );
        let fixture = Self {
            engine,
            server,
            config,
            options,
            session,
            outputs,
        };
        (fixture, export)
    }

    /// With `total` connections; 0 is the session alone, without a way to open more.
    async fn run(&self, export: &TablesExport, total: usize) -> TablesSummary {
        let secrets = Secrets::default();
        let more = (total > 0).then_some(MoreConnections {
            config: &self.config,
            secrets: &secrets,
            options: &self.options,
            total,
        });
        let outputs = Arc::clone(&self.outputs) as Arc<dyn TableOutputs>;
        let running = self
            .engine
            .export_tables(export, &self.session, more, outputs);
        let summary = sendable(running).await;
        while self.server.open_sessions() > 1 {
            tokio::task::yield_now().await;
        }
        assert_eq!(self.server.open_results(), 0);
        // Every output is whole or given up by now, and says what the export says of its table.
        for (index, output) in self.outputs().into_iter().enumerate() {
            let status = export.status(index);
            match (&status.state, output) {
                (TableState::Done, Output::Whole { rows }) => {
                    assert_eq!(status.rows, rows as u64);
                    assert_eq!(status.bytes, rows as u64 * 10);
                }
                (TableState::Failed(_) | TableState::Stopped, Output::None | Output::GivenUp) => {}
                (state, output) => panic!("table {index} is {state:?}, its output {output:?}"),
            }
        }
        summary
    }

    fn outputs(&self) -> Vec<Output> {
        self.outputs.outputs.lock().unwrap().clone()
    }

    fn fail(&self, table: usize, at: At, error: fn() -> io::Error) {
        self.outputs
            .fails
            .lock()
            .unwrap()
            .push((table, (at, error)));
    }

    fn slow(&self, table: usize, delay: Duration) {
        self.server.answer(&select(table), FakeAnswer::Slow(delay));
    }

    fn selects(&self) -> usize {
        let executed = self.server.executed();
        executed
            .iter()
            .filter(|sql| sql.starts_with("select *"))
            .count()
    }
}

/// A shell may run it on the runtime's threads.
fn sendable<F: Future + Send>(future: F) -> F {
    future
}

/// `D` done, `F` failed, `S` stopped, one for each table.
fn states(export: &TablesExport) -> String {
    (0..export.len())
        .map(|index| match export.status(index).state {
            TableState::Waiting => 'w',
            TableState::Writing => 'W',
            TableState::Done => 'D',
            TableState::Failed(_) => 'F',
            TableState::Stopped => 'S',
        })
        .collect()
}

fn error(export: &TablesExport, index: usize) -> String {
    match export.status(index).state {
        TableState::Failed(error) => error.to_string(),
        state => panic!("table {index} is {state:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn two_hundred_tables_over_four_connections() {
    let rows: Vec<usize> = (0..200).map(|table| table * 7 % 2_500).collect();
    let (fixture, export) = Fixture::new(&rows).await;
    assert_eq!(states(&export), "w".repeat(200));
    let summary = fixture.run(&export, 4).await;
    assert!(matches!(summary.end, TablesEnd::Finished));
    assert_eq!((summary.connections, summary.refused), (4, None));
    let whole: Vec<_> = rows.iter().map(|&rows| Output::Whole { rows }).collect();
    assert_eq!(fixture.outputs(), whole);
    assert_eq!(fixture.selects(), 200);
    let mut ended = export.ended().borrow().clone();
    ended.sort_unstable();
    assert_eq!(ended, (0..200).collect::<Vec<_>>());
    assert_eq!(export.status(3).files, 1);
}

#[tokio::test]
async fn four_tables_are_written_at_once() {
    let (fixture, export) = Fixture::new(&[0; 8]).await;
    for table in 0..8 {
        fixture.slow(table, Duration::from_secs(1));
    }
    let watched = export.clone();
    let (summary, ()) = tokio::join!(fixture.run(&export, 4), async {
        sleep(Duration::from_millis(500)).await;
        assert_eq!(states(&watched), "WWWWwwww");
        assert_eq!(fixture.server.open_sessions(), 4);
        assert!(watched.status(0).elapsed >= Duration::from_millis(400));
        assert_eq!(watched.status(7).elapsed, Duration::ZERO);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(states(&watched), "DDDDWWWW");
        assert!(watched.status(0).elapsed < Duration::from_millis(1_400));
    });
    assert!(summary.elapsed >= Duration::from_secs(2));
    assert!(summary.elapsed < Duration::from_secs(4));
    assert_eq!(states(&export), "DDDDDDDD");
}

#[tokio::test]
async fn never_more_connections_than_tables_or_asked_for() {
    for (tables, total, connections) in [(2, 8, 2), (8, 1, 1), (8, 0, 1), (1, 4, 1), (3, 3, 3)] {
        let (fixture, export) = Fixture::new(&vec![5; tables]).await;
        for table in 0..tables {
            fixture.slow(table, Duration::from_millis(50));
        }
        let summary = fixture.run(&export, total).await;
        assert_eq!(summary.connections, connections, "{tables} and {total}");
        assert_eq!(states(&export), "D".repeat(tables));
    }
}

#[tokio::test(start_paused = true)]
async fn no_tables_is_nothing_to_do() {
    let (fixture, export) = Fixture::new(&[]).await;
    assert!(export.is_empty());
    let summary = fixture.run(&export, 4).await;
    assert!(matches!(summary.end, TablesEnd::Finished));
    assert_eq!(summary.connections, 1);
}

#[tokio::test]
async fn a_server_with_room_for_two_gets_two() {
    let (fixture, export) = Fixture::new(&[0; 5]).await;
    for table in 0..5 {
        fixture.slow(table, Duration::from_millis(50));
    }
    fixture.server.set_most_sessions(2);
    let summary = fixture.run(&export, 4).await;
    assert!(matches!(summary.end, TablesEnd::Finished));
    assert_eq!(summary.connections, 2);
    let refused = summary.refused.unwrap().to_string();
    assert!(refused.contains("too many clients"), "{refused}");
    assert_eq!(states(&export), "DDDDD");
}

#[tokio::test(start_paused = true)]
async fn a_server_with_room_for_no_other_still_exports() {
    let (fixture, export) = Fixture::new(&[3, 4, 5]).await;
    fixture.server.set_most_sessions(1);
    let summary = fixture.run(&export, 4).await;
    assert_eq!(summary.connections, 1);
    assert_eq!(states(&export), "DDD");
}

/// Nobody waits for a connection that would have nothing to do.
#[tokio::test(start_paused = true)]
async fn slow_connections_do_not_hold_up_the_end() {
    let (fixture, export) = Fixture::new(&[3, 4, 5]).await;
    fixture.server.set_connect_delay(Duration::from_secs(30));
    let summary = fixture.run(&export, 4).await;
    assert!(summary.elapsed < Duration::from_secs(1), "{summary:?}");
    assert_eq!((summary.connections, summary.refused), (1, None));
    assert_eq!(states(&export), "DDD");
}

#[tokio::test(start_paused = true)]
async fn one_table_that_fails_lets_the_others_go_on() {
    let (fixture, export) = Fixture::new(&[10; 6]).await;
    fixture.server.answer(
        &select(1),
        FakeAnswer::Error(DbError {
            code: Some("42501".to_owned()),
            message: "permission denied for table t1".to_owned(),
            detail: None,
            hint: None,
            position: None,
        }),
    );
    fixture.fail(2, At::Rows, refusal);
    fixture.fail(3, At::Finish, folder);
    fixture.fail(4, At::Open, folder);
    for total in [0, 4] {
        let export = match total {
            0 => export.clone(),
            _ => Fixture::new(&[10; 6]).await.1,
        };
        let summary = fixture.run(&export, total).await;
        assert!(matches!(summary.end, TablesEnd::Finished), "{summary:?}");
        assert_eq!(states(&export), "DFFFFD");
        assert_eq!(error(&export, 1), "permission denied for table t1 (42501)");
        assert_eq!(
            error(&export, 2),
            "cannot write the export: two columns are named a"
        );
        assert_eq!(export.ended().borrow().len(), 6);
        assert_eq!(fixture.outputs()[5], Output::Whole { rows: 10 });
    }
}

#[tokio::test]
async fn a_full_disk_stops_them_all() {
    for at in [At::Open, At::Rows, At::Finish] {
        let (fixture, export) = Fixture::new(&[10; 8]).await;
        fixture.slow(1, Duration::from_secs(600));
        fixture.slow(2, Duration::from_millis(100));
        fixture.fail(2, at, disk_full);
        let started = Instant::now();
        let summary = fixture.run(&export, 2).await;
        assert!(started.elapsed() < Duration::from_secs(5), "{at:?}");
        let TablesEnd::Failed(reason) = summary.end else {
            panic!("{at:?}: {:?}", summary.end);
        };
        assert!(
            matches!(&*reason, ExportError::Write(error) if error.kind() == io::ErrorKind::StorageFull)
        );
        assert_eq!(states(&export), "DSFSSSSS", "{at:?}");
    }
}

#[tokio::test]
async fn a_lost_connection_stops_them_all() {
    let (fixture, export) = Fixture::new(&[10; 8]).await;
    fixture.slow(1, Duration::from_secs(600));
    fixture.server.answer(&select(3), FakeAnswer::Lost);
    let summary = fixture.run(&export, 2).await;
    let TablesEnd::Failed(reason) = summary.end else {
        panic!("{:?}", summary.end);
    };
    assert!(matches!(
        &*reason,
        ExportError::Query(Error::ConnectionLost { .. })
    ));
    assert_eq!(states(&export), "DSDFSSSS");
}

#[tokio::test]
async fn cancel_stops_the_running_and_the_waiting() {
    let (fixture, export) = Fixture::new(&[10; 8]).await;
    for table in [2, 3] {
        fixture.slow(table, Duration::from_secs(600));
    }
    let running = export.clone();
    let (summary, ()) = tokio::join!(fixture.run(&export, 2), async {
        sleep(Duration::from_millis(300)).await;
        assert_eq!(states(&running), "DDWWwwww");
        running.cancel();
    });
    assert!(matches!(summary.end, TablesEnd::Cancelled));
    assert!(summary.elapsed < Duration::from_secs(5));
    assert_eq!(states(&export), "DDSSSSSS");
    let mut ended = export.ended().borrow().clone();
    ended.sort_unstable();
    assert_eq!(ended, [0, 1]);
    // The session the caller gave still works.
    let sink = MemorySink {
        rows: Arc::default(),
        written: Arc::default(),
        fails: Vec::new(),
    };
    let summary = fixture.session.export("rows 5", Box::new(sink)).await;
    assert_eq!(summary.unwrap().rows, 5);
}

#[tokio::test(start_paused = true)]
async fn cancel_before_the_start_runs_nothing() {
    let (fixture, export) = Fixture::new(&[10; 3]).await;
    export.cancel();
    let summary = fixture.run(&export, 4).await;
    assert!(matches!(summary.end, TablesEnd::Cancelled));
    assert_eq!(states(&export), "SSS");
    assert_eq!(fixture.selects(), 0);
    assert_eq!(fixture.outputs(), [Output::None; 3]);
}

#[tokio::test]
async fn cancel_ends_the_wait_for_connections() {
    let (fixture, export) = Fixture::new(&[10; 8]).await;
    fixture.slow(0, Duration::from_secs(600));
    fixture.server.set_connect_delay(Duration::from_secs(600));
    let (summary, ()) = tokio::join!(fixture.run(&export, 4), async {
        sleep(Duration::from_millis(100)).await;
        export.cancel();
    });
    assert!(summary.elapsed < Duration::from_secs(5));
    assert_eq!(states(&export), "SSSSSSSS");
}

/// Real time and real threads: wherever the cancel lands, a table is whole or left nothing,
/// which [`Fixture::run`] checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_at_any_moment() {
    for step in 0..60 {
        let (fixture, export) = Fixture::new(&[3_000; 12]).await;
        let (summary, ()) = tokio::join!(fixture.run(&export, 4), async {
            sleep(Duration::from_micros(step * 100)).await;
            export.cancel();
        });
        let states = states(&export);
        assert!(!states.contains(['w', 'W', 'F']), "{states}");
        if states.contains('S') {
            assert!(matches!(summary.end, TablesEnd::Cancelled), "{states}");
        }
    }
}

#[tokio::test]
async fn the_first_reason_to_stop_is_the_one_told() {
    let (fixture, export) = Fixture::new(&[10; 4]).await;
    for table in 0..4 {
        fixture.slow(table, Duration::from_millis(100));
        fixture.fail(table, At::Finish, disk_full);
    }
    let (summary, ()) = tokio::join!(fixture.run(&export, 4), async {
        sleep(Duration::from_millis(150)).await;
        export.cancel();
    });
    assert!(matches!(summary.end, TablesEnd::Failed(_)));
    assert!(!states(&export).contains('D'));
}

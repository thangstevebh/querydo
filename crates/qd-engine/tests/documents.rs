//! Documents read through the engine, from a driver made here: what happens between the requests of
//! one connection, and what a buffer of documents shows. `documents_db.rs` reads a real MongoDB.

#[allow(dead_code)]
#[path = "common/documents.rs"]
mod fake;

use std::io;
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fake::{Server, column, config, index, loaded, open, open_with, orders, read, until};
use qd_core::{
    Column, ConnectionConfig, Database, DbError, DbKind, DocumentBytes, DocumentComparison,
    DocumentQuery, DocumentRead, Error, JsonForm, NoIds, Result, Row, Value,
};
use qd_driver::Outcome;
use qd_engine::{
    CloseReason, DocumentShape, DocumentsHandle, ExportError, FileDocument, MemoryCap,
    ResultBuffer, RowSink, Run, RunState, Secrets, Settings, Warning,
};

fn first_cells(buffer: &ResultBuffer, rows: Range<usize>) -> Vec<i64> {
    let rows = buffer.rows(rows);
    let number = |row: &Row| match row[0] {
        Value::Int(n) => n,
        ref other => panic!("{other:?}"),
    };
    rows.iter().map(number).collect()
}

#[tokio::test]
async fn a_read_loads_as_the_grid_asks_and_other_requests_leave_it_open() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    assert_eq!(handle.untested(), Some("2.0"));
    let run = read(&handle);
    let status = loaded(&run, 200).await;
    assert_eq!((status.loaded, status.state), (200, RunState::Reading));
    let Some(Outcome::Rows { columns }) = status.outcome else {
        panic!("no columns");
    };
    assert_eq!(columns, run.buffer().columns());
    let names: Vec<&str> = columns.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, ["n", "even", "third"]);

    let name = orders();
    assert_eq!(handle.databases().await.unwrap(), ["shop"]);
    assert!(handle.collections("shop").await.unwrap().is_empty());
    assert_eq!(handle.indexes(&name).await.unwrap().len(), 1);
    assert_eq!(handle.about(&name).await.unwrap(), 3_000);
    assert_eq!(handle.sizes(&name).await.unwrap().data, 4_096);
    let everything = DocumentRead::default();
    assert_eq!(handle.count(&name, everything).await.unwrap(), 7);
    let everything = DocumentRead::default();
    handle.check("shop", everything).await.unwrap();
    handle.plan(&name, DocumentQuery::default()).await.unwrap();
    assert_eq!(run.status().borrow().state, RunState::Reading);
    run.want_rows(201);
    assert_eq!(loaded(&run, 201).await.loaded, 1_200);
    assert_eq!(
        server.heard(),
        [
            "read",
            "next",
            "databases",
            "collections",
            "indexes",
            "about",
            "sizes",
            "count",
            "check",
            "plan",
            "next"
        ]
    );
    run.load_all();
    let status = until(&run, |status| status.state.is_final()).await;
    assert_eq!((status.loaded, status.state), (3_000, RunState::Done));
    assert_eq!(first_cells(run.buffer(), 2_998..4_000), [2_998, 2_999]);
    assert_eq!(server.heard(), ["next", "next", "end"]);
}

#[tokio::test]
async fn the_next_read_closes_the_one_before_and_a_closed_handle_answers_nothing() {
    let server = Server::of(1_000);
    let handle = open(&server).await;
    let first = read(&handle);
    loaded(&first, 200).await;
    let second = read(&handle);
    let status = until(&first, |status| status.state.is_final()).await;
    assert_eq!(
        (status.loaded, status.state),
        (200, RunState::Closed(CloseReason::NextStatement))
    );
    loaded(&second, 200).await;
    assert_eq!(server.heard(), ["read", "next", "end", "read", "next"]);

    let other = handle.clone();
    handle.close().await.unwrap();
    assert_eq!(
        second.status().borrow().state,
        RunState::Closed(CloseReason::ByUser)
    );
    assert_eq!(server.heard(), ["end", "close"]);
    assert!(other.databases().await.is_err());
    let late = read(&other);
    assert!(matches!(late.status().borrow().state, RunState::Failed(_)));
    assert_eq!(first_cells(second.buffer(), 0..3), [0, 1, 2]);
}

#[tokio::test]
async fn a_handle_nobody_holds_ends_its_connection() {
    let server = Server::of(1_000);
    let handle = open(&server).await;
    let run = read(&handle);
    loaded(&run, 200).await;
    drop(handle);
    until(&run, |status| status.state.is_final()).await;
    for _ in 0..100 {
        if server.heard.lock().unwrap().last().unwrap() == "close" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("still open: {:?}", server.heard());
}

fn first_ones(limit: u64) -> DocumentQuery {
    DocumentQuery {
        limit: Some(limit),
        ..DocumentQuery::default()
    }
}

#[tokio::test]
async fn a_look_at_the_keys_reads_no_more_than_asked_and_fills_no_buffer() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    let name = orders();
    let run = read(&handle);
    loaded(&run, 200).await;
    server.heard();
    let used = handle.memory_used();
    let reads = vec![first_ones(3), first_ones(2)];
    let seen = handle.seen_keys(&name, reads, Duration::from_secs(5));
    let seen = seen.await.unwrap();
    let names: Vec<_> = seen
        .keys
        .iter()
        .map(|key| key.name.as_deref().unwrap())
        .collect();
    assert_eq!(names, ["0", "1", "2", "0", "1"]);
    assert_eq!(
        run.status().borrow().state,
        RunState::Closed(CloseReason::NextStatement)
    );
    assert_eq!(
        server.heard(),
        ["end", "read", "next", "end", "read", "next", "end"]
    );
    assert_eq!(handle.memory_used(), used);

    *server.fails.lock().unwrap() = Some((1, Error::Cancelled));
    let refused = handle.seen_keys(&name, vec![first_ones(3)], Duration::from_secs(5));
    assert!(refused.await.is_err());
    assert_eq!(server.heard(), ["read", "next", "end"]);
}

#[tokio::test]
async fn a_look_that_takes_too_long_is_stopped_on_the_server() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    let name = orders();
    for slow in ["read", "next"] {
        server.hangs.lock().unwrap().push_back(slow);
        let within = Duration::from_millis(50);
        let look = handle.seen_keys(&name, vec![first_ones(3), first_ones(3)], within);
        let look = tokio::time::timeout(Duration::from_secs(10), look).await;
        let error = look.expect("the look ended in time").unwrap_err();
        assert!(matches!(error, Error::TimedOut { after } if after == within));
        let reads = server.heard();
        let reads = reads.iter().filter(|heard| *heard == "read").count();
        assert_eq!(reads, 1, "the second read never starts");
        assert_eq!(handle.databases().await.unwrap(), ["shop"]);
        server.heard();
    }
}

#[tokio::test]
async fn a_look_nobody_waits_for_is_stopped_or_never_starts() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    let name = orders();
    server.hangs.lock().unwrap().push_back("read");
    let long = Duration::from_secs(600);
    {
        let mut look = Box::pin(handle.seen_keys(&name, vec![first_ones(3)], long));
        tokio::select! {
            _ = &mut look => panic!("the server never answers"),
            () = server.arrived.notified() => {}
        }
        let mut next = Box::pin(handle.seen_keys(&name, vec![first_ones(3)], long));
        assert!(futures_util::poll!(&mut next).is_pending());
    }
    let names = tokio::time::timeout(Duration::from_secs(10), handle.databases()).await;
    assert_eq!(names.expect("the server is free again").unwrap(), ["shop"]);
    assert_eq!(server.heard(), ["read", "databases"]);
}

/// Cancels once the server waits in the request it hangs in.
async fn cancel_when_asked(server: &Server, handle: &DocumentsHandle) {
    server.arrived.notified().await;
    handle.cancel().await.unwrap();
}

#[tokio::test]
async fn a_cancel_is_for_the_request_the_server_works_on() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    let run = read(&handle);
    loaded(&run, 200).await;

    server.hangs.lock().unwrap().push_back("count");
    let name = orders();
    let counted = handle.count(&name, DocumentRead::default());
    let (counted, ()) = tokio::join!(counted, cancel_when_asked(&server, &handle));
    assert_eq!(counted.unwrap_err(), Error::Cancelled);
    assert_eq!(run.status().borrow().state, RunState::Reading);
    run.want_rows(1_000);
    assert_eq!(loaded(&run, 201).await.loaded, 1_200);

    server.hangs.lock().unwrap().push_back("next");
    run.want_rows(2_000);
    cancel_when_asked(&server, &handle).await;
    let status = until(&run, |status| status.state.is_final()).await;
    assert_eq!((status.loaded, status.state), (1_200, RunState::Cancelled));

    // Cancelled while it waits for its first documents, and while nothing is on its way.
    server.hangs.lock().unwrap().push_back("read");
    let never = read(&handle);
    cancel_when_asked(&server, &handle).await;
    let status = until(&never, |status| status.state.is_final()).await;
    assert_eq!((status.loaded, status.state), (0, RunState::Cancelled));
    let waiting = read(&handle);
    loaded(&waiting, 200).await;
    handle.cancel().await.unwrap();
    let status = until(&waiting, |status| status.state.is_final()).await;
    assert_eq!(status.state, RunState::Closed(CloseReason::ByUser));
}

#[tokio::test]
async fn what_is_loaded_stays_when_the_result_is_gone() {
    for (batch, error, rows) in [
        (2, Error::ResultDropped, 200),
        (2, Error::NoSuchCollection("orders".into()), 200),
        (1, Error::ResultDropped, 0),
    ] {
        let server = Server::of(3_000);
        *server.fails.lock().unwrap() = Some((batch, error.clone()));
        let handle = open(&server).await;
        let run = read(&handle);
        loaded(&run, 200).await;
        run.want_rows(1_000);
        let status = until(&run, |status| status.state.is_final()).await;
        assert_eq!(
            (status.loaded, status.state),
            (rows, RunState::Failed(error))
        );
        assert_eq!(run.buffer().rows(0..500).len(), rows);
        *server.fails.lock().unwrap() = None;
        assert_eq!(loaded(&read(&handle), 200).await.loaded, 200);
    }
}

#[tokio::test]
async fn an_empty_result_has_the_columns_of_its_indexes() {
    let server = Server::of(0);
    let handle = open(&server).await;
    let mut run = handle.read(&orders(), DocumentQuery::default(), vec![index("later")]);
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done);
    let names: Vec<&str> = run.buffer().columns().iter().map(|it| &*it.name).collect();
    assert_eq!(names, ["n", "later"]);
    assert_eq!(run.buffer().document_columns().len(), 2);
}

#[tokio::test]
async fn a_missing_key_is_told_from_null() {
    let server = Server::of(400);
    let handle = open(&server).await;
    let run = read(&handle);
    run.load_all();
    until(&run, |status| status.state.is_final()).await;
    // Row by row, as the grid reads, and as a walk through all of them.
    for range in [3..13, 0..2_000] {
        let rows = run.buffer().rows(range.clone());
        for (at, n) in range.enumerate().take(rows.len()) {
            let cell =
                |column: usize| (&rows.get(at).unwrap()[column], rows.is_missing(at, column));
            let null = &Value::Null;
            assert_eq!(cell(0), (&Value::Int(n as i64), false));
            assert_eq!(cell(1).1, n % 2 == 1, "{n}");
            match n % 6 {
                0 => assert_eq!(cell(2), (null, false), "{n}"),
                3 => assert_eq!(cell(2), (&Value::Int(n as i64 / 3), false), "{n}"),
                _ => assert_eq!(cell(2), (null, true), "{n}"),
            }
            assert!(!rows.is_missing(at, 3));
        }
        assert!(!rows.is_missing(rows.len(), 1));
    }
    let plain = ResultBuffer::filled(Vec::new(), vec![vec![Value::Null]]);
    assert!(!plain.rows(0..1).is_missing(0, 0));
}

#[tokio::test]
async fn another_view_shares_the_documents_and_what_loads_later() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    let run = read(&handle);
    loaded(&run, 200).await;
    let before = (run.buffer().estimated_bytes(), handle.memory_used());
    let path = ["address".to_owned(), "city".to_owned()];
    let added = run.buffer().column_at(&path, &[]).unwrap();
    assert_eq!(
        (added.name(), &*added.type_name),
        ("address.city".into(), "of 200")
    );
    let mut columns = run.buffer().document_columns().to_vec();
    columns.insert(1, added);
    let view = run.buffer().with_columns(columns).unwrap();
    assert_eq!(view.columns()[1].name, "address.city");
    assert_eq!(view.rows(4..5).get(0).unwrap().len(), 4);
    assert!(view.rows(4..5).is_missing(0, 1));
    assert_eq!(run.buffer().rows(4..5).get(0).unwrap().len(), 3);
    assert_eq!((view.estimated_bytes(), handle.memory_used()), before);

    run.load_all();
    until(&run, |status| status.state.is_final()).await;
    assert_eq!(first_cells(&view, 2_999..3_000), [2_999]);
    assert_eq!(view.column_at(&path, &[]).unwrap().type_name, "of 3000");
    drop(run);
    assert!(handle.memory_used() >= view.estimated_bytes());
    assert_eq!(first_cells(&view, 0..2), [0, 1]);
}

#[tokio::test]
async fn one_document_opens_as_json_and_as_a_tree() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    let run = read(&handle);
    run.want_rows(1_100);
    loaded(&run, 1_100).await;
    let buffer = run.buffer();
    // In the second batch.
    assert_eq!(buffer.document(1_050).unwrap().0, b"1050");
    assert_eq!(buffer.json(5, JsonForm::Line).unwrap(), r#"{"n":5}"#);
    assert_eq!(buffer.json(5, JsonForm::Indented).unwrap(), r#"{"n": 5}"#);
    assert_eq!(buffer.nodes(5, &[1, 2], 0..30).unwrap().total, 5_230);
    assert_eq!(
        buffer.typed_row(5).unwrap(),
        [Some("typed Int(5)".into()), None, None]
    );
    assert_eq!(buffer.node(1_050, &[1, 2]), Some(Value::Int(105_002)));
    assert_eq!(buffer.node(5, &[]), None);
    let typed = buffer.typed_node(1_050, &[1, 2]);
    assert_eq!(typed.as_deref(), Some("typed Int(105002)"));
    assert_eq!(buffer.typed_node(5, &[]), None);
    let typed = buffer.typed_document(1_050);
    assert_eq!(typed.as_deref(), Some("typed Int(1050)"));
    let ids = |row, key: &str| buffer.id_filter(row, &[key.to_owned()]);
    assert_eq!(ids(1_050, "n").unwrap().unwrap().text, "id Int(1050)");
    assert_eq!(ids(6, "third"), Some(Err(NoIds::Null)));
    assert_eq!(ids(5, "third"), Some(Err(NoIds::Missing)));
    assert_eq!(ids(9_999, "n"), None);
    assert_eq!(handle.texts().notation(), "fakesh");
    let tools = handle.texts().file_tools();
    assert_eq!((tools.writes, tools.reads), ("fakeexport", "fakeimport"));
    assert_eq!(buffer.document(9_999), None);
    let plain = ResultBuffer::filled(Vec::new(), vec![vec![Value::Null]]);
    assert_eq!(plain.document(0), None);
    assert_eq!(plain.node(0, &[0]), None);
    assert_eq!(plain.typed_node(0, &[0]), None);
    assert_eq!(plain.typed_document(0), None);
    assert_eq!(plain.id_filter(0, &["n".to_owned()]), None);
    assert_eq!(plain.json(0, JsonForm::Line), None);
    assert!(plain.with_columns(Vec::new()).is_none());
    assert!(plain.document_columns().is_empty());
}

#[tokio::test]
async fn cells_on_screen_are_read_once_and_a_walk_does_not_push_them_out() {
    let server = Server::of(5_000);
    let handle = open(&server).await;
    let run = read(&handle);
    run.load_all();
    until(&run, |status| status.state.is_final()).await;
    let read = || server.cells_read.swap(0, Ordering::SeqCst);
    read();
    for row in 0..50 {
        for _ in 0..10 {
            run.buffer().rows(row..row + 1);
        }
    }
    assert_eq!(read(), 50);
    assert_eq!(run.buffer().rows(0..5_000).len(), 5_000);
    assert_eq!(read(), 5_000);
    run.buffer().rows(0..50);
    assert_eq!(read(), 0);
    for start in (0..5_000).step_by(500) {
        run.buffer().rows(start..start + 500);
    }
    read();
    run.buffer().rows(0..50);
    assert_eq!(read(), 50, "only the last thousand are kept");

    // Two rows of 40 MB are over what is kept, and the last one stays all the same.
    let wide = run.buffer().with_columns(vec![column("wide")]).unwrap();
    for row in [0, 0, 1, 1, 0] {
        wide.rows(row..row + 1);
    }
    assert_eq!(read(), 3);
}

#[tokio::test]
async fn documents_count_against_the_cap_as_the_server_sent_them() {
    let server = Server::of(100_000);
    let settings = Settings {
        memory_cap: 200_000,
        ..Settings::default()
    };
    let (engine, handle) = open_with(&server, settings).await;
    let mut run = read(&handle);
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::CapReached(MemoryCap::Session));
    let used = handle.memory_used();
    assert!((200_000..600_000).contains(&used), "{used}");
    assert_eq!(
        (used, used),
        (run.buffer().estimated_bytes(), engine.memory_used())
    );
    assert!(status.loaded > 5_000, "{}", status.loaded);
    drop(run);
    assert_eq!(engine.memory_used(), 0);
}

#[tokio::test]
async fn the_connections_of_a_tab_share_its_cap() {
    let server = Server::of(100_000);
    let settings = Settings {
        memory_cap: 200_000,
        ..Settings::default()
    };
    let (engine, other_tab) = open_with(&server, settings).await;
    let (config, secrets) = (config(), Secrets::default());
    let memory = engine.tab_memory();
    let open = || engine.open_documents_in(&config, &secrets, memory.clone());
    let (data, beside) = (open().await.unwrap(), open().await.unwrap());

    let mut full = read(&data);
    full.load_all();
    let status = full.finished().await;
    assert_eq!(status.state, RunState::CapReached(MemoryCap::Session));
    assert_eq!(beside.memory_used(), data.memory_used());
    assert_eq!(other_tab.memory_used(), 0);

    // The other connection of the tab stops after its first documents.
    let first = Settings::default().first_batch;
    let mut stopped = read(&beside);
    let status = stopped.finished().await;
    assert_eq!(status.state, RunState::CapReached(MemoryCap::Session));
    assert_eq!(status.loaded, first);
    // A result that ends with them is whole.
    for documents in [0, 4, first] {
        *server.documents.lock().unwrap() = documents;
        let mut small = read(&beside);
        let status = small.finished().await;
        assert_eq!((status.state, status.loaded), (RunState::Done, documents));
    }

    // A tab beside has a cap of its own, and what is dropped makes room.
    *server.documents.lock().unwrap() = 1_000;
    let run = read(&other_tab);
    assert_eq!(loaded(&run, first).await.state, RunState::Reading);
    drop((full, stopped));
    let run = read(&beside);
    assert_eq!(loaded(&run, first).await.state, RunState::Reading);
}

/// A grid keeps what it shows until the next documents come, also over a read that was stopped.
#[tokio::test]
async fn a_read_goes_on_in_the_room_of_the_one_it_replaces() {
    let server = Server::of(100_000);
    let settings = Settings {
        memory_cap: 200_000,
        ..Settings::default()
    };
    let (_engine, handle) = open_with(&server, settings).await;
    let mut shown = read(&handle);
    shown.load_all();
    let full = shown.finished().await;
    assert_eq!(full.state, RunState::CapReached(MemoryCap::Session));

    let first = Settings::default().first_batch;
    let again = |shown: &Run| {
        let query = DocumentQuery::default();
        handle.read_instead(&orders(), query, Vec::new(), Some(shown.buffer()))
    };
    let stopped = again(&shown);
    assert_eq!(loaded(&stopped, first).await.state, RunState::Reading);
    drop(stopped);
    let mut next = again(&shown);
    assert_eq!(loaded(&next, first).await.state, RunState::Reading);
    drop(shown);
    next.load_all();
    let status = next.finished().await;
    assert_eq!((status.state, status.loaded), (full.state, full.loaded));
    assert_eq!(handle.memory_used(), next.buffer().estimated_bytes());
}

/// The columns, the rows, and whether the file was finished.
type Written = (Vec<Column>, Vec<Row>, bool);

#[derive(Default, Clone)]
struct Kept(Arc<Mutex<Written>>);

impl RowSink for Kept {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.0.lock().unwrap().0 = columns.to_vec();
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        let kept = &mut self.0.lock().unwrap().1;
        kept.extend_from_slice(rows);
        match kept.len() {
            2_500.. if kept.len() < 3_000 => Err(io::Error::other("disk full")),
            _ => Ok(()),
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        self.0.lock().unwrap().2 = true;
        Ok(())
    }
}

async fn exported(
    handle: &DocumentsHandle,
    shape: DocumentShape,
) -> (Result<u64, ExportError>, Vec<String>, Vec<Row>, bool) {
    let kept = Kept::default();
    let query = DocumentQuery::default();
    let written = handle
        .export(&orders(), query, Vec::new(), shape, Box::new(kept.clone()))
        .await;
    let (columns, rows, finished) = std::mem::take(&mut *kept.0.lock().unwrap());
    let names = columns.into_iter().map(|column| column.name).collect();
    (written.map(|summary| summary.rows), names, rows, finished)
}

#[tokio::test]
async fn an_export_writes_whole_documents_or_the_columns_asked_for() {
    let server = Server::of(2_200);
    let handle = open(&server).await;
    let run = read(&handle);
    loaded(&run, 200).await;
    let (written, names, rows, finished) = exported(&handle, DocumentShape::Whole).await;
    assert_eq!((written.unwrap(), finished), (2_200, true));
    assert_eq!(names, ["document"]);
    assert_eq!(rows[2_199], [Value::Json(r#"{"n":2199}"#.into())]);
    assert_eq!(
        run.status().borrow().state,
        RunState::Closed(CloseReason::NextStatement)
    );

    let empty = Value::Text(String::new());
    let shape = |columns| DocumentShape::Columns {
        columns,
        missing: empty.clone(),
    };
    let (_, names, rows, _) = exported(&handle, shape(None)).await;
    assert_eq!(names, ["n", "even", "third"]);
    assert_eq!(rows[1], [Value::Int(1), empty.clone(), empty.clone()]);
    assert_eq!(rows[6], [Value::Int(6), Value::Bool(true), Value::Null]);
    let some = Some(vec![column("third"), column("n")]);
    let (_, names, rows, _) = exported(&handle, shape(some)).await;
    assert_eq!(names, ["third", "n"]);
    assert_eq!(rows[9], [Value::Int(3), Value::Int(9)]);
    assert_eq!(handle.memory_used(), run.buffer().estimated_bytes());

    *server.documents.lock().unwrap() = 0;
    let (written, names, rows, finished) = exported(&handle, shape(None)).await;
    assert_eq!((written.unwrap(), rows.len(), finished), (0, 0, true));
    assert_eq!(names, ["n"]);
}

#[tokio::test]
async fn an_export_that_stops_says_why() {
    let server = Server::of(2_600);
    let handle = open(&server).await;
    let (written, _, _, finished) = exported(&handle, DocumentShape::Whole).await;
    let error = written.unwrap_err();
    assert_eq!(error.to_string(), "cannot write the export: disk full");
    assert!(!finished);

    *server.documents.lock().unwrap() = 1_000;
    server.hangs.lock().unwrap().push_back("next");
    let (stopped, ()) = tokio::join!(
        exported(&handle, DocumentShape::Whole),
        cancel_when_asked(&server, &handle)
    );
    assert!(matches!(
        stopped.0,
        Err(ExportError::Query(Error::Cancelled))
    ));
    assert!(!stopped.3);
    *server.fails.lock().unwrap() = Some((2, Error::ResultDropped));
    let (written, ..) = exported(&handle, DocumentShape::Whole).await;
    assert!(matches!(
        written,
        Err(ExportError::Query(Error::ResultDropped))
    ));
    *server.fails.lock().unwrap() = None;
    assert_eq!(
        exported(&handle, DocumentShape::Whole).await.0.unwrap(),
        1_000
    );
}

#[tokio::test]
async fn loaded_documents_are_written_as_the_grid_shows_them() {
    let server = Server::of(2_000);
    let handle = open(&server).await;
    let run = read(&handle);
    loaded(&run, 200).await;
    let kept = Kept::default();
    let written = run.export_loaded(Box::new(kept.clone())).await.unwrap();
    assert_eq!(
        (written.rows, written.warnings),
        (200, vec![Warning::NotReadToEnd])
    );
    let (columns, rows, finished) = std::mem::take(&mut *kept.0.lock().unwrap());
    assert_eq!((columns.len(), rows.len(), finished), (3, 200, true));
    assert_eq!(rows[3], [Value::Int(3), Value::Null, Value::Int(1)]);
}

#[tokio::test]
async fn documents_loaded_go_to_a_file_as_those_read_again_do() {
    let server = Server::of(1_500);
    let handle = open(&server).await;
    let run = read(&handle);
    loaded(&run, 200).await;
    let written = async |rows: Option<&[usize]>, shape: DocumentShape| {
        let kept = Kept::default();
        let rows = rows.map(|rows| rows.iter().copied().map(FileDocument::Loaded).collect());
        let written = run.export_documents(rows, shape, Box::new(kept.clone()));
        let written = written.await;
        let (columns, rows, finished) = std::mem::take(&mut *kept.0.lock().unwrap());
        let names: Vec<String> = columns.into_iter().map(|column| column.name).collect();
        (written, names, rows, finished)
    };
    server.heard();

    let (count, names, rows, finished) = written(None, DocumentShape::Whole).await;
    assert_eq!((count.unwrap(), rows.len(), finished), (200, 200, true));
    assert_eq!(names, ["document"]);
    assert_eq!(rows[199], [Value::Json(r#"{"n":199}"#.into())]);
    let picked = Some(&[7, 2, 7][..]);
    let (count, _, rows, _) = written(picked, DocumentShape::Whole).await;
    assert_eq!(count.unwrap(), 3);
    let whole = |n: i64| vec![Value::Json(format!("{{\"n\":{n}}}"))];
    assert_eq!(rows, [whole(7), whole(2), whole(7)]);

    let empty = Value::Text(String::new());
    let shape = |columns| DocumentShape::Columns {
        columns,
        missing: empty.clone(),
    };
    let (_, names, rows, _) = written(None, shape(None)).await;
    assert_eq!(names, ["n", "even", "third"]);
    assert_eq!(rows[1], [Value::Int(1), empty.clone(), empty.clone()]);
    assert_eq!(rows[6], [Value::Int(6), Value::Bool(true), Value::Null]);
    let some = Some(vec![column("third"), column("n")]);
    let (_, names, rows, _) = written(Some(&[9]), shape(some)).await;
    assert_eq!(names, ["third", "n"]);
    assert_eq!(rows, [[Value::Int(3), Value::Int(9)]]);

    let (nothing, names, rows, finished) = written(Some(&[]), shape(None)).await;
    assert_eq!((nothing.unwrap(), names.len()), (0, 3));
    assert_eq!((rows.len(), finished), (0, true));
    let (gone, _, _, finished) = written(Some(&[1, 200]), DocumentShape::Whole).await;
    let gone = gone.unwrap_err().to_string();
    assert!(gone.contains("no longer loaded"), "{gone}");
    assert!(!finished);
    assert_eq!(server.heard(), Vec::<String>::new());
}

#[tokio::test]
async fn a_file_of_the_documents_loaded_has_those_added_since_too() {
    let server = Server::of(20);
    let handle = open(&server).await;
    let run = read(&handle);
    loaded(&run, 20).await;
    let added = |text: &str| FileDocument::Added(DocumentBytes(text.into()));
    let picked = [
        added("1000 typed"),
        FileDocument::Loaded(6),
        added("1001"),
        added("1000 typed"),
    ];
    for (shape, wanted) in [
        (
            DocumentShape::Whole,
            ["1000", "6", "1001", "1000"].map(|n| vec![Value::Json(format!("{{\"n\":{n}}}"))]),
        ),
        (
            DocumentShape::Columns {
                columns: Some(vec![column("word"), column("n")]),
                missing: Value::Null,
            },
            [
                vec![Value::Text("typed".into()), Value::Int(1000)],
                vec![Value::Null, Value::Int(6)],
                vec![Value::Null, Value::Int(1001)],
                vec![Value::Text("typed".into()), Value::Int(1000)],
            ],
        ),
    ] {
        let kept = Kept::default();
        let picked = Some(picked.clone().into());
        let written = run.export_documents(picked, shape, Box::new(kept.clone()));
        assert_eq!(written.await.unwrap(), 4);
        assert_eq!(kept.0.lock().unwrap().1, wanted);
    }
}

#[tokio::test]
async fn a_file_of_the_documents_loaded_stops_when_it_cannot_be_written() {
    let server = Server::of(2_600);
    let handle = open(&server).await;
    let run = read(&handle);
    run.load_all();
    loaded(&run, 2_600).await;
    let kept = Kept::default();
    let written = run.export_documents(None, DocumentShape::Whole, Box::new(kept.clone()));
    let error = written.await.unwrap_err().to_string();
    assert_eq!(error, "cannot write the export: disk full");
    assert!(!kept.0.lock().unwrap().2);
}

#[tokio::test]
async fn each_kind_of_database_is_opened_in_its_own_way() {
    let server = Server::of(1);
    let (engine, handle) = open_with(&server, Settings::default()).await;
    assert!(engine.has_driver(Database::MongoDb));
    let secrets = Secrets::default();
    let refused = engine.open_points(&config(), &secrets).await.err().unwrap();
    assert_eq!(
        refused.to_string(),
        "not supported: MongoDB is read as documents, not as points"
    );
    let postgres = ConnectionConfig::new(DbKind::Postgres);
    let qdrant = ConnectionConfig::from_url("qdrant://localhost").unwrap().0;
    for (config, said) in [
        (
            &postgres,
            "not supported: PostgreSQL is read with SQL, not as documents",
        ),
        (&qdrant, "not supported: no driver for Qdrant"),
    ] {
        let opened = engine.open_documents(config, &secrets).await;
        assert_eq!(opened.err().unwrap().to_string(), said);
        let opened = engine.open_documents_alone(config, &secrets).await;
        assert_eq!(opened.err().unwrap().to_string(), said);
    }
    let texts = engine.document_texts(Database::MongoDb).unwrap();
    assert_eq!(texts.read_filter("x").unwrap().unwrap().0, b"x");
    for database in [Database::Qdrant, DbKind::Postgres.into()] {
        assert!(engine.document_texts(database).is_none());
    }
    let comparison = DocumentComparison::Null;
    let texts = handle.texts();
    let condition = texts.write_condition("a", &column("n"), &comparison);
    assert_eq!(condition.unwrap(), "a+n");
    assert!(texts.read_condition("a", &column("n")).is_none());
    assert_eq!(
        texts
            .names_in_filter("ab", 1, &[column("n")])
            .unwrap()
            .replace,
        0..1
    );
    let names = texts.names_in_pipeline("ab", 1, &[column("n")]);
    assert_eq!(names.unwrap().replace, 1..1);
    let edit = texts.start_pipeline("ab", "a", &[]).unwrap();
    assert_eq!((edit.replace, &*edit.text, edit.cursor), (0..2, "a", 0));
    assert_eq!(texts.lay_out("a", true).unwrap().text, "a\n");
    assert_eq!(texts.lay_out("a", false), None);
    assert_eq!(texts.mistaken_key("a", &[]), None);
    let refused = |code: &str| {
        Error::Database(DbError {
            code: Some(code.into()),
            message: "no".into(),
            detail: None,
            hint: None,
            position: None,
        })
    };
    assert_eq!(texts.refused(&refused("filter")), Some("no"));
    assert_eq!(texts.refused(&refused("rights")), None);
    assert_eq!(texts.refused(&Error::Cancelled), None);
}

//! A save of edited documents, on a driver made here that can go wrong at every step.
//! `document_save_db.rs` saves in a real MongoDB.

#[allow(dead_code)]
#[path = "common/documents.rs"]
mod fake;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use fake::{Fake, Server, Trouble, column, config, loaded, open, orders, secrets, until};
use qd_core::{
    ChangedKey, CollectionKind, ConnectionConfig, DocumentBytes, DocumentChange,
    DocumentCollection, DocumentQuery, DocumentRead, DocumentStep, DocumentValue, Error,
    NewDocument, NoDocumentEdit, Value, WriteRefusal,
};
use qd_engine::DocumentRow::{Changed, Deleted, New};
use qd_engine::{
    DeletedDocument, DocumentEdits, DocumentProblem, DocumentRow, DocumentSaveError,
    DocumentSavePlan, DocumentsHandle, DocumentsReadOnly, DocumentsSaved, EditedDocument, Engine,
    ResultBuffer, SavedDocument, Settings,
};

fn collection(kind: CollectionKind) -> DocumentCollection {
    DocumentCollection {
        name: "orders".into(),
        kind,
        capped: false,
        raw: DocumentBytes(Vec::new()),
    }
}

fn change(word: Option<&str>) -> DocumentChange {
    DocumentChange {
        at: vec![DocumentStep::Key("word".into())],
        to: word.map(|word| DocumentValue(DocumentBytes(word.into()))),
    }
}

/// `(row, the document as read, the new word)`.
fn edits(documents: &[(usize, &str, Option<&str>)]) -> DocumentEdits {
    let edited = |&(row, read, word): &(usize, &str, Option<&str>)| EditedDocument {
        row,
        document: DocumentBytes(read.into()),
        changes: vec![change(word)],
    };
    DocumentEdits {
        name: orders(),
        collection: collection(CollectionKind::Collection),
        server: "shop-dev".into(),
        filter: None,
        documents: documents.iter().map(edited).collect(),
        deleted: Vec::new(),
        inserted: Vec::new(),
    }
}

fn deleted(documents: &[(usize, &str)]) -> Vec<DeletedDocument> {
    let deleted = |&(row, read): &(usize, &str)| DeletedDocument {
        row,
        document: DocumentBytes(read.into()),
    };
    documents.iter().map(deleted).collect()
}

/// With this id made for it, as [`Fake`] has words for its only key.
fn new(id: &str, word: Option<&str>) -> NewDocument {
    NewDocument {
        id: DocumentValue(DocumentBytes(id.into())),
        from: None,
        changes: word.map(|word| change(Some(word))).into_iter().collect(),
    }
}

fn every<'a>(read: &'a [String], word: Option<&'a str>) -> Vec<(usize, &'a str, Option<&'a str>)> {
    let rows = read.iter().enumerate();
    rows.map(|(row, read)| (row, read.as_str(), word)).collect()
}

/// Three orders in the rows 2, 3 and 6, to be saved as `sent`.
fn three(handle: &DocumentsHandle) -> Arc<DocumentSavePlan> {
    let sent = Some("sent");
    let edits = edits(&[
        (1, "10 paid", sent),
        (2, "20 paid", sent),
        (5, "30 new", sent),
    ]);
    Arc::new(handle.prepare_save(edits).unwrap())
}

async fn shop(alone: bool) -> (Arc<Server>, DocumentsHandle) {
    let server = Server::of(0);
    server.kept.alone.store(alone, Ordering::SeqCst);
    let documents = [(10, "paid"), (20, "paid"), (30, "new"), (40, "paid")];
    server.kept.fill(&documents);
    let handle = open(&server).await;
    (server, handle)
}

fn saved_rows(documents: &[(DocumentRow, Option<&str>)]) -> Vec<SavedDocument> {
    let saved = |&(row, document): &(DocumentRow, Option<&str>)| SavedDocument {
        row,
        document: document.map(|document| DocumentBytes(document.into())),
        outside_filter: false,
    };
    documents.iter().map(saved).collect()
}

fn saved(documents: &[(usize, Option<&'static str>)]) -> Vec<SavedDocument> {
    let changed = |&(row, document): &(usize, Option<&'static str>)| (Changed(row), document);
    saved_rows(&documents.iter().map(changed).collect::<Vec<_>>())
}

fn refusal(said: &str) -> WriteRefusal {
    WriteRefusal {
        busy: false,
        keys: vec!["word".into()],
        said: said.into(),
    }
}

fn busy() -> WriteRefusal {
    WriteRefusal {
        busy: true,
        ..refusal("Write conflict")
    }
}

async fn in_time<T>(work: impl Future<Output = T>) -> T {
    let work = tokio::time::timeout(Duration::from_secs(10), work);
    work.await.expect("the save ended in time")
}

const UNTOUCHED: [&str; 4] = ["10 paid", "20 paid", "30 new", "40 paid"];

#[tokio::test]
async fn documents_are_read_again_and_saved_together() {
    let (server, handle) = shop(false).await;
    let plan = three(&handle);
    assert!(plan.together());
    assert_eq!(plan.collection(), &orders());
    assert_eq!(
        plan.commands().collect::<Vec<_>>(),
        [
            (Changed(1), "orders: 10 sent"),
            (Changed(2), "orders: 20 sent"),
            (Changed(5), "orders: 30 sent")
        ]
    );
    assert_eq!(
        server.heard(),
        [] as [&str; 0],
        "nothing is sent for the preview"
    );
    let done = in_time(handle.save(plan)).await.unwrap();
    let all = [
        (1, Some("10 sent")),
        (2, Some("20 sent")),
        (5, Some("30 sent")),
    ];
    assert_eq!(done.documents, saved(&all));
    assert_eq!(
        server.heard(),
        [
            "w connect",
            "w exists",
            "w begin",
            "w find 3",
            "w update 10 sent",
            "w update 20 sent",
            "w update 30 sent",
            "w commit",
            "w find 3",
            "w rest"
        ]
    );
    assert_eq!(
        server.kept.has(),
        ["10 sent", "20 sent", "30 sent", "40 paid"]
    );
}

#[tokio::test]
async fn a_server_without_transactions_and_a_capped_collection_save_one_after_another() {
    for capped in [false, true] {
        let (server, handle) = shop(!capped).await;
        let mut edits = edits(&[(0, "10 paid", Some("sent")), (3, "40 paid", None)]);
        edits.collection.capped = capped;
        let plan = handle.prepare_save(edits).unwrap();
        assert!(!plan.together());
        let done = in_time(handle.save(Arc::new(plan))).await.unwrap();
        assert_eq!(
            done.documents,
            saved(&[(0, Some("10 sent")), (3, Some("40"))])
        );
        assert_eq!(
            server.heard(),
            [
                "w connect",
                "w exists",
                "w find 2",
                "w update 10 sent",
                "w update 40",
                "w find 2",
                "w rest"
            ]
        );
        assert_eq!(server.kept.has(), ["10 sent", "20 paid", "30 new", "40"]);
    }
}

#[tokio::test]
async fn what_cannot_be_saved_is_refused_before_anything_is_sent() {
    let (server, handle) = shop(false).await;
    let refused = |edits| handle.prepare_save(edits).unwrap_err();

    let twice = refused(edits(&[
        (1, "10 paid", Some("sent")),
        (4, "10 paid", Some("lost")),
    ]));
    assert_eq!(
        twice.to_string(),
        "Can't save: rows 2 and 5 are the same document. Edit only one of them."
    );
    let mut id = edits(&[(2, "10 paid", Some("sent"))]);
    id.documents[0].changes[0].at = vec![DocumentStep::Key("_id".into())];
    let why = NoDocumentEdit::Id;
    let error = refused(id);
    assert_eq!(
        error,
        DocumentSaveError::NotEditable {
            row: Changed(2),
            why
        }
    );
    assert_eq!(
        error.to_string(),
        "Can't save row 3. _id can't be changed. Duplicate the document to give it another one."
    );

    let find = DocumentRead::default();
    for (kind, short, long) in [
        (
            CollectionKind::View { on: None },
            "Read-only: orders is a view",
            "Can't save: orders is a view.",
        ),
        (
            CollectionKind::TimeSeries,
            "Read-only: orders is a time series collection",
            "Can't save: orders is a time series collection.",
        ),
    ] {
        let collection = collection(kind);
        let why = handle.editable(&collection, &find).unwrap_err();
        assert_eq!(why.to_string(), short);
        let mut edits = edits(&[(0, "10 paid", Some("sent"))]);
        edits.collection = collection;
        assert_eq!(refused(edits).to_string(), long);
    }
    let plain = collection(CollectionKind::Collection);
    assert_eq!(handle.editable(&plain, &find), Ok(()));
    let pipeline = DocumentRead::Pipeline(Vec::new());
    let why = handle.editable(&plain, &pipeline).unwrap_err();
    assert_eq!(why, DocumentsReadOnly::Pipeline);
    assert_eq!(why.to_string(), "Read-only: result of a pipeline");
    assert_eq!(server.heard(), [] as [&str; 0]);
}

#[tokio::test]
async fn changes_that_change_nothing_are_not_sent() {
    let (server, handle) = shop(false).await;
    let same = Some("paid");
    let edits = edits(&[
        (0, "10 paid", same),
        (1, "10 paid", same),
        (2, "20 paid", None),
    ]);
    let plan = handle.prepare_save(edits).unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<_>>(),
        [(Changed(2), "orders: 20")]
    );

    let nothing = handle.prepare_save(self::edits(&[(0, "10 paid", same)]));
    let nothing = nothing.unwrap();
    assert_eq!(nothing.commands().len(), 0);
    let done = in_time(handle.save(Arc::new(nothing))).await.unwrap();
    assert!(done.documents.is_empty());
    assert_eq!(server.heard(), [] as [&str; 0]);
}

#[tokio::test]
async fn a_read_only_connection_saves_nothing() {
    let server = Server::of(0);
    let engine = Engine::new(Vec::new(), Settings::default())
        .with_document_drivers(vec![Box::new(Fake(Arc::clone(&server)))]);
    let config = ConnectionConfig {
        read_only: true,
        ..config()
    };
    let handle = engine.open_documents(&config, &secrets()).await.unwrap();
    let collection = collection(CollectionKind::Collection);
    let why = handle.editable(&collection, &DocumentRead::default());
    let why = why.unwrap_err();
    assert_eq!(why, DocumentsReadOnly::Connection);
    assert_eq!(why.to_string(), "Read-only connection");
    let edits = edits(&[(0, "10 paid", Some("sent"))]);
    assert_eq!(
        handle.prepare_save(edits).unwrap_err().to_string(),
        "Can't save: this connection is read-only in querydo."
    );
    assert_eq!(server.heard(), [] as [&str; 0]);
}

/// A save that saved nothing: the message, and that the server keeps what it had.
async fn nothing_saved(
    alone: bool,
    trouble: Vec<(&'static str, Trouble)>,
) -> (String, Vec<String>) {
    let (server, handle) = shop(alone).await;
    server.kept.expect(trouble);
    let error = in_time(handle.save(three(&handle))).await.unwrap_err();
    assert!(error.saved().is_empty());
    assert!(
        server.kept.trouble.lock().unwrap().is_empty(),
        "all of it met"
    );
    let theirs = |it: &String| it.ends_with("theirs") || UNTOUCHED.contains(&it.as_str());
    let has = server.kept.has();
    assert!(has.iter().all(theirs), "{has:?}");
    (error.to_string(), server.heard())
}

#[tokio::test]
async fn a_document_someone_else_changed_stops_the_save() {
    for alone in [false, true] {
        for (trouble, said) in [
            (
                Trouble::Before(20, Some("theirs")),
                "Nothing was saved. Row 3 changed since it was read: word is now theirs. Your \
                 edits are kept.",
            ),
            (
                Trouble::Before(30, None),
                "Nothing was saved. Row 6 was deleted by someone else. Your edits are kept.",
            ),
        ] {
            let (message, heard) = nothing_saved(alone, vec![("find", trouble)]).await;
            assert_eq!(message, said);
            assert!(
                !heard.iter().any(|it| it.starts_with("w update")),
                "{heard:?}"
            );
            assert_eq!(heard.last().unwrap(), "w rest");
        }
        // One that nobody edited here does not matter.
        let (server, handle) = shop(alone).await;
        server.kept.expect([("find", Trouble::Before(40, None))]);
        let done = in_time(handle.save(three(&handle))).await;
        assert_eq!(done.unwrap().documents.len(), 3);
    }
}

#[tokio::test]
async fn a_refusal_in_a_transaction_undoes_all_of_it() {
    let refused = |refusal| vec![("update", Trouble::Refused(refusal))];
    for (refusal, said) in [
        (
            refusal("the rules of this collection refuse total: -5, it must be 0 or more"),
            "Nothing was saved. Row 2: the rules of this collection refuse total: -5, it must be \
             0 or more. Your edits are kept.",
        ),
        (
            busy(),
            "Nothing was saved. Another program is changing row 2 right now. Save again in a \
             moment. Your edits are kept.",
        ),
    ] {
        let (message, heard) = nothing_saved(false, refused(refusal)).await;
        assert_eq!(message, said);
        let end = ["w update 10 sent", "w rest"];
        assert_eq!(heard[heard.len() - 2..], end, "nothing after it is sent");
    }
    // Refused as a whole, once every command was taken.
    for (refusal, said) in [
        (
            refusal("Transaction 1 has been aborted"),
            "Nothing was saved. The server refused to commit: Transaction 1 has been aborted. \
             Your edits are kept.",
        ),
        (
            busy(),
            "Nothing was saved. Another program is changing one of these documents right now. \
             Save again in a moment. Your edits are kept.",
        ),
    ] {
        let trouble = vec![("commit", Trouble::Refused(refusal))];
        assert_eq!(nothing_saved(false, trouble).await.0, said);
    }
}

#[tokio::test]
async fn without_a_transaction_a_save_stops_at_the_first_refusal() {
    let (server, handle) = shop(true).await;
    let why = refusal("another document already has word: sent");
    server.kept.expect([
        ("update", Trouble::Before(40, Some("theirs"))),
        ("update", Trouble::Refused(why)),
    ]);
    let error = in_time(handle.save(three(&handle))).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Saved 1 of 3 documents, then stopped. Row 3: another document already has word: sent. \
         Rows 3 and 6 are not saved and keep your edits."
    );
    assert_eq!(error.saved(), saved(&[(1, Some("10 sent"))]));
    assert_eq!(
        server.kept.has(),
        ["10 sent", "20 paid", "30 new", "40 theirs"]
    );
    assert!(!server.heard().contains(&"w update 30 sent".into()));
}

/// Without a transaction another program can come between the look and the command. The command
/// says what the document was, so it does nothing then.
#[tokio::test]
async fn a_change_between_the_look_and_the_command_is_found_by_the_command() {
    for (word, said) in [
        (
            Some("theirs"),
            "Row 2 changed since it was read: word is now theirs.",
        ),
        (None, "Row 2 was deleted by someone else."),
    ] {
        let trouble = vec![("update", Trouble::Before(10, word))];
        let (message, _) = nothing_saved(true, trouble).await;
        let said = format!("Nothing was saved. {said} Your edits are kept.");
        assert_eq!(message, said);
    }
    // Changed, and changed back before the second look.
    let back = vec![
        ("update", Trouble::Before(10, Some("theirs"))),
        ("find", Trouble::Before(10, Some("paid"))),
    ];
    let (server, handle) = shop(true).await;
    server.kept.expect(back);
    let error = in_time(handle.save(three(&handle))).await.unwrap_err();
    let problem = DocumentProblem::Changed(None);
    assert_eq!(
        error,
        DocumentSaveError::Document {
            row: Changed(1),
            problem
        }
    );
    assert_eq!(
        error.to_string(),
        "Nothing was saved. Row 2 changed since it was read. Your edits are kept."
    );
}

fn lost(done: bool) -> Trouble {
    Trouble::Lost { done }
}

#[tokio::test]
async fn a_connection_lost_before_the_commit_saved_nothing() {
    let said = "Nothing was saved: connection lost: the cable is out. Your edits are kept.";
    for at in ["connect", "exists", "find", "update"] {
        let (message, heard) = nothing_saved(false, vec![(at, lost(true))]).await;
        assert_eq!(message, said, "{at}");
        assert!(!heard.contains(&"w settle".into()), "{at}");
        assert_eq!(heard.last().unwrap(), "w rest", "{at}");
    }
    for at in ["connect", "exists", "find"] {
        let (message, _) = nothing_saved(true, vec![(at, lost(false))]).await;
        assert_eq!(message, said, "{at}");
    }
}

#[tokio::test]
async fn a_commit_without_an_answer_is_asked_about() {
    let (server, handle) = shop(false).await;
    server.kept.expect([("commit", lost(true))]);
    let error = in_time(handle.save(three(&handle))).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "The connection was lost while saving. querydo read the 3 documents again: all 3 were \
         saved."
    );
    let all = [
        (1, Some("10 sent")),
        (2, Some("20 sent")),
        (5, Some("30 sent")),
    ];
    assert_eq!(error.saved(), saved(&all));
    let heard = server.heard();
    assert_eq!(
        heard[heard.len() - 4..],
        ["w commit", "w settle", "w find 3", "w rest"],
        "the commit is not sent again"
    );

    let (message, _) = nothing_saved(false, vec![("commit", lost(false))]).await;
    assert_eq!(
        message,
        "The connection was lost while saving. querydo asked the server about the 3 documents \
         again: none of them was saved. Your edits are kept."
    );
}

#[tokio::test]
async fn a_command_without_an_answer_is_looked_up_in_its_document() {
    for (done, kept, said) in [
        (
            true,
            ["10 sent", "20 sent", "30 new", "40 paid"],
            "2 of 3 saved. Row 6 is not saved and keeps your edits.",
        ),
        (
            false,
            ["10 sent", "20 paid", "30 new", "40 paid"],
            "1 of 3 saved. Rows 3 and 6 are not saved and keep your edits.",
        ),
    ] {
        let (server, handle) = shop(true).await;
        server.kept.expect([
            ("update", Trouble::Before(99, None)),
            ("update", lost(done)),
        ]);
        let error = in_time(handle.save(three(&handle))).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "The connection was lost while saving. querydo asked the server about the 3 \
                 documents again: {said}"
            )
        );
        assert_eq!(server.kept.has(), kept);
        assert_eq!(error.saved().len(), if done { 2 } else { 1 });
        assert!(!server.heard().contains(&"w update 30 sent".into()));
    }
    let (server, handle) = shop(true).await;
    server.kept.expect([("update", lost(true))]);
    let one = handle.prepare_save(edits(&[(0, "10 paid", Some("sent"))]));
    let error = in_time(handle.save(Arc::new(one.unwrap()))).await;
    assert_eq!(
        error.unwrap_err().to_string(),
        "The connection was lost while saving. querydo read the document again: it was saved."
    );
}

#[tokio::test]
async fn a_server_that_does_not_answer_leaves_it_open_until_it_does() {
    let (server, handle) = shop(false).await;
    server.kept.expect([
        ("commit", lost(true)),
        ("settle", lost(false)),
        ("settle", lost(false)),
    ]);
    let said = "The connection was lost while saving, and shop-dev does not answer. It is not \
                known whether the 3 documents were saved. Your edits are kept.";
    let error = in_time(handle.save(three(&handle))).await.unwrap_err();
    assert_eq!(error.to_string(), said);
    assert!(error.saved().is_empty());
    let error = in_time(handle.check_save()).await.unwrap_err();
    assert_eq!(error.to_string(), said);
    server.heard();
    let error = in_time(handle.check_save()).await.unwrap_err();
    assert_eq!(error.saved().len(), 3);
    assert_eq!(server.heard(), ["w settle", "w find 3", "w rest"]);
    // It is known now, and there is nothing more to ask.
    let error = in_time(handle.check_save()).await.unwrap_err();
    assert!(matches!(
        error,
        DocumentSaveError::Query(Error::Unsupported(_))
    ));

    let (server, handle) = shop(true).await;
    server.kept.expect([
        ("update", Trouble::Before(99, None)),
        ("update", lost(false)),
        ("settle", lost(false)),
    ]);
    let error = in_time(handle.save(three(&handle))).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "The connection was lost while saving, and shop-dev does not answer. 1 of 3 documents \
         saved. It is not known whether row 3 was saved. Row 6 is not saved. Your edits are kept."
    );
    assert_eq!(error.saved(), saved(&[(1, None)]));
    let error = in_time(handle.check_save()).await.unwrap_err();
    assert_eq!(error.saved(), saved(&[(1, Some("10 sent"))]));
}

#[tokio::test]
async fn a_cancel_says_what_the_server_has() {
    for (alone, at, done, said) in [
        (
            false,
            "connect",
            false,
            "Nothing was saved: the save was cancelled. Your edits are kept.",
        ),
        (
            false,
            "update",
            true,
            "Nothing was saved: the save was cancelled. Your edits are kept.",
        ),
        (
            false,
            "commit",
            true,
            "The save was cancelled. querydo read the 3 documents again: all 3 were saved.",
        ),
        (
            false,
            "commit",
            false,
            "The save was cancelled. querydo asked the server about the 3 documents again: none \
             of them was saved. Your edits are kept.",
        ),
        (
            true,
            "update",
            true,
            "The save was cancelled. querydo asked the server about the 3 documents again: 1 of \
             3 saved. Rows 3 and 6 are not saved and keep your edits.",
        ),
    ] {
        let (server, handle) = shop(alone).await;
        server.kept.expect([(at, Trouble::Hangs { done })]);
        let save = handle.save(three(&handle));
        let cancel = async {
            server.arrived.notified().await;
            handle.cancel_save().await.unwrap();
        };
        let (error, ()) = in_time(async { tokio::join!(save, cancel) }).await;
        assert_eq!(error.unwrap_err().to_string(), said, "{at}");
    }
    // With no save on its way there is nothing to stop.
    let (_server, handle) = shop(false).await;
    handle.cancel_save().await.unwrap();
}

#[tokio::test]
async fn a_save_goes_on_when_nobody_waits_and_no_second_one_starts_beside_it() {
    let (server, handle) = shop(true).await;
    server
        .kept
        .expect([("update", Trouble::Hangs { done: true })]);
    drop(handle.save(three(&handle)));
    server.arrived.notified().await;
    let second = in_time(handle.save(three(&handle))).await.unwrap_err();
    assert_eq!(second, DocumentSaveError::Busy);
    assert_eq!(second.to_string(), "Another save is still under way.");
    handle.cancel_save().await.unwrap();
    in_time(async {
        while server.heard.lock().unwrap().last().unwrap() != "w rest" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(
        server.kept.has(),
        ["10 sent", "20 paid", "30 new", "40 paid"]
    );
}

#[tokio::test]
async fn one_writer_makes_every_save_of_a_tab() {
    let (server, handle) = shop(false).await;
    server
        .kept
        .expect([("commit", lost(true)), ("settle", lost(false))]);
    let unknown = in_time(handle.save(three(&handle))).await.unwrap_err();
    assert!(matches!(unknown, DocumentSaveError::Unknown { .. }));
    // A save after it leaves nothing to ask about.
    let edits = edits(&[(1, "10 sent", Some("back"))]);
    let plan = Arc::new(handle.prepare_save(edits).unwrap());
    let done = in_time(handle.save(plan)).await.unwrap();
    assert_eq!(done.documents, saved(&[(1, Some("10 back"))]));
    assert!(in_time(handle.check_save()).await.is_err());
    assert_eq!(server.kept.writers.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_server_of_another_kind_than_at_the_preview_saves_nothing() {
    for alone in [false, true] {
        let (server, handle) = shop(alone).await;
        let plan = three(&handle);
        server.kept.alone.store(!alone, Ordering::SeqCst);
        let error = in_time(handle.save(plan)).await.unwrap_err();
        assert_eq!(error, DocumentSaveError::Stale);
        assert_eq!(server.heard(), ["w connect", "w rest"]);
    }
}

#[tokio::test]
async fn a_saved_document_that_cannot_be_read_again_is_saved_all_the_same() {
    let (server, handle) = shop(false).await;
    let first_look = ("find", Trouble::Before(99, None));
    server.kept.expect([first_look, ("find", lost(false))]);
    let done = in_time(handle.save(three(&handle))).await.unwrap();
    assert_eq!(done.documents, saved(&[(1, None), (2, None), (5, None)]));
}

#[tokio::test]
async fn many_documents_are_read_again_in_parts() {
    let server = Server::of(0);
    let documents: Vec<(i64, &str)> = (0..250).map(|id| (id, "paid")).collect();
    server.kept.fill(&documents);
    let handle = open(&server).await;
    let read: Vec<String> = server.kept.has();
    let sent = Some("sent");
    let rows = every(&read, sent);
    let plan = Arc::new(handle.prepare_save(edits(&rows)).unwrap());
    let DocumentsSaved { documents, .. } = in_time(handle.save(plan)).await.unwrap();
    assert_eq!(documents.len(), 250);
    assert!(
        documents
            .iter()
            .enumerate()
            .all(|(row, it)| it.row == Changed(row) && it.document.is_some())
    );
    let heard = server.heard();
    assert_eq!(heard[3..6], ["w find 100", "w find 100", "w find 50"]);

    // A message names the first rows only.
    server.kept.alone.store(true, Ordering::SeqCst);
    let handle = open(&server).await;
    let read = server.kept.has();
    let rows = every(&read, None);
    let plan = Arc::new(handle.prepare_save(edits(&rows)).unwrap());
    server.kept.expect([
        ("update", Trouble::Before(300, None)),
        ("update", lost(false)),
    ]);
    let error = in_time(handle.save(plan)).await.unwrap_err();
    let rows = "Rows 2, 3, 4, 5, 6 and 244 more are not saved and keep your edits.";
    assert!(error.to_string().ends_with(rows), "{error}");
}

#[tokio::test]
async fn one_document_is_read_again() {
    let (server, handle) = shop(false).await;
    let paid = DocumentBytes(b"10 paid".to_vec());
    server.kept.fill(&[(10, "sent")]);
    let now = handle.read_again(&orders(), &paid).await.unwrap();
    assert_eq!(now.unwrap().0, b"10 sent");
    server.kept.fill(&[(20, "sent")]);
    assert_eq!(handle.read_again(&orders(), &paid).await.unwrap(), None);
    assert_eq!(server.heard(), ["documents", "documents"]);
}

#[tokio::test]
async fn saved_documents_take_their_place_in_every_view_of_the_result() {
    let server = Server::of(3_000);
    let handle = open(&server).await;
    let run = handle.read(&orders(), DocumentQuery::default(), Vec::new());
    run.want_rows(1_100);
    loaded(&run, 1_100).await;
    let buffer = run.buffer();
    let view = buffer
        .with_columns(vec![column("n"), column("word")])
        .unwrap();
    let cells = |row: usize| view.rows(row..row + 1).get(0).unwrap().clone();
    assert_eq!(cells(5), [Value::Int(5), Value::Null]);
    assert!(view.rows(5..6).is_missing(0, 1));
    assert_eq!(view.usual_kind(&["word".into()]), None);
    let before = buffer.len();

    let new = |id: usize| DocumentBytes(format!("{id} a longer word").into_bytes());
    buffer.replace_documents([(5, new(5)), (1_150, new(1_150)), (99_999, new(1))]);
    let word = Value::Text("a longer word".into());
    assert_eq!(cells(5), [Value::Int(5), word.clone()]);
    assert_eq!(cells(1_150)[1], word);
    assert_eq!(cells(6), [Value::Int(6), Value::Null]);
    assert_eq!(view.usual_kind(&["word".into()]), Some("string"));
    assert_eq!(buffer.len(), before);
    assert_eq!(handle.memory_used(), buffer.estimated_bytes());

    // Cells already on screen are read again once.
    server.cells_read.store(0, Ordering::SeqCst);
    for _ in 0..3 {
        cells(5);
    }
    assert_eq!(server.cells_read.load(Ordering::SeqCst), 0);

    let typed = DocumentChange {
        at: vec![DocumentStep::Key("word".into())],
        to: Some(DocumentValue(DocumentBytes(b"typed".to_vec()))),
    };
    let changes = view.with_change(5, &[], typed).unwrap().unwrap();
    let edited = view.edited(5, &changes).unwrap().unwrap();
    assert_eq!(edited.len(), 1);
    assert_eq!(edited.document_columns(), view.document_columns());
    let shown = edited.rows(0..1).get(0).unwrap().clone();
    assert_eq!(shown, [Value::Int(5), Value::Text("typed".into())]);
    assert_eq!(cells(5)[1], word);
    assert_eq!(handle.memory_used(), buffer.estimated_bytes());
    assert!(view.edited(99_999, &changes).is_none());

    let steps = view.steps(5, &[1]).unwrap();
    assert_eq!(view.may_edit(5, &steps), Some(Ok(())));
    let id = [DocumentStep::Key("n".into())];
    assert_eq!(view.may_edit(5, &id), Some(Err(NoDocumentEdit::Id)));
    assert_eq!(view.edited_text(5, &steps).unwrap().text, "a longer word");
    assert_eq!(view.edited_text(6, &steps), None);
    assert_eq!(view.steps(99_999, &[1]), None);
    let texts = handle.texts();
    let typed = texts.read_value("sent", "string").unwrap();
    assert_eq!(typed.0.0, b"sent");
    assert_eq!(texts.null_value().0.0, b"null");
    assert_eq!(texts.new_id().0.0, b"1000");
    let wrong = texts.read_value("", "string").unwrap_err();
    assert_eq!(wrong.to_string(), "Type a word.");
    run.load_all();
    until(&run, |status| status.state.is_final()).await;
    drop((run, view));
    assert_eq!(handle.memory_used(), 0);
}

#[tokio::test]
async fn a_new_document_is_edited_as_one_that_was_read() {
    let server = Server::of(3);
    let handle = open(&server).await;
    let run = handle.read(&orders(), DocumentQuery::default(), Vec::new());
    loaded(&run, 3).await;
    let columns = vec![column("n"), column("word")];
    let read = run.buffer().with_columns(columns).unwrap();
    let used = handle.memory_used();
    let id = [DocumentStep::Key("_id".into())];
    let typed_id = |id: Option<&str>| DocumentChange {
        at: vec![DocumentStep::Key("_id".into())],
        ..change(id)
    };
    let cells = |buffer: &ResultBuffer| buffer.rows(0..1).get(0).unwrap().clone();
    let text = |text: &str| Value::Text(text.into());

    let empty = read.new_document(None).unwrap().unwrap();
    assert_eq!(cells(&empty), [Value::Int(1000), Value::Null]);
    let copy = read.new_document(Some(DocumentBytes(b"2 open".to_vec())));
    let copy = copy.unwrap().unwrap();
    assert_eq!(cells(&copy), [Value::Int(1000), text("open")]);
    assert_eq!(copy.document_columns(), read.document_columns());
    assert_eq!((copy.len(), handle.memory_used()), (1, used));

    // Its id is the one made here until another is typed.
    assert_eq!(copy.may_edit(0, &id), Some(Ok(())));
    assert_eq!(read.may_edit(0, &id), Some(Err(NoDocumentEdit::Id)));
    assert!(copy.is_made_id(&id) && !read.is_made_id(&id));
    assert!(!copy.is_made_id(&[DocumentStep::Key("word".into())]));
    let changes = copy.with_change(0, &[], typed_id(Some("7"))).unwrap();
    let changes = changes.unwrap();
    let edited = copy.edited(0, &changes).unwrap().unwrap();
    assert_eq!(cells(&edited), [Value::Int(7), text("open")]);
    assert!(!edited.is_made_id(&id));
    assert_eq!(edited.may_edit(0, &id), Some(Ok(())));
    let narrow = edited.with_columns(vec![column("n")]).unwrap();
    assert_eq!(narrow.may_edit(0, &id), Some(Ok(())));
    let back = copy.with_change(0, &[], typed_id(None)).unwrap().unwrap();
    assert!(copy.edited(0, &back).unwrap().unwrap().is_made_id(&id));

    let new = copy.to_insert(changes.clone()).unwrap();
    assert_eq!(new.from, Some(DocumentBytes(b"1000 open".to_vec())));
    assert_eq!(new.id.0.0, b"1000");
    assert_eq!(new.changes, changes);
    assert_eq!(read.to_insert(changes), None);

    // Saved, it is as any other.
    let stored = read.alone(DocumentBytes(b"7 open".to_vec())).unwrap();
    assert_eq!(cells(&stored), [Value::Int(7), text("open")]);
    assert_eq!(stored.may_edit(0, &id), Some(Err(NoDocumentEdit::Id)));
    assert!(!stored.is_made_id(&id));
    assert_eq!(stored.to_insert(Vec::new()), None);
}

#[test]
fn a_key_that_is_gone_is_said_so() {
    let gone = ChangedKey {
        name: "coupon".into(),
        now: None,
    };
    let problem = DocumentProblem::Changed(Some(gone));
    let error = DocumentSaveError::Document {
        row: Changed(0),
        problem,
    };
    assert_eq!(
        error.to_string(),
        "Nothing was saved. Row 1 changed since it was read: coupon is no longer there. Your \
         edits are kept."
    );
}

/// Two orders to delete, one to change and two new ones, given in another order.
fn every_kind(handle: &DocumentsHandle) -> Arc<DocumentSavePlan> {
    let edits = DocumentEdits {
        inserted: vec![new("7", Some("new")), new("8", None)],
        deleted: deleted(&[(3, "40 paid"), (0, "10 paid")]),
        ..edits(&[(2, "30 new", Some("sent"))])
    };
    Arc::new(handle.prepare_save(edits).unwrap())
}

#[tokio::test]
async fn documents_are_deleted_then_changed_then_inserted() {
    for alone in [false, true] {
        let (server, handle) = shop(alone).await;
        let plan = every_kind(&handle);
        assert_eq!(
            plan.commands().collect::<Vec<_>>(),
            [
                (Deleted(3), "orders - 40"),
                (Deleted(0), "orders - 10"),
                (Changed(2), "orders: 30 sent"),
                (New(0), "orders + 7 new"),
                (New(1), "orders + 8")
            ]
        );
        let done = in_time(handle.save(plan)).await.unwrap();
        let all = [
            (Deleted(3), None),
            (Deleted(0), None),
            (Changed(2), Some("30 sent")),
            (New(0), Some("7 new")),
            (New(1), Some("8")),
        ];
        assert_eq!(done.documents, saved_rows(&all));
        let mut heard = server.heard();
        heard.retain(|it| it != "w begin" && it != "w commit");
        assert_eq!(
            heard,
            [
                "w connect",
                "w exists",
                "w find 3",
                "w delete 2",
                "w update 30 sent",
                "w insert 7 new",
                "w insert 8",
                "w find 3",
                "w rest"
            ]
        );
        assert_eq!(server.kept.has(), ["7 new", "8", "20 paid", "30 sent"]);
    }
}

#[tokio::test]
async fn a_new_document_may_take_the_id_of_one_that_goes() {
    let (server, handle) = shop(false).await;
    let id = DocumentChange {
        at: vec![DocumentStep::Key("_id".into())],
        ..change(Some("10"))
    };
    let mut again = new("7", Some("again"));
    again.changes.push(id);
    let edits = DocumentEdits {
        deleted: deleted(&[(0, "10 paid")]),
        inserted: vec![again],
        ..edits(&[])
    };
    let plan = Arc::new(handle.prepare_save(edits).unwrap());
    let done = in_time(handle.save(plan)).await.unwrap();
    let all = [(Deleted(0), None), (New(0), Some("10 again"))];
    assert_eq!(done.documents, saved_rows(&all));
    assert_eq!(
        server.kept.has(),
        ["10 again", "20 paid", "30 new", "40 paid"]
    );
}

#[tokio::test]
async fn a_document_that_goes_is_not_changed_too() {
    let (_server, handle) = shop(false).await;
    let both = |edited: &[(usize, &str, Option<&str>)], gone: &[(usize, &str)]| {
        handle.prepare_save(DocumentEdits {
            deleted: deleted(gone),
            ..edits(edited)
        })
    };
    let sent = Some("sent");
    let edited = [(0, "10 paid", sent), (1, "20 paid", sent)];
    let plan = both(&edited, &[(0, "10 paid")]).unwrap();
    assert_eq!(
        plan.commands().collect::<Vec<_>>(),
        [(Deleted(0), "orders - 10"), (Changed(1), "orders: 20 sent")]
    );
    // A read shows a document twice when it moved meanwhile.
    let twice = both(&[(4, "10 paid", sent)], &[(0, "10 paid")]).unwrap_err();
    let same = DocumentSaveError::SameDocument {
        first: 0,
        second: 4,
    };
    assert_eq!(twice, same);
    let plan = both(&[], &[(0, "10 paid"), (4, "10 paid")]).unwrap();
    let done = in_time(handle.save(Arc::new(plan))).await.unwrap();
    assert_eq!(done.documents.len(), 2);
}

#[tokio::test]
async fn a_new_document_that_cannot_be_is_refused_before_anything_is_sent() {
    let (server, handle) = shop(false).await;
    let mut wrong = new("8", Some("new"));
    wrong.changes[0].at = vec![DocumentStep::Key("n".into())];
    let edits = DocumentEdits {
        inserted: vec![new("7", None), wrong],
        ..edits(&[])
    };
    let error = handle.prepare_save(edits).unwrap_err();
    assert!(
        error.to_string().starts_with("Can't save new row 2. "),
        "{error}"
    );
    let mut duplicate = new("9", None);
    duplicate.from = Some(DocumentBytes(b"10 paid".to_vec()));
    let edits = DocumentEdits {
        inserted: vec![duplicate],
        ..self::edits(&[])
    };
    let plan = handle.prepare_save(edits).unwrap();
    assert_eq!(plan.commands().next(), Some((New(0), "orders + 9 paid")));
    assert_eq!(server.heard(), [] as [&str; 0]);
}

#[tokio::test]
async fn one_save_deletes_ten_thousand_documents_at_most() {
    let (server, handle) = shop(false).await;
    let read: Vec<String> = (0..12_400).map(|id| format!("{id} paid")).collect();
    let rows = read.iter().map(String::as_str).enumerate();
    let rows: Vec<_> = rows.collect();
    let of = |count: usize| {
        handle.prepare_save(DocumentEdits {
            deleted: deleted(&rows[..count]),
            ..edits(&[])
        })
    };
    let error = of(12_400).unwrap_err();
    assert_eq!(error, DocumentSaveError::TooManyDeletes(12_400));
    assert_eq!(
        error.to_string(),
        "Can't save: 12,400 documents to delete. One save deletes up to 10,000."
    );
    assert!(of(10_001).is_err());
    let plan = of(10_000).unwrap();
    server.kept.put_paid(10_000);
    let done = in_time(handle.save(Arc::new(plan))).await.unwrap();
    assert_eq!(done.documents.len(), 10_000);
    let heard = server.heard();
    let deletes = heard.iter().filter(|it| *it == "w delete 100").count();
    let looks = heard.iter().filter(|it| *it == "w find 100").count();
    assert_eq!(
        (deletes, looks),
        (100, 100),
        "one look at each, in a transaction"
    );
    assert!(server.kept.has().is_empty());
}

#[tokio::test]
async fn a_new_document_that_the_filter_leaves_out_is_said_so() {
    let (server, handle) = shop(false).await;
    let new = || DocumentEdits {
        filter: Some(DocumentBytes(b"paid".to_vec())),
        inserted: vec![new("7", Some("open")), new("8", Some("paid"))],
        ..edits(&[(0, "10 paid", Some("sent"))])
    };
    let outside = |done: DocumentsSaved| -> Vec<_> {
        let documents = done.documents.into_iter();
        documents.map(|it| (it.row, it.outside_filter)).collect()
    };
    let plan = Arc::new(handle.prepare_save(new()).unwrap());
    let done = in_time(handle.save(plan)).await.unwrap();
    // A changed one stays where it is, as in a table.
    let found = [(Changed(0), false), (New(0), true), (New(1), false)];
    assert_eq!(outside(done), found);
    assert!(server.heard().contains(&"w filter 2".into()));

    // It cannot be asked: then nothing is said of it.
    server.kept.fill(&[(10, "paid")]);
    server.kept.expect([("filter", lost(false))]);
    let plan = Arc::new(handle.prepare_save(new()).unwrap());
    let done = in_time(handle.save(plan)).await.unwrap();
    assert!(outside(done).iter().all(|(_, outside)| !outside));
}

#[tokio::test]
async fn a_document_to_delete_that_changed_stays_and_one_that_is_gone_is_no_trouble() {
    for alone in [false, true] {
        let (server, handle) = shop(alone).await;
        server
            .kept
            .expect([("find", Trouble::Before(10, Some("theirs")))]);
        let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Nothing was saved. Row 1 changed since it was read: word is now theirs. Your edits \
             are kept."
        );
        assert_eq!(
            server.kept.has(),
            ["10 theirs", "20 paid", "30 new", "40 paid"]
        );

        let (server, handle) = shop(alone).await;
        server.kept.expect([("find", Trouble::Before(10, None))]);
        let done = in_time(handle.save(every_kind(&handle))).await.unwrap();
        assert_eq!(done.documents.len(), 5);
        assert_eq!(server.kept.has(), ["7 new", "8", "20 paid", "30 sent"]);
    }
}

/// The server would make the collection again for the first document sent to it.
#[tokio::test]
async fn a_collection_that_is_gone_is_not_made_again() {
    for alone in [false, true] {
        let (server, handle) = shop(alone).await;
        server.kept.dropped.store(true, Ordering::SeqCst);
        for plan in [every_kind(&handle), three(&handle)] {
            let error = in_time(handle.save(plan)).await.unwrap_err();
            assert_eq!(error, DocumentSaveError::NoCollection(orders()));
            assert_eq!(
                error.to_string(),
                "Nothing was saved. The collection shop.orders no longer exists. Your edits are \
                 kept."
            );
            assert_eq!(server.heard(), ["w connect", "w exists", "w rest"]);
        }
    }
}

#[tokio::test]
async fn a_refused_new_document_says_which_and_what_was_saved() {
    let why = || refusal("another document already has number: 17 (unique index number_1)");
    let (server, handle) = shop(false).await;
    server.kept.expect([("insert", Trouble::Refused(why()))]);
    let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Nothing was saved. New row 1: another document already has number: 17 (unique index \
         number_1). Your edits are kept."
    );
    assert_eq!(server.kept.has(), UNTOUCHED);

    let (server, handle) = shop(true).await;
    server.kept.expect([("insert", Trouble::Refused(why()))]);
    let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Saved 3 of 5 changes, then stopped. New row 1: another document already has number: 17 \
         (unique index number_1). New rows 1 and 2 are not saved and keep your edits."
    );
    let first = [
        (Deleted(3), None),
        (Deleted(0), None),
        (Changed(2), Some("30 sent")),
    ];
    assert_eq!(error.saved(), saved_rows(&first));
    assert_eq!(server.kept.has(), ["20 paid", "30 sent"]);

    // The first command of all.
    server.kept.fill(&[(30, "new")]);
    server.kept.expect([("update", Trouble::Refused(busy()))]);
    let edits = DocumentEdits {
        inserted: vec![new("7", None)],
        ..edits(&[(2, "30 new", Some("sent"))])
    };
    let plan = Arc::new(handle.prepare_save(edits).unwrap());
    let error = in_time(handle.save(plan)).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Nothing was saved. Another program is changing row 3 right now. Save again in a moment. \
         Your edits are kept."
    );
}

#[tokio::test]
async fn a_refused_group_of_deletes_tells_those_that_are_gone() {
    let sorry = || refusal("not authorized on shop to change documents");
    // In a transaction all of them stay.
    for (whole, refusal, said) in [
        (
            false,
            sorry(),
            "Row 1: not authorized on shop to change documents.",
        ),
        (
            true,
            sorry(),
            "The server refused to delete the documents: not authorized on shop to change \
             documents.",
        ),
        (
            true,
            busy(),
            "Another program is changing one of these documents right now. Save again in a moment.",
        ),
    ] {
        let (server, handle) = shop(false).await;
        let trouble = Trouble::RefusedAfter {
            done: 1,
            whole,
            refusal: refusal.clone(),
        };
        server.kept.expect([("delete", trouble)]);
        let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
        let said = format!("Nothing was saved. {said} Your edits are kept.");
        assert_eq!(error.to_string(), said);
        assert_eq!(server.kept.has(), UNTOUCHED);

        // Only one to delete: it is that one.
        let trouble = Trouble::RefusedAfter {
            done: 0,
            whole,
            refusal,
        };
        server.kept.expect([("delete", trouble)]);
        let edits = DocumentEdits {
            deleted: deleted(&[(3, "40 paid")]),
            ..edits(&[])
        };
        let plan = Arc::new(handle.prepare_save(edits).unwrap());
        let error = in_time(handle.save(plan)).await.unwrap_err();
        assert!(error.to_string().contains("ow 4"), "{error}");
    }

    for whole in [false, true] {
        let (server, handle) = shop(true).await;
        let trouble = Trouble::RefusedAfter {
            done: 1,
            whole,
            refusal: sorry(),
        };
        server.kept.expect([("delete", trouble)]);
        let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Saved 1 of 5 changes, then stopped. Row 1: not authorized on shop to change \
             documents. Rows 1 and 3 and new rows 1 and 2 are not saved and keep your edits.",
            "{whole}"
        );
        assert_eq!(error.saved(), saved_rows(&[(Deleted(3), None)]));
        assert_eq!(server.kept.has(), ["10 paid", "20 paid", "30 new"]);
    }

    // Every one was gone all the same: the save goes on.
    let (server, handle) = shop(true).await;
    let trouble = Trouble::RefusedAfter {
        done: 2,
        whole: true,
        refusal: sorry(),
    };
    server.kept.expect([("delete", trouble)]);
    let done = in_time(handle.save(every_kind(&handle))).await.unwrap();
    assert_eq!(done.documents.len(), 5);
}

#[tokio::test]
async fn without_a_transaction_many_deletes_look_again_before_each_group() {
    let server = Server::of(0);
    server.kept.alone.store(true, Ordering::SeqCst);
    server.kept.put_paid(250);
    let handle = open(&server).await;
    let read: Vec<String> = (0..250).map(|id| format!("{id} paid")).collect();
    let rows: Vec<_> = read.iter().map(String::as_str).enumerate().collect();
    let plan = || {
        let edits = DocumentEdits {
            deleted: deleted(&rows),
            ..edits(&[])
        };
        Arc::new(handle.prepare_save(edits).unwrap())
    };
    // The third look is the last before the first command; the fifth is at the second group.
    let nobody = || ("find", Trouble::Before(999, None));
    let trouble = [nobody(), nobody(), nobody(), nobody()];
    server.kept.expect(trouble);
    server
        .kept
        .expect([("find", Trouble::Before(130, Some("theirs")))]);
    let error = in_time(handle.save(plan())).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Saved 130 of 250 changes, then stopped. Row 131 changed since it was read: word is now \
         theirs. Rows 131, 132, 133, 134, 135 and 115 more are not saved and keep your edits."
    );
    assert_eq!(server.kept.has().len(), 120);
    let heard = server.heard();
    assert_eq!(
        heard[2..],
        [
            "w find 100",
            "w find 100",
            "w find 50",
            "w find 100",
            "w delete 100",
            "w find 100",
            "w delete 30",
            "w rest"
        ]
    );

    // The first of a group: nothing of it is sent.
    server.kept.put_paid(250);
    server.kept.expect([nobody(), nobody(), nobody()]);
    server
        .kept
        .expect([("find", Trouble::Before(0, Some("theirs")))]);
    let error = in_time(handle.save(plan())).await.unwrap_err();
    assert!(
        error
            .to_string()
            .starts_with("Nothing was saved. Row 1 changed")
    );
    assert_eq!(server.kept.has().len(), 250);
    assert!(!server.heard().iter().any(|it| it.starts_with("w delete")));
}

#[tokio::test]
async fn a_delete_or_an_insert_without_an_answer_is_looked_up() {
    let start = "The connection was lost while saving. querydo asked the server about the 5 \
                 changes again: ";
    for (at, done, said, has) in [
        (
            "delete",
            true,
            "2 of 5 saved. Row 3 and new rows 1 and 2 are not saved and keep your edits.",
            &["20 paid", "30 new"][..],
        ),
        (
            "delete",
            false,
            "none of them was saved. Your edits are kept.",
            &UNTOUCHED,
        ),
        (
            "insert",
            true,
            "4 of 5 saved. New row 2 is not saved and keeps your edits.",
            &["7 new", "20 paid", "30 sent"],
        ),
        (
            "insert",
            false,
            "3 of 5 saved. New rows 1 and 2 are not saved and keep your edits.",
            &["20 paid", "30 sent"],
        ),
    ] {
        let (server, handle) = shop(true).await;
        server.kept.expect([(at, lost(done))]);
        let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
        assert_eq!(error.to_string(), format!("{start}{said}"), "{at} {done}");
        assert_eq!(server.kept.has(), has, "{at} {done}");
    }

    let (server, handle) = shop(false).await;
    server.kept.expect([("commit", lost(true))]);
    let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
    assert_eq!(error.to_string(), format!("{start}all 5 were saved."));
    assert_eq!(error.saved().len(), 5);

    // Nobody answers for now.
    let (server, handle) = shop(true).await;
    server
        .kept
        .expect([("delete", lost(true)), ("settle", lost(false))]);
    let error = in_time(handle.save(every_kind(&handle))).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "The connection was lost while saving, and shop-dev does not answer. It is not known \
         whether rows 1 and 4 were saved. Row 3 and new rows 1 and 2 are not saved. Your edits are \
         kept."
    );
    let error = in_time(handle.check_save()).await.unwrap_err();
    assert_eq!(error.saved().len(), 2);
}

/// Saving it again would make a second one if it had another id by then.
#[tokio::test]
async fn whose_new_document_it_is_shows_in_its_id() {
    let typed = |id: &str| {
        let id = DocumentChange {
            at: vec![DocumentStep::Key("_id".into())],
            ..change(Some(id))
        };
        let mut new = new("7", Some("mine"));
        new.changes.push(id);
        new
    };
    let trouble = |document| {
        [
            ("insert", Trouble::Before(9, Some(document))),
            ("insert", lost(false)),
        ]
    };
    for (new, theirs, is_mine) in [
        // The server may write a value of its own into it, and others may change it.
        (new("9", Some("mine")), "other", true),
        (typed("9"), "other", false),
        (typed("9"), "mine", true),
    ] {
        let (server, handle) = shop(true).await;
        server.kept.expect(trouble(theirs));
        let edits = DocumentEdits {
            inserted: vec![self::new("8", None), new],
            ..edits(&[])
        };
        let plan = Arc::new(handle.prepare_save(edits).unwrap());
        let error = in_time(handle.save(plan)).await.unwrap_err();
        let count = if is_mine { 2 } else { 1 };
        assert_eq!(error.saved().len(), count, "{theirs}: {error}");
    }
}

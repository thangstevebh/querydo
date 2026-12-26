//! An export under way, of a query tab or of a collection: where its rows come from, the file they
//! go to, and the words that say how it goes and how it ended.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::{AsyncWindowContext, SharedString, Task};
use qd_core::{
    CollectionName, DocumentColumn, DocumentIndex, DocumentQuery, Error, PointQuery, Row, Value,
};
use qd_engine::{
    DocumentsHandle, ExportError, FileDocument, PointsHandle, RowSink, Run, SessionHandle,
};
use qd_export::{FileOptions, FileOutput, InsertOptions, RowFormat, TempFiles};
use qd_sql::TableQuery;
use qd_store::ExportChoices;
use rust_i18n::t;
use tokio::task::JoinHandle;

use crate::documents_tab::{is_answer, is_listed};
use crate::export::{self, Claim, Counted, Shared, Via};
use crate::result::{self, count};
use crate::ui::Tone;

/// How often the line under the grid counts again.
const TICK: Duration = Duration::from_millis(100);

/// What the app calls the rows of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Rows,
    Points,
    Documents,
}

/// A connection an export reads over.
#[derive(Clone)]
pub(crate) enum Reading {
    Session(SessionHandle),
    Points(PointsHandle),
    Documents(DocumentsHandle),
}

impl Reading {
    pub(crate) async fn cancel(self) {
        let _ = match self {
            Self::Session(session) => session.cancel().await,
            Self::Points(points) => points.cancel().await,
            Self::Documents(documents) => documents.cancel().await,
        };
    }

    async fn close(self) {
        let _ = match self {
            Self::Session(session) => session.close().await,
            Self::Points(points) => points.close().await,
            Self::Documents(documents) => documents.close().await,
        };
    }
}

/// An export under way.
pub struct Exporting {
    /// The result it writes; a collection has one.
    pub slot: u64,
    pub(crate) unit: Unit,
    pub(crate) path: PathBuf,
    pub(crate) files: FileOptions,
    /// The statement runs again, so the rows to come are not known.
    pub again: bool,
    /// The rows loaded: all a memory export writes.
    pub total: usize,
    /// Where the statement runs again.
    pub via: Option<Via>,
    /// Run waits for the export: from memory, on the tab's session, or while the new connection
    /// opens.
    pub holds_tab: bool,
    /// Cancel was asked.
    pub stopping: bool,
    /// The export's own connection, once open: Cancel stops its statement.
    pub(crate) own: Option<Reading>,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) shared: Arc<Shared>,
    pub(crate) _task: Task<()>,
}

impl Exporting {
    /// The tab or the app closes: the file is not written.
    pub(crate) fn stop(self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(own) = self.own {
            drop(self.runtime.spawn(own.cancel()));
        }
    }

    pub fn written(&self) -> u64 {
        self.shared.written.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.shared.disk.bytes()
    }

    /// The file being written: of those of a split, the last one begun.
    pub fn file(&self) -> SharedString {
        let number = self.shared.disk.files().max(1);
        export::display_name(&self.files.file(&self.path, number)).into()
    }

    /// The whole line, for the status bar: `Exporting to orders.csv · 1,234,567 rows · 85.2 MB`.
    pub fn status_text(&self) -> SharedString {
        if !self.again {
            let exporting = t!("export.exporting", file = self.file());
            return format!("{exporting} · {}", self.share_text()).into();
        }
        let size = export::file_size(self.bytes());
        let rows = count(self.written() as usize);
        let file = self.file();
        match self.unit {
            Unit::Rows => t!(
                "export.exporting_rows",
                file = file,
                rows = rows,
                size = size
            ),
            Unit::Points => t!(
                "export.exporting_points",
                file = file,
                points = rows,
                size = size
            ),
            Unit::Documents => t!(
                "export.exporting_documents",
                file = file,
                documents = rows,
                size = size
            ),
        }
        .into()
    }

    /// `120 of 1,204 rows · 8 KB`, of an export from memory.
    pub fn share_text(&self) -> SharedString {
        let size = export::file_size(self.bytes());
        let done = count(self.total.min(self.written() as usize));
        let total = count(self.total);
        match self.unit {
            Unit::Rows => t!("export.of_rows", done = done, total = total, size = size),
            Unit::Points => t!("export.of_points", done = done, total = total, size = size),
            Unit::Documents => {
                t!(
                    "export.of_documents",
                    done = done,
                    total = total,
                    size = size
                )
            }
        }
        .into()
    }
}

pub(crate) enum Exported {
    Done {
        rows: u64,
        bytes: u64,
        files: Vec<PathBuf>,
        /// Numbered files of an earlier export, past those written now.
        left: Vec<PathBuf>,
        elapsed: Duration,
    },
    Cancelled {
        rows: u64,
        bytes: u64,
    },
    Failed {
        reason: String,
        lost: Option<Error>,
    },
}

/// How an export ended, in the app's words.
pub(crate) struct Said {
    pub tone: Tone,
    pub text: SharedString,
    /// The files of an earlier export it left.
    pub also: Option<String>,
    /// The first file written.
    pub file: Option<PathBuf>,
    pub lost: Option<Error>,
}

impl Said {
    /// With the files left, for a toast.
    pub(crate) fn whole(&self) -> SharedString {
        match &self.also {
            Some(also) => format!("{} {also}", self.text).into(),
            None => self.text.clone(),
        }
    }
}

impl Exported {
    pub(crate) fn failed(reason: String) -> Self {
        Self::Failed { reason, lost: None }
    }

    /// `split`: the export writes numbered files.
    pub(crate) fn said(self, unit: Unit, path: &Path, split: bool) -> Said {
        let nothing = match split {
            true => t!("export.none_written"),
            false => t!("export.not_written", file = export::display_name(path)),
        };
        let mut said = Said {
            tone: Tone::Err,
            text: SharedString::default(),
            also: None,
            file: None,
            lost: None,
        };
        said.text = match self {
            Self::Done {
                rows,
                bytes,
                files,
                left,
                elapsed,
            } => {
                let file = export::to_files(&files);
                let time = result::time(elapsed);
                let size = export::file_size(bytes);
                said.tone = Tone::Ok;
                said.also = export::left_sentence(&left);
                said.file = files.into_iter().next();
                let rows = rows as usize;
                match (unit, rows) {
                    (Unit::Rows, 1) => {
                        t!("export.done_one", size = size, file = file, time = time)
                    }
                    (Unit::Rows, rows) => t!(
                        "export.done",
                        rows = count(rows),
                        size = size,
                        file = file,
                        time = time
                    ),
                    (Unit::Points, 1) => {
                        t!("export.done_point", size = size, file = file, time = time)
                    }
                    (Unit::Points, points) => t!(
                        "export.done_points",
                        points = count(points),
                        size = size,
                        file = file,
                        time = time
                    ),
                    (Unit::Documents, 1) => {
                        t!(
                            "export.done_document",
                            size = size,
                            file = file,
                            time = time
                        )
                    }
                    (Unit::Documents, documents) => t!(
                        "export.done_documents",
                        documents = count(documents),
                        size = size,
                        file = file,
                        time = time
                    ),
                }
            }
            Self::Cancelled { rows, bytes } => {
                let size = export::file_size(bytes);
                said.tone = Tone::Warn;
                match (unit, rows as usize) {
                    (_, 0) => t!("export.cancelled_none", nothing = nothing),
                    (Unit::Rows, 1) => {
                        t!("export.cancelled_one", size = size, nothing = nothing)
                    }
                    (Unit::Rows, rows) => t!(
                        "export.cancelled",
                        rows = count(rows),
                        size = size,
                        nothing = nothing
                    ),
                    (Unit::Points, 1) => {
                        t!("export.cancelled_point", size = size, nothing = nothing)
                    }
                    (Unit::Points, points) => t!(
                        "export.cancelled_points",
                        points = count(points),
                        size = size,
                        nothing = nothing
                    ),
                    (Unit::Documents, 1) => {
                        t!("export.cancelled_document", size = size, nothing = nothing)
                    }
                    (Unit::Documents, documents) => t!(
                        "export.cancelled_documents",
                        documents = count(documents),
                        size = size,
                        nothing = nothing
                    ),
                }
            }
            Self::Failed { reason, lost } => {
                said.lost = lost;
                t!(
                    "export.failed",
                    reason = sentence(&reason),
                    nothing = nothing
                )
            }
        }
        .into();
        said
    }
}

/// `reason` with one mark at its end: Qdrant ends some of its own with `!`.
fn sentence(reason: &str) -> String {
    let reason = reason.trim_end().trim_end_matches('.');
    match reason.ends_with(['!', '?']) {
        true => reason.to_owned(),
        false => format!("{reason}."),
    }
}

/// Where the rows of an export come from.
pub(crate) enum Rows {
    /// The statement runs again on this session; Data reads its table again, as Run does, in a
    /// read-only transaction.
    Again(SessionHandle, String, Option<TableQuery>),
    /// The points of a collection, read again from the first one.
    Points(PointsHandle, String, Box<PointQuery>),
    /// The documents of a collection, or what a pipeline makes of them, read again from the first
    /// one.
    Documents(DocumentsHandle, Box<DocumentsRead>),
    /// Every row loaded, from memory.
    Loaded(Run),
    /// The rows picked, in the order they show.
    Picked(Run, Arc<[PickedRow]>),
    /// The documents loaded, or those picked in the order they show, with the columns shown.
    LoadedDocuments(Run, Option<Arc<[FileDocument]>>, Vec<DocumentColumn>),
}

impl Rows {
    fn are_documents(&self) -> bool {
        matches!(self, Self::Documents(..) | Self::LoadedDocuments(..))
    }
}

pub(crate) struct DocumentsRead {
    pub name: CollectionName,
    pub query: DocumentQuery,
    /// Of a file with columns; `None` for those of the first documents.
    pub columns: Option<Vec<DocumentColumn>>,
}

/// A row Export Selection… writes.
pub(crate) enum PickedRow {
    Loaded(usize),
    /// Added by a save and read back: its number in the grid, and its values.
    Added(usize, Row),
}

impl PickedRow {
    pub(crate) fn id(&self) -> usize {
        match self {
            Self::Loaded(row) | Self::Added(row, _) => *row,
        }
    }
}

/// The rows of Export Selection… go to the sink this many at a time.
const PICKED_CHUNK: usize = 1_000;

/// What an export writes, and where.
pub(crate) struct FileJob {
    pub path: PathBuf,
    pub files: FileOptions,
    pub choices: (ExportChoices, Option<InsertOptions>),
    pub shared: Arc<Shared>,
    pub stored: HashMap<usize, Vec<(usize, Value)>>,
    /// Of a file of the rows loaded: those a save deleted, and the rows saves added.
    pub saved: (HashSet<usize>, Vec<Row>),
    /// Held until the file is written or gone.
    pub claim: Claim,
}

/// The end of `writing`; `tick` as the bytes go, `None` once it says the tab is gone.
pub(crate) async fn follow(
    mut writing: JoinHandle<Exported>,
    cx: &mut AsyncWindowContext,
    mut tick: impl FnMut(&mut AsyncWindowContext) -> bool,
) -> Option<Exported> {
    loop {
        let timer = cx.background_executor().timer(TICK);
        tokio::select! {
            biased;
            ended = &mut writing => {
                let stopped = || Exported::failed(t!("connection.engine_stopped").into());
                return Some(ended.unwrap_or_else(|_| stopped()));
            }
            _ = timer => {
                if !tick(cx) {
                    return None;
                }
            }
        }
    }
}

/// On the engine's runtime: the file through a temporary one beside it (`FileOutput`), so a file of
/// the same name stays as it was when the export stops or fails. `own`, the export's connection,
/// closes at the end. A full disk says so, with the bytes written.
pub(crate) async fn write_export(job: FileJob, rows: Rows, own: Option<Reading>) -> Exported {
    let FileJob {
        path,
        files,
        choices: (choices, insert),
        shared,
        stored,
        saved,
        claim: _claim,
    } = job;
    let sink = |sink: Box<dyn RowSink>| {
        Box::new(Counted::new(sink, shared.clone(), stored).saved(saved.0, saved.1))
            as Box<dyn RowSink>
    };
    let ended = match export::row_format(&choices, insert) {
        Ok(format) => {
            let format = match rows.are_documents() {
                true => format.for_documents(),
                false => format,
            };
            write_file(&path, files, format, &rows, &shared, sink).await
        }
        Err(error) => Exported::failed(export::io_text(&error)),
    };
    if let Some(own) = own {
        drop(rows);
        own.close().await;
    }
    ended
}

async fn write_file(
    path: &Path,
    files: FileOptions,
    format: RowFormat,
    rows: &Rows,
    shared: &Arc<Shared>,
    counted: impl FnOnce(Box<dyn RowSink>) -> Box<dyn RowSink>,
) -> Exported {
    let started = Instant::now();
    let bytes = || shared.disk.bytes();
    let cancelled = || Exported::Cancelled {
        rows: shared.written.load(Ordering::Relaxed),
        bytes: bytes(),
    };
    if shared.stop.load(Ordering::Relaxed) {
        return cancelled();
    }
    let failed = |error: io::Error| Exported::Failed {
        reason: if export::disk_full(&error) {
            t!("export.disk_full", size = export::file_size(bytes())).into()
        } else {
            export::io_text(&error)
        },
        lost: None,
    };
    let shape = |columns| format.document_shape(columns);
    let shape = match rows {
        Rows::Documents(_, read) => shape(read.columns.clone()),
        Rows::LoadedDocuments(_, _, columns) => shape(Some(columns.clone())),
        _ => shape(None),
    };
    let opened = FileOutput::open(path, files, TempFiles::default(), Arc::clone(&shared.disk))
        .and_then(|output| {
            let sink = output.sink(Box::new(move |writer| format.sink(writer)))?;
            Ok((output, sink))
        });
    let (output, sink) = match opened {
        Ok((output, sink)) => (output, counted(sink)),
        Err(error) => return failed(error),
    };
    let result = match rows {
        Rows::Again(session, _, Some(query)) => session
            .export_table(query, sink)
            .await
            .map(|summary| summary.rows),
        Rows::Again(session, sql, None) => {
            session.export(sql, sink).await.map(|summary| summary.rows)
        }
        Rows::Points(points, collection, query) => match points.collection(collection).await {
            Ok(info) => points
                .export(info, query.as_ref().clone(), sink)
                .await
                .map(|summary| summary.rows),
            Err(error) => Err(error.into()),
        },
        Rows::Documents(documents, read) => match indexes_of(documents, &read.name).await {
            Ok(indexes) => documents
                .export(&read.name, read.query.clone(), indexes, shape, sink)
                .await
                .map(|summary| summary.rows),
            Err(error) => Err(error.into()),
        },
        Rows::LoadedDocuments(run, picked, _) => {
            run.export_documents(picked.clone(), shape, sink).await
        }
        // The sink leaves rows out and adds others: it counts what it wrote.
        Rows::Loaded(run) => run
            .export_loaded(sink)
            .await
            .map(|_| shared.written.load(Ordering::Relaxed)),
        Rows::Picked(run, picked) => write_picked(run, picked.clone(), sink).await,
    };
    match result {
        Ok(written) => {
            let path = path.to_owned();
            let finished = tokio::task::spawn_blocking(move || {
                let kept = output.finish(true)?;
                let left = match files.split_rows {
                    Some(_) => left_over(&path, files, &kept),
                    None => Vec::new(),
                };
                Ok((kept, left))
            });
            match finished.await {
                Ok(Ok((files, left))) => Exported::Done {
                    rows: written,
                    bytes: bytes(),
                    files,
                    left,
                    elapsed: started.elapsed(),
                },
                Ok(Err(error)) => failed(error),
                Err(error) => failed(io::Error::other(error)),
            }
        }
        Err(_) if shared.stop.load(Ordering::Relaxed) => cancelled(),
        Err(ExportError::Query(Error::Cancelled)) => cancelled(),
        Err(ExportError::Write(error)) => failed(error),
        Err(ExportError::Query(error)) => Exported::Failed {
            reason: result::error_text(&error),
            lost: Some(error),
        },
    }
}

/// The indexes of a collection, whose keys get a column seen or not. The server answers with none
/// also for a name it does not know, and the file would be one of an empty collection.
async fn indexes_of(
    documents: &DocumentsHandle,
    name: &CollectionName,
) -> Result<Vec<DocumentIndex>, Error> {
    // A user may read a collection and not see its indexes.
    let indexes = match documents.indexes(name).await {
        Err(error) if !is_answer(&error) => return Err(error),
        answer => answer.unwrap_or_default(),
    };
    if indexes.is_empty() && is_listed(name) {
        match documents.collections(&name.database).await {
            Ok(all) if !all.iter().any(|known| known.name == name.collection) => {
                return Err(Error::NoSuchCollection(name.collection.clone()));
            }
            Err(error) if !is_answer(&error) => return Err(error),
            _ => {}
        }
    }
    Ok(indexes)
}

/// The numbered files in the folder that `kept` did not replace: read with the new ones they
/// would add old rows. A folder that cannot be read leaves them unsaid.
fn left_over(path: &Path, files: FileOptions, kept: &[PathBuf]) -> Vec<PathBuf> {
    let mut there = qd_export::existing_files(&[path.to_owned()], files).unwrap_or_default();
    there.retain(|path| !kept.contains(path));
    there
}

/// The rows picked, from memory, in the order they show.
async fn write_picked(
    run: &Run,
    picked: Arc<[PickedRow]>,
    mut sink: Box<dyn RowSink>,
) -> Result<u64, ExportError> {
    let buffer = run.buffer().clone();
    let written = tokio::task::spawn_blocking(move || -> io::Result<u64> {
        let view = buffer.rows(0..buffer.len());
        let loaded: Vec<&Row> = view.iter().collect();
        if picked
            .iter()
            .any(|row| matches!(row, PickedRow::Loaded(row) if *row >= loaded.len()))
        {
            return Err(io::Error::other("the rows picked are no longer loaded"));
        }
        sink.begin(buffer.columns())?;
        for chunk in picked.chunks(PICKED_CHUNK) {
            let rows: Vec<Row> = chunk
                .iter()
                .map(|row| match row {
                    PickedRow::Loaded(row) => loaded[*row].clone(),
                    PickedRow::Added(_, values) => values.clone(),
                })
                .collect();
            sink.rows(&rows)?;
        }
        sink.finish()?;
        Ok(picked.len() as u64)
    })
    .await;
    match written {
        Ok(written) => Ok(written?),
        Err(error) => Err(ExportError::Write(io::Error::other(error))),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::{Exported, Unit};
    use crate::ui::Tone;

    const FILE: &str = "/tmp/products.csv";

    fn done(rows: u64, left: &[&str]) -> Exported {
        Exported::Done {
            rows,
            bytes: 2_500,
            files: vec![PathBuf::from(FILE)],
            left: left.iter().map(PathBuf::from).collect(),
            elapsed: Duration::from_millis(12),
        }
    }

    fn whole(ended: Exported, unit: Unit, split: bool) -> String {
        ended.said(unit, Path::new(FILE), split).whole().to_string()
    }

    #[test]
    fn an_end_counts_what_it_wrote_as_the_tab_calls_it() {
        for (ended, unit, text) in [
            (
                done(1204, &[]),
                Unit::Rows,
                "Exported 1,204 rows (3 KB) to products.csv in 12 ms.",
            ),
            (
                done(1204, &[]),
                Unit::Points,
                "Exported 1,204 points (3 KB) to products.csv in 12 ms.",
            ),
            (
                done(1, &[]),
                Unit::Points,
                "Exported 1 point (3 KB) to products.csv in 12 ms.",
            ),
            (
                Exported::Cancelled {
                    rows: 1,
                    bytes: 2_500,
                },
                Unit::Points,
                "Export cancelled after 1 point (3 KB). products.csv was not written.",
            ),
            (
                Exported::Cancelled {
                    rows: 1200,
                    bytes: 2_500,
                },
                Unit::Points,
                "Export cancelled after 1,200 points (3 KB). products.csv was not written.",
            ),
            (
                Exported::Cancelled { rows: 0, bytes: 0 },
                Unit::Points,
                "Export cancelled. products.csv was not written.",
            ),
            (
                done(1204, &[]),
                Unit::Documents,
                "Exported 1,204 documents (3 KB) to products.csv in 12 ms.",
            ),
            (
                done(1, &[]),
                Unit::Documents,
                "Exported 1 document (3 KB) to products.csv in 12 ms.",
            ),
            (
                Exported::Cancelled {
                    rows: 1,
                    bytes: 2_500,
                },
                Unit::Documents,
                "Export cancelled after 1 document (3 KB). products.csv was not written.",
            ),
            (
                Exported::Cancelled {
                    rows: 1200,
                    bytes: 2_500,
                },
                Unit::Documents,
                "Export cancelled after 1,200 documents (3 KB). products.csv was not written.",
            ),
        ] {
            assert_eq!(whole(ended, unit, false), text);
        }
    }

    #[test]
    fn a_done_export_has_a_file_to_show_and_says_what_it_left() {
        let said = done(3, &["/tmp/products-004.csv"]).said(Unit::Points, Path::new(FILE), true);
        assert_eq!(
            (said.tone, said.file.as_deref()),
            (Tone::Ok, Some(Path::new(FILE)))
        );
        let also = said.also.clone().expect("the file left");
        assert!(also.contains("products-004.csv"), "{also}");
        assert_eq!(said.whole(), format!("{} {also}", said.text));
    }

    #[test]
    fn a_reason_ends_with_one_mark() {
        for (reason, text) in [
            ("Permission denied", "Permission denied."),
            ("Permission denied.", "Permission denied."),
            (
                "Collection `a` doesn't exist!",
                "Collection `a` doesn't exist!",
            ),
        ] {
            let said = whole(Exported::failed(reason.to_owned()), Unit::Points, false);
            assert_eq!(
                said,
                format!("Export failed: {text} products.csv was not written.")
            );
        }
        let said = whole(Exported::failed("Disk".to_owned()), Unit::Points, true);
        assert_eq!(said, "Export failed: Disk. No file was written.");
    }
}

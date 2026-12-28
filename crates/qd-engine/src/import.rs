use std::fmt;
use std::io;
use std::time::{Duration, Instant};

use qd_core::{DbError, Error, TransactionStatus};
use qd_driver::{InsertError, InsertTarget, Session};
use qd_sql::Savepoint;
use tokio::sync::{mpsc, watch};

use crate::actor::{Step, begin, gated, launch, lost, query_error, simple};
use crate::run::RunShared;
use crate::session::Shared;

/// Characters of a refused cell an [`ImportError::Row`] keeps.
pub const VALUE_CHARS: usize = 100;

/// Rows to import, read batch by batch on a blocking thread. `qd-import` reads CSV with it.
pub trait RowSource: Send {
    /// The next rows, at most `max`; none at the end.
    fn read(&mut self, max: usize) -> Result<SourceBatch, SourceError>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceBatch {
    /// One cell per column of the [`InsertTarget`], in order: text the server converts to the
    /// column's type, `None` for `NULL`.
    pub rows: Vec<Vec<Option<String>>>,
    /// The line of the file each row starts on, from 1, the header counted.
    pub lines: Vec<u64>,
    /// Bytes of the file read so far, for a progress bar over the file's size.
    pub position: u64,
}

/// Why a [`RowSource`] stopped; the row it names never reached the server.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// A row with more or fewer cells than the file has columns.
    #[error("line {line}: {cells} cells, expected {expected}")]
    Cells {
        line: u64,
        cells: usize,
        expected: usize,
    },
    /// Only UTF-8 is read.
    #[error("line {line}: the file is not UTF-8")]
    NotUtf8 { line: u64 },
    /// A quote opened on `line` is still open at the end of the file.
    #[error("line {line}: a quoted cell is not closed by the end of the file")]
    Unclosed { line: u64 },
    #[error("cannot read the file: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportProgress {
    /// Rows the server took. Nothing is committed before the last.
    pub rows_sent: u64,
    /// [`SourceBatch::position`] of the last batch read.
    pub position: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSummary {
    pub rows_sent: u64,
    /// As the server counts them.
    pub rows_inserted: u64,
    pub elapsed: Duration,
}

/// Why an import stopped. Whatever it sent was rolled back.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// A cancel, a lost connection, a failed `BEGIN` or `COMMIT`.
    #[error(transparent)]
    Query(#[from] Error),
    /// The connection has the read-only flag; nothing was sent.
    #[error("read-only connection: querydo does not import into it, so nothing was sent")]
    ReadOnly,
    /// No column of the file goes to a column of the table; nothing was sent.
    #[error("no column of the file goes to a column of the table")]
    NoColumns,
    #[error(transparent)]
    Read(#[from] SourceError),
    /// The first row the server refused.
    #[error("{0}")]
    Row(Box<RowError>),
}

/// A row the server refused, with its place in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowError {
    /// In the file, from 1, the header counted.
    pub line: u64,
    /// When the error points at one column.
    pub column: Option<String>,
    /// The cell of that column, at most [`VALUE_CHARS`] characters; `None` for `NULL`.
    pub value: Option<String>,
    /// Word for word.
    pub error: DbError,
}

impl fmt::Display for RowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}", self.line)?;
        if let Some(column) = &self.column {
            write!(f, ", column {column}")?;
            match &self.value {
                Some(value) => write!(f, ", value {value:?}")?,
                None => f.write_str(", value NULL")?,
            }
        }
        write!(f, ": {}", self.error)
    }
}

pub(crate) struct Job {
    pub(crate) target: InsertTarget,
    pub(crate) source: Box<dyn RowSource>,
    pub(crate) progress: watch::Sender<ImportProgress>,
}

/// One transaction, a savepoint per batch. A batch the server refuses goes back to its savepoint
/// and is sent again row by row to find the first bad row, unless the driver named it; that row
/// ends the import and rolls everything back. A server that ended the transaction itself has the
/// batch tried row by row in a new one. Cancel rolls back too.
pub(crate) async fn run(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    job: Job,
) -> (Result<ImportSummary, ImportError>, Step) {
    let started = Instant::now();
    let Job {
        target,
        source,
        progress,
    } = job;
    let state = shared.transaction.borrow().clone();
    let refused = if shared.read_only {
        Some(ImportError::ReadOnly)
    } else if target.columns.is_empty() {
        Some(ImportError::NoColumns)
    } else if state.is_open() {
        Some(
            Error::TransactionOpen {
                statements: state.statements,
            }
            .into(),
        )
    } else if state.manual_commit {
        Some(Error::Unsupported("importing on a session that commits by hand".into()).into())
    } else if run.cancel_requested() {
        Some(Error::Cancelled.into())
    } else {
        None
    };
    if let Some(error) = refused {
        return (Err(error), Step::Next(None));
    }
    let size = shared
        .settings
        .import_batch
        .unwrap_or_else(|| shared.driver.import_batch());
    let (batches, mut received) = mpsc::channel(1);
    // Capacity 1: the next batch is read while this one goes to the server, and no more than
    // that is held, so memory does not grow with the file.
    let reader = tokio::task::spawn_blocking(move || {
        let mut source = source;
        loop {
            let batch = source.read(size);
            let end = batch.as_ref().map_or(true, |batch| batch.rows.is_empty());
            if batches.blocking_send(batch).is_err() || end {
                break;
            }
        }
    });
    let savepoint = qd_sql::savepoint("qd_import", shared.kind);
    let mut import = Import {
        session,
        shared,
        run,
        target: &target,
        begin: qd_sql::begin(shared.kind),
        savepoint: &savepoint,
        sent: 0,
        inserted: 0,
    };
    let mut poked = run.demand.subscribe();
    let result = async {
        import.send(import.begin).await?;
        loop {
            // A cancel while the file is read takes effect without waiting for the read.
            let next = tokio::select! {
                next = received.recv() => next,
                () = cancelled(run, &mut poked) => return Err(Error::Cancelled.into()),
            };
            let batch = match next {
                Some(Ok(batch)) => batch,
                Some(Err(error)) => return Err(ImportError::Read(error)),
                None => {
                    return Err(match reader.await {
                        Err(error) if error.is_panic() => {
                            std::panic::resume_unwind(error.into_panic())
                        }
                        _ => SourceError::Io(io::Error::other("the reader stopped")).into(),
                    });
                }
            };
            if batch.rows.is_empty() {
                break;
            }
            import.batch(&batch).await?;
            progress.send_replace(ImportProgress {
                rows_sent: import.sent,
                position: batch.position,
            });
        }
        import.send("COMMIT").await?;
        Ok(())
    }
    .await;
    drop(received);
    let (sent, inserted) = (import.sent, import.inserted);
    match result {
        Ok(()) => (
            Ok(ImportSummary {
                rows_sent: sent,
                rows_inserted: inserted,
                elapsed: started.elapsed(),
            }),
            Step::Next(None),
        ),
        Err(error) => import.undo(error).await,
    }
}

async fn cancelled(run: &RunShared, poked: &mut watch::Receiver<crate::run::Demand>) {
    while !run.cancel_requested() {
        if poked.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

struct Import<'a> {
    session: &'a mut dyn Session,
    shared: &'a Shared,
    run: &'a RunShared,
    target: &'a InsertTarget,
    begin: &'static str,
    savepoint: &'a Savepoint,
    sent: u64,
    inserted: u64,
}

impl Import<'_> {
    /// A statement a cancel reaches.
    async fn send(&mut self, sql: &str) -> Result<(), ImportError> {
        let (_, gate) = begin(self.shared, self.run)
            .await
            .map_err(|_| Error::Cancelled)?;
        let result = launch(gate, simple(self.session, sql)).await;
        self.run.set_busy(false);
        result
            .map(|_| ())
            .map_err(|error| query_error(self.shared, self.run, error).into())
    }

    #[expect(
        clippy::result_large_err,
        reason = "one InsertError per batch; moving it costs nothing next to the round trip"
    )]
    async fn insert(&mut self, rows: &[Vec<Option<String>>]) -> Result<u64, InsertError> {
        let (_, gate) = begin(self.shared, self.run)
            .await
            .map_err(|_| InsertError::from(Error::Cancelled))?;
        let result = launch(gate, self.session.insert_rows(self.target, rows)).await;
        self.run.set_busy(false);
        result.map_err(|error| InsertError {
            error: query_error(self.shared, self.run, error.error),
            ..error
        })
    }

    async fn batch(&mut self, batch: &SourceBatch) -> Result<(), ImportError> {
        self.send(&self.savepoint.set).await?;
        let error = match self.insert(&batch.rows).await {
            Ok(inserted) => {
                self.inserted += inserted;
                self.sent += batch.rows.len() as u64;
                if let Some(release) = &self.savepoint.release {
                    self.send(release).await?;
                }
                return Ok(());
            }
            Err(error) => error,
        };
        if let Some(row) = error.row {
            return Err(self.refused(batch, row, error));
        }
        if !matches!(error.error, Error::Database(_)) {
            return Err(error.error.into());
        }
        // SQL Server ends the transaction on a conversion error, MySQL on a deadlock: what was
        // sent is gone with the savepoint, so the rows are tried in a transaction of their own,
        // which `undo` rolls back.
        let ended = match self.send(&self.savepoint.back).await {
            Ok(()) => false,
            Err(ImportError::Query(Error::Database(_)))
                if self.session.transaction_status() == Some(TransactionStatus::Idle) =>
            {
                self.send(self.begin).await?;
                true
            }
            Err(other) => return Err(other),
        };
        for (row, cells) in batch.rows.iter().enumerate() {
            match self.insert(std::slice::from_ref(cells)).await {
                Ok(inserted) => {
                    self.inserted += inserted;
                    self.sent += 1;
                }
                Err(error) => return Err(self.refused(batch, row, error)),
            }
        }
        if ended {
            return Err(error.error.into());
        }
        if let Some(release) = &self.savepoint.release {
            self.send(release).await?;
        }
        Ok(())
    }

    fn refused(&self, batch: &SourceBatch, row: usize, error: InsertError) -> ImportError {
        let Error::Database(db) = error.error else {
            return error.error.into();
        };
        let line = batch.lines.get(row).copied().unwrap_or_default();
        let value = error.column.as_ref().and_then(|column| {
            let index = self.target.columns.iter().position(|c| c == column)?;
            batch.rows.get(row)?.get(index)?.as_deref().map(shortened)
        });
        ImportError::Row(Box::new(RowError {
            line,
            column: error.column,
            value,
            error: db,
        }))
    }

    /// Rolls back whatever was sent; a lost connection ends the session.
    async fn undo(self, error: ImportError) -> (Result<ImportSummary, ImportError>, Step) {
        if let ImportError::Query(
            gone @ (Error::ConnectionLost { .. } | Error::TransactionLost { .. }),
        ) = &error
        {
            let gone = lost(self.shared, gone.clone());
            return (Err(error), Step::Lost(gone));
        }
        match gated(self.session, self.shared, "ROLLBACK").await {
            Err(gone @ Error::ConnectionLost { .. }) => {
                let gone = lost(self.shared, gone);
                (Err(error), Step::Lost(gone))
            }
            _ => (Err(error), Step::Next(None)),
        }
    }
}

/// At most [`VALUE_CHARS`] characters, the last an ellipsis when cut.
fn shortened(text: &str) -> String {
    if text.chars().count() <= VALUE_CHARS {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(VALUE_CHARS - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_values_are_cut_to_a_hundred_characters() {
        assert_eq!(shortened("12,50"), "12,50");
        let exact = "ẁ".repeat(VALUE_CHARS);
        assert_eq!(shortened(&exact), exact);
        let long = "ẁ".repeat(VALUE_CHARS + 1);
        let cut = shortened(&long);
        assert_eq!(cut.chars().count(), VALUE_CHARS);
        assert!(cut.ends_with("ẁ…"));
        assert_eq!(shortened(""), "");
    }

    #[test]
    fn a_row_error_names_the_line_the_column_and_the_value() {
        let error = |column: Option<&str>, value: Option<&str>| RowError {
            line: 48_213,
            column: column.map(str::to_owned),
            value: value.map(str::to_owned),
            error: DbError {
                code: Some("22P02".to_owned()),
                message: "invalid input syntax for type numeric: \"12,50\"".to_owned(),
                detail: None,
                hint: None,
                position: None,
            },
        };
        assert_eq!(
            error(Some("amount"), Some("12,50")).to_string(),
            "line 48213, column amount, value \"12,50\": invalid input syntax for type numeric: \
             \"12,50\" (22P02)"
        );
        assert_eq!(
            error(Some("amount"), None).to_string(),
            "line 48213, column amount, value NULL: invalid input syntax for type numeric: \
             \"12,50\" (22P02)"
        );
        assert_eq!(
            error(None, None).to_string(),
            "line 48213: invalid input syntax for type numeric: \"12,50\" (22P02)"
        );
    }
}

//! The thread of one session: it owns the `rusqlite::Connection` and keeps a statement's `Rows`
//! between batches.

use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use qd_core::{Checked, Column, ColumnOrigin, Error, Result, Row, Unchecked, Value};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, InterruptHandle, Statement};
use tokio::sync::oneshot;

use crate::error::convert;
use crate::kind::{self, Seen};
use crate::open::{self, Settings};

pub enum Command {
    Execute {
        sql: String,
        reply: oneshot::Sender<Result<Started>>,
    },
    Batch {
        max_rows: usize,
        reply: oneshot::Sender<Result<Vec<Row>>>,
    },
    /// `reply` is `None` when an `Execution` is dropped without `close()`.
    CloseResult { reply: Option<oneshot::Sender<()>> },
    Check {
        sql: String,
        reply: oneshot::Sender<Result<Checked>>,
    },
}

pub enum Started {
    Command {
        tag: Option<String>,
        rows_affected: Option<u64>,
    },
    Rows(Vec<Column>),
}

/// How many instructions of SQLite's virtual machine run between two looks at a requested cancel:
/// some microseconds of work.
const CANCEL_EVERY: c_int = 1_000;

pub struct Opened {
    pub version: String,
    pub interrupt: InterruptHandle,
}

/// Opens the file, reports how that went, then serves commands until the session's sender is
/// dropped. Dropping `done` on return tells `Session::close` the connection is closed.
/// `in_transaction` is set before each answer, so the session reads it current once the answer
/// arrives. A statement stops when `cancel_requested` is set.
pub fn run(
    settings: Settings,
    commands: Receiver<Command>,
    ready: oneshot::Sender<Result<Opened>>,
    done: oneshot::Sender<()>,
    in_transaction: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
) {
    let _done = done;
    let opened = open::open(&settings).and_then(|(mut connection, version)| {
        let seen = kind::watch(&mut connection).map_err(convert)?;
        let stop = move || cancel_requested.load(Ordering::SeqCst);
        connection
            .progress_handler(CANCEL_EVERY, Some(stop))
            .map_err(convert)?;
        Ok((connection, seen, version))
    });
    let (connection, seen) = match opened {
        Ok((connection, seen, version)) => {
            let interrupt = connection.get_interrupt_handle();
            if ready.send(Ok(Opened { version, interrupt })).is_err() {
                return;
            }
            (connection, seen)
        }
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let mut next = None;
    let status = Status {
        connection: &connection,
        flag: &in_transaction,
    };
    while let Some(command) = next.take().or_else(|| commands.recv().ok()) {
        next = match command {
            Command::Execute { sql, reply } => execute(&status, &seen, &sql, reply, &commands),
            Command::Batch { reply, .. } => {
                let _ = reply.send(Ok(Vec::new()));
                None
            }
            Command::CloseResult { reply } => {
                if let Some(reply) = reply {
                    let _ = reply.send(());
                }
                None
            }
            Command::Check { sql, reply } => {
                status.answer(reply, check(&connection, &seen, &sql));
                None
            }
        };
    }
}

/// Prepares the statement without a step, then finalizes it.
fn check(connection: &Connection, seen: &Mutex<Seen>, sql: &str) -> Result<Checked> {
    *kind::lock(seen) = Seen::checking();
    let prepared = connection.prepare(sql).map(drop);
    let pragma = std::mem::take(&mut *kind::lock(seen)).pragma;
    let error = match prepared {
        Ok(()) => return Ok(Checked::Fine),
        Err(_) if pragma => return Ok(Checked::Unchecked(Unchecked::NotPreparable)),
        Err(rusqlite::Error::Empty) => return Ok(Checked::Unchecked(Unchecked::Empty)),
        Err(error) => convert(error),
    };
    match error {
        Error::Database(error) => Ok(Checked::Problem {
            missing_name: MISSING_NAME
                .iter()
                .any(|start| error.message.starts_with(start)),
            error,
        }),
        other => Err(other),
    }
}

/// How SQLite's message starts for a name it does not have.
const MISSING_NAME: [&str; 3] = ["no such table", "no such column", "no such function"];

/// The session's view of the transaction, kept by the thread.
struct Status<'a> {
    connection: &'a Connection,
    flag: &'a AtomicBool,
}

impl Status<'_> {
    /// Sends an answer after recording the transaction status it follows.
    fn answer<T>(&self, reply: oneshot::Sender<T>, value: T) -> bool {
        self.flag
            .store(!self.connection.is_autocommit(), Ordering::Release);
        reply.send(value).is_ok()
    }
}

/// Runs one statement. A statement with columns keeps its rows here until `CloseResult`, or
/// until any other command arrives, which closes the result and is returned to run next.
fn execute(
    status: &Status<'_>,
    seen: &Mutex<Seen>,
    sql: &str,
    reply: oneshot::Sender<Result<Started>>,
    commands: &Receiver<Command>,
) -> Option<Command> {
    let connection = status.connection;
    kind::lock(seen).clear();
    let mut statement = match connection.prepare(sql) {
        Ok(statement) => statement,
        Err(rusqlite::Error::Empty) => {
            let empty = Started::Command {
                tag: None,
                rows_affected: None,
            };
            status.answer(reply, Ok(empty));
            return None;
        }
        Err(error) => {
            status.answer(reply, Err(convert(error)));
            return None;
        }
    };
    // Unbound parameters would run as NULL.
    if statement.parameter_count() > 0 {
        let refused = Error::Unsupported(
            "statements with parameters such as ? or :name; write the values into the statement"
                .into(),
        );
        status.answer(reply, Err(refused));
        return None;
    }
    if statement.column_count() == 0 {
        let started = statement.raw_execute().map_err(convert).map(|_| {
            let (tag, rows_affected) = kind::lock(seen).outcome(connection.changes());
            Started::Command { tag, rows_affected }
        });
        status.answer(reply, started);
        return None;
    }
    let columns = columns(&statement);
    let width = columns.len();
    let mut rows = statement.raw_query();
    // The first step runs now, so INSERT ... RETURNING writes its rows even when the result is
    // closed before the first batch.
    let mut first = match rows.next() {
        Ok(row) => row.map(|row| read(row, width)),
        Err(error) => {
            status.answer(reply, Err(convert(error)));
            return None;
        }
    };
    let mut done = first.is_none();
    let mut failed: Option<Error> = None;
    if !status.answer(reply, Ok(Started::Rows(columns))) {
        return None;
    }
    let end = loop {
        match commands.recv() {
            Ok(Command::Batch { max_rows, reply }) => {
                if let Some(error) = failed.take() {
                    status.answer(reply, Err(error));
                    continue;
                }
                let mut batch: Vec<Row> = first.take().into_iter().collect();
                while !done && batch.len() < max_rows.max(1) {
                    match rows.next() {
                        Ok(Some(row)) => batch.push(read(row, width)),
                        Ok(None) => done = true,
                        Err(error) => {
                            done = true;
                            failed = Some(convert(error));
                        }
                    }
                }
                // Rows read before an error go out first; the error comes with the next batch.
                let answer = match failed.take() {
                    Some(error) if batch.is_empty() => Err(error),
                    Some(error) => {
                        failed = Some(error);
                        Ok(batch)
                    }
                    None => Ok(batch),
                };
                status.answer(reply, answer);
            }
            Ok(Command::CloseResult { reply }) => break Ok(reply),
            Ok(other) => break Err(Some(other)),
            Err(_) => break Err(None),
        }
    };
    drop(rows);
    drop(statement);
    match end {
        Ok(reply) => {
            if let Some(reply) = reply {
                status.answer(reply, ());
            }
            None
        }
        Err(next) => next,
    }
}

/// SQLite names the table column behind each result column through views, CTEs and subqueries, and
/// names the first branch of a `UNION`.
fn columns(statement: &Statement<'_>) -> Vec<Column> {
    statement
        .columns()
        .zip(statement.columns_with_metadata())
        .map(|(column, metadata)| Column {
            name: column.name().to_owned(),
            type_name: column.decl_type().unwrap_or_default().to_owned(),
            nullable: None,
            origin: match (
                metadata.database_name(),
                metadata.table_name(),
                metadata.origin_name(),
            ) {
                (Some(namespace), Some(relation), Some(column)) => Some(ColumnOrigin::Named {
                    namespace: namespace.to_owned(),
                    relation: relation.to_owned(),
                    column: column.to_owned(),
                }),
                _ => None,
            },
        })
        .collect()
}

fn read(row: &rusqlite::Row<'_>, width: usize) -> Row {
    (0..width)
        .map(|idx| value(row.get_ref_unwrap(idx)))
        .collect()
}

/// By the storage class of the cell, not the declared type of the column.
fn value(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => Value::Int(n),
        ValueRef::Real(f) => Value::Float64(f),
        // TEXT that is not UTF-8 keeps its exact bytes rather than losing them to U+FFFD.
        ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => Value::Text(text.to_owned()),
            Err(_) => Value::Bytes(bytes.to_vec()),
        },
        ValueRef::Blob(bytes) => Value::Bytes(bytes.to_vec()),
    }
}

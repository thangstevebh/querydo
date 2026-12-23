use std::io::{self, BufWriter, IsTerminal, Write};
use std::time::Instant;

use qd_core::{Column, DbKind, Error, Row, TransactionStatus};
use qd_engine::{
    Check, Engine, ExportError, OnError, Outcome, RowSink, RunState, Script, SessionHandle,
    Settings, Warning,
};
use qd_sql::TxEffect;

use crate::cli::{Cli, Format, pick_format};
use crate::confirm::{self, Answer};
use crate::connect::{How, Opened, Target};
use crate::exit::{Exit, Failure, fail};
use crate::input::{self, Input};
use crate::insert::Insert;
use crate::output::{End, Output, write_failed};
use crate::signals::Signals;
use crate::table::write_table;
use crate::{connect, import, report, ssh};

pub async fn run(cli: Cli) -> Exit {
    let format = pick_format(
        cli.format,
        cli.output.as_deref(),
        io::stdout().is_terminal(),
    );
    if let Err(error) = cli.check(format) {
        error.exit();
    }
    let input = match input::read(&cli, io::stdin().is_terminal()) {
        Ok(input) => input,
        Err(failure) => return fail(failure),
    };
    let path = cli.output.as_deref();
    let output = match Output::ask_and_open(path, &cli.rows, cli.yes, "nothing ran").await {
        Ok(Some(output)) => output,
        Ok(None) => return Exit::Failed,
        Err(failure) => return fail(failure),
    };
    let engine = connect::engine();
    let runner = Runner {
        cli: &cli,
        format,
        input: &input,
        output: &output,
        settings: engine.settings(),
    };
    let end = match runner.connect_and_run(&engine).await {
        Ok(end) => end,
        Err(failure) => End::stop(fail(failure)),
    };
    output.end(end, path, cli.quiet)
}

struct Runner<'a> {
    cli: &'a Cli,
    format: Format,
    input: &'a Input,
    output: &'a Output,
    settings: &'a Settings,
}

impl Runner<'_> {
    async fn connect_and_run(&self, engine: &Engine) -> Result<End, Failure> {
        let ssh = ssh::route(&self.cli.ssh)?;
        let target = Target::new(
            self.cli.conn.as_deref(),
            self.cli.url.as_deref(),
            ssh.as_ref(),
        )?;
        let kind = connect::kind_of(target, |_| {})?;
        if self.cli.single_transaction
            && let Some(message) = outside_transaction(self.input, kind)
        {
            return Err(Failure::new(Exit::Usage, message));
        }
        let table = match &self.cli.table {
            Some(text) => Some(import::table_name(text, kind)?),
            None => None,
        };
        let warn = |message: &str| eprintln!("warning: {message}");
        let mut prepared = connect::prepare(target, &warn).await?;
        let insert = match table {
            Some(table) => {
                let rows = self.cli.rows.insert_rows;
                Some(Insert::new(engine, target, &mut prepared, table, rows).await?)
            }
            None => None,
        };
        let how = How {
            read_only: self.cli.read_only,
            single_transaction: self.cli.single_transaction,
        };
        let opened = connect::open(engine, prepared, how).await?;
        let session = &opened.session;
        let signals =
            Signals::listen(session.clone(), self.output.temp_files()).map_err(|error| {
                Failure::new(Exit::Failed, format!("cannot listen for Ctrl+C: {error}"))
            })?;
        let end = match self.script(&opened, &signals).await {
            Err(end) => end,
            Ok(script) if self.format == Format::Table => {
                self.tables(session, &signals, script).await
            }
            Ok(script) => {
                self.export(session, &signals, script, insert.as_ref())
                    .await
            }
        };
        let end = if self.cli.single_transaction {
            self.end_transaction(session, end).await
        } else {
            end
        };
        let _ = opened.session.clone().close().await;
        Ok(end)
    }

    /// The script, once its dangerous statements are confirmed. A statement the read-only flag
    /// refuses is left to the run, which reports it before anything is sent.
    async fn script(&self, opened: &Opened, signals: &Signals) -> Result<Script, End> {
        let session = &opened.session;
        let Check::NeedsConfirm(confirm) = session.check(&self.input.text) else {
            return Ok(session.script(&self.input.text, self.on_error()));
        };
        if self.cli.yes {
            return Ok(session.script_confirmed(confirm, self.on_error()));
        }
        match confirm::ask(&confirm, &opened.place, signals).await {
            Answer::Yes => Ok(session.script_confirmed(confirm, self.on_error())),
            Answer::No => {
                eprintln!("Nothing ran.");
                Err(End::stop(Exit::Failed))
            }
            Answer::NoTerminal => {
                eprint!(
                    "error: {}; nothing ran\n{}",
                    confirm::sentence(&confirm, &opened.place),
                    confirm::statements(&confirm)
                );
                eprintln!(
                    "hint: run qd from a terminal to answer, or add --yes to run them without \
                     asking"
                );
                Err(End::stop(Exit::Failed))
            }
            Answer::Interrupted => {
                eprintln!("cancelled");
                Err(End::stop(signals.received().unwrap_or(Exit::Interrupted)))
            }
        }
    }

    /// `--single-transaction`: `COMMIT` when every statement ran, `ROLLBACK` otherwise. A lost
    /// connection took the transaction with it.
    async fn end_transaction(&self, session: &SessionHandle, end: End) -> End {
        match end.exit {
            Exit::Done => {
                let started = Instant::now();
                match session.commit().await {
                    Ok(()) => {
                        self.status(report::command_line(Some("COMMIT"), started.elapsed()));
                        end
                    }
                    Err(error) => {
                        eprintln!("error: {error}");
                        End::stop(if lost(&error) {
                            Exit::Connect
                        } else {
                            Exit::Failed
                        })
                    }
                }
            }
            Exit::Connect => end,
            _ => {
                let open = session.transaction().borrow().status != TransactionStatus::Idle;
                let started = Instant::now();
                if session.rollback().await.is_ok() && open {
                    self.status(report::command_line(Some("ROLLBACK"), started.elapsed()));
                }
                end
            }
        }
    }

    fn on_error(&self) -> OnError {
        if self.cli.continue_on_error {
            OnError::Continue
        } else {
            OnError::Stop
        }
    }

    fn status(&self, line: String) {
        if !self.cli.quiet {
            eprintln!("{line}");
        }
    }

    /// Not silenced by `--quiet`: the output misses something.
    fn warnings(&self, warnings: &[Warning]) {
        for warning in warnings {
            eprintln!("{}", report::warning_line(*warning));
        }
    }

    fn statement_error(&self, range: std::ops::Range<usize>, error: &Error) {
        eprintln!("{}", report::statement_error(self.input, range, error));
    }

    /// `failed`: a statement failed; `incomplete`: the output misses rows.
    fn end(&self, signals: &Signals, failed: bool, incomplete: bool) -> End {
        if let Some(exit) = signals.received() {
            eprintln!("cancelled");
            return End::stop(exit);
        }
        End {
            exit: if failed || incomplete {
                Exit::Failed
            } else {
                Exit::Done
            },
            keep: !incomplete && (!failed || self.cli.continue_on_error),
        }
    }

    async fn export(
        &self,
        session: &SessionHandle,
        signals: &Signals,
        mut script: Script,
        insert: Option<&Insert>,
    ) -> End {
        let mut failed = false;
        while signals.received().is_none() {
            let sink = match self.sink(insert) {
                Ok(sink) if !session.exact_floats() => Box::new(ShortFloats {
                    sink,
                    session: session.clone(),
                }),
                Ok(sink) => sink,
                Err(error) => return write_failed(&error),
            };
            let Some(result) = signals.until_done(script.next_export(sink)).await else {
                break;
            };
            let range = script.statements()[script.started() - 1].range.clone();
            match result {
                Ok(summary) => {
                    self.status(match &summary.outcome {
                        Outcome::Rows { .. } => report::rows_line(summary.rows, summary.elapsed),
                        Outcome::Command { tag, .. } => {
                            report::command_line(tag.as_deref(), summary.elapsed)
                        }
                    });
                    self.warnings(&summary.warnings);
                    if let Some(line) = insert.and_then(Insert::left_out) {
                        eprintln!("warning: {line}");
                    }
                }
                Err(error) if insert.is_some() && error.is_refusal() => {
                    let ExportError::Write(error) = error else {
                        unreachable!("only a write is refused")
                    };
                    let message = error.to_string();
                    eprintln!("{}", report::result_error(self.input, range, &message));
                    return End::stop(Exit::Failed);
                }
                Err(ExportError::Write(error)) => return write_failed(&error),
                Err(ExportError::Query(Error::Cancelled)) if signals.received().is_some() => break,
                Err(ExportError::Query(error)) => {
                    self.statement_error(range, &error);
                    if lost(&error) {
                        return End::stop(Exit::Connect);
                    }
                    failed = true;
                }
            }
        }
        self.end(signals, failed, false)
    }

    fn sink(&self, insert: Option<&Insert>) -> io::Result<Box<dyn RowSink>> {
        if let Some(insert) = insert {
            return insert.sink(self.output);
        }
        let format = self.cli.rows.format(self.format);
        self.output
            .sink(format.expect("INSERT is written above, and tables are not exported"))
    }

    /// Each result set is read to the end, or to a memory cap, so its columns can be as wide as its
    /// widest value. A statement returning several sets prints them as separate results.
    async fn tables(&self, session: &SessionHandle, signals: &Signals, mut script: Script) -> End {
        let mut out = BufWriter::with_capacity(64 << 10, self.output.writer());
        let mut failed = false;
        let mut incomplete = false;
        let mut printed = false;
        while signals.received().is_none() {
            let Some(next) = signals.until_done(script.next()).await else {
                break;
            };
            let range = script.statements()[script.started() - 1].range.clone();
            let mut run = match next {
                Ok(run) => run,
                Err(error) => {
                    self.statement_error(range, &error);
                    // Refused before anything ran: exit 1.
                    let refused =
                        matches!(error, Error::ReadOnly { .. } | Error::NeedsConfirm { .. });
                    return End::stop(if refused { Exit::Failed } else { Exit::Connect });
                }
            };
            run.load_all();
            let status = signals.until_done(run.finished()).await;
            match &status.state {
                RunState::Failed(error) => {
                    self.statement_error(range, error);
                    if lost(error) {
                        return End::stop(Exit::Connect);
                    }
                    failed = true;
                    continue;
                }
                RunState::Cancelled | RunState::Closed(_) if signals.received().is_some() => break,
                RunState::Cancelled => {
                    self.statement_error(range, &Error::Cancelled);
                    failed = true;
                    continue;
                }
                _ => {}
            }
            match &status.outcome {
                Some(Outcome::Rows { columns }) => {
                    if session.short_floats(columns.iter().map(|c| c.type_name.as_str())) {
                        eprintln!("{}", report::short_floats_line(None));
                    }
                    let rows = run.buffer().rows(0..status.loaded);
                    let written = (|| {
                        if printed {
                            writeln!(out)?;
                        }
                        let complete = write_table(
                            &mut out,
                            columns,
                            || rows.iter(),
                            self.cli.table_null(),
                            || signals.received().is_some(),
                        )?;
                        out.flush()?;
                        Ok::<_, io::Error>(complete)
                    })();
                    printed = true;
                    match written {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => return write_failed(&error),
                    }
                    self.status(report::rows_line(status.loaded as u64, status.elapsed));
                    if let RunState::CapReached(cap) = status.state {
                        let line = report::cap_line(cap, self.settings, status.loaded, "row");
                        eprintln!("{line}");
                        incomplete = true;
                    }
                }
                Some(Outcome::Command { tag, .. }) => {
                    self.status(report::command_line(tag.as_deref(), status.elapsed));
                }
                None => {}
            }
            self.warnings(&status.warnings);
        }
        self.end(signals, failed, incomplete)
    }
}

/// Warns once the columns are known, before the rows are written.
struct ShortFloats {
    sink: Box<dyn RowSink>,
    session: SessionHandle,
}

impl RowSink for ShortFloats {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        if self
            .session
            .short_floats(columns.iter().map(|c| c.type_name.as_str()))
        {
            eprintln!("{}", report::short_floats_line(None));
        }
        self.sink.begin(columns)
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        self.sink.rows(rows)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.sink.finish()
    }
}

/// `--single-transaction` runs the script in one transaction, so a statement that starts, ends or
/// commits one of its own, or cannot run inside one, is refused before connecting.
fn outside_transaction(input: &Input, kind: DbKind) -> Option<String> {
    let text = &input.text;
    for statement in qd_sql::split(text, kind) {
        let class = qd_sql::classify(statement.text(text), kind);
        let what = match class.transaction {
            TxEffect::Begins => "starts a transaction of its own",
            TxEffect::Ends => "ends the transaction",
            TxEffect::ImplicitCommit => "commits the transaction before it runs",
            TxEffect::NoTransaction => "cannot run inside a transaction",
            _ => continue,
        };
        let line = report::first_word_line(text, &statement, kind);
        let place = match &input.label {
            Some(label) => format!("{label}:{line}"),
            None => format!("line {line}"),
        };
        return Some(format!(
            "--single-transaction runs the script in one transaction, but {} at {place} {what}; \
             take it out, or run without --single-transaction",
            class.verb
        ));
    }
    None
}

/// The session is gone; a transaction open on it was lost with it.
fn lost(error: &Error) -> bool {
    matches!(
        error,
        Error::ConnectionLost { .. } | Error::TransactionLost { .. }
    )
}

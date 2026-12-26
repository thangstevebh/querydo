//! `qd documents`: reads a collection of a document database, or what a pipeline makes of it,
//! through the engine's `DocumentsHandle`.

use std::io::{self, IsTerminal};
use std::num::NonZeroUsize;

use qd_core::{
    CollectionName, DocumentBytes, DocumentColumn, DocumentIndex, DocumentOrder, DocumentQuery,
    DocumentRead, Reads, Row, SshRoute, TextProblem, Value,
};
use qd_engine::{DocumentTexts, DocumentsHandle, Engine, ResultBuffer};

use crate::cli::{DocumentsArgs, Format, pick_format};
use crate::connect::{self, Target};
use crate::exit::{Exit, Failure, fail};
use crate::input::{self, Input};
use crate::output::{End, Output, write_failed};
use crate::reading::{self, Reading, failed};
use crate::report;
use crate::signals::Signals;
use crate::ssh;

pub async fn run(args: DocumentsArgs) -> Exit {
    let path = args.output.as_deref();
    let format = pick_format(args.format, path, io::stdout().is_terminal());
    if let Err(error) = args.check(format) {
        error.exit();
    }
    let engine = connect::engine();
    let asked = match Asked::read(&args, &engine) {
        Ok(asked) => asked,
        Err(exit) => return exit,
    };
    let output = match Output::ask_and_open(path, &args.rows, args.yes, "nothing was read").await {
        Ok(Some(output)) => output,
        Ok(None) => return Exit::Failed,
        Err(failure) => return fail(failure),
    };
    let end = match read(&args, &asked, format, &engine, &output).await {
        Ok(end) => end,
        Err(failure) => End::stop(fail(failure)),
    };
    output.end(end, path, args.quiet)
}

/// What the flags ask, read before the keychain or a server is.
struct Asked {
    ssh: Option<SshRoute>,
    name: CollectionName,
    query: DocumentQuery,
    /// `--columns`.
    columns: Option<Vec<Vec<String>>>,
}

impl Asked {
    /// Errors are printed already.
    fn read(args: &DocumentsArgs, engine: &Engine) -> Result<Self, Exit> {
        let ssh = ssh::route(&args.ssh).map_err(fail)?;
        let config = Target::new(args.conn.as_deref(), args.url.as_deref(), ssh.as_ref())
            .and_then(|target| connect::config_of(target, |_| {}))
            .map_err(fail)?;
        connect::check_reads(config.kind, Reads::Documents).map_err(fail)?;
        let name = collection(&args.collection, config.database.as_deref()).map_err(fail)?;
        let texts = engine
            .document_texts(config.kind)
            .ok_or_else(|| fail(connect::not_supported(config.kind)))?;
        let columns = match &args.columns {
            Some(keys) => {
                let paths = keys.split(',').map(|key| key_path("--columns", key));
                Some(paths.collect::<Result<_, _>>().map_err(fail)?)
            }
            None => None,
        };
        let read = match pipeline(args).map_err(fail)? {
            Some(input) => DocumentRead::Pipeline(stages(&texts, &input, args.to_stage)?),
            None => DocumentRead::Find {
                filter: match &args.filter {
                    Some(text) => filter(&texts, &typed(text))?,
                    None => None,
                },
                order: match &args.sort {
                    Some(key) => vec![DocumentOrder {
                        path: key_path("--sort", key).map_err(fail)?,
                        descending: args.desc,
                    }],
                    None => Vec::new(),
                },
            },
        };
        Ok(Self {
            columns,
            name,
            query: DocumentQuery {
                read,
                limit: args.limit.map(std::num::NonZeroU64::get),
            },
            ssh,
        })
    }
}

/// `shop.orders`, or `orders` in the database of the connection. The first dot ends the database,
/// whose name can have none; the name of a collection can.
fn collection(text: &str, database: Option<&str>) -> Result<CollectionName, Failure> {
    let refuse = |message: String| Err(Failure::new(Exit::Usage, message));
    match (text.split_once('.'), database) {
        (Some((database, collection)), _) if !database.is_empty() && !collection.is_empty() => {
            Ok(CollectionName::new(database, collection))
        }
        (Some(_), _) => refuse(format!("`{text}` is not DATABASE.COLLECTION")),
        (None, _) if text.is_empty() => refuse("the collection has no name".to_owned()),
        (None, Some(database)) => Ok(CollectionName::new(database, text)),
        (None, None) => refuse(format!(
            "`{text}` is in which database? Write DATABASE.{text}; the connection names none"
        )),
    }
}

/// `address.city`: a key, or one inside an object.
fn key_path(flag: &str, text: &str) -> Result<Vec<String>, Failure> {
    let path: Vec<String> = text.trim().split('.').map(str::to_owned).collect();
    if path.iter().any(String::is_empty) {
        let message = format!("{flag} has a key without a name: `{text}`");
        return Err(Failure::new(Exit::Usage, message));
    }
    Ok(path)
}

/// The text of a flag.
fn typed(text: &str) -> Input {
    Input {
        text: text.to_owned(),
        label: None,
        bom: false,
    }
}

/// `--pipeline`, or the file of `-f`.
fn pipeline(args: &DocumentsArgs) -> Result<Option<Input>, Failure> {
    match (&args.pipeline, &args.file) {
        (Some(text), _) => Ok(Some(typed(text))),
        (None, Some(file)) => input::read_text(None, Some(file), true, "").map(Some),
        (None, None) => Ok(None),
    }
}

fn filter(texts: &DocumentTexts, input: &Input) -> Result<Option<DocumentBytes>, Exit> {
    texts
        .read_filter(&input.text)
        .map_err(|problem| refused(input, "--filter", &problem))
}

/// The stages to send: the first `to_stage`, which is enough of them to be right.
fn stages(
    texts: &DocumentTexts,
    input: &Input,
    to_stage: Option<NonZeroUsize>,
) -> Result<Vec<DocumentBytes>, Exit> {
    let read = texts.read_pipeline(&input.text);
    let wanted = to_stage.map(NonZeroUsize::get);
    let enough = wanted.is_some_and(|wanted| wanted <= read.stages.len());
    if let Some(problem) = read.problem.filter(|_| !enough) {
        return Err(refused(input, "--pipeline", &problem));
    }
    let there = read.stages.len();
    if let Some(wanted) = wanted.filter(|wanted| *wanted > there) {
        let has = report::counted(there as u64, "stage");
        let message = format!("--to-stage asks for stage {wanted}, and the pipeline has {has}");
        return Err(fail(Failure::new(Exit::Usage, message)));
    }
    let stages = read.stages.into_iter().take(wanted.unwrap_or(there));
    Ok(stages.map(|stage| stage.stage).collect())
}

fn refused(input: &Input, flag: &str, problem: &TextProblem) -> Exit {
    eprintln!("{}", report::text_error(input, flag, problem));
    if input.label.is_none() && shell_took_a_name(&input.text, problem) {
        eprintln!(
            "hint: between double quotes the shell takes $gt and $match for variables of its own; \
             put the text between single quotes: {flag} '…'"
        );
    }
    Exit::Usage
}

/// `{total: {: 100}}`: what a shell leaves of `{total: {$gt: 100}}` between double quotes.
fn shell_took_a_name(text: &str, problem: &TextProblem) -> bool {
    let Some((before, after)) = text.split_at_checked(problem.at.start) else {
        return false;
    };
    after.trim_start().starts_with(':') && before.trim_end().ends_with(['{', ','])
}

async fn read(
    args: &DocumentsArgs,
    asked: &Asked,
    format: Format,
    engine: &Engine,
    output: &Output,
) -> Result<End, Failure> {
    let target = Target::new(
        args.conn.as_deref(),
        args.url.as_deref(),
        asked.ssh.as_ref(),
    )?;
    let warn = |message: &str| eprintln!("warning: {message}");
    let mut prepared = connect::prepare(target, &warn).await?;
    let documents = connect::connect_documents(engine, &mut prepared).await?;
    let signals = Signals::listen(documents.clone(), output.temp_files()).map_err(|error| {
        Failure::new(Exit::Failed, format!("cannot listen for Ctrl+C: {error}"))
    })?;
    let reading = Reading {
        engine,
        output,
        signals: &signals,
        null: args.rows.null.as_deref(),
        quiet: args.quiet,
        unit: "document",
    };
    let end = send(args, asked, format, &documents, &reading).await;
    let _ = documents.close().await;
    reading::ended(end, &signals)
}

async fn send(
    args: &DocumentsArgs,
    asked: &Asked,
    format: Format,
    documents: &DocumentsHandle,
    reading: &Reading<'_>,
) -> Result<End, Failure> {
    let found = reading.signals.until_done(indexes(documents, &asked.name));
    let indexes = match (found.await?, &asked.query.read) {
        // What the stages make need not have the keys of the collection.
        (_, DocumentRead::Pipeline(_)) => Vec::new(),
        (indexes, DocumentRead::Find { .. }) => indexes,
    };
    if reading.signals.received().is_some() {
        return Ok(End::stop(Exit::Interrupted));
    }
    let query = asked.query.clone();
    let Some(row_format) = args.rows.format(format) else {
        let mut run = documents.read(&asked.name, query, indexes.clone());
        let mut loaded = reading.load(&mut run).await?;
        let chosen = asked.columns.as_ref().and_then(|paths| {
            let column = |path: &Vec<String>| run.buffer().column_at(path, &indexes);
            let columns: Option<Vec<_>> = paths.iter().map(column).collect();
            run.buffer().with_columns(columns?)
        });
        let buffer = chosen.as_ref().unwrap_or(run.buffer());
        if chosen.is_some() {
            loaded.columns = buffer.columns().to_vec();
        }
        let count = loaded.count();
        return Ok(reading.print(&loaded, || rows(buffer, count)));
    };
    let row_format = row_format.for_documents();
    let shape = row_format.document_shape(asked.columns.as_ref().map(|paths| {
        let column = |path: &Vec<String>| DocumentColumn {
            path: Some(path.clone()),
            type_name: String::new(),
            indexed: false,
        };
        paths.iter().map(column).collect()
    }));
    let sink = match reading.output.sink(row_format) {
        Ok(sink) => sink,
        Err(error) => return Ok(write_failed(&error)),
    };
    let export = documents.export(&asked.name, query, indexes, shape, sink);
    reading.written(export).await
}

/// The indexes of a collection, which the server answers with none also for a name it does not
/// know; reading that would look like an empty collection.
async fn indexes(
    documents: &DocumentsHandle,
    name: &CollectionName,
) -> Result<Vec<DocumentIndex>, Failure> {
    let indexes = match documents.indexes(name).await {
        Ok(indexes) => indexes,
        Err(error) => match failed(error) {
            lost if lost.exit == Exit::Connect => return Err(lost),
            // A user may read a collection and not see its indexes, which only give columns.
            _ => return Ok(Vec::new()),
        },
    };
    if indexes.is_empty()
        && !name.collection.starts_with(OF_THE_SERVER)
        && let Ok(all) = documents.collections(&name.database).await
        && !all.iter().any(|known| known.name == name.collection)
    {
        return Err(no_collection(name));
    }
    Ok(indexes)
}

/// Collections the server keeps for itself, which it does not list.
const OF_THE_SERVER: &str = "system.";

pub fn no_collection(name: &CollectionName) -> Failure {
    let message = format!(
        "no collection {name}; `qd schema {}` lists them",
        name.database
    );
    Failure::new(Exit::Failed, message)
}

/// Of the documents a table reads the cells some at a time: together they take several times the
/// memory of the documents.
const ROWS_AT_ONCE: usize = 2_000;

/// A key a document does not have is an empty cell, unlike one that holds `null`.
fn rows(buffer: &ResultBuffer, count: usize) -> impl Iterator<Item = Row> {
    (0..count).step_by(ROWS_AT_ONCE).flat_map(move |start| {
        let part = buffer.rows(start..count.min(start + ROWS_AT_ONCE));
        (0..part.len()).map(move |at| {
            let cells = part.get(at).into_iter().flatten().enumerate();
            cells
                .map(|(column, value)| match part.is_missing(at, column) {
                    true => Value::Text(String::new()),
                    false => value.clone(),
                })
                .collect()
        })
    })
}

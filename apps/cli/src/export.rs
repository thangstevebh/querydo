//! `qd export`: tables to files in a folder, over several connections.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qd_core::{ColumnInfo, DbKind, Error, RelationKind};
use qd_engine::{
    Metadata, MoreConnections, SessionOptions, TableState, TablesEnd, TablesExport, TablesSummary,
};
use qd_export::{
    FileOptions, RowFormat, TableFile, TableFiles, existing_files, file_size, table_file_names,
};
use qd_sql::TableQuery;

use crate::cli::{ExportArgs, Format};
use crate::connect::{self, Target};
use crate::exit::{Exit, Failure};
use crate::import::{Table, default_namespace, table_name};
use crate::signals::Signals;
use crate::{files, insert, report, schema, ssh};

pub async fn run(args: ExportArgs) -> Exit {
    if let Err(error) = args.rows.check(args.format) {
        error.exit();
    }
    match export(&args).await {
        Ok(exit) => exit,
        Err(failure) => {
            eprintln!("error: {}", failure.message);
            failure.exit
        }
    }
}

async fn export(args: &ExportArgs) -> Result<Exit, Failure> {
    let ssh = ssh::route(&args.ssh)?;
    let target = Target::new(args.conn.as_deref(), args.url.as_deref(), ssh.as_ref())?;
    // Names and the folder are checked before connecting: a mistake costs no password.
    let kind = connect::kind_of(target, |_| {})?;
    connect::check_ssh(kind.into(), ssh.is_some())?;
    let which = Which::new(args, kind)?;
    check_folder(&args.dir)?;

    let warn = |message: &str| eprintln!("warning: {message}");
    let mut prepared = connect::prepare(target, &warn).await?;
    let engine = connect::engine();
    let metadata = connect::connect_metadata(&engine, &mut prepared).await?;
    let short_floats = !prepared.config.exact_floats();
    let found = find(&metadata, which, args.format, short_floats, kind).await;
    let _ = metadata.close().await;
    let tables = found?;

    let options = args.rows.file_options();
    let source = insert::source(target, &prepared);
    let queries: Vec<TableQuery> = tables.iter().map(Found::query).collect();
    let extension = match args.rows.format(args.format) {
        Some(format) => format.extension(),
        None => "sql",
    };
    let outputs: Vec<TableFile> = table_file_names(&queries, extension)
        .into_iter()
        .zip(&tables)
        .map(|(name, table)| TableFile {
            path: args.dir.join(name),
            format: args.rows.format(args.format).unwrap_or_else(|| {
                let rows = args.rows.insert_rows;
                let columns = table.columns.as_deref();
                let options = insert::options(table.name(), columns, rows, &source, kind);
                RowFormat::Insert(Box::new(options))
            }),
        })
        .collect();
    let paths: Vec<PathBuf> = outputs.iter().map(|output| output.path.clone()).collect();
    let nothing = "nothing was exported";
    if files::ask_to_replace(&paths, options, args.yes, nothing)
        .await?
        .is_none()
    {
        return Ok(Exit::Failed);
    }

    let session_options = SessionOptions {
        idle_close: None,
        ..connect::session_options(&prepared)
    };
    let session = connect::connect(&engine, &mut prepared, session_options.clone()).await?;
    for table in &tables {
        let types = table.columns.iter().flat_map(|columns| columns.iter());
        if session.short_floats(types.map(|column| column.type_name.as_str())) {
            let name = table.name().shown(kind);
            eprintln!("{}", report::short_floats_line(Some(&name)));
        }
    }
    let made = make_folder(&args.dir)?;
    let export = TablesExport::new(queries);
    let left_out: Vec<Vec<String>> = outputs.iter().map(left_out).collect();
    let outputs = Arc::new(TableFiles::new(outputs, options));
    let signals = Signals::listen(export.clone(), outputs.temp_files()).map_err(|error| {
        Failure::new(Exit::Failed, format!("cannot listen for Ctrl+C: {error}"))
    })?;
    let report = Report {
        args,
        kind,
        tables: &tables,
        left_out: &left_out,
        export: &export,
        outputs: &outputs,
        options,
        paths: &paths,
    };
    let more = MoreConnections {
        config: &prepared.config,
        secrets: &prepared.secrets,
        options: &session_options,
        total: usize::from(args.jobs),
    };
    let running = engine.export_tables(&export, &session, Some(more), Arc::clone(&outputs) as _);
    let summary = report.follow(running).await;
    let _ = session.close().await;
    let exit = report.end(&summary, &signals);
    if made {
        // Only when nothing was written to it.
        let _ = fs::remove_dir(&args.dir);
    }
    Ok(exit)
}

/// What the flags name, before it is looked up.
enum Which {
    Tables(Vec<Table>),
    Schema(String),
}

impl Which {
    fn new(args: &ExportArgs, kind: DbKind) -> Result<Self, Failure> {
        let Some(schema) = &args.schema else {
            let tables = args.table.iter().map(|text| table_name(text, kind));
            return Ok(Self::Tables(tables.collect::<Result<_, _>>()?));
        };
        match qd_sql::parse_name(schema, kind).as_deref() {
            Some([name]) => Ok(Self::Schema(name.clone())),
            _ => Err(Failure::new(
                Exit::Usage,
                format!(
                    "cannot read --schema {schema:?}: give the name of one {}, quoted when it has \
                     a dot, a space or other special characters",
                    schema::namespace_word(kind)
                ),
            )),
        }
    }
}

/// A table the connection has.
struct Found {
    namespace: String,
    relation: String,
    /// Read for `INSERT`, and to warn of a `FLOAT` read in 6 digits.
    columns: Option<Arc<Vec<ColumnInfo>>>,
}

impl Found {
    fn name(&self) -> Table {
        Table {
            namespace: Some(self.namespace.clone()),
            name: self.relation.clone(),
        }
    }

    fn query(&self) -> TableQuery {
        TableQuery {
            namespace: Some(self.namespace.clone()),
            relation: self.relation.clone(),
            ..TableQuery::default()
        }
    }
}

/// Each table once, in the order given or the order of the schema. A name that is not there
/// stops the export before it starts.
async fn find(
    metadata: &Metadata,
    which: Which,
    format: Format,
    short_floats: bool,
    kind: DbKind,
) -> Result<Vec<Found>, Failure> {
    let namespaces = metadata.namespaces().await.map_err(schema::failed)?;
    let real = |name: &str| {
        insert::find(namespaces.iter().map(|known| &known.name), name, kind)
            .cloned()
            .ok_or_else(|| schema::no_namespace(name, kind))
    };
    let mut found = Vec::new();
    match which {
        Which::Schema(name) => {
            let namespace = real(&name)?;
            let relations = metadata
                .relations(&namespace)
                .await
                .map_err(schema::failed)?;
            found.extend(
                relations
                    .iter()
                    .filter(|relation| relation.kind == RelationKind::Table)
                    .map(|relation| (namespace.clone(), relation.name.clone())),
            );
            if found.is_empty() {
                let word = schema::namespace_word(kind);
                let name = qd_sql::quote_identifier(&namespace, kind);
                return Err(Failure::new(
                    Exit::Failed,
                    format!("{word} {name} has no tables; nothing was exported"),
                ));
            }
        }
        Which::Tables(tables) => {
            for table in tables {
                let namespace = match &table.namespace {
                    Some(name) => real(name)?,
                    None => default_namespace(&namespaces, kind)?.to_owned(),
                };
                let relations = metadata
                    .relations(&namespace)
                    .await
                    .map_err(schema::failed)?;
                let names = relations.iter().map(|relation| &relation.name);
                let name = insert::find(names, &table.name, kind)
                    .cloned()
                    .ok_or_else(|| schema::not_found(&namespace, &table.name, kind))?;
                found.push((namespace, name));
            }
            let mut seen = HashSet::new();
            found.retain(|table| seen.insert(table.clone()));
        }
    }
    let mut columns = match format {
        _ if short_floats => columns(metadata, &found).await?,
        Format::Insert => columns(metadata, &found).await?,
        _ => BTreeMap::new(),
    };
    Ok(found
        .into_iter()
        .map(|(namespace, relation)| Found {
            columns: columns.remove(&(namespace.clone(), relation.clone())),
            namespace,
            relation,
        })
        .collect())
}

/// The columns of every table, in one read for each namespace.
async fn columns(
    metadata: &Metadata,
    tables: &[(String, String)],
) -> Result<BTreeMap<(String, String), Arc<Vec<ColumnInfo>>>, Failure> {
    let mut by_namespace: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (namespace, relation) in tables {
        by_namespace.entry(namespace).or_default().push(relation);
    }
    let mut found = BTreeMap::new();
    for (namespace, relations) in by_namespace {
        let columns = metadata
            .columns(namespace, &relations)
            .await
            .map_err(schema::failed)?;
        for (relation, columns) in columns {
            found.insert((namespace.to_owned(), relation), columns);
        }
    }
    Ok(found)
}

fn left_out(output: &TableFile) -> Vec<String> {
    match &output.format {
        RowFormat::Insert(options) => options.computed().into_iter().map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

/// The folder is there, or is the last part of a path that is: a whole path is more likely a
/// mistake than a wish.
fn check_folder(dir: &Path) -> Result<(), Failure> {
    let usage = |message: String| Err(Failure::new(Exit::Usage, message));
    match fs::metadata(dir) {
        Ok(found) if found.is_dir() => Ok(()),
        Ok(_) => usage(format!("--dir {} is a file, not a folder", dir.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = match dir.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent,
                _ => Path::new("."),
            };
            if parent.is_dir() {
                Ok(())
            } else {
                usage(format!("there is no folder {}", parent.display()))
            }
        }
        Err(error) => usage(format!("cannot read --dir {}: {error}", dir.display())),
    }
}

/// Whether it was made.
fn make_folder(dir: &Path) -> Result<bool, Failure> {
    match fs::create_dir(dir) {
        Ok(()) => Ok(true),
        Err(_) if dir.is_dir() => Ok(false),
        Err(error) => Err(Failure::new(
            Exit::Failed,
            format!("cannot make the folder {}: {error}", dir.display()),
        )),
    }
}

/// `orders.csv`, or `12 files, orders-001.csv to orders-012.csv`: the folder is told at the end.
fn file_names(paths: &[PathBuf]) -> String {
    let name = |path: &PathBuf| path.file_name().unwrap_or_default().display().to_string();
    match paths {
        [] => String::new(),
        [only] => name(only),
        [first, .., last] => format!("{} files, {} to {}", paths.len(), name(first), name(last)),
    }
}

struct Report<'a> {
    args: &'a ExportArgs,
    kind: DbKind,
    tables: &'a [Found],
    left_out: &'a [Vec<String>],
    export: &'a TablesExport,
    outputs: &'a TableFiles,
    options: FileOptions,
    paths: &'a [PathBuf],
}

impl Report<'_> {
    /// Prints a line for each table as it ends.
    async fn follow(&self, running: impl Future<Output = TablesSummary>) -> TablesSummary {
        let mut ended = self.export.ended();
        let mut told = 0;
        tokio::pin!(running);
        loop {
            let summary = tokio::select! {
                summary = &mut running => Some(summary),
                _ = ended.changed() => None,
            };
            let now = ended.borrow_and_update().clone();
            for &index in &now[told..] {
                self.table(index);
            }
            told = now.len();
            if let Some(summary) = summary {
                return summary;
            }
        }
    }

    fn name(&self, index: usize) -> String {
        self.tables[index].name().shown(self.kind)
    }

    fn table(&self, index: usize) {
        let name = self.name(index);
        let status = self.export.status(index);
        match status.state {
            TableState::Done => {
                if !self.args.quiet {
                    let rows = if status.rows == 1 { "row" } else { "rows" };
                    eprintln!(
                        "{name}: {} {rows}, {}, {}, in {}",
                        status.rows,
                        file_size(status.bytes),
                        report::elapsed_text(status.elapsed),
                        file_names(&self.outputs.kept(index))
                    );
                }
                if let Some(line) = insert::left_out(&self.left_out[index]) {
                    eprintln!("warning: {name}: {line}");
                }
            }
            TableState::Failed(error) => eprintln!("error: {name}: {error}"),
            TableState::Waiting | TableState::Writing | TableState::Stopped => {}
        }
    }

    fn end(&self, summary: &TablesSummary, signals: &Signals) -> Exit {
        let of = |wanted: fn(&TableState) -> bool| -> Vec<usize> {
            (0..self.export.len())
                .filter(|&index| wanted(&self.export.status(index).state))
                .collect()
        };
        let done = of(|state| matches!(state, TableState::Done));
        let failed = of(|state| matches!(state, TableState::Failed(_)));
        if let Some(error) = &summary.refused {
            eprintln!(
                "warning: only {} of {} connections opened: {error}",
                summary.connections,
                usize::from(self.args.jobs).min(self.export.len())
            );
        }
        self.warn_left_over(&done);
        let total = self.export.len();
        let unit = if total == 1 { "table" } else { "tables" };
        let count = match done.len() {
            count if count == total => format!("{total} {unit}"),
            count => format!("{count} of {total} {unit}"),
        };
        let (message, exit) = match &summary.end {
            TablesEnd::Finished => (
                format!(
                    "Exported {count} to {} in {}.",
                    self.args.dir.display(),
                    report::elapsed_text(summary.elapsed)
                ),
                if failed.is_empty() {
                    Exit::Done
                } else {
                    Exit::Failed
                },
            ),
            TablesEnd::Cancelled => (
                format!("Export cancelled; {count} exported."),
                signals.received().unwrap_or(Exit::Interrupted),
            ),
            TablesEnd::Failed(error) => (
                format!("Export stopped; {count} exported."),
                match &**error {
                    qd_engine::ExportError::Query(
                        Error::ConnectionLost { .. } | Error::TransactionLost { .. },
                    ) => Exit::Connect,
                    _ => Exit::Failed,
                },
            ),
        };
        if !self.args.quiet || exit != Exit::Done {
            eprintln!("{message}");
        }
        exit
    }

    /// Of the tables done: numbered files past the last one written now.
    fn warn_left_over(&self, done: &[usize]) {
        if self.options.split_rows.is_none() {
            return;
        }
        let paths: Vec<_> = done
            .iter()
            .map(|&index| self.paths[index].clone())
            .collect();
        let written: Vec<_> = done
            .iter()
            .flat_map(|&index| self.outputs.kept(index))
            .collect();
        if let Ok(there) = existing_files(&paths, self.options)
            && let Some(line) = files::left_over(&there, &written)
        {
            eprintln!("warning: {line}");
        }
    }
}

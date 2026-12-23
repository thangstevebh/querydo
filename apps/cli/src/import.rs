//! `qd import`: a CSV file into a table, in one transaction.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use qd_core::{ColumnInfo, DbKind, Error, Namespace};
use qd_engine::{ImportError, ImportProgress, Metadata, SourceError};
use qd_export::TempFiles;
use qd_import::{ColumnMap, CsvOptions, CsvSource, MapError, sniff, sniff_as};
use qd_sql::quote_identifier;
use tokio::sync::watch;

use crate::cli::ImportArgs;
use crate::connect::{self, Target};
use crate::exit::{Exit, Failure};
use crate::signals::Signals;
use crate::{report, schema, ssh};

pub async fn run(args: ImportArgs) -> Exit {
    match import(&args).await {
        Ok(exit) => exit,
        Err(failure) => {
            if matches!(failure.exit, Exit::Interrupted | Exit::Terminated) {
                eprintln!("{}", failure.message);
            } else {
                eprintln!("error: {}", failure.message);
            }
            failure.exit
        }
    }
}

/// A table as `--table` names it.
#[derive(Debug)]
pub struct Table {
    /// `None`: the connection's default schema or database.
    pub namespace: Option<String>,
    pub name: String,
}

async fn import(args: &ImportArgs) -> Result<Exit, Failure> {
    let ssh = ssh::route(&args.ssh)?;
    let target = Target::new(args.conn.as_deref(), args.url.as_deref(), ssh.as_ref())?;
    // Flags and the file are checked before connecting: a mistake costs no password.
    let kind = connect::kind_of(target, |_| {})?;
    connect::check_ssh(kind.into(), ssh.is_some())?;
    let table = table_name(&args.table, kind)?;
    let delimiter = args.delimiter.map(delimiter_byte).transpose()?;
    let label = args.file.display().to_string();
    open_file(&args.file, &label)?;

    let warn = |message: &str| eprintln!("warning: {message}");
    let mut prepared = connect::prepare(target, &warn).await?;
    if prepared.config.read_only {
        return Err(Failure::new(
            Exit::Failed,
            ImportError::ReadOnly.to_string(),
        ));
    }
    let engine = connect::engine();
    let metadata = connect::connect_metadata(&engine, &mut prepared).await?;
    let found = table_columns(&metadata, &table, kind).await;
    let _ = metadata.close().await;
    let (namespace, columns) = found?;
    let shown = format!(
        "{}.{}",
        quote_identifier(&namespace, kind),
        quote_identifier(&table.name, kind)
    );

    let names: Vec<String> = columns.iter().map(|column| column.name.clone()).collect();
    let sniffed = match delimiter {
        Some(delimiter) => sniff_as(&args.file, delimiter, &names),
        None => sniff(&args.file, &names),
    }
    .map_err(|error| file_failure(&label, &error, Exit::Usage, None))?;
    if sniffed.first.is_empty() {
        return Err(Failure::new(
            Exit::Failed,
            format!("{label} has no rows; nothing was imported"),
        ));
    }
    let header = !args.no_header && sniffed.header;
    let map = if header {
        ColumnMap::by_name(&sniffed.first, &columns, kind)
    } else {
        ColumnMap::by_position(sniffed.first.len(), &columns, kind)
    }
    .map_err(|error| map_failure(&error, header, &shown))?;
    for line in column_warnings(&map, &shown) {
        warn(&line);
    }

    let options = CsvOptions {
        delimiter: sniffed.delimiter,
        header,
        null_text: args.null.clone(),
    };
    let source = CsvSource::open(&args.file, &options, &map)
        .map_err(|error| file_failure(&label, &error, Exit::Usage, None))?;
    let session_options = connect::session_options(&prepared);
    let session = connect::connect(&engine, &mut prepared, session_options).await?;
    let signals = Signals::listen(session.clone(), TempFiles::default()).map_err(|error| {
        Failure::new(Exit::Failed, format!("cannot listen for Ctrl+C: {error}"))
    })?;
    let (progress, sent) = watch::channel(ImportProgress::default());
    let target = map.target(Some(namespace), table.name);
    let imported = signals
        .until_done(session.import(target, Box::new(source), progress))
        .await;
    let _ = session.clone().close().await;
    let unchanged = format!("Nothing was imported: {shown} is unchanged.");
    match imported {
        Ok(summary) => {
            let unit = if summary.rows_inserted == 1 {
                "row"
            } else {
                "rows"
            };
            eprintln!(
                "Imported {} {unit} into {shown} in {}.",
                summary.rows_inserted,
                report::elapsed_text(summary.elapsed)
            );
            Ok(Exit::Done)
        }
        Err(_) if signals.received().is_some() => {
            let exit = signals.received().unwrap_or(Exit::Interrupted);
            let rows = sent.borrow().rows_sent;
            Err(Failure::new(
                exit,
                format!("Import cancelled after {rows} rows. {shown} is unchanged."),
            ))
        }
        Err(ImportError::Row(row)) => Err(Failure::new(
            Exit::Failed,
            format!("{label}: {row}\n{unchanged}"),
        )),
        Err(ImportError::Read(error)) => {
            Err(file_failure(&label, &error, Exit::Failed, Some(&unchanged)))
        }
        Err(ImportError::Query(
            error @ (Error::ConnectionLost { .. } | Error::TransactionLost { .. }),
        )) => Err(Failure::new(Exit::Connect, format!("{error}\n{unchanged}"))),
        Err(error) => Err(Failure::new(Exit::Failed, format!("{error}\n{unchanged}"))),
    }
}

/// `TABLE` or `NAMESPACE.TABLE`, read as `qd schema` reads names.
pub fn table_name(text: &str, kind: DbKind) -> Result<Table, Failure> {
    let bad = || {
        Failure::new(
            Exit::Usage,
            format!(
                "cannot read --table {text:?}: give TABLE or {}.TABLE, and quote a name with a \
                 dot, a space or other special characters, e.g. {}",
                schema::namespace_word(kind).to_ascii_uppercase(),
                qd_sql::name_example(kind)
            ),
        )
    };
    let mut parts = qd_sql::parse_name(text, kind).ok_or_else(bad)?;
    let name = parts.pop().ok_or_else(bad)?;
    Ok(Table {
        namespace: parts.pop(),
        name,
    })
}

/// The CSV reader splits on one byte; a quote or a line break cannot be it.
fn delimiter_byte(delimiter: char) -> Result<u8, Failure> {
    match delimiter {
        '"' | '\r' | '\n' => {}
        c if c.is_ascii() => return Ok(c as u8),
        _ => {}
    }
    Err(Failure::new(
        Exit::Usage,
        format!(
            "the CSV delimiter must be one ASCII character other than a quote or a line break, \
             not {delimiter:?}"
        ),
    ))
}

/// Missing, a folder, or not readable: a usage error, as `-f` gives.
fn open_file(path: &Path, label: &str) -> Result<(), Failure> {
    let file = File::open(path)
        .map_err(|error| Failure::new(Exit::Usage, format!("cannot read {label}: {error}")))?;
    let is_dir = file.metadata().is_ok_and(|metadata| metadata.is_dir());
    if is_dir {
        return Err(Failure::new(
            Exit::Usage,
            format!("cannot read {label}: it is a folder"),
        ));
    }
    Ok(())
}

/// Where a `--table` without a namespace is.
pub fn default_namespace(namespaces: &[Namespace], kind: DbKind) -> Result<&str, Failure> {
    let default = namespaces.iter().find(|namespace| namespace.is_default);
    default
        .map(|namespace| namespace.name.as_str())
        .ok_or_else(|| {
            let word = schema::namespace_word(kind);
            Failure::new(
                Exit::Usage,
                format!(
                    "the connection has no default {word}; give --table {}.TABLE",
                    word.to_ascii_uppercase()
                ),
            )
        })
}

/// The namespace the table is in and its columns; a missing table is an error before the
/// file is read.
async fn table_columns(
    metadata: &Metadata,
    table: &Table,
    kind: DbKind,
) -> Result<(String, Arc<Vec<ColumnInfo>>), Failure> {
    let namespaces = metadata.namespaces().await.map_err(schema::failed)?;
    let namespace = match &table.namespace {
        Some(namespace) => {
            if !namespaces.iter().any(|known| known.name == *namespace) {
                return Err(schema::no_namespace(namespace, kind));
            }
            namespace.clone()
        }
        None => default_namespace(&namespaces, kind)?.to_owned(),
    };
    let relations = metadata
        .relations(&namespace)
        .await
        .map_err(schema::failed)?;
    if !relations.iter().any(|relation| relation.name == table.name) {
        return Err(schema::not_found(&namespace, &table.name, kind));
    }
    let mut columns = metadata
        .columns(&namespace, &[&table.name])
        .await
        .map_err(schema::failed)?;
    let columns = columns
        .remove(&table.name)
        .ok_or_else(|| schema::not_found(&namespace, &table.name, kind))?;
    Ok((namespace, columns))
}

/// What the map leaves out, as the import dialog reports it.
fn column_warnings(map: &ColumnMap, shown: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let skipped = map.skipped();
    if !skipped.is_empty() {
        let noun = if skipped.len() == 1 {
            "column"
        } else {
            "columns"
        };
        lines.push(format!(
            "{} {noun} of the file skipped, not in {shown}: {}",
            skipped.len(),
            skipped.join(", ")
        ));
    }
    let defaulted = map.defaulted();
    if !defaulted.is_empty() {
        let (noun, verb) = if defaulted.len() == 1 {
            ("column", "gets its")
        } else {
            ("columns", "get their")
        };
        lines.push(format!(
            "{} {noun} of {shown} not in the file {verb} default: {}",
            defaulted.len(),
            defaulted.join(", ")
        ));
    }
    lines
}

fn map_failure(error: &MapError, header: bool, shown: &str) -> Failure {
    let mut message = error.to_string();
    if header && *error == MapError::NoColumns {
        message.push_str(&format!(
            "\nhint: the first line names none of the columns of {shown}; with --no-header the \
             file's columns go to the table's in order"
        ));
    }
    Failure::new(Exit::Failed, message)
}

/// An error of the file, with the way out for one that is not UTF-8.
fn file_failure(label: &str, error: &SourceError, exit: Exit, after: Option<&str>) -> Failure {
    let mut message = match error {
        SourceError::Io(error) => format!("cannot read {label}: {error}"),
        error => format!("{label}: {error}"),
    };
    if let SourceError::NotUtf8 { .. } = error {
        message.push_str(&format!(
            "\nhint: convert it first, e.g. iconv -f WINDOWS-1252 -t UTF-8 {label} > utf8.csv"
        ));
    }
    if let Some(after) = after {
        message.push('\n');
        message.push_str(after);
    }
    Failure::new(exit, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delimiters_are_one_ascii_byte() {
        for (given, byte) in [
            (',', b','),
            (';', b';'),
            ('\t', b'\t'),
            ('|', b'|'),
            ('#', b'#'),
        ] {
            assert_eq!(delimiter_byte(given).unwrap(), byte);
        }
        for given in ['"', '\n', '\r', 'é', '→'] {
            let failure = delimiter_byte(given).unwrap_err();
            assert_eq!(failure.exit, Exit::Usage, "{given:?}");
            assert!(failure.message.contains("one ASCII character"), "{given:?}");
        }
    }

    #[test]
    fn table_names_take_an_optional_namespace() {
        let table = table_name("orders", DbKind::Postgres).unwrap();
        assert_eq!((table.namespace, table.name.as_str()), (None, "orders"));
        let table = table_name("Sales.Orders", DbKind::Postgres).unwrap();
        assert_eq!(
            (table.namespace.as_deref(), table.name.as_str()),
            (Some("sales"), "orders")
        );
        let table = table_name("[my schema].[a]]b]", DbKind::SqlServer).unwrap();
        assert_eq!(
            (table.namespace.as_deref(), table.name.as_str()),
            (Some("my schema"), "a]b")
        );
        let table = table_name("`shop`.`Orders`", DbKind::MySql).unwrap();
        assert_eq!(
            (table.namespace.as_deref(), table.name.as_str()),
            (Some("shop"), "Orders")
        );
        for (text, kind, word) in [
            ("a.b.c", DbKind::Postgres, "SCHEMA.TABLE"),
            ("", DbKind::MySql, "DATABASE.TABLE"),
            ("a b", DbKind::Sqlite, "DATABASE.TABLE"),
            ("[a", DbKind::SqlServer, "SCHEMA.TABLE"),
        ] {
            let failure = table_name(text, kind).unwrap_err();
            assert_eq!(failure.exit, Exit::Usage, "{text}");
            assert!(
                failure.message.contains(word),
                "{text}: {}",
                failure.message
            );
        }
    }

    fn column(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: "text".into(),
            nullable: true,
            default: None,
            comment: None,
            primary_key: false,
            ..ColumnInfo::default()
        }
    }

    #[test]
    fn warnings_name_skipped_and_defaulted_columns() {
        let table = [column("id"), column("name"), column("note")];
        let header: Vec<String> = ["name", "extra"].map(String::from).to_vec();
        let map = ColumnMap::by_name(&header, &table, DbKind::Postgres).unwrap();
        assert_eq!(
            column_warnings(&map, "public.t"),
            [
                "1 column of the file skipped, not in public.t: extra",
                "2 columns of public.t not in the file get their default: id, note",
            ]
        );
        let header: Vec<String> = ["id", "name", "note"].map(String::from).to_vec();
        let map = ColumnMap::by_name(&header, &table, DbKind::Postgres).unwrap();
        assert!(column_warnings(&map, "public.t").is_empty());
        let map = ColumnMap::by_position(2, &table, DbKind::Postgres).unwrap();
        assert_eq!(
            column_warnings(&map, "public.t"),
            ["1 column of public.t not in the file gets its default: note"]
        );
    }

    #[test]
    fn a_header_that_names_no_column_points_to_no_header() {
        let failure = map_failure(&MapError::NoColumns, true, "public.t");
        assert_eq!(failure.exit, Exit::Failed);
        assert!(
            failure.message.contains("--no-header"),
            "{}",
            failure.message
        );
        let failure = map_failure(&MapError::NoColumns, false, "public.t");
        assert!(!failure.message.contains("hint"), "{}", failure.message);
    }

    #[test]
    fn a_file_that_is_not_utf8_gets_the_iconv_hint() {
        let failure = file_failure(
            "orders.csv",
            &SourceError::NotUtf8 { line: 9 },
            Exit::Failed,
            Some("Nothing was imported: t is unchanged."),
        );
        assert_eq!(
            failure.message,
            "orders.csv: line 9: the file is not UTF-8\nhint: convert it first, e.g. iconv -f \
             WINDOWS-1252 -t UTF-8 orders.csv > utf8.csv\nNothing was imported: t is unchanged."
        );
    }
}

//! `qd schema`: reads the catalog through the engine's `Metadata`, the way the desktop app's schema
//! tree does.

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;

use qd_core::{
    AutoKind, Column, ColumnInfo, DbKind, Error, FkAction, IndexInfo, KeyInfo, KeyKind,
    MetadataLimit, NamespaceKind, Reads, Reference, RelationKind, RelationProperties, Row,
    TriggerEvent, TriggerInfo, TriggerTiming, Value,
};
use qd_engine::{Metadata, RowSink};
use qd_export::{CsvOptions, CsvSink, JsonLayout, JsonSink, TsvOptions, TsvSink};
use qd_sql::quote_identifier;

use crate::cli::{Format, SshArgs, pick_format};
use crate::connect::{self, Target};
use crate::exit::{Exit, Failure, fail};
use crate::table::write_table;
use crate::{collections, document_schema, ssh};

pub struct Request<'a> {
    pub conn: Option<&'a str>,
    pub url: Option<&'a str>,
    pub ssh: &'a SshArgs,
    pub name: Option<&'a str>,
    pub ddl: bool,
    pub sizes: bool,
    pub format: Option<Format>,
}

pub async fn run(request: Request<'_>) -> Exit {
    match show(request).await {
        Ok(exit) => exit,
        Err(failure) => fail(failure),
    }
}

/// One result set: its columns and rows.
pub type Set = (Vec<Column>, Vec<Row>);

async fn show(request: Request<'_>) -> Result<Exit, Failure> {
    let ssh = ssh::route(request.ssh)?;
    let target = Target::new(request.conn, request.url, ssh.as_ref())?;
    // The name is read before connecting, so a wrong one costs no connection and no password.
    // Warnings about the URL come from the connection below.
    let database = connect::database_of(target, |_| {})?;
    let format = pick_format(request.format, None, io::stdout().is_terminal());
    let Some(kind) = database.sql() else {
        let shown = match database.reads() {
            Reads::Documents => document_schema::show(&request, target).await?,
            _ => Shown::Sets(collections::sets(&request, target).await?),
        };
        return print(shown, format);
    };
    let path = match request.name {
        Some(name) => name_parts(name, kind)?,
        None => Vec::new(),
    };
    if request.ddl && path.len() != 2 {
        return Err(Failure::new(Exit::Usage, "--ddl needs NAMESPACE.RELATION"));
    }
    if request.sizes && path.len() != 1 {
        return Err(Failure::new(Exit::Usage, "--sizes needs NAMESPACE"));
    }
    let engine = connect::engine();
    let (metadata, _) = connect::open_metadata(&engine, target, |message| {
        eprintln!("warning: {message}");
    })
    .await?;
    let shown = match path.as_slice() {
        [] => namespaces(&metadata)
            .await
            .map(|set| Shown::Sets(vec![set])),
        [namespace] => relations(&metadata, namespace, kind, request.sizes).await,
        [namespace, relation] if request.ddl => ddl(&metadata, namespace, relation, kind)
            .await
            .map(Shown::Text),
        [namespace, relation] => details(&metadata, namespace, relation, kind).await,
        _ => unreachable!("a name has one or two parts"),
    };
    let _ = metadata.close().await;
    print(shown?, format)
}

fn print(shown: Shown, format: Format) -> Result<Exit, Failure> {
    match shown {
        Shown::Sets(sets) => written(write_sets(format, &sets), Exit::Done),
        Shown::Incomplete(sets) => written(write_sets(format, &sets), Exit::Failed),
        Shown::Text(text) => written(write_text(&text), Exit::Done),
    }
}

/// `exit`, unless the output could not be written.
fn written(output: io::Result<()>, exit: Exit) -> Result<Exit, Failure> {
    match output {
        Ok(()) => Ok(exit),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(Exit::BrokenPipe),
        Err(error) => Err(Failure::new(
            Exit::Failed,
            format!("cannot write the output: {error}"),
        )),
    }
}

pub enum Shown {
    Sets(Vec<Set>),
    /// Some could not be read and are empty; the error is already on stderr.
    Incomplete(Vec<Set>),
    Text(String),
}

async fn namespaces(metadata: &Metadata) -> Result<Set, Failure> {
    let namespaces = metadata.namespaces().await.map_err(failed)?;
    let rows = namespaces
        .iter()
        .map(|namespace| {
            vec![
                Value::Text(namespace.name.clone()),
                Value::Bool(namespace.is_default),
            ]
        })
        .collect();
    Ok((columns(&[("name", false), ("default", false)]), rows))
}

/// The relations of `namespace`; with `sizes`, the size of each table too, read in one go after the
/// names.
async fn relations(
    metadata: &Metadata,
    namespace: &str,
    kind: DbKind,
    sizes: bool,
) -> Result<Shown, Failure> {
    // `relations` gives an empty list for a namespace that does not exist.
    let namespaces = metadata.namespaces().await.map_err(failed)?;
    if !namespaces.iter().any(|known| known.name == namespace) {
        return Err(no_namespace(namespace, kind));
    }
    let relations = metadata.relations(namespace).await.map_err(failed)?;
    let mut complete = true;
    let found = if sizes {
        part(
            "table sizes",
            metadata.sizes(namespace).await.map(Some),
            &mut complete,
        )?
    } else {
        None
    };
    let rows = relations
        .iter()
        .map(|relation| {
            let mut row = vec![
                Value::Text(relation.name.clone()),
                Value::Text(relation_kind(relation.kind).to_owned()),
                text_or_null(relation.comment.as_deref()),
            ];
            if sizes {
                let size = found.as_ref().and_then(|found| found.get(&relation.name));
                row.extend([
                    count(size.map(|size| size.total_bytes)),
                    count(size.map(|size| size.data_bytes)),
                    count(size.map(|size| size.index_bytes)),
                ]);
            }
            row
        })
        .collect();
    let mut names = vec![("name", false), ("kind", false), ("comment", true)];
    if sizes {
        names.extend([
            ("total_bytes", true),
            ("data_bytes", true),
            ("index_bytes", true),
        ]);
    }
    let set = (columns(&names), rows);
    Ok(if complete {
        Shown::Sets(vec![set])
    } else {
        Shown::Incomplete(vec![set])
    })
}

async fn details(
    metadata: &Metadata,
    namespace: &str,
    relation: &str,
    kind: DbKind,
) -> Result<Shown, Failure> {
    let missing = || not_found(namespace, relation, kind);
    let details = metadata
        .details(namespace, relation)
        .await
        .map_err(failed)?
        .ok_or_else(missing)?;
    let mut complete = true;
    let references = part(
        "references",
        metadata.references(namespace, relation).await,
        &mut complete,
    )?;
    let triggers = part(
        "triggers",
        metadata.triggers(namespace, relation).await,
        &mut complete,
    )?;
    let properties = part(
        "properties",
        metadata.properties(namespace, relation).await,
        &mut complete,
    )?;
    for limit in properties.iter().flat_map(|found| &found.limits) {
        eprintln!("warning: {}", limit_warning(*limit));
    }
    let sets = vec![
        (
            columns(&[
                ("name", false),
                ("type", false),
                ("nullable", false),
                ("default", true),
                ("comment", true),
                ("length", true),
                ("precision", true),
                ("scale", true),
                ("auto", true),
                ("generated", true),
                ("collation", true),
            ]),
            details.columns.iter().map(column_row).collect(),
        ),
        (
            columns(&[
                ("name", false),
                ("columns", false),
                ("unique", false),
                ("primary", false),
                ("method", true),
                ("include", true),
                ("predicate", true),
            ]),
            details.indexes.iter().map(index_row).collect(),
        ),
        (
            columns(&[
                ("name", true),
                ("kind", false),
                ("columns", false),
                ("definition", true),
                ("on_delete", true),
                ("on_update", true),
            ]),
            details.keys.iter().map(key_row).collect(),
        ),
        (
            columns(&[
                ("name", true),
                ("table", false),
                ("columns", false),
                ("referenced_columns", false),
                ("on_delete", true),
                ("on_update", true),
            ]),
            references
                .iter()
                .flat_map(|found| found.iter())
                .map(reference_row)
                .collect(),
        ),
        (
            columns(&[
                ("name", false),
                ("timing", false),
                ("events", false),
                ("level", false),
                ("enabled", false),
                ("definition", true),
            ]),
            triggers
                .iter()
                .flat_map(|found| found.iter())
                .map(trigger_row)
                .collect(),
        ),
        (
            columns(&[("name", false), ("value", false)]),
            properties
                .iter()
                .flat_map(|found| property_rows(found))
                .collect(),
        ),
    ];
    Ok(if complete {
        Shown::Sets(sets)
    } else {
        Shown::Incomplete(sets)
    })
}

/// A part read on its own: failing to read it leaves the others to print, unless the connection
/// went with it.
pub fn part<T>(
    what: &str,
    read: Result<Option<Arc<T>>, Error>,
    complete: &mut bool,
) -> Result<Option<Arc<T>>, Failure> {
    match read {
        Ok(found) => Ok(found),
        Err(error) => {
            let failure = failed(error);
            if failure.exit == Exit::Connect {
                return Err(failure);
            }
            eprintln!("error: cannot read the {what}: {}", failure.message);
            *complete = false;
            Ok(None)
        }
    }
}

fn limit_warning(limit: MetadataLimit) -> &'static str {
    match limit {
        MetadataLimit::DefinitionsHidden => {
            "this account cannot see triggers, computed columns and checks in full; it needs \
             VIEW DEFINITION on the table"
        }
        MetadataLimit::ForeignKeyRulesHidden => {
            "this account cannot see ON DELETE and ON UPDATE; MariaDB shows them only with more \
             than SELECT on the table"
        }
        MetadataLimit::TriggersNeedPrivilege => {
            "this account cannot see triggers; it needs the TRIGGER privilege on the table"
        }
    }
}

fn column_row(column: &ColumnInfo) -> Row {
    let generated = column.generated.as_ref().map(|generated| {
        let kept = if generated.stored {
            "stored"
        } else {
            "virtual"
        };
        match &generated.expression {
            Some(expression) => format!("{kept}: {expression}"),
            None => kept.to_owned(),
        }
    });
    vec![
        Value::Text(column.name.clone()),
        Value::Text(column.type_name.clone()),
        Value::Bool(column.nullable),
        text_or_null(column.default.as_deref()),
        text_or_null(column.comment.as_deref()),
        int_or_null(column.length),
        int_or_null(column.precision),
        int_or_null(column.scale),
        text_or_null(column.auto.map(auto)),
        text_or_null(generated.as_deref()),
        text_or_null(column.collation.as_deref()),
    ]
}

fn index_row(index: &IndexInfo) -> Row {
    let include = (!index.include.is_empty()).then(|| index.include.join(", "));
    vec![
        Value::Text(index.name.clone()),
        Value::Text(index.columns.join(", ")),
        Value::Bool(index.unique),
        Value::Bool(index.primary),
        text_or_null(index.method.as_deref()),
        text_or_null(include.as_deref()),
        text_or_null(index.predicate.as_deref()),
    ]
}

fn key_row(key: &KeyInfo) -> Row {
    let (mut on_delete, mut on_update) = (None, None);
    let (kind, definition) = match &key.kind {
        KeyKind::Primary => ("primary key", None),
        KeyKind::Unique => ("unique", None),
        KeyKind::Foreign {
            namespace,
            relation,
            columns,
            on_delete: delete,
            on_update: update,
            ..
        } => {
            (on_delete, on_update) = (*delete, *update);
            (
                "foreign key",
                Some(format!("{namespace}.{relation} ({})", columns.join(", "))),
            )
        }
        KeyKind::Check { expression, .. } => {
            let expression = (!expression.is_empty()).then(|| expression.clone());
            ("check", expression)
        }
    };
    vec![
        text_or_null(key.name.as_deref()),
        Value::Text(kind.to_owned()),
        Value::Text(key.columns.join(", ")),
        text_or_null(definition.as_deref()),
        text_or_null(on_delete.map(fk_action)),
        text_or_null(on_update.map(fk_action)),
    ]
}

fn reference_row(reference: &Reference) -> Row {
    vec![
        text_or_null(reference.name.as_deref()),
        Value::Text(format!("{}.{}", reference.namespace, reference.relation)),
        Value::Text(reference.columns.join(", ")),
        Value::Text(reference.referenced.join(", ")),
        text_or_null(reference.on_delete.map(fk_action)),
        text_or_null(reference.on_update.map(fk_action)),
    ]
}

fn trigger_row(trigger: &TriggerInfo) -> Row {
    let timing = match trigger.timing {
        TriggerTiming::Before => "before",
        TriggerTiming::After => "after",
        TriggerTiming::InsteadOf => "instead of",
    };
    let events: Vec<&str> = trigger
        .events
        .iter()
        .map(|event| match event {
            TriggerEvent::Insert => "insert",
            TriggerEvent::Update => "update",
            TriggerEvent::Delete => "delete",
            TriggerEvent::Truncate => "truncate",
        })
        .collect();
    let level = if trigger.row_level {
        "row"
    } else {
        "statement"
    };
    vec![
        Value::Text(trigger.name.clone()),
        Value::Text(timing.to_owned()),
        Value::Text(events.join(", ")),
        Value::Text(level.to_owned()),
        Value::Bool(trigger.enabled),
        text_or_null(trigger.definition.as_deref()),
    ]
}

fn property_rows(properties: &RelationProperties) -> Vec<Row> {
    let number = |value: Option<u64>| value.map(|value| value.to_string());
    let known = [
        ("Estimated rows", number(properties.estimated_rows)),
        ("Total bytes", number(properties.total_bytes)),
        ("Data bytes", number(properties.data_bytes)),
        ("Index bytes", number(properties.index_bytes)),
        ("Comment", properties.comment.clone()),
        ("Created", properties.created.clone()),
        ("Modified", properties.modified.clone()),
    ];
    known
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_owned(), value?)))
        .chain(properties.extra.iter().cloned())
        .map(|(name, value)| vec![Value::Text(name), Value::Text(value)])
        .collect()
}

fn auto(auto: AutoKind) -> &'static str {
    match auto {
        AutoKind::Identity { always: true } => "identity, always",
        AutoKind::Identity { always: false } => "identity",
        AutoKind::Serial => "serial",
        AutoKind::AutoIncrement => "auto-increment",
        AutoKind::RowId => "rowid",
    }
}

fn fk_action(action: FkAction) -> &'static str {
    match action {
        FkAction::NoAction => "no action",
        FkAction::Restrict => "restrict",
        FkAction::Cascade => "cascade",
        FkAction::SetNull => "set null",
        FkAction::SetDefault => "set default",
    }
}

async fn ddl(
    metadata: &Metadata,
    namespace: &str,
    relation: &str,
    kind: DbKind,
) -> Result<String, Failure> {
    metadata
        .ddl(namespace, relation)
        .await
        .map_err(failed)?
        .ok_or_else(|| not_found(namespace, relation, kind))
}

pub fn columns(names: &[(&str, bool)]) -> Vec<Column> {
    names
        .iter()
        .map(|(name, nullable)| Column {
            name: (*name).to_owned(),
            type_name: "text".to_owned(),
            nullable: Some(*nullable),
            origin: None,
        })
        .collect()
}

pub fn text_or_null(text: Option<&str>) -> Value {
    text.map_or(Value::Null, |text| Value::Text(text.to_owned()))
}

pub fn count(number: Option<u64>) -> Value {
    number.map_or(Value::Null, |number| {
        Value::Int(i64::try_from(number).unwrap_or(i64::MAX))
    })
}

fn int_or_null(number: Option<impl Into<i64>>) -> Value {
    number.map_or(Value::Null, |number| Value::Int(number.into()))
}

fn relation_kind(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table => "table",
        RelationKind::View => "view",
        RelationKind::MaterializedView => "materialized view",
        RelationKind::ForeignTable => "foreign table",
    }
}

pub fn namespace_word(kind: DbKind) -> &'static str {
    match kind.capabilities().namespace {
        NamespaceKind::Schema => "schema",
        NamespaceKind::Database => "database",
    }
}

pub fn no_namespace(name: &str, kind: DbKind) -> Failure {
    Failure::new(
        Exit::Failed,
        format!(
            "no {} {}",
            namespace_word(kind),
            quote_identifier(name, kind)
        ),
    )
}

pub fn not_found(namespace: &str, relation: &str, kind: DbKind) -> Failure {
    Failure::new(
        Exit::Failed,
        format!(
            "no table or view {}.{}",
            quote_identifier(namespace, kind),
            quote_identifier(relation, kind)
        ),
    )
}

pub fn failed(error: Error) -> Failure {
    let exit = match error {
        Error::ConnectionLost { .. } | Error::TransactionLost { .. } => Exit::Connect,
        _ => Exit::Failed,
    };
    Failure::new(exit, error.to_string())
}

/// `namespace` or `namespace.relation`, as [`qd_sql::parse_name`] reads them.
fn name_parts(text: &str, kind: DbKind) -> Result<Vec<String>, Failure> {
    qd_sql::parse_name(text, kind).ok_or_else(|| {
        Failure::new(
            Exit::Usage,
            format!(
                "cannot read the name {text:?}: give NAMESPACE or NAMESPACE.RELATION, and quote \
                 a name with a dot, a space or other special characters, e.g. {}",
                qd_sql::name_example(kind)
            ),
        )
    })
}

/// As `qd` prints the result sets of one statement: tables apart by a blank line, a header per
/// set in CSV and TSV, an array per set in JSON.
fn write_sets(format: Format, sets: &[Set]) -> io::Result<()> {
    let stdout = io::stdout();
    if format == Format::Table {
        let mut out = stdout.lock();
        for (i, (columns, rows)) in sets.iter().enumerate() {
            if i > 0 {
                writeln!(out)?;
            }
            write_table(&mut out, columns, || rows.iter(), "NULL", || false)?;
        }
        return out.flush();
    }
    for (columns, rows) in sets {
        let mut sink: Box<dyn RowSink> = match format {
            Format::Tsv => Box::new(TsvSink::new(io::stdout(), TsvOptions::default())?),
            Format::Csv => Box::new(CsvSink::new(io::stdout(), CsvOptions::default())?),
            Format::Json => Box::new(JsonSink::new(io::stdout(), JsonLayout::Array)),
            Format::Jsonl => Box::new(JsonSink::new(io::stdout(), JsonLayout::Lines)),
            Format::Table => unreachable!("written above"),
            Format::Insert => unreachable!("not a format of lists"),
        };
        sink.begin(columns)?;
        sink.rows(rows)?;
        sink.finish()?;
    }
    Ok(())
}

fn write_text(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        out.write_all(b"\n")?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One part that cannot be read leaves the others, and the exit code says so; a lost
    /// connection leaves nothing.
    #[test]
    fn a_part_that_cannot_be_read() {
        let mut complete = true;
        let read = part("triggers", Ok(Some(Arc::new(1))), &mut complete);
        assert_eq!(read.ok(), Some(Some(Arc::new(1))));
        assert!(complete);

        let refused = Err(Error::TimedOut {
            after: std::time::Duration::from_secs(30),
        });
        let read: Result<Option<Arc<()>>, _> = part("triggers", refused, &mut complete);
        assert_eq!(read.ok(), Some(None));
        assert!(!complete);

        let lost = Err(Error::ConnectionLost {
            message: "gone".to_owned(),
        });
        let read: Result<Option<Arc<()>>, _> = part("triggers", lost, &mut complete);
        assert!(read.is_err_and(|failure| failure.exit == Exit::Connect));
    }
}

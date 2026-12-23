//! `qd copy`: tables of one saved connection into a schema of another of the same kind, made there
//! when they are not, filled when they are empty.

use std::collections::BTreeSet;

use qd_core::{Database, DbKind, Error, ReachedBy, RelationKind};
use qd_engine::{
    CopyCheck, CopyEnd, CopyError, CopySide, CopyState, CopySummary, CopyWay, Loses, Metadata,
    PartKind, Side, TablesCopy, TargetState,
};
use qd_export::TempFiles;
use qd_store::NotCopiedInto;

use crate::cli::CopyArgs;
use crate::connect::{self, Target};
use crate::exit::{Exit, Failure};
use crate::import::{Table, default_namespace, table_name};
use crate::signals::Signals;
use crate::{insert, report, schema};

pub async fn run(args: CopyArgs) -> Exit {
    match copy(&args).await {
        Ok(exit) => exit,
        Err(failure) => {
            eprintln!("error: {}", failure.message);
            failure.exit
        }
    }
}

async fn copy(args: &CopyArgs) -> Result<Exit, Failure> {
    // The rules are checked before the keychain: a refused target costs no password.
    let kind = refuse(args)?;
    let which = Which::new(args, kind)?;
    let warn = |message: &str| eprintln!("warning: {message}");
    let engine = connect::engine();

    let mut source = connect::prepare(Target::Saved(&args.from), &warn).await?;
    let metadata = connect::connect_metadata(&engine, &mut source).await?;
    let found = find(&metadata, which, kind).await;
    let _ = metadata.close().await;
    let (namespace, chosen) = found?;

    let mut target = connect::prepare(Target::Saved(&args.to), &warn).await?;
    let metadata = connect::connect_metadata(&engine, &mut target).await?;
    let into = find_into(&metadata, args, &namespace, kind).await;
    let _ = metadata.close().await;
    let into = into?;
    if args.from == args.to && into == namespace {
        return Err(onto_themselves(args, kind, None));
    }

    let way = CopyWay {
        from: CopySide {
            config: &source.config,
            secrets: &source.secrets,
            namespace: &namespace,
        },
        to: CopySide {
            config: &target.config,
            secrets: &target.secrets,
            namespace: &into,
        },
        refused: None,
    };
    let check = engine
        .check_copy(way)
        .await
        .map_err(|error| check_failure(error, args, kind))?;
    let report = Report {
        args,
        kind,
        namespace: &namespace,
        into: &into,
    };
    let names: Vec<&str> = chosen.iter().map(String::as_str).collect();
    let told = report.before(&check, &names);
    let copy = check.plan(&names);
    if copy.is_empty() {
        return Err(Failure::new(Exit::Failed, "nothing was copied"));
    }
    let signals = Signals::listen(copy.clone(), TempFiles::default()).map_err(|error| {
        Failure::new(Exit::Failed, format!("cannot listen for Ctrl+C: {error}"))
    })?;
    let summary = report.follow(&copy, engine.copy_tables(&copy)).await;
    Ok(report.end(&copy, &summary, &told, &signals))
}

/// The kind of database both connections share, unless the target is one tables are never
/// copied into.
fn refuse(args: &CopyArgs) -> Result<DbKind, Failure> {
    let store = connect::store()?;
    let find = |name: &str| {
        store
            .find(name)
            .map_err(|error| connect::store_failure(error, "qd conn list"))
    };
    let (from, to) = (find(&args.from)?, find(&args.to)?);
    let listing = store
        .list()
        .map_err(|error| connect::store_failure(error, "qd conn list"))?;
    if from.config.kind != to.config.kind {
        return Err(Failure::new(
            Exit::Usage,
            format!(
                "{} is {} and {} is {}: tables are copied only between connections of the same \
                 kind of database",
                args.from,
                from.config.kind.products().join(" or "),
                args.to,
                to.config.kind.products().join(" or ")
            ),
        ));
    }
    let kind = connect::sql_kind(from.config.kind)?;
    if let Some(refusal) = listing.copy_refusal(&to) {
        let message = match refusal {
            NotCopiedInto::Environment(environment) => format!(
                "tables are never copied into {}, a connection in {environment}; to copy into \
                 it, give it another environment first (qd conn edit)",
                args.to
            ),
            NotCopiedInto::ReadOnly => {
                format!("tables are never copied into {}: it is read-only", args.to)
            }
        };
        return Err(Failure::new(Exit::Usage, message));
    }
    Ok(kind)
}

/// What the flags name, before it is looked up.
enum Which {
    Tables(Vec<Table>),
    Schema(String),
}

impl Which {
    fn new(args: &CopyArgs, kind: DbKind) -> Result<Self, Failure> {
        let Some(text) = &args.schema else {
            let tables = args.tables.iter().map(|text| table_name(text, kind));
            return Ok(Self::Tables(tables.collect::<Result<_, _>>()?));
        };
        one_name(text, "--schema", kind).map(Self::Schema)
    }
}

fn one_name(text: &str, flag: &str, kind: DbKind) -> Result<String, Failure> {
    match qd_sql::parse_name(text, kind).as_deref() {
        Some([name]) => Ok(name.clone()),
        _ => Err(Failure::new(
            Exit::Usage,
            format!(
                "cannot read {flag} {text:?}: give the name of one {}, quoted when it has a dot, \
                 a space or other special characters",
                schema::namespace_word(kind)
            ),
        )),
    }
}

/// The schema the tables come from and their names in it, each once, in the order given or
/// the order of the schema.
async fn find(
    metadata: &Metadata,
    which: Which,
    kind: DbKind,
) -> Result<(String, Vec<String>), Failure> {
    let namespaces = metadata.namespaces().await.map_err(schema::failed)?;
    let real = |name: &str| {
        insert::find(namespaces.iter().map(|known| &known.name), name, kind)
            .cloned()
            .ok_or_else(|| schema::no_namespace(name, kind))
    };
    let word = schema::namespace_word(kind);
    match which {
        Which::Schema(name) => {
            let namespace = real(&name)?;
            let relations = metadata
                .relations(&namespace)
                .await
                .map_err(schema::failed)?;
            let tables: Vec<String> = relations
                .iter()
                .filter(|relation| relation.kind == RelationKind::Table)
                .map(|relation| relation.name.clone())
                .collect();
            if tables.is_empty() {
                let name = qd_sql::quote_identifier(&namespace, kind);
                return Err(Failure::new(
                    Exit::Failed,
                    format!("{word} {name} has no tables; nothing was copied"),
                ));
            }
            Ok((namespace, tables))
        }
        Which::Tables(tables) => {
            let mut namespace: Option<String> = None;
            for table in &tables {
                let name = match &table.namespace {
                    Some(name) => real(name)?,
                    None => default_namespace(&namespaces, kind)?.to_owned(),
                };
                match &namespace {
                    Some(first) if *first != name => {
                        return Err(Failure::new(
                            Exit::Usage,
                            format!("the tables of one copy come from one {word}"),
                        ));
                    }
                    _ => namespace = Some(name),
                }
            }
            let namespace = namespace.expect("clap requires one table at least");
            let relations = metadata
                .relations(&namespace)
                .await
                .map_err(schema::failed)?;
            let mut found: Vec<String> = Vec::new();
            for table in tables {
                let relation = relations
                    .iter()
                    .find(|relation| relation.name == table.name)
                    .or_else(|| {
                        let names = relations.iter().map(|relation| &relation.name);
                        let name = insert::find(names, &table.name, kind)?;
                        relations.iter().find(|relation| relation.name == *name)
                    })
                    .ok_or_else(|| schema::not_found(&namespace, &table.name, kind))?;
                if relation.kind != RelationKind::Table {
                    let shown = shown(&namespace, &relation.name, kind);
                    return Err(Failure::new(
                        Exit::Usage,
                        format!("{shown} is not a table; only tables are copied"),
                    ));
                }
                if !found.contains(&relation.name) {
                    found.push(relation.name.clone());
                }
            }
            Ok((namespace, found))
        }
    }
}

/// The target's spelling of `--into-schema`, or of the source's schema; never made.
async fn find_into(
    metadata: &Metadata,
    args: &CopyArgs,
    namespace: &str,
    kind: DbKind,
) -> Result<String, Failure> {
    let name = match &args.into_schema {
        Some(text) => one_name(text, "--into-schema", kind)?,
        None => namespace.to_owned(),
    };
    let namespaces = metadata.namespaces().await.map_err(schema::failed)?;
    insert::find(namespaces.iter().map(|known| &known.name), &name, kind)
        .cloned()
        .ok_or_else(|| {
            let word = schema::namespace_word(kind);
            let quoted = qd_sql::quote_identifier(&name, kind);
            let hint = match args.into_schema {
                Some(_) => String::new(),
                None => format!("; give --into-schema to copy into another {word}"),
            };
            Failure::new(
                Exit::Failed,
                format!(
                    "{} has no {word} {quoted}, and querydo does not make one{hint}",
                    args.to
                ),
            )
        })
}

/// `same` names the place when two saved connections reach it.
fn onto_themselves(args: &CopyArgs, kind: DbKind, same: Option<&str>) -> Failure {
    let word = schema::namespace_word(kind);
    let same = same.map_or(String::new(), |place| {
        format!(": {} and {} reach the same {place}", args.from, args.to)
    });
    Failure::new(
        Exit::Usage,
        format!(
            "the tables would be copied onto themselves{same}; give --into-schema another {word} \
             of {}",
            args.to
        ),
    )
}

fn check_failure(error: CopyError, args: &CopyArgs, kind: DbKind) -> Failure {
    if let CopyError::SameSchema = error {
        let place = match Database::from(kind).reach().reached_by {
            ReachedBy::File => "file",
            ReachedBy::Server => "database",
        };
        return onto_themselves(args, kind, Some(place));
    }
    let name = |side| match side {
        Side::From => args.from.as_str(),
        Side::To => args.to.as_str(),
    };
    let exit = match &error {
        CopyError::Refused(_)
        | CopyError::ReadOnly
        | CopyError::SameSchema
        | CopyError::OtherKind => Exit::Usage,
        CopyError::Connect { .. } => Exit::Connect,
        CopyError::Read { error, .. } => schema::failed(error.clone()).exit,
        CopyError::NoNamespace { .. } => Exit::Failed,
    };
    let message = match error.side() {
        Some(side) => format!("{}: {error}", name(side)),
        None => error.to_string(),
    };
    Failure::new(exit, message)
}

/// The words that go with one thing, or with several.
fn forms<'a>(count: usize, one: [&'a str; 2], many: [&'a str; 2]) -> (&'a str, &'a str) {
    let [a, b] = if count == 1 { one } else { many };
    (a, b)
}

fn shown(namespace: &str, table: &str, kind: DbKind) -> String {
    Table {
        namespace: Some(namespace.to_owned()),
        name: table.to_owned(),
    }
    .shown(kind)
}

/// What was said before the copy: how many tables are left out, and the foreign keys that will
/// not be there, by table and key.
struct Told {
    left: usize,
    keys: BTreeSet<(String, String)>,
}

struct Report<'a> {
    args: &'a CopyArgs,
    kind: DbKind,
    namespace: &'a str,
    into: &'a str,
}

impl Report<'_> {
    fn name(&self, table: &str) -> String {
        shown(self.namespace, table, self.kind)
    }

    /// Says what the check found before anything is copied: the tables left out and why, and
    /// what the others will not have.
    fn before(&self, check: &CopyCheck, chosen: &[&str]) -> Told {
        let to = &self.args.to;
        let mut left = 0;
        if let Some(note) = check.servers_note() {
            eprintln!("warning: {note}");
        }
        for name in chosen {
            let Some(table) = check.table(name) else {
                continue;
            };
            let shown = self.name(name);
            let not_copied = |reason: String| eprintln!("error: {shown}: not copied: {reason}");
            match &table.state {
                TargetState::New => {
                    if let Some(loses) = table.loses {
                        let what = match loses {
                            Loses::Partitions => {
                                "it is partitioned; the copy is one table with the rows of every \
                                 partition"
                            }
                            Loses::Versions => {
                                "it keeps the old versions of its rows; the copy has only the \
                                 current rows, in a table without system versioning"
                            }
                        };
                        eprintln!("warning: {shown}: {what}");
                    }
                }
                TargetState::Empty {
                    left_behind,
                    defaulted,
                } => {
                    let mut parts = Vec::new();
                    if !left_behind.is_empty() {
                        let (is, its) = forms(left_behind.len(), ["is", "its"], ["are", "their"]);
                        parts.push(format!(
                            "{} {is} not in {to}, so {its} values stay behind",
                            left_behind.join(", ")
                        ));
                    }
                    if !defaulted.is_empty() {
                        let (is, takes) = forms(defaulted.len(), ["is", "takes"], ["are", "take"]);
                        let (_, its) = forms(defaulted.len(), ["", "its"], ["", "their"]);
                        parts.push(format!(
                            "{} {is} only there and {takes} {its} default",
                            defaulted.join(", ")
                        ));
                    }
                    if !parts.is_empty() {
                        eprintln!(
                            "warning: {shown} has other columns in {to}: {}",
                            parts.join("; ")
                        );
                    }
                }
                TargetState::HasRows => {
                    left += 1;
                    not_copied(format!(
                        "it has rows in {to}, and querydo copies only into tables that are new \
                         or empty; delete its rows there or drop it first"
                    ));
                }
                TargetState::NoColumnInCommon => {
                    left += 1;
                    not_copied(format!("the table in {to} has no column of the same name"));
                }
                TargetState::Taken(kind) => {
                    left += 1;
                    let what = match kind {
                        RelationKind::View => "a view",
                        RelationKind::MaterializedView => "a materialized view",
                        RelationKind::ForeignTable => "a foreign table",
                        RelationKind::Table => "a table",
                    };
                    not_copied(format!("{what} in {to} has this name"));
                }
                TargetState::CannotCreate(reason) => {
                    left += 1;
                    not_copied(format!("it cannot be created: {reason}"));
                }
                TargetState::Unreadable(reason) => {
                    left += 1;
                    not_copied(format!("cannot read the table in {to}: {reason}"));
                }
            }
        }
        let mut keys = BTreeSet::new();
        for missing in check.missing_keys(chosen) {
            let at = qd_sql::quote_identifier(&missing.relation, self.kind);
            eprintln!(
                "warning: {} will have no foreign key {}: {at} is not in {to} and is not copied",
                self.name(&missing.table),
                missing.key
            );
            keys.insert((missing.table, missing.key));
        }
        Told { left, keys }
    }

    /// Prints a line for each table as it ends.
    async fn follow(
        &self,
        copy: &TablesCopy,
        running: impl Future<Output = CopySummary>,
    ) -> CopySummary {
        let mut ended = copy.ended();
        let mut told = 0;
        tokio::pin!(running);
        loop {
            let summary = tokio::select! {
                summary = &mut running => Some(summary),
                _ = ended.changed() => None,
            };
            let now = ended.borrow_and_update().clone();
            for &index in &now[told..] {
                self.table(copy, index);
            }
            told = now.len();
            if let Some(summary) = summary {
                return summary;
            }
        }
    }

    fn table(&self, copy: &TablesCopy, index: usize) {
        let name = self.name(copy.name(index));
        let status = copy.status(index);
        match status.state {
            CopyState::Done => {
                if !self.args.quiet {
                    let rows = if status.rows == 1 { "row" } else { "rows" };
                    let made = if copy.is_new(index) {
                        ", new table"
                    } else {
                        ""
                    };
                    eprintln!(
                        "{name}: {} {rows}, {}{made}",
                        status.rows,
                        report::elapsed_text(status.elapsed)
                    );
                }
                for part in &status.missing {
                    let what = match part.kind {
                        PartKind::Index => "index",
                        PartKind::Check => "check",
                        PartKind::ForeignKey => continue,
                    };
                    eprintln!(
                        "warning: {name} has no {what} {}: {}",
                        part.name, part.reason
                    );
                }
            }
            CopyState::Failed(failure) => eprintln!("error: {name}: {failure}"),
            _ => {}
        }
    }

    fn end(
        &self,
        copy: &TablesCopy,
        summary: &CopySummary,
        told: &Told,
        signals: &Signals,
    ) -> Exit {
        let left = told.left;
        let of = |wanted: fn(&CopyState) -> bool| -> usize {
            (0..copy.len())
                .filter(|&index| wanted(&copy.status(index).state))
                .count()
        };
        let done = of(|state| matches!(state, CopyState::Done));
        let failed = of(|state| matches!(state, CopyState::Failed(_)));
        for index in 0..copy.len() {
            let table = copy.name(index);
            for part in copy.status(index).missing {
                let before = told.keys.contains(&(table.to_owned(), part.name.clone()));
                if part.kind == PartKind::ForeignKey && !before {
                    eprintln!(
                        "warning: {} has no foreign key {}: {}",
                        self.name(table),
                        part.name,
                        part.reason
                    );
                }
            }
        }
        if let Some(error) = &summary.refused {
            eprintln!(
                "warning: only {} of {} pairs of connections opened: {error}",
                summary.pairs,
                copy.len().min(4)
            );
        }
        let total = copy.len() + left;
        let unit = if total == 1 { "table" } else { "tables" };
        let count = match done {
            done if done == total => format!("{total} {unit}"),
            done => format!("{done} of {total} {unit}"),
        };
        let place = format!("from {} to {}", self.args.from, self.args.to);
        let into = if self.into == self.namespace {
            String::new()
        } else {
            format!(", into {}", qd_sql::quote_identifier(self.into, self.kind))
        };
        let (message, exit) = match &summary.end {
            CopyEnd::Finished => (
                format!(
                    "Copied {count} {place}{into} in {}.",
                    report::elapsed_text(summary.elapsed)
                ),
                if failed == 0 && left == 0 {
                    Exit::Done
                } else {
                    Exit::Failed
                },
            ),
            CopyEnd::Cancelled => (
                format!("Copy cancelled; {done} of {total} {unit} copied."),
                signals.received().unwrap_or(Exit::Interrupted),
            ),
            CopyEnd::Failed { side, error } => {
                let name = match side {
                    Side::From => &self.args.from,
                    Side::To => &self.args.to,
                };
                eprintln!("error: {name}: {error}");
                let exit = match error {
                    Error::ConnectionLost { .. } | Error::TransactionLost { .. } => Exit::Connect,
                    Error::Connect { .. } | Error::Ssh { .. } | Error::Tls { .. } => Exit::Connect,
                    _ => Exit::Failed,
                };
                (
                    format!("Copy stopped; {done} of {total} {unit} copied."),
                    exit,
                )
            }
        };
        if !self.args.quiet || exit != Exit::Done {
            eprintln!("{message}");
        }
        exit
    }
}

//! `qd --format insert`: one result as `INSERT` statements for `--table`.

use std::io;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::Local;
use qd_core::{Column, ColumnInfo, ConnectionConfig, DbKind, Error, ReachedBy, Row};
use qd_engine::{Engine, Metadata, RowSink};
use qd_export::{InsertOptions, RowFormat};
use qd_sql::quote_identifier;

use crate::connect::{self, Prepared, Target};
use crate::exit::Failure;
use crate::import::Table;
use crate::output::Output;
use crate::{schema, ssh};

pub struct Insert {
    options: InsertOptions,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    /// A result was written.
    begun: AtomicBool,
    /// The columns left out of it.
    computed: Mutex<Vec<String>>,
}

impl Insert {
    /// Reads the columns of `table` when the connection has it, to know what the file leaves out.
    pub async fn new(
        engine: &Engine,
        target: Target<'_>,
        prepared: &mut Prepared,
        table: Table,
        rows: Option<NonZeroUsize>,
    ) -> Result<Self, Failure> {
        let kind = connect::sql_kind(prepared.config.kind)?;
        let metadata = connect::connect_metadata(engine, prepared).await?;
        let found = columns(&metadata, &table, kind).await;
        let _ = metadata.close().await;
        let columns = found.map_err(schema::failed)?;
        Ok(Self {
            options: options(
                table,
                columns.as_deref(),
                rows,
                &source(target, prepared),
                kind,
            ),
            state: Arc::default(),
        })
    }

    pub fn sink(&self, output: &Output) -> io::Result<Box<dyn RowSink>> {
        let format = RowFormat::Insert(Box::new(self.options.clone()));
        Ok(Box::new(OneResult {
            sink: output.sink(format)?,
            options: self.options.clone(),
            state: Arc::clone(&self.state),
        }))
    }

    /// What to warn about the result just written, once.
    pub fn left_out(&self) -> Option<String> {
        let mut computed = self
            .state
            .computed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        left_out(&std::mem::take(&mut *computed))
    }
}

/// `1 column left out, as the database computes it: total`
pub fn left_out(names: &[String]) -> Option<String> {
    let what = match names.len() {
        0 => return None,
        1 => "1 column left out, as the database computes it".to_owned(),
        count => format!("{count} columns left out, as the database computes them"),
    };
    Some(format!("{what}: {}", names.join(", ")))
}

/// `columns`: of the table, when the connection has it.
pub fn options(
    table: Table,
    columns: Option<&Vec<ColumnInfo>>,
    rows: Option<NonZeroUsize>,
    source: &str,
    kind: DbKind,
) -> InsertOptions {
    let heading = format!(
        "{} from {source}, written by qd at {}",
        table.shown(kind),
        Local::now().format("%Y-%m-%d %H:%M")
    );
    InsertOptions {
        table_columns: columns.cloned(),
        rows,
        heading: Some(heading),
        ..InsertOptions::new(kind, table.namespace, table.name)
    }
}

/// Where the rows come from, for the first line of the file.
pub fn source(target: Target<'_>, prepared: &Prepared) -> String {
    match target {
        Target::Saved(_) => prepared.place.clone(),
        Target::Url { .. } => place(&prepared.config),
    }
}

/// `--table` names one table, so a second result would go to the wrong one.
struct OneResult {
    sink: Box<dyn RowSink>,
    options: InsertOptions,
    state: Arc<State>,
}

impl RowSink for OneResult {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        if self.state.begun.swap(true, Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--format insert takes one result for --table, and the script returns another",
            ));
        }
        let plan = self.options.plan(columns)?;
        *self
            .state
            .computed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = plan.computed;
        self.sink.begin(columns)
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        self.sink.rows(rows)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.sink.finish()
    }
}

async fn columns(
    metadata: &Metadata,
    table: &Table,
    kind: DbKind,
) -> Result<Option<Arc<Vec<ColumnInfo>>>, Error> {
    let namespaces = metadata.namespaces().await?;
    let namespace = match &table.namespace {
        Some(name) => find(namespaces.iter().map(|known| &known.name), name, kind),
        None => namespaces
            .iter()
            .find(|known| known.is_default)
            .map(|known| &known.name),
    };
    let Some(namespace) = namespace else {
        return Ok(None);
    };
    let relations = metadata.relations(namespace).await?;
    let relation = find(relations.iter().map(|known| &known.name), &table.name, kind);
    let Some(relation) = relation else {
        return Ok(None);
    };
    let mut columns = metadata.columns(namespace, &[relation]).await?;
    Ok(columns.remove(relation))
}

/// Databases other than PostgreSQL may take a name in another case for the same table.
pub fn find<'a>(
    names: impl Iterator<Item = &'a String> + Clone,
    name: &str,
    kind: DbKind,
) -> Option<&'a String> {
    names.clone().find(|known| *known == name).or_else(|| {
        names
            .into_iter()
            .find(|known| qd_sql::same_name(known, name, kind))
    })
}

/// The database of `--url` for the first line of the file, which may travel: no user.
fn place(config: &ConnectionConfig) -> String {
    if config.kind.reach().reached_by == ReachedBy::File {
        let file = config.path.as_deref().and_then(|path| path.file_name());
        return file.map_or_else(
            || config.kind.name().to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
    }
    let host = config.host.as_deref().unwrap_or("localhost");
    let mut place = match config.port {
        Some(port) => ssh::host_port(host, port),
        None => host.to_owned(),
    };
    if let Some(database) = &config.database {
        place.push('/');
        place.push_str(database);
    }
    place
}

impl Table {
    pub fn shown(&self, kind: DbKind) -> String {
        let name = quote_identifier(&self.name, kind);
        match &self.namespace {
            Some(namespace) => format!("{}.{name}", quote_identifier(namespace, kind)),
            None => name.into_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_names_no_user_and_no_folder() {
        for (url, shown) in [
            (
                "postgres://ann:secret@db.example.com:6432/shop?sslmode=require",
                "db.example.com:6432/shop",
            ),
            ("mysql://ann@[::1]:3307/shop", "[::1]:3307/shop"),
            ("sqlserver://ann@db.example.com", "db.example.com"),
            ("sqlite:///Users/ann/data/app.db", "app.db"),
            ("sqlite::memory:", ":memory:"),
        ] {
            let (config, _) = ConnectionConfig::from_url(url).unwrap();
            assert_eq!(place(&config), shown, "{url}");
        }
    }

    #[test]
    fn names_in_another_case() {
        let names = ["Orders".to_owned(), "orders".to_owned(), "Items".to_owned()];
        let found = |name, kind| find(names.iter(), name, kind).map(String::as_str);
        for kind in DbKind::ALL {
            assert_eq!(found("orders", kind), Some("orders"));
            assert_eq!(found("Orders", kind), Some("Orders"));
            assert_eq!(found("nope", kind), None);
        }
        assert_eq!(found("items", DbKind::SqlServer), Some("Items"));
        assert_eq!(found("items", DbKind::Postgres), None);
    }

    #[test]
    fn the_columns_left_out_are_told_once() {
        let insert = Insert {
            options: InsertOptions::new(DbKind::Postgres, None, "t".to_owned()),
            state: Arc::default(),
        };
        assert_eq!(insert.left_out(), None);
        let set = |names: &[&str]| {
            *insert.state.computed.lock().unwrap() =
                names.iter().map(|&name| name.to_owned()).collect();
        };
        set(&["total"]);
        assert_eq!(
            insert.left_out().as_deref(),
            Some("1 column left out, as the database computes it: total")
        );
        assert_eq!(insert.left_out(), None);
        set(&["total", "v"]);
        assert_eq!(
            insert.left_out().as_deref(),
            Some("2 columns left out, as the database computes them: total, v")
        );
    }
}

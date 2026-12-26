//! The contract between `qd-engine` and every database driver: trait objects returning boxed
//! futures, results read in batches by an `Execution` that borrows its `Session` until closed.
//! Metadata comes from an [`Introspector`] that reads the catalog through a session. An import
//! writes rows with [`Session::insert_rows`]; a copy of tables makes each from a [`TableScript`]
//! and writes rows with [`Session::write_rows`]. A database read through requests instead of
//! statements has its own pair of traits: [`PointDriver`] and [`PointSession`] for points,
//! [`DocumentDriver`] and [`DocumentSession`] for documents.

use std::collections::BTreeMap;
use std::sync::Arc;

use qd_core::{
    Capabilities, Checked, Column, ColumnInfo, ConnectionConfig, DbError, DbKind, Error, Namespace,
    Reference, Relation, RelationColumn, RelationDetails, RelationProperties, Result, Row,
    ServerInfo, TableSize, TransactionStatus, TriggerInfo, Unchecked,
};
use secrecy::SecretString;

mod cells;
#[cfg(feature = "conformance")]
pub mod conformance;
mod copy;
mod documents;
mod insert;
mod points;
#[cfg(feature = "testing")]
pub mod testing;
#[cfg(any(feature = "testing", feature = "conformance"))]
pub mod time_limit;
#[cfg(feature = "tls")]
pub mod tls;

pub use cells::{Cells, unexpected};
pub use copy::{
    AfterRows, AfterRowsKind, KeyScript, KeyTarget, Loses, SharedObject, TableFacts, TableScript,
    write_values,
};
pub use documents::{
    Direct, DocumentDriver, DocumentSession, DocumentWriter, OpenPath, Path, Paths, Settled,
};
pub use insert::{InsertError, column_named, insert_values};
pub use points::{PointDriver, PointSession};
pub use qd_sql::InsertTarget;

pub type BoxFuture<'a, T> = futures_util::future::BoxFuture<'a, T>;

pub trait Driver: Send + Sync {
    fn kind(&self) -> DbKind;

    /// What the database can do: the table of `qd-core` unless the driver knows better.
    fn capabilities(&self) -> Capabilities {
        self.kind().capabilities()
    }

    /// Whether `error` is the server's own refusal to write: on a read-only session, in a
    /// read-only transaction, in a read-only database.
    fn refused_write(&self, _error: &DbError) -> bool {
        false
    }

    /// Rows an import gives [`Session::insert_rows`] at a time: one `INSERT` of the default.
    fn import_batch(&self) -> usize {
        qd_sql::INSERT_ROWS
    }

    /// The password goes only here, never into `config`.
    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>>>;

    /// The default answers every call with [`Error::Unsupported`].
    fn introspector(&self) -> Arc<dyn Introspector> {
        Arc::new(NoIntrospector)
    }
}

/// One connection, running one statement at a time.
pub trait Session: Send {
    fn server(&self) -> &ServerInfo;

    /// The dialect of the statements it takes: [`DbKind::MySql`] for MariaDB too.
    fn kind(&self) -> DbKind;

    /// Taken once and kept outside the session's actor, so a cancel never waits behind the
    /// statement it cancels.
    fn canceller(&self) -> Arc<dyn Canceller>;

    /// Resolves once the server has taken the statement and described its first result.
    fn execute<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>>;

    /// Where the transaction stands after the last statement, once its `Execution` is closed.
    /// `None` when the driver cannot tell.
    fn transaction_status(&self) -> Option<TransactionStatus> {
        None
    }

    /// Inserts `rows` into `target` in order and returns how many went in. Each cell is text the
    /// server converts to its column's type; `None` is `NULL`. The default sends the multi-row
    /// `INSERT`s of [`insert_values`]. A failure may leave earlier rows in, so the engine runs it
    /// inside a savepoint. Empty `rows` sends nothing.
    fn insert_rows<'a>(
        &'a mut self,
        target: &'a InsertTarget,
        rows: &'a [Vec<Option<String>>],
    ) -> BoxFuture<'a, std::result::Result<u64, InsertError>> {
        let kind = self.kind();
        Box::pin(insert_values(self, kind, target, rows))
    }

    /// Writes rows read from a table of the same kind of database into `target`, in order: every
    /// column then holds the value it was read with, binary ones too. `types` are the server's
    /// names for the types of the columns read. The default sends the multi-row `INSERT`s of
    /// [`write_values`]. A failure may leave earlier rows in, so the engine runs it inside a
    /// transaction. Empty `rows` sends nothing.
    fn write_rows<'a>(
        &'a mut self,
        target: &'a InsertTarget,
        types: &'a [String],
        rows: &'a [Row],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(write_values(self, target, types, rows))
    }

    /// Has the server read `sql` without running it: no row changes and no object is made, whatever
    /// the statement. What the server finds wrong is [`Checked::Problem`]; `Err` is about the
    /// connection. The default checks nothing.
    fn check<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Checked>> {
        let _ = sql;
        Box::pin(async { Ok(Checked::Unchecked(Unchecked::Unsupported)) })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Rows {
        columns: Vec<Column>,
    },
    /// `INSERT`, `UPDATE`, DDL and the like.
    Command {
        tag: Option<String>,
        rows_affected: Option<u64>,
    },
}

pub trait Execution: Send {
    /// Of the current result set.
    fn outcome(&self) -> &Outcome;

    /// At most `max_rows` rows. An empty batch means the current result set is done; a
    /// `Command` result set has no rows.
    fn next_batch(&mut self, max_rows: usize) -> BoxFuture<'_, Result<Vec<Row>>>;

    /// Moves to the next result set (MySQL `CALL`); `false` when there is none. Rows left in
    /// the current set are read away first, which takes as long as reading them.
    fn next_result(&mut self) -> BoxFuture<'_, Result<bool>>;

    /// False when no result set can follow the current one, so the engine need not call
    /// [`Execution::next_result`] to find out, nor read away the rows left of a statement that
    /// returns one set.
    fn may_have_more_results(&self) -> bool;

    /// Drops whatever is unread and leaves the session ready for the next statement. The
    /// engine calls it before every next statement, after errors and cancels too.
    fn close(&mut self) -> BoxFuture<'_, Result<()>>;
}

pub trait Canceller: Send + Sync {
    /// Resolves once the cancel request has reached the server.
    fn cancel(&self) -> BoxFuture<'_, Result<()>>;
}

/// Reads the catalog with ordinary statements on the session it is given: read-only, with names put
/// in as quoted literals. Lists are sorted by name, byte by byte.
pub trait Introspector: Send + Sync {
    fn namespaces<'a>(
        &'a self,
        session: &'a mut dyn Session,
    ) -> BoxFuture<'a, Result<Vec<Namespace>>>;

    /// Tables and views; empty when the namespace does not exist.
    fn relations<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Relation>>>;

    /// Columns of several relations in one read, keyed by relation name, in column order.
    /// Relations that do not exist are left out.
    fn columns<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relations: &'a [&'a str],
    ) -> BoxFuture<'a, Result<BTreeMap<String, Vec<ColumnInfo>>>>;

    /// `None` when the relation does not exist.
    fn details<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationDetails>>>;

    /// The statements that create the relation; `None` when it does not exist.
    fn ddl<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>>;

    /// The statements that make the table again in the schema `into` of another connection, with
    /// its keys, checks, indexes and comments, and the types and sequences of its own schema that
    /// it uses; no triggers, privileges, owner or partitions. The session must have the settings of
    /// [`qd_sql::copy_settings`], and some may change while it reads. `None` when there is no such
    /// table.
    fn create_table<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _namespace: &'a str,
        _relation: &'a str,
        _into: &'a str,
    ) -> BoxFuture<'a, Result<Option<TableScript>>> {
        Box::pin(async { Err(Error::Unsupported("copying tables".into())) })
    }

    /// What a copy asks about every table of the schema, in a few reads however many there are.
    /// A table with nothing to say is left out.
    fn table_facts<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableFacts>>> {
        Box::pin(async { Err(Error::Unsupported("copying tables".into())) })
    }

    /// Foreign keys of other relations that point at this one, in the whole database (MySQL,
    /// MariaDB: the whole server), sorted by namespace, relation, name. `None` when the relation
    /// does not exist.
    fn references<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _namespace: &'a str,
        _relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Reference>>>> {
        Box::pin(async { Err(Error::Unsupported("reading references".into())) })
    }

    /// Triggers on the relation, by name. `None` when the relation does not exist.
    fn triggers<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _namespace: &'a str,
        _relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<TriggerInfo>>>> {
        Box::pin(async { Err(Error::Unsupported("reading triggers".into())) })
    }

    /// Size, row estimate, comment and the rest of what Properties shows. `None` when the
    /// relation does not exist.
    fn properties<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _namespace: &'a str,
        _relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationProperties>>> {
        Box::pin(async { Err(Error::Unsupported("reading table properties".into())) })
    }

    /// The size of every table of the namespace, in one read, from the same sources as
    /// [`Introspector::properties`]. A relation with no size (a view, a foreign table, a table
    /// another session holds locked) is left out; a namespace that does not exist gives none.
    fn table_sizes<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableSize>>> {
        Box::pin(async { Err(Error::Unsupported("reading table sizes".into())) })
    }

    /// PostgreSQL: the table columns behind `(table, column)` pairs of
    /// [`ColumnOrigin::Oid`](qd_core::ColumnOrigin::Oid), in the order given, in one read. `None`
    /// for a pair that names no column of a relation [`RelationKind`](qd_core::RelationKind) has
    /// a kind for: a dropped table, a sequence. Drivers whose columns carry names report
    /// [`Error::Unsupported`].
    fn origins<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _columns: &'a [(u32, i16)],
    ) -> BoxFuture<'a, Result<Vec<Option<RelationColumn>>>> {
        Box::pin(async { Err(Error::Unsupported("reading column origins".into())) })
    }

    /// SQL Server: the table column behind each column of the first result of `sql`, without
    /// running it. `None` for a column that is an expression or that the server cannot trace.
    /// Drivers whose columns carry their origin report [`Error::Unsupported`].
    fn query_origins<'a>(
        &'a self,
        _session: &'a mut dyn Session,
        _sql: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Option<RelationColumn>>>> {
        Box::pin(async { Err(Error::Unsupported("reading column origins".into())) })
    }
}

/// Runs one statement to the end and returns its rows. The execution is closed even when
/// reading fails.
pub async fn read_rows(session: &mut dyn Session, sql: &str) -> Result<Vec<Row>> {
    const BATCH: usize = 1_000;
    let mut execution = session.execute(sql).await?;
    let mut rows = Vec::new();
    let read = loop {
        match execution.next_batch(BATCH).await {
            Ok(batch) if batch.is_empty() => break Ok(()),
            Ok(batch) => rows.extend(batch),
            Err(error) => break Err(error),
        }
    };
    let closed = execution.close().await;
    read?;
    closed?;
    Ok(rows)
}

struct NoIntrospector;

impl NoIntrospector {
    fn fail<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T>> {
        Box::pin(async { Err(Error::Unsupported("reading the schema".into())) })
    }
}

impl Introspector for NoIntrospector {
    fn namespaces<'a>(&'a self, _: &'a mut dyn Session) -> BoxFuture<'a, Result<Vec<Namespace>>> {
        Self::fail()
    }

    fn relations<'a>(
        &'a self,
        _: &'a mut dyn Session,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Relation>>> {
        Self::fail()
    }

    fn columns<'a>(
        &'a self,
        _: &'a mut dyn Session,
        _: &'a str,
        _: &'a [&'a str],
    ) -> BoxFuture<'a, Result<BTreeMap<String, Vec<ColumnInfo>>>> {
        Self::fail()
    }

    fn details<'a>(
        &'a self,
        _: &'a mut dyn Session,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationDetails>>> {
        Self::fail()
    }

    fn ddl<'a>(
        &'a self,
        _: &'a mut dyn Session,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Self::fail()
    }
}

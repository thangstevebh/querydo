//! The contract for a database read through requests of its own instead of statements: Qdrant.
//! Every call reads; nothing here writes.

use std::sync::Arc;

use qd_core::{
    CollectionInfo, ConnectionConfig, Database, FormFilter, MapQuery, Neighbours, NotForm, Point,
    PointFilter, PointId, PointQuery, Result, ServerInfo, TextMatch,
};
use secrecy::SecretString;

use crate::{BoxFuture, Canceller, Execution};

pub trait PointDriver: Send + Sync {
    fn database(&self) -> Database;

    /// The API key goes only here, never into `config`.
    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn PointSession>>>;

    /// What [`qd_core::FilterOp::Contains`] finds on `key`, by the server's version and the key's
    /// index.
    fn text_match(&self, server: &ServerInfo, info: &CollectionInfo, key: &str) -> TextMatch;

    /// The form in the server's words: what the JSON tab shows after the form, and what is sent.
    fn filter_json(&self, form: &FormFilter) -> String;

    /// The JSON tab's text as the form, when the form can show it. Keys take their kind from
    /// the index of `info`, else from the values written.
    fn filter_form(
        &self,
        info: &CollectionInfo,
        json: &str,
    ) -> std::result::Result<FormFilter, NotForm>;
}

/// One connection, one request at a time. The server keeps nothing between requests, so nothing is
/// left open between pages either.
pub trait PointSession: Send {
    fn server(&self) -> &ServerInfo;

    /// Taken once and kept outside the session's actor. A cancel closes the connection, the only
    /// way the API has; the server finishes what it was doing.
    fn canceller(&self) -> Arc<dyn Canceller>;

    /// Names, sorted byte by byte.
    fn collections(&mut self) -> BoxFuture<'_, Result<Vec<String>>>;

    fn collection<'a>(&'a mut self, name: &'a str) -> BoxFuture<'a, Result<CollectionInfo>>;

    /// Points that pass `filter`, counted exactly.
    fn count<'a>(
        &'a mut self,
        collection: &'a str,
        filter: Option<&'a PointFilter>,
    ) -> BoxFuture<'a, Result<u64>>;

    /// Points that pass the filter of `query` but are left out when sorting by its key: those
    /// without a value of the key's kind. 0 without a sort.
    fn left_out<'a>(
        &'a mut self,
        info: &'a CollectionInfo,
        query: &'a PointQuery,
    ) -> BoxFuture<'a, Result<u64>>;

    /// Resolves once the first page has come. Rows are `id`, `score` for similar points, a column
    /// per payload key and `other keys`; later pages are asked for as [`Execution::next_batch`]
    /// needs them. One result set, no `Command`.
    fn read<'a>(
        &'a mut self,
        info: &'a CollectionInfo,
        query: &'a PointQuery,
    ) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>>;

    /// With its payload, and its vectors when `with_vectors`; `None` when the collection has no
    /// such point.
    fn point<'a>(
        &'a mut self,
        collection: &'a str,
        id: &'a PointId,
        with_vectors: bool,
    ) -> BoxFuture<'a, Result<Option<Point>>>;

    /// The `limit` nearest points of each point in a sample of `query.points` that the server draws
    /// among those that pass the filter and have the vector. A server too old for it gets nothing
    /// and the answer is [`qd_core::Error::ServerTooOld`].
    fn neighbours<'a>(
        &'a mut self,
        info: &'a CollectionInfo,
        query: &'a MapQuery,
        limit: usize,
    ) -> BoxFuture<'a, Result<Neighbours>>;

    /// Points that pass the filter of `query` but have no such vector; `None` when the server
    /// cannot count them.
    fn missing_vector<'a>(&'a mut self, query: &'a MapQuery) -> BoxFuture<'a, Result<Option<u64>>>;

    /// The payload of each of `ids`, in that order, as the server wrote it; `{}` for a point
    /// without one or no longer there. Reads `page` points a request.
    fn payloads<'a>(
        &'a mut self,
        collection: &'a str,
        ids: &'a [PointId],
        page: usize,
    ) -> BoxFuture<'a, Result<Vec<String>>>;

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>>;
}

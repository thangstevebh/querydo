//! MongoDB over its own protocol, on TCP or TLS. A session reads: fourteen commands that log in,
//! read or stop a read, and pipelines of the stages that read. A writer saves documents and makes
//! and drops indexes and collections with ten more, which nothing else can send. The binary form of documents
//! (BSON) stays in this crate.

use std::net::SocketAddr;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use bson::RawBsonRef;
use bson::oid::ObjectId;
use qd_core::{
    BulkChange, BulkWork, ChangeProblem, ChangedKey, CollectionName, ConditionProblem,
    ConnectionConfig, Database, DbError, DocumentBatch, DocumentBytes, DocumentChange,
    DocumentCollection, DocumentColumn, DocumentComparison, DocumentIds, DocumentIndex,
    DocumentInsert, DocumentNodes, DocumentOrder, DocumentQuery, DocumentRead, DocumentStep,
    DocumentUpdate, DocumentValue, EditedText, Error, FileTools, FilterKind, IdFilter, IndexClash,
    IndexCommand, IndexDrop, IndexProblem, JsonForm, KeyOrder, LaidOut, MistakenKey, NamesAt,
    NewDocument, NewDocumentIndex, NoDocumentEdit, NoIds, PipelineText, Result, SeenKeys,
    ServerInfo, TextEdit, TextProblem, TlsMode, TypedKind, Value, ValueProblem,
};
use qd_driver::{BoxFuture, DocumentDriver, DocumentSession, DocumentWriter, Paths};
use rustls::pki_types::ServerName;
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::watch;

mod catalog;
mod change;
mod check;
mod collection;
mod columns;
mod command;
mod condition;
mod date;
mod dns;
mod edit;
mod extended;
mod ids;
mod index;
mod kinds;
mod link;
mod login;
mod mistake;
mod notation;
mod raw;
mod read;
mod refusal;
mod sample;
mod seen;
mod session;
mod stages;
mod tree;
mod value;
mod views;
mod wire;
mod write;

pub use stages::READ_STAGES;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_PORT: u16 = 27017;
/// The oldest release in the test matrix.
const OLDEST_TESTED: (u32, &str) = (7, "7.0");

#[derive(Debug, Default)]
pub struct MongoDbDriver {
    resolvers: Option<Vec<SocketAddr>>,
}

impl MongoDbDriver {
    /// Asks these name servers for the servers of a `mongodb+srv` address, and not those of this
    /// computer.
    pub fn with_name_servers(resolvers: Vec<SocketAddr>) -> Self {
        Self {
            resolvers: Some(resolvers),
        }
    }
}

impl DocumentDriver for MongoDbDriver {
    fn database(&self) -> Database {
        Database::MongoDb
    }

    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
        paths: Arc<dyn Paths>,
    ) -> BoxFuture<'a, Result<Box<dyn DocumentSession>>> {
        Box::pin(async move {
            let target = target(config, secret, self.resolvers.clone())?;
            let (cancel, cancels) = watch::channel(0);
            let link = link::Link::new(target, paths, cancels);
            let session = session::MongoDbSession::connect(link, session::Cancel(cancel)).await?;
            Ok(Box::new(session) as Box<dyn DocumentSession>)
        })
    }

    fn untested(&self, server: &ServerInfo) -> Option<&'static str> {
        let major: u32 = server.version.split('.').next()?.parse().ok()?;
        (major < OLDEST_TESTED.0).then_some(OLDEST_TESTED.1)
    }

    fn columns(&self, first: &DocumentBatch, indexes: &[DocumentIndex]) -> Vec<DocumentColumn> {
        columns::columns(first, indexes)
    }

    fn column(
        &self,
        read: &[Arc<DocumentBatch>],
        path: &[String],
        indexes: &[DocumentIndex],
    ) -> DocumentColumn {
        columns::column(read, path, indexes)
    }

    fn keys(&self, read: &[Arc<DocumentBatch>], indexes: &[DocumentIndex]) -> Vec<DocumentColumn> {
        columns::keys(read, indexes)
    }

    fn seen_keys(&self, read: &[DocumentBatch]) -> SeenKeys {
        seen::keys(read)
    }

    fn row(&self, document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<Value>> {
        columns::row(document, columns)
    }

    fn typed_row(&self, document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<String>> {
        columns::typed_row(document, columns)
    }

    fn notation(&self) -> &'static str {
        "mongosh"
    }

    fn file_tools(&self) -> FileTools {
        FileTools {
            writes: "mongoexport",
            reads: "mongoimport",
        }
    }

    fn extended_json(&self, document: &[u8], form: JsonForm, out: &mut String) {
        extended::extended_json(document, form, out);
    }

    fn nodes(&self, document: &[u8], at: &[usize], range: Range<usize>) -> DocumentNodes {
        tree::nodes(document, at, range)
    }

    fn node(&self, document: &[u8], at: &[usize]) -> Option<Value> {
        tree::value(document, at)
    }

    fn typed_node(&self, document: &[u8], at: &[usize]) -> Option<String> {
        tree::typed(document, at)
    }

    fn read_filter(&self, text: &str) -> Result<Option<DocumentBytes>, TextProblem> {
        let root = notation::filter(text)?.root;
        let entries = root.map(|root| root.entries).unwrap_or_default();
        let filter = (!entries.is_empty()).then(|| notation::document(&entries).into_bytes());
        Ok(filter.map(DocumentBytes))
    }

    fn read_pipeline(&self, text: &str) -> PipelineText {
        notation::pipeline(text)
    }

    fn write_condition(
        &self,
        text: &str,
        column: &DocumentColumn,
        comparison: &DocumentComparison,
    ) -> Result<String, ConditionProblem> {
        condition::write(text, column, comparison)
    }

    fn read_condition(&self, text: &str, column: &DocumentColumn) -> Option<DocumentComparison> {
        condition::read(text, column)
    }

    fn names_in_filter(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        notation::names_at::in_filter(text, cursor, keys)
    }

    fn names_in_pipeline(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        notation::names_at::in_pipeline(text, cursor, keys)
    }

    fn names_in_change(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        notation::names_at::in_change(text, cursor, keys)
    }

    fn start_pipeline(
        &self,
        text: &str,
        filter: &str,
        order: &[DocumentOrder],
    ) -> Option<TextEdit> {
        notation::start::start(text, filter, order)
    }

    fn lay_out(&self, text: &str, lines: bool) -> Option<LaidOut> {
        notation::layout::lay_out(text, lines)
    }

    fn definition(&self, view: &DocumentCollection) -> Option<String> {
        catalog::definition(view)
    }

    fn index_options(&self, index: &DocumentIndex) -> String {
        catalog::index_options(index)
    }

    fn filter_kind(&self, column: &DocumentColumn) -> Option<FilterKind> {
        condition::filter_kind(column)
    }

    fn mistaken_key(&self, text: &str, keys: &[DocumentColumn]) -> Option<MistakenKey> {
        mistake::mistaken_key(text, keys)
    }

    fn id_filter(&self, document: &[u8], path: &[String]) -> Result<IdFilter, NoIds> {
        ids::filter(document, path)
    }

    fn searched(&self, read: &DocumentRead) -> Option<DocumentQuery> {
        check::searched(read)
    }

    fn refuses_filter(&self, error: &DbError) -> bool {
        wire::Refusal::is_of_a_filter(error)
    }

    fn steps(&self, document: &[u8], at: &[usize]) -> Option<Vec<DocumentStep>> {
        edit::steps(document, at)
    }

    fn may_edit(
        &self,
        document: &[u8],
        at: &[DocumentStep],
        new: bool,
    ) -> Result<(), NoDocumentEdit> {
        edit::may_edit(document, at, new)
    }

    fn edited_text(&self, document: &[u8], at: &[DocumentStep]) -> Option<EditedText> {
        edit::edited_text(document, at)
    }

    fn usual_kind(&self, read: &[Arc<DocumentBatch>], path: &[String]) -> Option<&'static str> {
        edit::usual_kind(read, path)
    }

    fn kinds(&self) -> &'static [TypedKind] {
        kinds::KINDS
    }

    fn read_value(&self, text: &str, kind: &str) -> Result<DocumentValue, ValueProblem> {
        kinds::read(text, kind)
    }

    fn null_value(&self) -> DocumentValue {
        kinds::null()
    }

    fn id(&self, document: &[u8]) -> Option<DocumentValue> {
        edit::id(document)
    }

    fn id_key(&self) -> &'static str {
        edit::ID
    }

    fn edited(
        &self,
        document: &[u8],
        changes: &[DocumentChange],
    ) -> Result<DocumentBytes, NoDocumentEdit> {
        edit::edited(document, changes)
    }

    fn with_change(
        &self,
        document: &[u8],
        changes: &[DocumentChange],
        change: DocumentChange,
    ) -> Result<Vec<DocumentChange>, NoDocumentEdit> {
        edit::with_change(document, changes, change)
    }

    fn without_change(
        &self,
        document: &[u8],
        changes: &[DocumentChange],
        at: &[DocumentStep],
    ) -> Result<Vec<DocumentChange>, NoDocumentEdit> {
        edit::without_change(document, changes, at)
    }

    fn update(
        &self,
        collection: &str,
        document: &[u8],
        changes: &[DocumentChange],
    ) -> Result<Option<DocumentUpdate>, NoDocumentEdit> {
        edit::update(collection, document, changes)
    }

    fn changed_since(
        &self,
        read: &[u8],
        now: &[u8],
        changes: &[DocumentChange],
    ) -> Option<ChangedKey> {
        edit::changed_since(read, now, changes)
    }

    fn holds(&self, document: &[u8], changes: &[DocumentChange]) -> bool {
        edit::holds(document, changes)
    }

    fn new_id(&self) -> DocumentValue {
        raw::value_of(RawBsonRef::ObjectId(ObjectId::new()))
    }

    fn insert(
        &self,
        collection: &str,
        new: &NewDocument,
    ) -> Result<DocumentInsert, NoDocumentEdit> {
        edit::insert(collection, new)
    }

    fn deletion(&self, collection: &str, id: &DocumentValue) -> String {
        edit::deletion(collection, id)
    }

    fn difference(&self, read: &[u8], now: &[u8]) -> Option<ChangedKey> {
        edit::difference(read, now)
    }

    fn read_change(&self, text: &str) -> Result<BulkChange, ChangeProblem> {
        change::read(text)
    }

    fn bulk_text(
        &self,
        collection: &str,
        filter: Option<&DocumentBytes>,
        work: &BulkWork,
    ) -> String {
        change::text(collection, filter, work)
    }

    fn collection_command(&self, name: &CollectionName) -> Result<String, String> {
        collection::create(name)
    }

    fn collection_drop(&self, name: &CollectionName) -> Result<String, String> {
        collection::drop(name)
    }

    fn index_orders(&self) -> Vec<KeyOrder> {
        index::orders()
    }

    fn index_command(
        &self,
        collection: &str,
        index: &NewDocumentIndex,
    ) -> Result<IndexCommand, IndexProblem> {
        index::command(collection, index)
    }

    fn index_clash(&self, new: &IndexCommand, there: &[DocumentIndex]) -> Option<IndexClash> {
        index::clash(new, there)
    }

    fn index_drop(&self, collection: &str, index: &DocumentIndex) -> Result<IndexDrop, String> {
        index::drop(collection, index)
    }

    fn kept_id(&self, ids: &DocumentIds, at: usize) -> Option<DocumentValue> {
        raw::Slice::kept(ids, at).map(raw::Slice::into_value)
    }

    fn writer(
        &self,
        config: &ConnectionConfig,
        secret: Option<&SecretString>,
        paths: Arc<dyn Paths>,
    ) -> Result<Box<dyn DocumentWriter>> {
        if config.read_only {
            return Err(Error::ReadOnlyConnection);
        }
        let target = target(config, secret, self.resolvers.clone())?;
        let (cancel, cancels) = watch::channel(0);
        let link = link::Link::new(target, paths, cancels);
        let writer = write::MongoDbWriter::new(link, session::Cancel(cancel));
        Ok(Box::new(writer))
    }
}

/// Options other than `connect_timeout` are refused by name, never by value.
fn target(
    config: &ConnectionConfig,
    secret: Option<&SecretString>,
    resolvers: Option<Vec<SocketAddr>>,
) -> Result<link::Target> {
    let invalid = |message: String| Err(Error::InvalidConfig(message));
    if config.kind != Database::MongoDb {
        return invalid(format!("not a MongoDB connection ({})", config.kind.name()));
    }
    let mut connect_timeout = DEFAULT_CONNECT_TIMEOUT;
    for (key, value) in &config.options {
        match key.as_str() {
            "connect_timeout" => match value.parse::<u64>() {
                Ok(seconds) if seconds > 0 => connect_timeout = Duration::from_secs(seconds),
                _ => {
                    return invalid(
                        "connect_timeout must be a whole number of seconds above 0".into(),
                    );
                }
            },
            _ => return invalid(format!("unknown MongoDB option `{key}`")),
        }
    }
    let host = config.host.as_deref().unwrap_or("localhost");
    if host.starts_with('/') {
        return invalid(
            "querydo reaches MongoDB by host and port, not through a socket file".into(),
        );
    }
    let set = &config.set;
    let servers = if set.srv {
        link::Servers::Dns(host.to_owned(), resolvers)
    } else {
        let port = |port: Option<u16>| port.unwrap_or(DEFAULT_PORT);
        let more = set.more.iter().map(|it| (it.host.clone(), port(it.port)));
        let first = (host.to_owned(), port(config.port));
        link::Servers::Named(std::iter::once(first).chain(more).collect())
    };
    let secret = secret.filter(|secret| !secret.expose_secret().is_empty());
    let login = match (&config.user, secret) {
        (None, Some(_)) => {
            return invalid("this connection has a password and no user name".into());
        }
        (user, None) if config.tls.client_cert.is_some() => {
            link::Login::Certificate { user: user.clone() }
        }
        (None, None) => link::Login::None,
        (Some(user), password) => link::Login::Password {
            user: user.clone(),
            password: password.cloned().unwrap_or_default(),
            database: set.auth_database.clone(),
        },
    };
    Ok(link::Target {
        servers,
        direct: set.direct,
        set_name: set.name.clone(),
        tls: tls(config)?,
        login,
        connect_timeout,
    })
}

fn tls(config: &ConnectionConfig) -> Result<Option<link::Tls>> {
    let mut tls = config.tls.clone();
    if config.set.srv && tls.mode.is_none() {
        tls.mode = Some(TlsMode::VerifyFull);
    }
    let mode = tls.mode();
    if !Database::MongoDb.reach().tls_modes.contains(&mode) {
        return Err(Error::InvalidConfig(format!(
            "MongoDB takes TLS modes disable, require, verify-ca and verify-full, not {}",
            mode.as_str()
        )));
    }
    let name = match &tls.server_name {
        Some(name) => Some(ServerName::try_from(name.clone()).map_err(|_| {
            Error::InvalidConfig(format!("TLS needs a host name or address, not `{name}`"))
        })?),
        None => None,
    };
    let config = qd_driver::tls::client_config(&tls)?;
    Ok(config.map(|config| link::Tls { config, mode, name }))
}

#[cfg(test)]
mod tests {
    use qd_core::DbKind;

    use super::*;

    fn config(url: &str) -> ConnectionConfig {
        ConnectionConfig::from_url(url).unwrap().0
    }

    fn taken(config: &ConnectionConfig, password: Option<&str>) -> Result<link::Target> {
        target(config, password.map(SecretString::from).as_ref(), None)
    }

    fn refused(config: &ConnectionConfig, password: Option<&str>) -> String {
        match taken(config, password) {
            Err(Error::InvalidConfig(message)) => message,
            Err(other) => panic!("{other}"),
            Ok(_) => panic!("taken"),
        }
    }

    #[test]
    fn settings_name_the_servers_the_login_and_tls() {
        let found = taken(
            &config("mongodb://db1,db2:27018/shop?connect_timeout=3"),
            None,
        )
        .unwrap();
        let link::Servers::Named(servers) = &found.servers else {
            panic!("DNS");
        };
        assert_eq!(*servers, [("db1".into(), 27017), ("db2".into(), 27018)]);
        assert_eq!(found.connect_timeout, Duration::from_secs(3));
        assert!(found.tls.is_none() && matches!(found.login, link::Login::None));

        let found = taken(&config("mongodb+srv://ann@c0.example.com"), Some("x")).unwrap();
        assert!(
            matches!(&found.servers, link::Servers::Dns(host, None) if host == "c0.example.com")
        );
        assert_eq!(found.tls.map(|tls| tls.mode), Some(TlsMode::VerifyFull));
        assert!(matches!(
            found.login,
            link::Login::Password { user, database: None, .. } if user == "ann"
        ));

        let found = taken(&config("mongodb+srv://c0.example.com/?tls=false"), None).unwrap();
        assert!(found.tls.is_none());
    }

    #[test]
    fn a_certificate_logs_in_when_there_is_no_password() {
        let mut both = config("mongodb://ann@db1");
        both.tls.client_cert = Some("/c.pem".into());
        assert!(matches!(
            taken(&both, None).unwrap().login,
            link::Login::Certificate { user: Some(_) }
        ));
        assert!(matches!(
            taken(&both, Some("x")).unwrap().login,
            link::Login::Password { .. }
        ));
        assert!(matches!(
            taken(&both, Some("")).unwrap().login,
            link::Login::Certificate { .. }
        ));
    }

    #[test]
    fn what_does_not_fit_is_refused_before_connecting() {
        let mut other = config("mongodb://db1");
        other.options.insert("retries".into(), "3".into());
        assert_eq!(refused(&other, None), "unknown MongoDB option `retries`");
        assert_eq!(
            refused(&config("mongodb://db1/?connect_timeout=0"), None),
            "connect_timeout must be a whole number of seconds above 0"
        );
        let mut socket = config("mongodb://db1");
        socket.host = Some("/tmp/mongodb-27017.sock".into());
        assert!(refused(&socket, None).ends_with("not through a socket file"));
        assert_eq!(
            refused(&config("mongodb://db1"), Some("x")),
            "this connection has a password and no user name"
        );
        let mut prefer = config("mongodb://db1");
        prefer.tls.mode = Some(TlsMode::Prefer);
        assert_eq!(
            refused(&prefer, None),
            "MongoDB takes TLS modes disable, require, verify-ca and verify-full, not prefer"
        );
        let postgres = ConnectionConfig::new(DbKind::Postgres);
        assert_eq!(
            refused(&postgres, None),
            "not a MongoDB connection (PostgreSQL)"
        );
    }

    #[test]
    fn versions_before_7_are_read_and_not_tested() {
        let untested = |version: &str| {
            MongoDbDriver::default().untested(&ServerInfo {
                product: "MongoDB".into(),
                version: version.into(),
                tls: None,
            })
        };
        assert_eq!(untested("6.0.21"), Some("7.0"));
        assert_eq!(untested("4.4"), Some("7.0"));
        assert_eq!(untested("7.0.50"), None);
        assert_eq!(untested("10.1.0"), None);
        assert_eq!(untested("newer than 9.0"), None);
    }
}

//! The connection to the server: found, opened, logged in, and opened again when it was closed.
//! [`Link::send`] is the only way out. It takes a [`Message`], which is a [`Command`] of the closed
//! list that reads, or one of the list that `write.rs` keeps to itself.

use std::collections::HashSet;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bson::oid::ObjectId;
use bson::{RawBsonRef, RawDocument, RawDocumentBuf};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use qd_core::{ConnectErrorKind, Error, Result, TlsInfo, TlsMode};
use qd_driver::{Path, Paths};
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use secrecy::SecretString;
use tokio::io::ReadBuf;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;

use crate::command::{Command, Explained};
use crate::dns;
use crate::login::{Mechanism, Scram, auth};
use crate::wire::{self, Failure, Io, Refusal, Reply, number};

/// What `maxWireVersion` says of a server, which tells its version only after the login.
const RELEASES: [(i64, &str); 24] = [
    (6, "3.6"),
    (7, "4.0"),
    (8, "4.2"),
    (9, "4.4"),
    (10, "4.7"),
    (11, "4.8"),
    (12, "4.9"),
    (13, "5.0"),
    (14, "5.1"),
    (15, "5.2"),
    (16, "5.3"),
    (17, "6.0"),
    (18, "6.1"),
    (19, "6.2"),
    (20, "6.3"),
    (21, "7.0"),
    (22, "7.1"),
    (23, "7.2"),
    (24, "7.3"),
    (25, "8.0"),
    (26, "8.1"),
    (27, "8.2"),
    (28, "8.3"),
    (29, "9.0"),
];
/// The wire version of 4.4.
const OLDEST: i64 = 9;
/// The wire version of 6.0, the first that explains a pipeline of no collection and sorts on disk
/// without being told to.
pub(crate) const V6_0: i64 = 17;
/// Primaries named by servers that are none: more than this many is a set that does not agree.
const MOST_FOLLOWED: usize = 3;
/// A cancel waits this long, and no longer, for the server to be told to stop.
const STOPPED_WITHIN: Duration = Duration::from_secs(3);
/// Between two looks at whether it has.
const LOOK_AGAIN: Duration = Duration::from_millis(30);

/// What can be sent.
pub(crate) trait Message: Sync {
    /// `secondary`: the server is not the primary, and answers only when told that it may.
    fn document(&self, secondary: bool) -> Result<RawDocumentBuf>;

    /// Sent twice, it does the same as once.
    fn repeats(&self) -> bool;

    /// The server may go on with it after the connection has closed.
    fn may_go_on(&self) -> bool;
}

impl Message for Command<'_> {
    fn document(&self, secondary: bool) -> Result<RawDocumentBuf> {
        self.document(secondary)
    }

    fn repeats(&self) -> bool {
        self.repeats()
    }

    fn may_go_on(&self) -> bool {
        Command::may_go_on(self)
    }
}

pub(crate) struct Target {
    pub servers: Servers,
    /// Read from the server reached, whatever its role.
    pub direct: bool,
    pub set_name: Option<String>,
    pub tls: Option<Tls>,
    pub login: Login,
    pub connect_timeout: Duration,
}

pub(crate) enum Servers {
    Named(Vec<(String, u16)>),
    /// A name for DNS, and the name servers to ask instead of this computer's.
    Dns(String, Option<Vec<SocketAddr>>),
}

pub(crate) struct Tls {
    pub config: Arc<ClientConfig>,
    pub mode: TlsMode,
    /// The name the certificate must have, when it is not the server's own.
    pub name: Option<ServerName<'static>>,
}

pub(crate) enum Login {
    None,
    Password {
        user: String,
        password: SecretString,
        /// Where the user was created; `None` is what DNS says, or `admin`.
        database: Option<String>,
    },
    Certificate {
        user: Option<String>,
    },
}

pub(crate) struct Link {
    target: Target,
    paths: Arc<dyn Paths>,
    open: Option<Open>,
    cancels: watch::Receiver<u64>,
    pub version: String,
    pub tls: Option<TlsInfo>,
    /// The wire version of the server.
    pub wire: i64,
    /// It is not the primary.
    pub secondary: bool,
    /// It can save several documents together.
    pub transactions: bool,
    /// The connection opened last, whether it still is or not.
    last: Option<Opened>,
}

/// A connection as the server knows it, to find from another one what it was running.
struct Opened {
    host: String,
    port: u16,
    /// Where the user was created.
    database: String,
    id: ConnectionId,
}

/// The number is of one server process, and another counts its own.
#[derive(Clone, Copy)]
struct ConnectionId {
    process: ObjectId,
    number: i64,
}

struct Open {
    stream: Box<dyn Io>,
    /// The number of the last message.
    id: i32,
    /// This server is not the primary, and answers only when a command says it may.
    secondary: bool,
    _path: Box<dyn Path>,
}

impl Open {
    async fn exchange(&mut self, command: &impl Message) -> Result<Exchanged> {
        let document = command.document(self.secondary)?;
        self.id = self.id.wrapping_add(1);
        Ok(
            match wire::exchange(&mut *self.stream, self.id, &document).await {
                Ok(reply) => match reply.refusal() {
                    None => Exchanged::Reply(reply),
                    Some(refusal) => Exchanged::Refused(refusal),
                },
                Err(failure) => Exchanged::Failed(failure),
            },
        )
    }

    /// An exchange of the login, where a broken connection has nothing to go on with.
    async fn ask(&mut self, command: &Command<'_>) -> Result<std::result::Result<Reply, Refusal>> {
        match self.exchange(command).await? {
            Exchanged::Reply(reply) => Ok(Ok(reply)),
            Exchanged::Refused(refusal) => Ok(Err(refusal)),
            Exchanged::Failed(failure) => Err(network(lost(&failure))),
        }
    }

    /// Whether the server has closed the connection while nobody looked. Nothing may come on one
    /// that waits, so bytes are as bad as an end.
    fn is_closed(&mut self) -> bool {
        let mut byte = [0; 1];
        let mut buffer = ReadBuf::new(&mut byte);
        let mut context = Context::from_waker(Waker::noop());
        !matches!(
            Pin::new(&mut *self.stream).poll_read(&mut context, &mut buffer),
            Poll::Pending
        )
    }
}

enum Exchanged {
    Reply(Reply),
    Refused(Refusal),
    Failed(Failure),
}

/// A server that answered `hello`.
struct Greeted {
    open: Open,
    host: String,
    port: u16,
    id: Option<ConnectionId>,
    tls: Option<TlsInfo>,
    wire: i64,
    transactions: bool,
    /// Takes every command: a primary, a server on its own, or a `mongos`.
    primary: bool,
    /// The primary it names, when it is another one.
    names: Option<(String, u16)>,
    mechanisms: Option<Vec<String>>,
}

/// Why a server was not greeted.
enum Miss {
    /// No connection, for this reason.
    Unreached(String),
    /// It answered, and cannot be used.
    Unusable(Error),
}

impl From<Error> for Miss {
    fn from(error: Error) -> Self {
        Self::Unusable(error)
    }
}

impl Link {
    pub fn new(target: Target, paths: Arc<dyn Paths>, cancels: watch::Receiver<u64>) -> Self {
        Self {
            target,
            paths,
            open: None,
            cancels,
            version: String::new(),
            tls: None,
            wire: 0,
            secondary: false,
            transactions: false,
            last: None,
        }
    }

    /// Cancels asked for from here on count.
    pub fn begin(&mut self) {
        self.cancels.borrow_and_update();
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    /// Finds the server, logs in and learns its version.
    pub async fn connect(&mut self) -> Result<()> {
        if self.open.is_none() {
            self.open = Some(self.reach().await?);
        }
        Ok(())
    }

    /// As [`connect`](Self::connect), until a cancel.
    pub async fn connect_or_cancel(&mut self) -> Result<()> {
        let cancels = self.cancels.clone();
        tokio::select! {
            biased;
            () = asked(cancels) => Err(Error::Cancelled),
            connected = self.connect() => connected,
        }
    }

    /// Sends `command` and gives the server's answer or its refusal. A cancel closes the connection
    /// and is [`Error::Cancelled`], once the server has also been told to stop what a closed
    /// connection does not stop. Dropping the future only closes the connection. The next command
    /// connects again.
    pub async fn send(
        &mut self,
        command: &impl Message,
    ) -> Result<std::result::Result<Reply, Refusal>> {
        let cancels = self.cancels.clone();
        let work = self.run(command);
        tokio::select! {
            biased;
            () = asked(cancels) => {}
            answer = work => return answer,
        }
        if command.may_go_on() {
            self.stop_running().await;
        }
        Err(Error::Cancelled)
    }

    /// Has the server stop what the connection just closed was running. That this fails is no
    /// error: the command was cancelled, and the user waits for no answer to it.
    async fn stop_running(&self) {
        if let Some(last) = &self.last {
            let within = self.target.connect_timeout.min(STOPPED_WITHIN);
            let _ = tokio::time::timeout(within, self.stop(last)).await;
        }
    }

    async fn stop(&self, last: &Opened) -> std::result::Result<(), Miss> {
        if let Some(mut open) = self.beside(last).await? {
            stop_all(&mut open, last.id.number).await?;
        }
        Ok(())
    }

    /// Has the server stop what the connection opened last was running, and waits until nothing of
    /// it is left. An error says that this is not known.
    pub async fn stopped(&mut self) -> Result<()> {
        // Whatever comes next goes over a new one.
        self.open = None;
        let Some(last) = &self.last else {
            return Err(network(
                "the server does not say what a connection was running".into(),
            ));
        };
        let look = async {
            let Some(mut open) = self.beside(last).await? else {
                return Ok(());
            };
            while stop_all(&mut open, last.id.number).await? > 0 {
                tokio::time::sleep(LOOK_AGAIN).await;
            }
            Ok(())
        };
        let within = self.target.connect_timeout + STOPPED_WITHIN;
        match tokio::time::timeout(within, look).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(Miss::Unusable(error))) => Err(error),
            Ok(Err(Miss::Unreached(reason))) => {
                let place = place(&last.host, last.port);
                Err(network(format!("cannot reach {place}: {reason}")))
            }
            Err(_) => Err(network(format!(
                "the server went on with a command for {} s",
                within.as_secs()
            ))),
        }
    }

    /// Another connection to the server that `last` was of; `None` when that one is not running
    /// any more.
    async fn beside(&self, last: &Opened) -> std::result::Result<Option<Open>, Miss> {
        let Opened {
            host,
            port,
            database,
            id,
        } = last;
        let place = place(host, *port);
        let greeting = self.greeting(host, *port, &place, None, database);
        let Greeted {
            mut open,
            id: now,
            mechanisms,
            ..
        } = greeting.await?;
        // One address may lead to several servers, or to one that has started again.
        if now.map(|now| now.process) != Some(id.process) {
            return Ok(None);
        }
        self.login(&mut open, mechanisms, database).await?;
        Ok(Some(open))
    }

    /// [`send`](Self::send) for a command whose refusals have no meaning of their own.
    pub async fn ask(&mut self, command: &Command<'_>) -> Result<Reply> {
        self.send(command).await?.map_err(Refusal::into_error)
    }

    async fn run(&mut self, command: &impl Message) -> Result<std::result::Result<Reply, Refusal>> {
        let mut retried = false;
        loop {
            // Out of `self` while in use, so that a dropped future closes it.
            let waited = self.open.take();
            // Nothing was sent on one the server has closed: any command may go over a new one.
            let waited = waited.and_then(|mut open| (!open.is_closed()).then_some(open));
            let fresh = waited.is_none();
            let mut open = match waited {
                Some(open) => open,
                None => self.reach().await?,
            };
            let again = command.repeats() && !retried;
            match open.exchange(command).await? {
                Exchanged::Reply(reply) => {
                    self.open = Some(open);
                    return Ok(Ok(reply));
                }
                Exchanged::Refused(refusal) if refusal.not_primary() && again => {}
                Exchanged::Refused(refusal) => {
                    self.open = Some(open);
                    return Ok(Err(refusal));
                }
                Exchanged::Failed(failure) if failure.closed() && !fresh && again => {}
                Exchanged::Failed(failure) => {
                    return Err(Error::ConnectionLost {
                        message: lost(&failure),
                    });
                }
            }
            retried = true;
        }
    }

    async fn reach(&mut self) -> Result<Open> {
        let until = Instant::now() + self.target.connect_timeout;
        let mut found = dns::Found::default();
        let servers = match &self.target.servers {
            Servers::Named(servers) => servers,
            Servers::Dns(host, resolvers) => {
                found = tokio::time::timeout_at(until, dns::servers(host, resolvers.as_deref()))
                    .await
                    .map_err(|_| {
                        network(format!("DNS did not answer for {host} {}", self.late()))
                    })??;
                &found.servers
            }
        };
        let database = match &self.target.login {
            Login::Password {
                database: Some(database),
                ..
            } => database.as_str(),
            _ => found.auth_database.as_deref().unwrap_or("admin"),
        };
        let set_name = self
            .target
            .set_name
            .as_deref()
            .or(found.set_name.as_deref());
        let greeted = self.find(servers, set_name, database, until).await?;
        let Greeted {
            mut open,
            host,
            port,
            id,
            tls,
            wire,
            transactions,
            mechanisms,
            ..
        } = greeted;
        let last = id.map(|id| Opened {
            host,
            port,
            database: database.to_owned(),
            id,
        });
        let version = tokio::time::timeout_at(until, async {
            let user = self.login(&mut open, mechanisms, database).await?;
            version(&mut open, wire, user).await
        })
        .await
        .map_err(|_| {
            network(format!(
                "the server did not finish the login {}",
                self.late()
            ))
        })??;
        self.version = version;
        self.tls = tls;
        self.wire = wire;
        self.transactions = transactions;
        self.secondary = open.secondary;
        self.last = last;
        Ok(open)
    }

    fn late(&self) -> String {
        format!("within {} s", self.target.connect_timeout.as_secs())
    }

    /// Greets all servers at once and takes the first that is the primary, going on to the one the
    /// others name. With `direct` the first server is the one, whatever its role.
    async fn find(
        &self,
        servers: &[(String, u16)],
        set_name: Option<&str>,
        database: &str,
        until: Instant,
    ) -> Result<Greeted> {
        let direct = self.target.direct;
        let servers = if direct { &servers[..1] } else { servers };
        let mut known: HashSet<(String, u16)> = servers.iter().cloned().collect();
        let mut asked: FuturesUnordered<_> = servers
            .iter()
            .enumerate()
            .map(|(at, (host, port))| {
                self.greet(Some(at), host.clone(), *port, set_name, database, until)
            })
            .collect();
        let mut misses: Vec<(usize, String, Miss)> = Vec::new();
        let (mut unreachable, mut unusable) = (None, None);
        let (mut secondaries, mut followed) = (0, 0);
        while let Some((at, place, greeted)) = asked.next().await {
            match (greeted, at) {
                (Ok(greeted), _) if greeted.primary || direct => return Ok(greeted),
                (Ok(greeted), _) => {
                    secondaries += 1;
                    if let Some((host, port)) = greeted.names
                        && followed < MOST_FOLLOWED
                        && known.insert((host.clone(), port))
                    {
                        followed += 1;
                        asked.push(self.greet(None, host, port, set_name, database, until));
                    }
                }
                (Err(miss), Some(at)) => misses.push((at, place, miss)),
                (Err(Miss::Unreached(reason)), None) => {
                    unreachable = Some(Error::PrimaryUnreachable {
                        primary: place,
                        reason,
                    });
                }
                (Err(Miss::Unusable(error)), None) => unusable = Some(error),
            }
        }
        if let Some(error) = unusable.or(unreachable) {
            return Err(error);
        }
        // One that answered says more than one that did not; then the order of the address.
        misses.sort_by_key(|(at, _, miss)| (matches!(miss, Miss::Unreached(_)), *at));
        match misses.into_iter().next() {
            Some((_, _, Miss::Unusable(error))) => Err(error),
            Some((_, place, Miss::Unreached(reason))) if secondaries == 0 => {
                Err(network(format!("cannot reach {place}: {reason}")))
            }
            _ => Err(other(
                "none of the servers reached is the primary, and none names one; to read from one \
                 of them all the same, connect to this server only",
            )),
        }
    }

    async fn greet(
        &self,
        at: Option<usize>,
        host: String,
        port: u16,
        set_name: Option<&str>,
        database: &str,
        until: Instant,
    ) -> (Option<usize>, String, std::result::Result<Greeted, Miss>) {
        let place = place(&host, port);
        let greeting = self.greeting(&host, port, &place, set_name, database);
        let greeted = tokio::time::timeout_at(until, greeting)
            .await
            .unwrap_or_else(|_| Err(Miss::Unreached(format!("no answer {}", self.late()))));
        (at, place, greeted)
    }

    async fn greeting(
        &self,
        host: &str,
        port: u16,
        place: &str,
        set_name: Option<&str>,
        database: &str,
    ) -> std::result::Result<Greeted, Miss> {
        let path = self
            .paths
            .open(host, port)
            .await
            .map_err(|error| match error {
                // The words of the way there, without a second "cannot connect" in front.
                Error::Connect {
                    kind: ConnectErrorKind::Network,
                    message,
                } => Miss::Unreached(message),
                other => Miss::Unusable(other),
            })?;
        match self.over(&*path, host, place, set_name, database).await {
            Ok((stream, tls, hello)) => {
                let open = Open {
                    stream,
                    id: 1,
                    secondary: !hello.primary,
                    _path: path,
                };
                Ok(Greeted {
                    open,
                    host: host.to_owned(),
                    port,
                    id: hello.id,
                    tls,
                    wire: hello.wire,
                    transactions: hello.transactions,
                    primary: hello.primary,
                    names: hello.names,
                    mechanisms: hello.mechanisms,
                })
            }
            // An SSH server that would not go on closes the socket and tells the way why.
            Err(miss) => Err(path.refusal().map_or(miss, Miss::Unusable)),
        }
    }

    async fn over(
        &self,
        path: &dyn Path,
        host: &str,
        place: &str,
        set_name: Option<&str>,
        database: &str,
    ) -> std::result::Result<(Box<dyn Io>, Option<TlsInfo>, Hello), Miss> {
        let tcp = TcpStream::connect(path.address())
            .await
            .map_err(|error| Miss::Unreached(error.to_string()))?;
        let _ = tcp.set_nodelay(true);
        let (mut stream, tls): (Box<dyn Io>, _) = match &self.target.tls {
            None => (Box::new(tcp), None),
            Some(tls) => {
                let name = match &tls.name {
                    Some(name) => name.clone(),
                    None => ServerName::try_from(host.to_owned()).map_err(|_| {
                        other(format!("TLS needs a host name or address, not `{host}`"))
                    })?,
                };
                let stream = TlsConnector::from(tls.config.clone())
                    .connect(name, tcp)
                    .await
                    .map_err(tls_failed)?;
                let info = qd_driver::tls::info(stream.get_ref().1, tls.mode);
                (Box::new(stream), Some(info))
            }
        };
        let login = match &self.target.login {
            Login::Password { user, .. } => Some((database, user.as_str())),
            _ => None,
        };
        let hello = Command::Hello { login }.document(false)?;
        let reply = match wire::exchange(&mut *stream, 1, &hello).await {
            Ok(reply) => reply,
            Err(failure) if failure.closed() && tls.is_none() => {
                return Err(other("the server closed the connection; it may need TLS").into());
            }
            Err(Failure::NotMongoDb) => {
                return Err(
                    other(format!("the server at {place} does not answer as MongoDB")).into(),
                );
            }
            Err(failure) => return Err(network(lost(&failure)).into()),
        };
        let hello = Hello::read(&reply, place, set_name)?;
        Ok((stream, tls, hello))
    }

    /// Whether the connection has a user now.
    async fn login(
        &self,
        open: &mut Open,
        mechanisms: Option<Vec<String>>,
        database: &str,
    ) -> Result<User> {
        match &self.target.login {
            Login::None => Ok(User::None),
            Login::Certificate { user } => {
                let command = Command::Authenticate {
                    user: user.as_deref(),
                };
                match open.ask(&command).await? {
                    Ok(_) => Ok(User::Known),
                    Err(refusal) if refusal.unknown_user() => {
                        let error = auth(
                            "the server did not accept this client certificate; it may have no \
                             user with the name in it",
                        );
                        // A server may ask every client for a certificate and have no users.
                        match user {
                            Some(_) => Err(error),
                            None => Ok(User::Refused(error)),
                        }
                    }
                    Err(refusal) => Err(refusal.into_error()),
                }
            }
            Login::Password { user, password, .. } => {
                let listed = |mechanism: Mechanism| {
                    let names = mechanisms.as_deref().unwrap_or_default();
                    names.iter().any(|name| name == mechanism.name())
                };
                // A server that names none does not know the user, or knows it from before 4.0.
                let first = if listed(Mechanism::Sha256) {
                    Mechanism::Sha256
                } else {
                    Mechanism::Sha1
                };
                let mut refused = scram(open, first, database, user, password).await?;
                if let Some(refusal) = &refused
                    && refusal.code == Refusal::MECHANISM_UNAVAILABLE
                {
                    refused = scram(open, first.other(), database, user, password).await?;
                }
                match refused {
                    None => Ok(User::Known),
                    Some(refusal) if refusal.unknown_user() => Err(auth(format!(
                        "the server did not accept this user and password; the user may have \
                             been created in a database other than {database}"
                    ))),
                    Some(refusal) => Err(auth(refusal.into_error().to_string())),
                }
            }
        }
    }
}

/// Resolves at a cancel that has not been seen yet, and never without one.
async fn asked(mut cancels: watch::Receiver<u64>) {
    if cancels.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Tells the server to stop what the connection of this number is running: how much that is.
async fn stop_all(open: &mut Open, connection: i64) -> Result<usize> {
    let Ok(reply) = open.ask(&Command::Running { connection }).await? else {
        return Ok(0);
    };
    let (found, _) = reply.into_batch("firstBatch")?;
    for command in found.iter() {
        // Where the number is a text, the command is one of another server's.
        let command = RawDocument::from_bytes(command).ok();
        if let Some(op) = command.and_then(|command| number(command, "opid")) {
            let _ = open.ask(&Command::KillOp(op)).await?;
        }
    }
    Ok(found.len())
}

enum User {
    None,
    Known,
    /// The server has no user for the certificate, which matters only if it needs one.
    Refused(Error),
}

/// The refusal, when there is one.
async fn scram(
    open: &mut Open,
    mechanism: Mechanism,
    database: &str,
    user: &str,
    password: &SecretString,
) -> Result<Option<Refusal>> {
    let scram = Scram::new(mechanism, user)?;
    let start = Command::SaslStart {
        database,
        mechanism: mechanism.name(),
        payload: scram.first(),
    };
    let reply = match open.ask(&start).await? {
        Ok(reply) => reply,
        Err(refusal) => return Ok(Some(refusal)),
    };
    let conversation = number(reply.body(), "conversationId").unwrap_or(1);
    let proof = scram.proof(payload(reply.body()), user, password)?;
    let mut answer = Command::SaslContinue {
        database,
        conversation,
        payload: proof.message.clone(),
    };
    let reply = match open.ask(&answer).await? {
        Ok(reply) => reply,
        Err(refusal) => return Ok(Some(refusal)),
    };
    proof.check(payload(reply.body()))?;
    if reply.body().get_bool("done").unwrap_or(false) {
        return Ok(None);
    }
    // Servers before 4.4 want one more, with nothing in it.
    answer = Command::SaslContinue {
        database,
        conversation,
        payload: Vec::new(),
    };
    match open.ask(&answer).await? {
        Ok(reply) if reply.body().get_bool("done").unwrap_or(false) => Ok(None),
        Ok(_) => Err(auth("the server did not finish the login")),
        Err(refusal) => Ok(Some(refusal)),
    }
}

fn payload(answer: &RawDocument) -> &[u8] {
    match answer.get("payload") {
        Ok(Some(RawBsonRef::Binary(payload))) => payload.bytes,
        _ => b"",
    }
}

/// The server's version, which it tells no one before the login. The question for it is also the
/// one that shows whether the server needs a login: every answer to `explain` holds the version,
/// and explaining a pipeline of no collection reads nothing.
async fn version(open: &mut Open, wire: i64, user: User) -> Result<String> {
    if wire >= V6_0 {
        match open.ask(&Command::Explain(Explained::Nothing)).await? {
            Ok(reply) => {
                if let Some(version) = version_in(reply.body(), 0) {
                    return Ok(version);
                }
            }
            Err(refusal) => needs_user(&refusal, &user)?,
        }
    }
    if let Err(refusal) = open.ask(&Command::ListDatabases).await? {
        needs_user(&refusal, &user)?;
    }
    Ok(release(wire))
}

fn needs_user(refusal: &Refusal, user: &User) -> Result<()> {
    match user {
        _ if refusal.code != Refusal::UNAUTHORIZED => Ok(()),
        User::Known => Ok(()),
        User::None => Err(auth("this server needs a user and password")),
        User::Refused(error) => Err(error.clone()),
    }
}

/// `serverInfo.version`, which a `mongos` puts one level further in.
fn version_in(document: &RawDocument, depth: u8) -> Option<String> {
    if let Ok(server) = document.get_document("serverInfo")
        && let Ok(version) = server.get_str("version")
    {
        return Some(version.to_owned());
    }
    if depth == 3 {
        return None;
    }
    document
        .iter()
        .flatten()
        .find_map(|(_, value)| match value {
            RawBsonRef::Document(inner) => version_in(inner, depth + 1),
            _ => None,
        })
}

/// The release a wire version came with.
fn release(wire: i64) -> String {
    RELEASES
        .iter()
        .find(|(version, _)| *version == wire)
        .map_or_else(
            || "newer than 9.0".to_owned(),
            |(_, name)| (*name).to_owned(),
        )
}

struct Hello {
    wire: i64,
    transactions: bool,
    primary: bool,
    names: Option<(String, u16)>,
    mechanisms: Option<Vec<String>>,
    id: Option<ConnectionId>,
}

impl Hello {
    fn read(reply: &Reply, place: &str, set_name: Option<&str>) -> Result<Self> {
        if let Some(refusal) = reply.refusal() {
            return Err(match refusal.code {
                Refusal::COMMAND_NOT_FOUND => other(
                    "this server runs a MongoDB older than 4.4.2; querydo needs 4.4.2 or newer",
                ),
                _ => refusal.into_error(),
            });
        }
        let body = reply.body();
        let Some(wire) = number(body, "maxWireVersion") else {
            return Err(other(format!(
                "the server at {place} does not answer as MongoDB"
            )));
        };
        if wire < OLDEST {
            let version = match wire {
                ..6 => "older than 3.6".to_owned(),
                _ => release(wire),
            };
            return Err(other(format!(
                "this server runs MongoDB {version}; querydo needs 4.4 or newer"
            )));
        }
        let its_set = body.get_str("setName").ok();
        if let Some(name) = set_name
            && its_set != Some(name)
        {
            return Err(other(match its_set {
                Some(its) => {
                    format!("the server at {place} is in the replica set `{its}`, not `{name}`")
                }
                None => format!("the server at {place} is in no replica set, and not in `{name}`"),
            }));
        }
        let me = body.get_str("me").ok();
        let names = body
            .get_str("primary")
            .ok()
            .filter(|name| Some(*name) != me);
        let mechanisms = body.get_array("saslSupportedMechs").ok().map(|names| {
            names
                .into_iter()
                .flatten()
                .filter_map(|name| Some(name.as_str()?.to_owned()))
                .collect()
        });
        let process = body
            .get_document("topologyVersion")
            .and_then(|version| version.get_object_id("processId"));
        let id = process.ok().zip(number(body, "connectionId"));
        Ok(Self {
            id: id.map(|(process, number)| ConnectionId { process, number }),
            wire,
            transactions: its_set.is_some() || body.get_str("msg").ok() == Some("isdbgrid"),
            primary: body.get_bool("isWritablePrimary").unwrap_or(false),
            names: names.and_then(host_port),
            mechanisms,
        })
    }
}

/// `db2.internal:27017`, `[::1]:27017`.
fn host_port(text: &str) -> Option<(String, u16)> {
    let (host, port) = text.rsplit_once(':')?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    (!host.is_empty()).then_some((host.to_ascii_lowercase(), port.parse().ok()?))
}

fn place(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn tls_failed(error: io::Error) -> Error {
    let found = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>());
    match found {
        Some(rustls::Error::InvalidMessage(_)) => qd_driver::tls::no_tls(),
        Some(found) => qd_driver::tls::handshake_error(found),
        // A MongoDB without TLS drops a hello it cannot read.
        None if error.kind() == io::ErrorKind::UnexpectedEof
            || error.kind() == io::ErrorKind::ConnectionReset =>
        {
            qd_driver::tls::no_tls()
        }
        None => network(error.to_string()),
    }
}

/// What to say of a connection that broke during a command.
fn lost(failure: &Failure) -> String {
    match failure {
        Failure::NotMongoDb => "the server sent something that is no answer of MongoDB".into(),
        Failure::Io(error) => match qd_driver::tls::find_handshake_error(error) {
            Some(Error::Tls { message, .. }) => message,
            _ if failure.closed() => "the server closed the connection".into(),
            _ => error.to_string(),
        },
    }
}

fn network(message: String) -> Error {
    Error::Connect {
        kind: ConnectErrorKind::Network,
        message,
    }
}

pub(crate) fn other(message: impl Into<String>) -> Error {
    Error::Connect {
        kind: ConnectErrorKind::Other,
        message: message.into(),
    }
}

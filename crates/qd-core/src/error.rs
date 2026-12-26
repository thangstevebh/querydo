use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{JsonProblem, MapProblem, PointId};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("{kind}: {message}")]
    Connect {
        kind: ConnectErrorKind,
        message: String,
    },
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("query cancelled")]
    Cancelled,
    /// The engine gave up waiting and cancelled the query, as for a metadata read.
    #[error("timed out after {}", seconds(.after))]
    TimedOut { after: Duration },
    #[error("connection lost: {message}")]
    ConnectionLost { message: String },
    #[error("not supported: {0}")]
    Unsupported(String),
    #[error("invalid connection settings: {0}")]
    InvalidConfig(String),
    /// A connection with the read-only flag sends only statements that read; nothing of the run was
    /// sent. `line` counts from 1 in the text that was run.
    #[error("{}", read_only(*.line, .verb, *.turns_off))]
    ReadOnly {
        line: usize,
        verb: String,
        turns_off: bool,
    },
    /// A write on a connection with the read-only flag, where there is no statement to name.
    #[error("this connection is read-only in querydo; nothing was sent to the server")]
    ReadOnlyConnection,
    /// The statement asks before it runs and was run without the confirmation; nothing of the run
    /// was sent.
    #[error(
        "line {line} is {} that needs confirmation, so nothing was sent to the server",
        with_article(.verb)
    )]
    NeedsConfirm { line: usize, verb: String },
    /// The server refused to write on a session with the read-only flag.
    #[error("{0}\nThis connection is read-only in querydo.")]
    ReadOnlyRefused(DbError),
    /// The WHERE or ORDER BY text of table data does not fit its place; nothing was sent.
    #[error("{0}")]
    Filter(FilterProblem),
    /// The JSON filter of a vector database is read before anything is sent.
    #[error("the filter {0}; nothing was sent to the server")]
    FilterJson(JsonProblem),
    /// Sorted by `key`, more than `most` points in a row have one value: past them the server can
    /// only be asked for points it has already given.
    #[error(
        "more than {most} points have the same `{key}`; add a condition to the filter to read \
         past them"
    )]
    TooManyTies { key: String, most: usize },
    /// Points like `point` were asked for by a vector it does not have; `vector` is `None` for
    /// the one without a name.
    #[error("point {point} has no {}", named_vector(.vector.as_deref()))]
    NoSuchVector {
        point: PointId,
        vector: Option<String>,
    },
    /// Points like this one were asked for, and the collection does not have it.
    #[error("the collection has no point {0}")]
    NoSuchPoint(PointId),
    /// Points were not placed.
    #[error("{0}")]
    Map(MapProblem),
    /// The server is older than the request needs; nothing was sent. `needs` names the
    /// product and version, as "Qdrant 1.12".
    #[error("this needs {needs} or later")]
    ServerTooOld { needs: String },
    /// The server reached is not the primary of its replica set, and the one it names cannot be
    /// reached. `reason` is why.
    #[error(
        "cannot connect: the server named {primary} as the primary, and that address cannot be \
         reached from here ({reason})"
    )]
    PrimaryUnreachable { primary: String, reason: String },
    /// The server closed a result that was not read for a while; what was read stays valid.
    #[error("the server dropped this result, as it does after 10 minutes without reading it")]
    ResultDropped,
    /// The collection went away while it was read.
    #[error("the collection `{0}` no longer exists")]
    NoSuchCollection(String),
    /// A pipeline is checked stage by stage before anything is sent.
    #[error("{0}")]
    Stage(StageProblem),
    /// The server refused to write in the read-only transaction table data is read in: a function
    /// in the WHERE or ORDER BY text writes.
    #[error("table data only reads; the server refused: {0}")]
    TableDataRefused(DbError),
    /// The connection dropped while a transaction was open; the server rolled it back.
    #[error(
        "the connection was lost while a transaction was open; the server rolled back {}",
        count_statements(*.statements)
    )]
    TransactionLost { statements: usize },
    /// Asked to switch between auto-commit and manual commit while a transaction is open.
    #[error(
        "a transaction is open with {}; commit or roll it back first",
        count_statements(*.statements)
    )]
    TransactionOpen { statements: usize },
    /// The SSH tunnel failed before the database was reached.
    #[error("ssh: {message}")]
    Ssh {
        stage: SshStage,
        hop: SshHop,
        message: String,
    },
    /// The SSH server's key is in no known_hosts file. Nothing was sent past the key exchange; the
    /// shell asks the user, saves `key` if they trust it, and connects again.
    #[error(
        "ssh: the authenticity of {}{} can't be established; {key_type} key fingerprint is \
         {fingerprint}",
        host_port(.host, *.port),
        reached_through(.through.as_deref())
    )]
    HostKeyUnknown {
        host: String,
        port: u16,
        /// The server in front of this one, when there is one.
        through: Option<Box<str>>,
        /// As OpenSSH names it: `ED25519`, `RSA`, `ECDSA`.
        key_type: String,
        /// `SHA256:` and the unpadded base64 of the hash, as OpenSSH prints it.
        fingerprint: String,
        /// The key as a known_hosts line holds it: `ssh-ed25519 AAAA…`.
        key: Box<str>,
    },
    /// The server's key differs from the one saved on `line` of `file`, or that line revokes it
    /// (`@revoked`). Never asked about: the user edits the file.
    #[error("ssh: {}", host_key_changed(.host, *.port, .file, *.line, *.revoked))]
    HostKeyChanged {
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
        file: PathBuf,
        /// Counts from 1.
        line: usize,
        revoked: bool,
    },
    /// The SSH login needs a secret that was not given. The CLI asks for it, the app points to Edit
    /// Connection…. `hop` says which of the connection's two SSH secrets it is.
    #[error("ssh: {secret}")]
    SshSecretMissing { hop: SshHop, secret: SshSecret },
    /// TLS with the database failed. `message` keeps the words of rustls; `problem` lets the shell
    /// add the way out.
    #[error("TLS: {message}")]
    Tls {
        problem: TlsProblem,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TlsProblem {
    /// No trusted CA signed the server's certificate: choose the CA file.
    UnknownCa,
    /// The certificate is for another host name: connect by that name, or check the CA only.
    WrongName,
    /// The server takes no TLS connections: choose a lower mode.
    NoTls,
    /// The server's certificate is X.509 version 1, which the modes that check it can't read:
    /// choose Require, or give the server a version 3 certificate.
    OldCertificate,
    Other,
}

/// Where an SSH tunnel failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SshStage {
    /// Reaching the SSH server: name, TCP, the protocol handshake.
    Connect,
    /// Reading the known_hosts files.
    HostKey,
    Auth,
    /// The server would not forward to the database, or to the next SSH server.
    Channel,
    /// `~/.ssh/config` asks for what querydo cannot do, or OpenSSH cannot read it.
    Config,
    /// The `ssh` command, which reads `~/.ssh/config`, cannot be run.
    NoCommand,
}

/// Which SSH server of the way to the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SshHop {
    /// The one that forwards to the database.
    #[default]
    Last,
    /// One in front of it.
    Jump,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshSecret {
    Password {
        user: String,
        host: String,
    },
    /// `key` as the connection names it.
    Passphrase {
        key: PathBuf,
    },
}

impl fmt::Display for SshSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password { user, host } => {
                write!(f, "the login to {user}@{host} needs a password")
            }
            Self::Passphrase { key } => write!(f, "the key {} needs a passphrase", key.display()),
        }
    }
}

fn reached_through(through: Option<&str>) -> String {
    through.map_or_else(String::new, |host| format!(", reached through {host},"))
}

fn host_port(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

fn host_key_changed(host: &str, port: u16, file: &Path, line: usize, revoked: bool) -> String {
    let file = file.display();
    if revoked {
        format!(
            "the key of {host}:{port} is revoked on line {line} of {file}; querydo will not \
             connect with it"
        )
    } else {
        format!(
            "the key of {host}:{port} changed; the saved key is on line {line} of {file}. If the \
             new key is expected, delete that line and connect again"
        )
    }
}

fn read_only(line: usize, verb: &str, turns_off: bool) -> String {
    let what = if turns_off {
        format!("{} that turns read-only mode off", with_article(verb))
    } else if verb.is_empty() {
        "not a statement that reads".to_owned()
    } else {
        with_article(verb)
    };
    format!(
        "read-only connection: querydo runs only statements that read; line {line} is {what}, \
         so nothing was sent to the server"
    )
}

fn with_article(verb: &str) -> String {
    match verb.chars().next() {
        None => "a statement".to_owned(),
        Some(first) if "AEIOU".contains(first.to_ascii_uppercase()) => format!("an {verb}"),
        Some(_) => format!("a {verb}"),
    }
}

fn named_vector(name: Option<&str>) -> String {
    match name {
        Some(name) => format!("`{name}` vector"),
        None => "vector".to_owned(),
    }
}

fn count_statements(count: usize) -> String {
    match count {
        1 => "1 statement".to_owned(),
        n => format!("{n} statements"),
    }
}

fn seconds(duration: &Duration) -> String {
    match duration.subsec_millis() {
        0 => format!("{} s", duration.as_secs()),
        _ => format!("{:.1} s", duration.as_secs_f64()),
    }
}

/// What the user types to narrow or sort table data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterField {
    Where,
    OrderBy,
}

impl fmt::Display for FilterField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Where => "WHERE",
            Self::OrderBy => "ORDER BY",
        })
    }
}

/// Why the text of a field is not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterProblem {
    pub field: FilterField,
    pub kind: FilterProblemKind,
    /// The bytes of the field's text to point at.
    pub at: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterProblemKind {
    /// `;` or a `GO` line: what follows would be another statement.
    EndsStatement,
    /// `/*! … */` of MySQL and MariaDB, which the server runs.
    ExecutableComment,
    /// A string, a comment or a quoted name that runs to the end of the text.
    NotClosed,
    /// `(` without its `)`.
    ParenthesisNotClosed,
    /// `)` without its `(`.
    ParenthesisNotOpened,
    /// A word that starts another clause, in upper case: `LIMIT`, `FOR`.
    Clause(String),
    /// With this text the statement would do more than read.
    NotARead,
}

impl fmt::Display for FilterProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the {} text ", self.field)?;
        match &self.kind {
            FilterProblemKind::EndsStatement => f.write_str("ends the statement"),
            FilterProblemKind::ExecutableComment => {
                f.write_str("has a comment the server would run")
            }
            FilterProblemKind::NotClosed => {
                f.write_str("has a string, comment or quoted name that is not closed")
            }
            FilterProblemKind::ParenthesisNotClosed => {
                f.write_str("has a parenthesis that is not closed")
            }
            FilterProblemKind::ParenthesisNotOpened => {
                f.write_str("closes a parenthesis it did not open")
            }
            FilterProblemKind::Clause(word) => write!(f, "cannot have {word}"),
            FilterProblemKind::NotARead => f.write_str("does more than read"),
        }?;
        f.write_str("; nothing was sent to the server")
    }
}

/// A stage of a pipeline that querydo does not send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageProblem {
    pub kind: StageProblemKind,
    /// Where the stage is: its number from 0, then the names and numbers on the way into a pipeline
    /// inside a stage, as `["1", "$lookup", "pipeline", "0"]`.
    pub path: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageProblemKind {
    /// It writes to a collection.
    Writes(String),
    /// It waits for changes and never ends.
    NeverEnds(String),
    /// Not a stage querydo knows to read only. `near` is the known one with almost its name.
    Unknown {
        stage: String,
        near: Option<&'static str>,
    },
    /// A stage is an object with one key.
    NotOneKey,
}

impl fmt::Display for StageProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}; nothing was sent to the server", self.kind)
    }
}

impl fmt::Display for StageProblemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Writes(stage) => write!(
                f,
                "{stage} writes to a collection, and querydo only reads from MongoDB"
            ),
            Self::NeverEnds(stage) => {
                write!(f, "{stage} never ends, so querydo does not run it")
            }
            Self::Unknown { stage, near } => {
                write!(f, "querydo does not know {stage}")?;
                near.map_or(Ok(()), |near| write!(f, " (did you mean {near}?)"))
            }
            Self::NotOneKey => {
                f.write_str("a stage is an object with one key, the name of the stage")
            }
        }
    }
}

/// `Auth` stands apart so the user is told "wrong password", not "cannot connect".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectErrorKind {
    Network,
    Auth,
    Other,
}

impl fmt::Display for ConnectErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Network => "network error",
            Self::Auth => "authentication failed",
            Self::Other => "cannot connect",
        })
    }
}

/// An error the server returned for one statement, word for word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbError {
    /// SQLSTATE (PostgreSQL), error number (MySQL), extended result code (SQLite) or the name of the
    /// error (MongoDB).
    pub code: Option<String>,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    /// Character position in the statement, when the server reports one (PostgreSQL).
    pub position: Option<u32>,
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(code) = &self.code {
            write!(f, " ({code})")?;
        }
        if let Some(detail) = &self.detail {
            write!(f, "\nDETAIL: {detail}")?;
        }
        if let Some(hint) = &self.hint {
            write!(f, "\nHINT: {hint}")?;
        }
        Ok(())
    }
}

impl std::error::Error for DbError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn db_error(message: &str) -> DbError {
        DbError {
            code: None,
            message: message.into(),
            detail: None,
            hint: None,
            position: None,
        }
    }

    #[test]
    fn connect_error_names_its_kind() {
        let err = Error::Connect {
            kind: ConnectErrorKind::Auth,
            message: r#"password authentication failed for user "qd""#.into(),
        };
        assert_eq!(
            err.to_string(),
            r#"authentication failed: password authentication failed for user "qd""#
        );
        let err = Error::Connect {
            kind: ConnectErrorKind::Network,
            message: "Connection refused (os error 61)".into(),
        };
        assert_eq!(
            err.to_string(),
            "network error: Connection refused (os error 61)"
        );
    }

    #[test]
    fn database_error_keeps_server_text() {
        let err = Error::from(db_error("division by zero"));
        assert_eq!(err.to_string(), "division by zero");

        let err = Error::Database(DbError {
            code: Some("23505".into()),
            message: r#"duplicate key value violates unique constraint "users_pkey""#.into(),
            detail: Some("Key (id)=(1) already exists.".into()),
            hint: Some("Pick another id.".into()),
            position: None,
        });
        assert_eq!(
            err.to_string(),
            "duplicate key value violates unique constraint \"users_pkey\" (23505)\n\
             DETAIL: Key (id)=(1) already exists.\n\
             HINT: Pick another id."
        );
    }

    #[test]
    fn table_data_errors_name_the_field() {
        let problem = |field, kind| {
            Error::Filter(FilterProblem {
                field,
                kind,
                at: 0..1,
            })
        };
        assert_eq!(
            problem(FilterField::Where, FilterProblemKind::EndsStatement).to_string(),
            "the WHERE text ends the statement; nothing was sent to the server"
        );
        assert_eq!(
            problem(
                FilterField::OrderBy,
                FilterProblemKind::Clause("LIMIT".into())
            )
            .to_string(),
            "the ORDER BY text cannot have LIMIT; nothing was sent to the server"
        );
        assert_eq!(
            Error::TableDataRefused(db_error("cannot execute DELETE in a read-only transaction"))
                .to_string(),
            "table data only reads; the server refused: cannot execute DELETE in a read-only \
             transaction"
        );
    }

    #[test]
    fn other_errors_read_plainly() {
        assert_eq!(Error::Cancelled.to_string(), "query cancelled");
        let after = |millis| Error::TimedOut {
            after: Duration::from_millis(millis),
        };
        assert_eq!(after(30_000).to_string(), "timed out after 30 s");
        assert_eq!(after(1_500).to_string(), "timed out after 1.5 s");
        assert_eq!(
            Error::ConnectionLost {
                message: "server closed the connection unexpectedly".into()
            }
            .to_string(),
            "connection lost: server closed the connection unexpectedly"
        );
        assert_eq!(
            Error::Unsupported("manual transactions".into()).to_string(),
            "not supported: manual transactions"
        );
        assert_eq!(
            Error::InvalidConfig("missing path".into()).to_string(),
            "invalid connection settings: missing path"
        );
    }

    #[test]
    fn point_errors_say_nothing_was_sent_or_how_to_read_on() {
        assert_eq!(
            Error::FilterJson(JsonProblem::Syntax {
                message: "expected `,` or `}`".into(),
                line: 1,
                column: 29
            })
            .to_string(),
            "the filter is not valid JSON: expected `,` or `}` at line 1, character 29; nothing \
             was sent to the server"
        );
        assert_eq!(
            Error::FilterJson(JsonProblem::NotObject).to_string(),
            "the filter is not a JSON object; nothing was sent to the server"
        );
        assert_eq!(
            Error::TooManyTies {
                key: "price".into(),
                most: 50_000
            }
            .to_string(),
            "more than 50000 points have the same `price`; add a condition to the filter to read \
             past them"
        );
        let without = |vector: Option<&str>| Error::NoSuchVector {
            point: PointId::Number(2),
            vector: vector.map(Into::into),
        };
        assert_eq!(
            without(Some("image")).to_string(),
            "point 2 has no `image` vector"
        );
        assert_eq!(without(None).to_string(), "point 2 has no vector");
        assert_eq!(
            Error::NoSuchPoint(PointId::Number(9)).to_string(),
            "the collection has no point 9"
        );
    }

    #[test]
    fn document_errors_say_what_happened_to_the_result_or_the_stage() {
        assert_eq!(
            Error::PrimaryUnreachable {
                primary: "db2.internal:27017".into(),
                reason: "no address found".into(),
            }
            .to_string(),
            "cannot connect: the server named db2.internal:27017 as the primary, and that address \
             cannot be reached from here (no address found)"
        );
        let stage = |kind| {
            Error::Stage(StageProblem {
                kind,
                path: vec!["0".into()],
            })
            .to_string()
        };
        assert_eq!(
            stage(StageProblemKind::Writes("$out".into())),
            "$out writes to a collection, and querydo only reads from MongoDB; nothing was sent \
             to the server"
        );
        assert_eq!(
            stage(StageProblemKind::Unknown {
                stage: "$grop".into(),
                near: Some("$group"),
            }),
            "querydo does not know $grop (did you mean $group?); nothing was sent to the server"
        );
        assert_eq!(
            stage(StageProblemKind::NeverEnds("$changeStream".into())),
            "$changeStream never ends, so querydo does not run it; nothing was sent to the server"
        );
    }

    #[test]
    fn safety_errors_name_the_line() {
        let read_only = |verb: &str, turns_off| Error::ReadOnly {
            line: 3,
            verb: verb.into(),
            turns_off,
        };
        assert_eq!(
            read_only("UPDATE", false).to_string(),
            "read-only connection: querydo runs only statements that read; line 3 is an \
             UPDATE, so nothing was sent to the server"
        );
        assert!(
            read_only("DELETE", false)
                .to_string()
                .contains("line 3 is a DELETE,")
        );
        assert!(
            read_only("SET", true)
                .to_string()
                .contains("line 3 is a SET that turns read-only mode off,")
        );
        assert!(
            read_only("", false)
                .to_string()
                .contains("line 3 is not a statement that reads,")
        );
        assert_eq!(
            Error::NeedsConfirm {
                line: 1,
                verb: "DROP".into()
            }
            .to_string(),
            "line 1 is a DROP that needs confirmation, so nothing was sent to the server"
        );
        let refused = Error::ReadOnlyRefused(DbError {
            code: Some("25006".into()),
            ..db_error("cannot execute nextval() in a read-only transaction")
        });
        assert_eq!(
            refused.to_string(),
            "cannot execute nextval() in a read-only transaction (25006)\n\
             This connection is read-only in querydo."
        );
        assert_eq!(
            Error::TransactionLost { statements: 3 }.to_string(),
            "the connection was lost while a transaction was open; the server rolled back 3 \
             statements"
        );
        assert_eq!(
            Error::TransactionOpen { statements: 1 }.to_string(),
            "a transaction is open with 1 statement; commit or roll it back first"
        );
    }

    #[test]
    fn tls_errors_say_which_check_failed() {
        assert_eq!(
            Error::Tls {
                problem: TlsProblem::UnknownCa,
                message: "invalid peer certificate: UnknownIssuer".into(),
            }
            .to_string(),
            "TLS: invalid peer certificate: UnknownIssuer"
        );
        assert_eq!(
            Error::Tls {
                problem: TlsProblem::NoTls,
                message: "the server does not accept TLS connections".into(),
            }
            .to_string(),
            "TLS: the server does not accept TLS connections"
        );
    }

    #[test]
    fn ssh_errors_say_which_stage_failed() {
        assert_eq!(
            Error::Ssh {
                stage: SshStage::Connect,
                hop: SshHop::Last,
                message: "cannot reach bastion.example.com:22: connection refused".into(),
            }
            .to_string(),
            "ssh: cannot reach bastion.example.com:22: connection refused"
        );
        let unknown = |through: Option<&str>| Error::HostKeyUnknown {
            host: "bastion.example.com".into(),
            port: 22,
            through: through.map(Into::into),
            key_type: "ED25519".into(),
            fingerprint: "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".into(),
            key: "ssh-ed25519 AAAA".into(),
        };
        assert_eq!(
            unknown(None).to_string(),
            "ssh: the authenticity of bastion.example.com:22 can't be established; ED25519 key \
             fingerprint is SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8"
        );
        assert_eq!(
            unknown(Some("jump.example.com")).to_string(),
            "ssh: the authenticity of bastion.example.com:22, reached through jump.example.com, \
             can't be established; ED25519 key fingerprint is \
             SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8"
        );
        let changed = |revoked| Error::HostKeyChanged {
            host: "bastion.example.com".into(),
            port: 22,
            key_type: "ED25519".into(),
            fingerprint: "SHA256:x".into(),
            file: PathBuf::from("/Users/me/.ssh/known_hosts"),
            line: 14,
            revoked,
        };
        assert_eq!(
            changed(false).to_string(),
            "ssh: the key of bastion.example.com:22 changed; the saved key is on line 14 of \
             /Users/me/.ssh/known_hosts. If the new key is expected, delete that line and connect \
             again"
        );
        assert_eq!(
            changed(true).to_string(),
            "ssh: the key of bastion.example.com:22 is revoked on line 14 of \
             /Users/me/.ssh/known_hosts; querydo will not connect with it"
        );
        assert_eq!(
            Error::SshSecretMissing {
                hop: SshHop::Last,
                secret: SshSecret::Passphrase {
                    key: PathBuf::from("~/.ssh/id_ed25519"),
                },
            }
            .to_string(),
            "ssh: the key ~/.ssh/id_ed25519 needs a passphrase"
        );
        assert_eq!(
            Error::SshSecretMissing {
                hop: SshHop::Last,
                secret: SshSecret::Password {
                    user: "deploy".into(),
                    host: "bastion.example.com".into(),
                },
            }
            .to_string(),
            "ssh: the login to deploy@bastion.example.com needs a password"
        );
    }
}

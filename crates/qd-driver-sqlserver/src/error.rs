//! `tiberius` errors as `qd-core` errors.

use qd_core::{ConnectErrorKind, DbError, Error, TlsProblem};
use qd_driver::tls::CertificateFailure;
use tiberius::error::{Error as TdsError, TokenError};

/// `Login failed for user …`: SQL Server words a wrong password and an unknown user the same.
const LOGIN_FAILED: u32 = 18_456;
/// From this severity on the server ends the connection.
pub(crate) const FATAL_CLASS: u8 = 20;

pub(crate) fn connect_error(error: TdsError, failure: &CertificateFailure) -> Error {
    if let Some(tls) = failure.take() {
        return tls;
    }
    let (kind, message) = match error {
        TdsError::Server(error) => {
            let kind = if error.code() == LOGIN_FAILED {
                ConnectErrorKind::Auth
            } else {
                ConnectErrorKind::Other
            };
            (kind, server_text(&error))
        }
        TdsError::Io { message, .. } => (ConnectErrorKind::Network, message),
        TdsError::Tls(message) => {
            return Error::Tls {
                problem: TlsProblem::Other,
                message,
            };
        }
        // Asked for TLS; the server has no certificate.
        TdsError::Protocol(text) if text.contains("does not allow the requested encryption") => {
            return qd_driver::tls::no_tls();
        }
        TdsError::Routing { host, port } => (
            ConnectErrorKind::Other,
            format!(
                "the server sends the connection on to {host}:{port}, which querydo does not \
                 follow; connect to that address"
            ),
        ),
        other => (ConnectErrorKind::Other, other.to_string()),
    };
    Error::Connect { kind, message }
}

/// `Message (number)`, as the other drivers write a server's refusal.
pub(crate) fn server_text(error: &TokenError) -> String {
    format!("{} ({})", error.message(), error.code())
}

pub(crate) fn database(error: &TokenError) -> Error {
    Error::Database(DbError {
        code: Some(error.code().to_string()),
        message: error.message().to_owned(),
        detail: Some(detail(error)),
        hint: None,
        position: None,
    })
}

/// Where the error came from, in the words SQL Server's own tools use. The line counts from the
/// start of the statement sent.
fn detail(error: &TokenError) -> String {
    let mut text = format!("Level {}, State {}", error.class(), error.state());
    if !error.procedure().is_empty() {
        text.push_str(&format!(", Procedure {}", error.procedure()));
    }
    text.push_str(&format!(", Line {}", error.line()));
    text
}

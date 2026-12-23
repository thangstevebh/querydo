//! `mysql_async` errors as `qd-core` errors.

use mysql_async::{DriverError, IoError, ServerError};
use qd_core::{ConnectErrorKind, DbError, Error, TlsProblem};

/// `ER_QUERY_INTERRUPTED`: the statement was stopped by `KILL QUERY`.
pub(crate) const QUERY_INTERRUPTED: u16 = 1317;
const ACCESS_DENIED: u16 = 1045;
const ACCESS_DENIED_NO_PASSWORD: u16 = 1698;

pub(crate) fn connect_error(error: mysql_async::Error) -> Error {
    if let Some(tls) = qd_driver::tls::find_handshake_error(&error) {
        return tls;
    }
    let (kind, message) = match error {
        mysql_async::Error::Server(error) => {
            let kind = if [ACCESS_DENIED, ACCESS_DENIED_NO_PASSWORD].contains(&error.code) {
                ConnectErrorKind::Auth
            } else {
                ConnectErrorKind::Other
            };
            (kind, format!("{} ({})", error.message, error.code))
        }
        // MySQL names this plugin for a user that does not exist, instead of refusing outright.
        mysql_async::Error::Driver(DriverError::UnknownAuthPlugin { name })
            if name == "sha256_password" =>
        {
            (
                ConnectErrorKind::Auth,
                "access denied (the server asked for sha256_password, which MySQL does for a \
                 user that does not exist)"
                    .to_owned(),
            )
        }
        mysql_async::Error::Driver(DriverError::UnknownAuthPlugin { name }) => (
            ConnectErrorKind::Other,
            format!(
                "the server asks for the authentication plugin {name}, which querydo does not support"
            ),
        ),
        // The server cannot tell a wrong password from one it has not cached since it started:
        // both end in a request for the full password.
        mysql_async::Error::Driver(DriverError::ServerPublicKeyRefused) => (
            ConnectErrorKind::Other,
            "MySQL wants the full password (it is wrong, or the server has not cached it since \
             it started) and the connection is not encrypted; add ?get_server_public_key=on to \
             send it encrypted with the server's key"
                .to_owned(),
        ),
        // Asked for TLS (`Prefer` has gone on without it in `open`).
        mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer) => {
            return qd_driver::tls::no_tls();
        }
        mysql_async::Error::Io(IoError::Tls(error)) => {
            return Error::Tls {
                problem: TlsProblem::Other,
                message: error.to_string(),
            };
        }
        mysql_async::Error::Io(error) => (ConnectErrorKind::Network, error.to_string()),
        other => (ConnectErrorKind::Other, other.to_string()),
    };
    Error::Connect { kind, message }
}

pub(crate) fn database(error: ServerError, sql: &str) -> Error {
    Error::Database(DbError {
        code: Some(error.code.to_string()),
        position: position(sql, &error.message),
        message: error.message,
        detail: None,
        hint: None,
    })
}

/// A syntax error names the rest of the statement from the failing token:
/// `… near '<rest>' at line N`. The position counts characters from 1, as PostgreSQL does, and
/// is left out whenever it could be wrong.
fn position(sql: &str, message: &str) -> Option<u32> {
    let start = message.find(" near '")? + " near '".len();
    let end = message.rfind("' at line ")?;
    let line: usize = message[end + "' at line ".len()..].trim().parse().ok()?;
    let rest = message.get(start..end)?;
    let at = if !maybe_cut(rest) && sql.ends_with(rest) {
        sql.len() - rest.len()
    } else {
        let wanted = rest.strip_suffix("...").unwrap_or(rest);
        if wanted.is_empty() {
            return None;
        }
        let mut found = sql
            .match_indices(wanted)
            .map(|(at, _)| at)
            .filter(|at| sql[..*at].matches('\n').count() + 1 == line);
        let at = found.next()?;
        if found.next().is_some() {
            return None;
        }
        at
    };
    u32::try_from(sql[..at].chars().count() + 1).ok()
}

/// MySQL cuts the quoted rest at 80 bytes without a mark; MariaDB cuts it and adds `...`.
fn maybe_cut(rest: &str) -> bool {
    rest.len() >= 80 || rest.ends_with("...")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(rest: &str, line: u32) -> String {
        format!(
            "You have an error in your SQL syntax; check the manual that corresponds to your \
             MySQL server version for the right syntax to use near '{rest}' at line {line}"
        )
    }

    #[test]
    fn positions_from_the_quoted_rest() {
        assert_eq!(position("selec 1", &near("selec 1", 1)), Some(1));
        let sql = "select 'ẅ', nope nope";
        assert_eq!(position(sql, &near("nope", 1)), Some(18));
        assert_eq!(position("select 1 +", &near("", 1)), Some(11));
        assert_eq!(position("select 1,\n  2 2", &near("2", 2)), Some(15));
        let other = "Unknown column 'x' in 'field list'";
        assert_eq!(position("select 1", other), None);
    }

    #[test]
    fn a_cut_rest_is_searched_on_its_line() {
        let sql = format!("select 1 frm t where a = '{}'", "x".repeat(100));
        let rest = &sql["select 1 ".len()..];
        assert_eq!(position(&sql, &near(&rest[..80], 1)), Some(10), "MySQL");
        let mariadb = format!("{}...", &rest[..50]);
        assert_eq!(position(&sql, &near(&mariadb, 1)), Some(10), "MariaDB");

        let line = format!("selec 1 from t where a = '{}'", "y".repeat(90));
        let sql = format!("{line}\n{line}");
        assert_eq!(position(&sql, &near(&line[..80], 1)), Some(1));
        let second = u32::try_from(line.len() + 2).unwrap();
        assert_eq!(position(&sql, &near(&line[..80], 2)), Some(second));
        assert_eq!(position(&sql, &near(&line[..80], 3)), None);
        let same_line = format!("{line} {line}");
        assert_eq!(position(&same_line, &near(&line[..80], 1)), None);
    }
}

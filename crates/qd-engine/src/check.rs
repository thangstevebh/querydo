//! Checks the statements of a script in order, for `qd check` and `qd mcp`: one rule about names,
//! and one wording of why a statement was not checked.

use qd_core::{Checked, DbKind, Unchecked};

use crate::{Metadata, language};

/// Nothing runs, so from the first statement that would change what later ones see, the server's
/// "no such table" may be about a name the script makes itself, and only the syntax counts.
pub struct ScriptCheck<'a> {
    metadata: &'a Metadata,
    origin: u64,
    kind: DbKind,
    names: bool,
}

impl<'a> ScriptCheck<'a> {
    /// `origin` as for [`Metadata::check`]: scripts checked at the same time need one each.
    pub fn new(metadata: &'a Metadata, origin: u64, kind: DbKind) -> Self {
        Self {
            metadata,
            origin,
            kind,
            names: true,
        }
    }

    /// Checks the statement after the ones given so far.
    pub async fn next(&mut self, sql: &str) -> Checked {
        let checked = self.metadata.check(self.origin, sql, self.names).await;
        if self.names
            && (language::changes_session_view(sql, self.kind)
                || language::changes_schema(sql, self.kind))
        {
            self.names = false;
        }
        checked
    }

    /// Whether a name the server does not have is an error in the next statement.
    pub fn checks_names(&self) -> bool {
        self.names
    }
}

/// Why a statement was not checked, in the app's words. `product` is the server as it named itself.
pub fn unchecked_text(reason: Unchecked, product: &str, sql: &str, kind: DbKind) -> String {
    match reason {
        Unchecked::NotPreparable => format!(
            "{product} cannot check {} without running it.",
            language::leading_words(sql, kind).unwrap_or_else(|| "this statement".to_owned())
        ),
        Unchecked::TimedOut => "the server took more than 5 s to answer.".to_owned(),
        Unchecked::TooLong => "the statement is longer than 64 KB.".to_owned(),
        Unchecked::Password => {
            "the statement contains a password, so it is not sent before it runs.".to_owned()
        }
        Unchecked::Unsupported => format!("{product} cannot check this statement."),
        Unchecked::NotConnected
        | Unchecked::ConnectionLost
        | Unchecked::Empty
        | Unchecked::Replaced
        | Unchecked::Failed => "the server could not check it.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reasons_name_the_server() {
        for (reason, product, sql, kind, text) in [
            (
                Unchecked::NotPreparable,
                "SQL Server",
                "create view v as select 1",
                DbKind::SqlServer,
                "SQL Server cannot check CREATE VIEW without running it.",
            ),
            (
                Unchecked::NotPreparable,
                "MySQL",
                "use qd_test",
                DbKind::MySql,
                "MySQL cannot check USE without running it.",
            ),
            (
                Unchecked::TooLong,
                "PostgreSQL",
                "select 1",
                DbKind::Postgres,
                "the statement is longer than 64 KB.",
            ),
        ] {
            assert_eq!(unchecked_text(reason, product, sql, kind), text);
        }
    }
}

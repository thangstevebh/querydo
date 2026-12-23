use qd_core::DbKind;

use crate::complete::name_value;
use crate::split::split_tokens;
use crate::token::{Token, TokenKind, tokenize};

/// What running one statement does, as far as its words tell. Never an error, whatever the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    /// The statement's first word in upper case: `SELECT`, `UPDATE`, `SET`. Inside a MySQL
    /// `/*! … */`, the first word inside. After `WITH`, the word of a CTE that is not a read, else
    /// of the statement the CTEs lead to; after MariaDB `SET STATEMENT … FOR`, the word after
    /// `FOR`. Empty for a statement of comments only.
    pub verb: String,
    pub danger: Option<Danger>,
    pub read: ReadCheck,
    pub transaction: TxEffect,
}

/// A statement that asks before it runs. Names are as the server reads them, qualified as written;
/// `None` when the statement names more than one, or none it could read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Danger {
    UpdateWithoutWhere {
        table: Option<String>,
    },
    DeleteWithoutWhere {
        table: Option<String>,
    },
    /// `object` is what `DROP` names, in upper case: `TABLE`, `MATERIALIZED VIEW`, `INDEX`;
    /// empty when the statement names no kind of object it knows.
    Drop {
        object: String,
        name: Option<String>,
    },
    Truncate {
        table: Option<String>,
    },
    /// `object` and `name` are what `ALTER` changes; `dropped` what goes, in upper case:
    /// `COLUMN`, `CONSTRAINT`, `PARTITION`, `DEFAULT`, `PRIMARY KEY`.
    AlterDrop {
        object: String,
        name: Option<String>,
        dropped: String,
    },
}

impl Danger {
    /// What the question names the statement by: `DELETE without WHERE`, `DROP TABLE`,
    /// `ALTER TABLE … DROP`.
    pub fn title(&self) -> String {
        let kind = |word: &str, object: &str| match object {
            "" => word.to_owned(),
            object => format!("{word} {object}"),
        };
        match self {
            Self::UpdateWithoutWhere { .. } => "UPDATE without WHERE".to_owned(),
            Self::DeleteWithoutWhere { .. } => "DELETE without WHERE".to_owned(),
            Self::Drop { object, .. } => kind("DROP", object),
            Self::Truncate { .. } => "TRUNCATE".to_owned(),
            Self::AlterDrop { object, .. } => format!("{} … DROP", kind("ALTER", object)),
        }
    }
}

/// Whether a connection with the read-only flag may send the statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadCheck {
    /// In the list of statements that read.
    Reads,
    /// Turns the session's read-only mode off, for the session, the transaction or itself.
    TurnsOffReadOnly,
    /// Anything else, known or not.
    NotARead,
}

/// What the statement does to the transaction, for manual commit and `--single-transaction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxEffect {
    /// `BEGIN`, `START TRANSACTION`.
    Begins,
    /// `COMMIT`, `ROLLBACK`, `END`, `ABORT`; PostgreSQL `PREPARE TRANSACTION`.
    Ends,
    /// `SAVEPOINT`, `RELEASE`, `ROLLBACK TO`.
    Savepoint,
    /// `SET TRANSACTION …`: sets the transaction about to start.
    SetsNextTransaction,
    /// MySQL, MariaDB: commits the open transaction before it runs (DDL, `LOCK TABLES`,
    /// `SET autocommit = 1` …).
    ImplicitCommit,
    /// Cannot run inside a transaction: PostgreSQL `VACUUM`, `CREATE DATABASE`,
    /// `… CONCURRENTLY`, `ALTER SYSTEM`, `DISCARD ALL`; SQLite `VACUUM`, `PRAGMA`.
    NoTransaction,
    Other,
}

/// Reads `statement`, one statement as `split` gives it. Text holding more than one is read as
/// each of them: the worst read check, the first danger, the first effect on the transaction.
/// T-SQL text needs no `;` between statements (`SELECT 1 DELETE FROM t`), so it is also cut at
/// the words that start one.
pub fn classify(statement: &str, kind: DbKind) -> Class {
    let tokens = tokenize(statement, kind);
    let parts = split_tokens(statement, &tokens, kind);
    let reader = Classifier { kind };
    let whole = || reader.part(&significant_tokens(statement, &tokens, kind));
    if parts.len() <= 1 {
        return whole();
    }
    let classes: Vec<Class> = parts
        .iter()
        .map(|part| reader.part(&significant(part.text(statement), kind)))
        .collect();
    // A MySQL routine body under the client's `DELIMITER` holds `;` that end nothing.
    if kind != DbKind::SqlServer && classes[0].verb == "CREATE" {
        return whole();
    }
    combine(classes)
}

/// How many statements `text` holds: the parts `split` gives, and on SQL Server also those
/// T-SQL runs one after the other without a `;` (`SELECT 1 SELECT 2`), as `classify` cuts them.
pub fn statement_count(text: &str, kind: DbKind) -> usize {
    let tokens = tokenize(text, kind);
    let parts = split_tokens(text, &tokens, kind);
    if kind != DbKind::SqlServer {
        return parts.len();
    }
    parts
        .iter()
        .map(|part| tsql_statements(&significant(part.text(text), kind)).len())
        .sum()
}

/// Whether every statement of `text` only reads and leaves the session as it found it, so the same
/// query on a new session reads the same rows: `SELECT`, `WITH`, `VALUES`, `TABLE`, `SHOW`,
/// `EXPLAIN`, `DESCRIBE` that pass the read check. `SET`, `USE`, `PRAGMA`, `DECLARE`, `ATTACH`,
/// cursors, procedures, transaction statements and writes do not, nor a statement with `INTO` (a
/// table or a variable), PostgreSQL `set_config(…)` or a MySQL `:=`. Comments only do.
pub fn only_plain_reads(text: &str, kind: DbKind) -> bool {
    const VERBS: [&str; 9] = [
        "", "SELECT", "WITH", "VALUES", "TABLE", "SHOW", "EXPLAIN", "DESCRIBE", "DESC",
    ];
    let reader = Classifier { kind };
    let plain = |tokens: &[Tok]| {
        let class = reader.statement(tokens, 0);
        class.read == ReadCheck::Reads
            && VERBS.contains(&class.verb.as_str())
            && !tokens.iter().any(|token| token.is("INTO"))
            && !(kind == DbKind::Postgres && tokens.iter().any(|token| token.is("set_config")))
            && !(kind == DbKind::MySql
                && tokens
                    .windows(2)
                    .any(|pair| pair[0].is_symbol(":") && pair[1].is_symbol("=")))
    };
    let tokens = tokenize(text, kind);
    split_tokens(text, &tokens, kind).iter().all(|part| {
        let tokens = significant(part.text(text), kind);
        if kind == DbKind::SqlServer {
            tsql_statements(&tokens).into_iter().all(plain)
        } else {
            plain(&tokens)
        }
    })
}

fn combine(classes: Vec<Class>) -> Class {
    let read = classes
        .iter()
        .map(|class| class.read)
        .fold(ReadCheck::Reads, worst);
    let verb = classes
        .iter()
        .find(|class| class.read == read)
        .map(|class| class.verb.clone())
        .unwrap_or_default();
    Class {
        verb,
        danger: classes.iter().find_map(|class| class.danger.clone()),
        read,
        transaction: classes
            .iter()
            .map(|class| class.transaction)
            .find(|effect| *effect != TxEffect::Other)
            .unwrap_or(TxEffect::Other),
    }
}

fn worst(a: ReadCheck, b: ReadCheck) -> ReadCheck {
    let rank = |check| match check {
        ReadCheck::Reads => 0,
        ReadCheck::NotARead => 1,
        ReadCheck::TurnsOffReadOnly => 2,
    };
    if rank(b) > rank(a) { b } else { a }
}

/// A token that carries something for the server, with its text.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tok<'a> {
    pub kind: TokenKind,
    pub text: &'a str,
}

impl Tok<'_> {
    pub fn is(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }

    pub fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }

    pub fn is_symbol(&self, symbol: &str) -> bool {
        self.kind == TokenKind::Other && self.text == symbol
    }

    /// A word or quoted name in lower case, without its quotes: how the servers compare
    /// variable names.
    fn loose_name(&self) -> Option<String> {
        match self.kind {
            TokenKind::Word => Some(self.text.to_ascii_lowercase()),
            TokenKind::QuotedIdentifier => {
                let inner = self.text.get(1..self.text.len().saturating_sub(1))?;
                Some(inner.to_ascii_lowercase())
            }
            _ => None,
        }
    }
}

/// Tokens other than whitespace, comments and delimiters, with what a MySQL `/*! … */` or
/// MariaDB `/*M! … */` holds in its place: the server runs it.
pub(crate) fn significant(text: &str, kind: DbKind) -> Vec<Tok<'_>> {
    significant_tokens(text, &tokenize(text, kind), kind)
}

fn significant_tokens<'a>(text: &'a str, tokens: &[Token], kind: DbKind) -> Vec<Tok<'a>> {
    let mut out = Vec::new();
    for token in tokens {
        let piece = &text[token.range.clone()];
        match token.kind {
            TokenKind::Whitespace
            | TokenKind::LineComment
            | TokenKind::BlockComment
            | TokenKind::Delimiter
            | TokenKind::DelimiterCommand
            | TokenKind::BatchSeparator => {}
            TokenKind::ExecutableComment => {
                out.extend(significant(executable_body(piece), kind));
            }
            token_kind => out.push(Tok {
                kind: token_kind,
                text: piece,
            }),
        }
    }
    out
}

/// What `/*!50001 … */` or `/*M!100100 … */` runs, without the version.
fn executable_body(comment: &str) -> &str {
    let inner = comment
        .strip_prefix("/*M!")
        .or_else(|| comment.strip_prefix("/*!"))
        .unwrap_or(comment);
    let inner = inner.trim_start_matches(|c: char| c.is_ascii_digit());
    inner.strip_suffix("*/").unwrap_or(inner)
}

/// After this many statements inside statements (CTEs, `EXPLAIN ANALYZE`, `SET STATEMENT`), the
/// rest reads as not a read: deep enough for any real query, short of the stack.
const MAX_LEVEL: usize = 32;

/// The variables that hold read-only mode: PostgreSQL, MySQL 8, MariaDB 11.8 and 10.11.
const READ_ONLY_VARIABLES: [&str; 3] = [
    "default_transaction_read_only",
    "transaction_read_only",
    "tx_read_only",
];

/// Words naming a kind of object after `DROP` or `ALTER`.
const OBJECT_WORDS: [&str; 54] = [
    "ACCESS",
    "AGGREGATE",
    "CAST",
    "CLASS",
    "COLLATION",
    "CONFIGURATION",
    "CONVERSION",
    "DATA",
    "DATABASE",
    "DICTIONARY",
    "DOMAIN",
    "EVENT",
    "EXTENSION",
    "FAMILY",
    "FOREIGN",
    "FUNCTION",
    "GROUP",
    "INDEX",
    "LANGUAGE",
    "LOGFILE",
    "MAPPING",
    "MATERIALIZED",
    "METHOD",
    "OPERATOR",
    "OWNED",
    "PARSER",
    "POLICY",
    "PREPARE",
    "PROC",
    "PROCEDURAL",
    "PROCEDURE",
    "PUBLICATION",
    "REFERENCE",
    "RESOURCE",
    "ROLE",
    "ROUTINE",
    "RULE",
    "SCHEMA",
    "SEARCH",
    "SEQUENCE",
    "SERVER",
    "SPATIAL",
    "STATISTICS",
    "SUBSCRIPTION",
    "SYNONYM",
    "SYSTEM",
    "TABLE",
    "TABLESPACE",
    "TEMPLATE",
    "TEXT",
    "TRANSFORM",
    "TRIGGER",
    "TYPE",
    "VIEW",
];

/// What `ALTER … DROP` may name before the thing it drops; anything else drops a column.
const DROPPED_WORDS: [&str; 15] = [
    "ATTRIBUTE",
    "CHECK",
    "COLUMN",
    "CONSTRAINT",
    "DEFAULT",
    "EXPRESSION",
    "FOREIGN",
    "IDENTITY",
    "INDEX",
    "KEY",
    "NOT",
    "PARTITION",
    "PRIMARY",
    "SUBPARTITION",
    "VALUE",
];

/// Words that start a T-SQL statement. All are reserved, so none is a bare name.
const TSQL_STARTERS: &[&str] = &[
    "ALTER",
    "BACKUP",
    "BEGIN",
    "BREAK",
    "BULK",
    "CHECKPOINT",
    "CLOSE",
    "COMMIT",
    "CONTINUE",
    "CREATE",
    "DBCC",
    "DEALLOCATE",
    "DECLARE",
    "DELETE",
    "DENY",
    "DROP",
    "ELSE",
    "END",
    "EXEC",
    "EXECUTE",
    "FETCH",
    "GOTO",
    "GRANT",
    "IF",
    "INSERT",
    "KILL",
    "MERGE",
    "OPEN",
    "PRINT",
    "RAISERROR",
    "READTEXT",
    "RECONFIGURE",
    "RESTORE",
    "RETURN",
    "REVERT",
    "REVOKE",
    "ROLLBACK",
    "SAVE",
    "SELECT",
    "SET",
    "SETUSER",
    "SHUTDOWN",
    "TRUNCATE",
    "UPDATE",
    "UPDATETEXT",
    "USE",
    "WAITFOR",
    "WHILE",
    "WRITETEXT",
];

/// T-SQL statements that start with a word that is not reserved, by their first two words.
const TSQL_UNRESERVED_STARTERS: [(&str, &str); 7] = [
    ("DISABLE", "TRIGGER"),
    ("ENABLE", "TRIGGER"),
    ("END", "CONVERSATION"),
    ("GET", "CONVERSATION"),
    ("MOVE", "CONVERSATION"),
    ("RECEIVE", "TOP"),
    ("SEND", "ON"),
];

/// What `CREATE`, `ALTER` make in T-SQL that runs to the end of the batch.
const TSQL_ROUTINES: [&str; 5] = ["PROC", "PROCEDURE", "FUNCTION", "TRIGGER", "VIEW"];

/// Words that start a statement a CTE, `EXPLAIN` or MariaDB `ANALYZE` can lead to.
const QUERY_WORDS: [&str; 8] = [
    "SELECT", "WITH", "VALUES", "TABLE", "INSERT", "UPDATE", "DELETE", "REPLACE",
];

struct Classifier {
    kind: DbKind,
}

impl Classifier {
    /// One part as `split` gives it.
    fn part(&self, tokens: &[Tok]) -> Class {
        if self.kind != DbKind::SqlServer {
            return self.statement(tokens, 0);
        }
        let statements = tsql_statements(tokens);
        if statements.len() == 1 {
            return self.statement(tokens, 0);
        }
        combine(
            statements
                .into_iter()
                .map(|statement| self.statement(statement, 0))
                .collect(),
        )
    }

    fn statement(&self, tokens: &[Tok], level: usize) -> Class {
        let start = tokens
            .iter()
            .position(|token| !token.is_symbol("("))
            .unwrap_or(tokens.len());
        let body = &tokens[start..];
        let Some(head) = body.first() else {
            return class("", ReadCheck::Reads, TxEffect::Other);
        };
        if level > MAX_LEVEL {
            return class(
                &head.text.to_ascii_uppercase(),
                ReadCheck::NotARead,
                TxEffect::Other,
            );
        }
        let verb = if head.kind == TokenKind::Word {
            head.text.to_ascii_uppercase()
        } else {
            head.text.to_owned()
        };
        let mut out = self.by_verb(&verb, body, level);
        if self.kind == DbKind::Postgres && set_config_turns_off(tokens) {
            out.read = ReadCheck::TurnsOffReadOnly;
        }
        out
    }

    fn by_verb(&self, verb: &str, body: &[Tok], level: usize) -> Class {
        let kind = self.kind;
        if kind == DbKind::SqlServer
            && let Some(out) = self.tsql(verb, body, level)
        {
            return out;
        }
        let reads = |effect| class(verb, ReadCheck::Reads, effect);
        let not_a_read = || class(verb, ReadCheck::NotARead, self.ddl_effect(verb, body));
        let read_write = |effect| {
            let check = if has_read_write(body) {
                ReadCheck::TurnsOffReadOnly
            } else {
                ReadCheck::Reads
            };
            class(verb, check, effect)
        };
        match verb {
            "SELECT" => class(verb, self.select_read(body), TxEffect::Other),
            "VALUES" | "TABLE" => reads(TxEffect::Other),
            "WITH" => self.with(body, level),
            "SHOW" if matches!(kind, DbKind::Postgres | DbKind::MySql) => reads(TxEffect::Other),
            "EXPLAIN" => self.explain(verb, body, level),
            "DESCRIBE" | "DESC" if kind == DbKind::MySql => self.explain(verb, body, level),
            "ANALYZE" | "ANALYSE" => self.analyze(verb, body, level),
            "USE" if kind == DbKind::MySql => reads(TxEffect::Other),
            "SET" if kind != DbKind::Sqlite => self.set(body, level),
            "RESET" => self.reset(body),
            "DISCARD" if kind == DbKind::Postgres => {
                if body.get(1).is_some_and(|token| token.is("ALL")) {
                    class(verb, ReadCheck::TurnsOffReadOnly, TxEffect::NoTransaction)
                } else {
                    not_a_read()
                }
            }
            "BEGIN" => read_write(TxEffect::Begins),
            "START" if body.get(1).is_some_and(|token| token.is("TRANSACTION")) => {
                read_write(TxEffect::Begins)
            }
            "COMMIT" | "ROLLBACK" => self.end(verb, body),
            "END" if kind != DbKind::MySql => self.end(verb, body),
            "ABORT" if kind == DbKind::Postgres => self.end(verb, body),
            "SAVEPOINT" | "RELEASE" => reads(TxEffect::Savepoint),
            "PREPARE"
                if kind == DbKind::Postgres
                    && body.get(1).is_some_and(|token| token.is("TRANSACTION")) =>
            {
                class(verb, ReadCheck::NotARead, TxEffect::Ends)
            }
            "DECLARE" if kind == DbKind::Postgres => self.declare(body, level),
            "FETCH" | "MOVE" | "CLOSE" if kind == DbKind::Postgres => reads(TxEffect::Other),
            "PRAGMA" if kind == DbKind::Sqlite => reads(TxEffect::NoTransaction),
            "UPDATE" => {
                let danger =
                    (!has_word_at_top(body, "WHERE")).then(|| Danger::UpdateWithoutWhere {
                        table: self.update_target(body),
                    });
                with_danger(not_a_read(), danger)
            }
            "DELETE" => {
                let danger =
                    (!has_word_at_top(body, "WHERE")).then(|| Danger::DeleteWithoutWhere {
                        table: self.delete_target(body),
                    });
                with_danger(not_a_read(), danger)
            }
            "DROP" => {
                let (object, name) = self.object_and_name(body, 1);
                with_danger(not_a_read(), Some(Danger::Drop { object, name }))
            }
            "TRUNCATE" => {
                let mut index = 1;
                while body
                    .get(index)
                    .is_some_and(|token| token.is_any(&["TABLE", "ONLY"]))
                {
                    index += 1;
                }
                let table = self.single_name(body, index);
                with_danger(not_a_read(), Some(Danger::Truncate { table }))
            }
            "ALTER" => {
                let danger = self.alter_drop(body);
                with_danger(not_a_read(), danger)
            }
            _ => not_a_read(),
        }
    }

    /// T-SQL verbs the common arms do not know, or read another way: control of flow, cursors,
    /// variables, `BEGIN TRAN`, `SAVE TRAN`.
    fn tsql(&self, verb: &str, body: &[Tok], level: usize) -> Option<Class> {
        let second_is = |words: &[&str]| body.get(1).is_some_and(|token| token.is_any(words));
        let reads = |effect| class(verb, ReadCheck::Reads, effect);
        let out = match verb {
            "BEGIN" if second_is(&["TRAN", "TRANSACTION", "DISTRIBUTED"]) => {
                reads(TxEffect::Begins)
            }
            "BEGIN" | "END" if second_is(&["DIALOG", "CONVERSATION"]) => {
                class(verb, ReadCheck::NotARead, TxEffect::Other)
            }
            "WAITFOR" if !second_is(&["DELAY", "TIME"]) => {
                class(verb, ReadCheck::NotARead, TxEffect::Other)
            }
            "BEGIN" | "END" | "IF" | "ELSE" | "WHILE" | "BREAK" | "CONTINUE" | "RETURN"
            | "GOTO" | "PRINT" | "RAISERROR" | "THROW" | "WAITFOR" | "USE" | "OPEN" | "FETCH"
            | "CLOSE" | "DEALLOCATE" => reads(TxEffect::Other),
            "SAVE" => reads(TxEffect::Savepoint),
            "DECLARE" => self.declare(body, level),
            "UPDATE" if second_is(&["STATISTICS"]) => {
                class(verb, ReadCheck::NotARead, TxEffect::Other)
            }
            _ => return None,
        };
        Some(out)
    }

    /// PostgreSQL `SELECT … INTO` creates a table, as T-SQL `SELECT … INTO` does; MySQL
    /// `INTO OUTFILE`, `INTO DUMPFILE` write a file on the server.
    fn select_read(&self, body: &[Tok]) -> ReadCheck {
        let writes = match self.kind {
            DbKind::Postgres => body.iter().any(|token| token.is("INTO")),
            DbKind::MySql => body
                .windows(2)
                .any(|pair| pair[0].is("INTO") && pair[1].is_any(&["OUTFILE", "DUMPFILE"])),
            DbKind::Sqlite => false,
            DbKind::SqlServer => has_word_at_top(body, "INTO"),
        };
        if writes {
            ReadCheck::NotARead
        } else {
            ReadCheck::Reads
        }
    }

    fn with(&self, body: &[Tok], level: usize) -> Class {
        let Some(parts) = with_parts(body) else {
            return class("WITH", ReadCheck::NotARead, TxEffect::Other);
        };
        let ctes: Vec<Class> = parts
            .ctes
            .iter()
            .map(|range| self.statement(&body[range.clone()], level + 1))
            .collect();
        let main = self.statement(&body[parts.main..], level + 1);
        let read = ctes.iter().map(|cte| cte.read).fold(main.read, worst);
        let verb = if main.read == read {
            main.verb.clone()
        } else {
            ctes.iter()
                .find(|cte| cte.read == read)
                .map(|cte| cte.verb.clone())
                .unwrap_or_default()
        };
        Class {
            verb: if verb.is_empty() { "WITH".into() } else { verb },
            danger: ctes
                .iter()
                .find_map(|cte| cte.danger.clone())
                .or(main.danger),
            read,
            transaction: main.transaction,
        }
    }

    /// `EXPLAIN` of PostgreSQL and MySQL runs the statement with `ANALYZE`; SQLite never does,
    /// SQL Server has no `EXPLAIN`.
    fn explain(&self, verb: &str, body: &[Tok], level: usize) -> Class {
        let reads = class(verb, ReadCheck::Reads, TxEffect::Other);
        let mut index = 1;
        let mut analyze = false;
        match self.kind {
            DbKind::Sqlite | DbKind::SqlServer => return reads,
            DbKind::Postgres => {
                if body.get(index).is_some_and(|token| token.is_symbol("(")) {
                    let close = closing(body, index);
                    analyze = options_analyze(&body[index + 1..close]);
                    index = close + 1;
                }
                while let Some(token) = body.get(index) {
                    if token.is_any(&["ANALYZE", "ANALYSE"]) {
                        analyze = true;
                    } else if !token.is("VERBOSE") {
                        break;
                    }
                    index += 1;
                }
            }
            DbKind::MySql => loop {
                match body.get(index) {
                    Some(token) if token.is("ANALYZE") => {
                        analyze = true;
                        index += 1;
                    }
                    Some(token) if token.is_any(&["EXTENDED", "PARTITIONS"]) => index += 1,
                    Some(token)
                        if token.is("FORMAT")
                            && body.get(index + 1).is_some_and(|t| t.is_symbol("=")) =>
                    {
                        index += 3;
                    }
                    _ => break,
                }
            },
        }
        if !analyze {
            return reads;
        }
        let inner = self.statement(body.get(index..).unwrap_or_default(), level + 1);
        Class {
            verb: verb.to_owned(),
            danger: inner.danger,
            read: inner.read,
            transaction: TxEffect::Other,
        }
    }

    /// MariaDB `ANALYZE <statement>` runs the statement; `ANALYZE TABLE` and PostgreSQL,
    /// SQLite `ANALYZE` write statistics.
    fn analyze(&self, verb: &str, body: &[Tok], level: usize) -> Class {
        if self.kind == DbKind::MySql {
            let mut index = 1;
            if body.get(index).is_some_and(|token| token.is("FORMAT"))
                && body
                    .get(index + 1)
                    .is_some_and(|token| token.is_symbol("="))
            {
                index += 3;
            }
            let runs = body.get(index).is_some_and(|token| {
                (token.is_any(&QUERY_WORDS) && !token.is("TABLE")) || token.is_symbol("(")
            });
            if runs {
                let inner = self.statement(&body[index..], level + 1);
                return Class {
                    verb: verb.to_owned(),
                    danger: inner.danger,
                    read: inner.read,
                    transaction: TxEffect::Other,
                };
            }
        }
        class(verb, ReadCheck::NotARead, self.ddl_effect(verb, body))
    }

    fn set(&self, body: &[Tok], level: usize) -> Class {
        let rest = &body[1..];
        let first = rest.first();
        let second = rest.get(1);
        if self.kind == DbKind::MySql && first.is_some_and(|token| token.is("STATEMENT")) {
            return self.set_statement(&rest[1..], level);
        }
        let read_write = |effect| {
            let check = if has_read_write(rest) {
                ReadCheck::TurnsOffReadOnly
            } else {
                ReadCheck::Reads
            };
            class("SET", check, effect)
        };
        if first.is_some_and(|token| token.is("TRANSACTION")) {
            return read_write(TxEffect::SetsNextTransaction);
        }
        if first.is_some_and(|token| token.is_any(&["SESSION", "LOCAL"]))
            && second.is_some_and(|token| token.is_any(&["CHARACTERISTICS", "TRANSACTION"]))
        {
            return read_write(TxEffect::Other);
        }
        if self.kind == DbKind::MySql {
            if first.is_some_and(|token| token.is("PASSWORD")) {
                return class("SET", ReadCheck::NotARead, TxEffect::ImplicitCommit);
            }
            if first.is_some_and(|token| token.is("DEFAULT")) {
                return class("SET", ReadCheck::NotARead, TxEffect::ImplicitCommit);
            }
            if first.is_some_and(|token| token.is("RESOURCE")) {
                return class("SET", ReadCheck::NotARead, TxEffect::Other);
            }
        }
        let assigned = self.assignments(rest);
        class("SET", assigned.read, assigned.effect)
    }

    /// MariaDB `SET STATEMENT var = value [, …] FOR <statement>`: the variables hold only for
    /// the statement after `FOR`.
    fn set_statement(&self, rest: &[Tok], level: usize) -> Class {
        let Some(for_index) = top_level(rest).find(|&i| rest[i].is("FOR")) else {
            return class("SET", ReadCheck::NotARead, TxEffect::Other);
        };
        let assigned = self.assignments(&rest[..for_index]);
        let inner = self.statement(&rest[for_index + 1..], level + 1);
        Class {
            verb: if inner.verb.is_empty() {
                "SET".into()
            } else {
                inner.verb
            },
            danger: inner.danger,
            read: worst(inner.read, assigned.read),
            transaction: inner.transaction,
        }
    }

    /// `name = value [, …]`, `name TO value`, with `GLOBAL`, `SESSION`, `@@global.` scopes.
    fn assignments(&self, rest: &[Tok]) -> Assigned {
        let mut out = Assigned {
            read: ReadCheck::Reads,
            effect: TxEffect::Other,
        };
        for part in split_top_level(rest, ",") {
            let operator = part
                .iter()
                .position(|token| token.is_symbol("=") || token.is("TO"));
            let (target, value) = match operator {
                Some(i) => (&part[..i], &part[i + 1..]),
                None => (part, &part[part.len()..]),
            };
            let global = target.iter().any(|token| {
                token.is_any(&["GLOBAL", "PERSIST", "PERSIST_ONLY"])
                    && (self.kind == DbKind::MySql || token.is("GLOBAL"))
            });
            let user_variable = target.first().is_some_and(|token| token.is_symbol("@"))
                && !target.get(1).is_some_and(|token| token.is_symbol("@"));
            let name = target
                .iter()
                .rev()
                .filter(|token| !token.is_symbol(":"))
                .find_map(|token| token.loose_name());
            if user_variable {
                continue;
            }
            if let Some(name) = name.as_deref() {
                if READ_ONLY_VARIABLES.contains(&name) && !is_on(value) {
                    out.read = ReadCheck::TurnsOffReadOnly;
                }
                // The driver learns of a read-only change only through these reports.
                if self.kind == DbKind::MySql && name.starts_with("session_track_") {
                    out.read = ReadCheck::TurnsOffReadOnly;
                }
                if self.kind == DbKind::MySql && name == "autocommit" && !is_off(value) {
                    out.effect = TxEffect::ImplicitCommit;
                }
            }
            if global {
                out.read = worst(out.read, ReadCheck::NotARead);
            }
        }
        out
    }

    fn reset(&self, body: &[Tok]) -> Class {
        match self.kind {
            DbKind::Postgres => {
                let turns_off = body.get(1).is_some_and(|token| {
                    token.is("ALL")
                        || token
                            .loose_name()
                            .is_some_and(|name| READ_ONLY_VARIABLES.contains(&name.as_str()))
                });
                let check = if turns_off {
                    ReadCheck::TurnsOffReadOnly
                } else {
                    ReadCheck::Reads
                };
                class("RESET", check, TxEffect::Other)
            }
            DbKind::MySql => {
                let persist = body.get(1).is_some_and(|token| token.is("PERSIST"));
                let effect = if persist {
                    TxEffect::Other
                } else {
                    TxEffect::ImplicitCommit
                };
                class("RESET", ReadCheck::NotARead, effect)
            }
            DbKind::Sqlite | DbKind::SqlServer => {
                class("RESET", ReadCheck::NotARead, TxEffect::Other)
            }
        }
    }

    fn end(&self, verb: &str, body: &[Tok]) -> Class {
        if self.kind == DbKind::Postgres && body.get(1).is_some_and(|token| token.is("PREPARED")) {
            return class(verb, ReadCheck::NotARead, TxEffect::Other);
        }
        let effect = if verb == "ROLLBACK" && body.iter().any(|token| token.is("TO")) {
            TxEffect::Savepoint
        } else {
            TxEffect::Ends
        };
        class(verb, ReadCheck::Reads, effect)
    }

    /// `DECLARE c [options] CURSOR [WITH HOLD] FOR <query>`: reads as its query. T-SQL
    /// `DECLARE @x int`, `DECLARE @t TABLE (…)`, `DECLARE @c CURSOR` declare a variable.
    fn declare(&self, body: &[Tok], level: usize) -> Class {
        let query = body
            .iter()
            .position(|token| token.is("CURSOR"))
            .and_then(|cursor| (cursor..body.len()).find(|&i| body[i].is("FOR")));
        let read = match query {
            Some(for_index) => self.statement(&body[for_index + 1..], level + 1).read,
            None if self.kind == DbKind::SqlServer => ReadCheck::Reads,
            None => ReadCheck::NotARead,
        };
        class("DECLARE", read, TxEffect::Other)
    }

    /// `UPDATE [ONLY | LOW_PRIORITY | IGNORE | OR … | TOP (n)] name`: one name, not a join.
    /// T-SQL `UPDATE a SET … FROM t AS a JOIN …` may name an alias.
    fn update_target(&self, body: &[Tok]) -> Option<String> {
        let mut index = 1;
        while let Some(token) = body.get(index) {
            if token.is_any(&["ONLY", "LOW_PRIORITY", "IGNORE"]) {
                index += 1;
            } else if token.is("OR") {
                index += 2;
            } else if token.is("TOP") {
                index = after_top(body, index);
            } else {
                break;
            }
        }
        if self.kind == DbKind::SqlServer && has_word_at_top(body, "FROM") {
            return None;
        }
        let (name, next) = self.qualified_name(body, index)?;
        let joined = body.get(next).is_some_and(|token| {
            token.is_symbol(",")
                || token.is_any(&[
                    "JOIN",
                    "INNER",
                    "LEFT",
                    "RIGHT",
                    "CROSS",
                    "NATURAL",
                    "STRAIGHT_JOIN",
                ])
        });
        (!joined).then_some(name)
    }

    /// `DELETE [modifiers] FROM [ONLY] name`; MySQL's `DELETE t1, t2 FROM …` names no one table.
    /// T-SQL: `DELETE [TOP (n)] [FROM] name`; `DELETE a FROM t AS a JOIN …` may name an alias.
    fn delete_target(&self, body: &[Tok]) -> Option<String> {
        let mut index = 1;
        while let Some(token) = body.get(index) {
            if token.is_any(&["LOW_PRIORITY", "QUICK", "IGNORE"]) {
                index += 1;
            } else if token.is("TOP") {
                index = after_top(body, index);
            } else {
                break;
            }
        }
        if body.get(index)?.is("FROM") {
            index += 1;
        } else if self.kind != DbKind::SqlServer {
            return None;
        }
        if body.get(index).is_some_and(|token| token.is("ONLY")) {
            index += 1;
        }
        if self.kind == DbKind::SqlServer && has_word_at_top(&body[index..], "FROM") {
            return None;
        }
        self.single_name(body, index)
    }

    /// The kind of object after the verb, and its name: `DROP TEMPORARY TABLE IF EXISTS t`.
    fn object_and_name(&self, body: &[Tok], mut index: usize) -> (String, Option<String>) {
        let mut object = Vec::new();
        while let Some(token) = body.get(index) {
            if token.is_any(&["TEMPORARY", "TEMP", "UNIQUE", "ONLINE", "IGNORE"]) {
                index += 1;
            } else if token.is_any(&OBJECT_WORDS) {
                object.push(token.text.to_ascii_uppercase());
                index += 1;
            } else {
                break;
            }
        }
        while body
            .get(index)
            .is_some_and(|token| token.is_any(&["IF", "EXISTS", "CONCURRENTLY", "ONLY"]))
        {
            index += 1;
        }
        let name = if object.is_empty() {
            None
        } else {
            self.single_name(body, index)
        };
        (object.join(" "), name)
    }

    fn alter_drop(&self, body: &[Tok]) -> Option<Danger> {
        let drop = top_level(body).skip(1).find(|&i| body[i].is("DROP"))?;
        let (object, name) = self.object_and_name(body, 1);
        let next = body.get(drop + 1);
        let dropped = match next {
            Some(token) if token.is_any(&["PRIMARY", "FOREIGN"]) => {
                format!("{} KEY", token.text.to_ascii_uppercase())
            }
            Some(token) if token.is("NOT") => "NOT NULL".to_owned(),
            Some(token) if token.is_any(&DROPPED_WORDS) => token.text.to_ascii_uppercase(),
            Some(token) if object != "TABLE" && token.kind == TokenKind::Word => {
                token.text.to_ascii_uppercase()
            }
            _ => "COLUMN".to_owned(),
        };
        Some(Danger::AlterDrop {
            object,
            name,
            dropped,
        })
    }

    /// A name at `index` that is the only one: not followed by `,`.
    fn single_name(&self, body: &[Tok], index: usize) -> Option<String> {
        let (name, next) = self.qualified_name(body, index)?;
        let more = body.get(next).is_some_and(|token| token.is_symbol(","));
        (!more).then_some(name)
    }

    /// `a.b.c` at `index`, as the server reads each part; and where it stops.
    fn qualified_name(&self, body: &[Tok], mut index: usize) -> Option<(String, usize)> {
        let mut parts = Vec::new();
        while let Some(token) = body.get(index) {
            parts.push(name_value(token.text, token.kind, self.kind)?);
            index += 1;
            if body.get(index).is_some_and(|token| token.is_symbol(".")) {
                index += 1;
            } else {
                break;
            }
        }
        (!parts.is_empty()).then(|| (parts.join("."), index))
    }

    /// The effect of a statement that is not a read, by its first words.
    fn ddl_effect(&self, verb: &str, body: &[Tok]) -> TxEffect {
        let second = body.get(1);
        let second_is = |words: &[&str]| second.is_some_and(|token| token.is_any(words));
        match self.kind {
            DbKind::MySql => {
                let commits = match verb {
                    "CREATE" | "DROP" => !second_is(&["TEMPORARY", "PREPARE"]),
                    "ALTER" | "RENAME" | "TRUNCATE" | "GRANT" | "REVOKE" | "LOCK" | "UNLOCK"
                    | "FLUSH" | "OPTIMIZE" | "REPAIR" | "CHECK" | "CACHE" | "INSTALL"
                    | "UNINSTALL" | "CHANGE" | "STOP" | "ANALYZE" => true,
                    "LOAD" => second_is(&["INDEX"]),
                    "START" => second_is(&["REPLICA", "SLAVE", "GROUP_REPLICATION"]),
                    _ => false,
                };
                if commits {
                    TxEffect::ImplicitCommit
                } else {
                    TxEffect::Other
                }
            }
            DbKind::Postgres => {
                let concurrently = || has_word_at_top(body, "CONCURRENTLY");
                let outside = match verb {
                    "VACUUM" => true,
                    "CREATE" | "DROP" => {
                        second_is(&["DATABASE", "TABLESPACE", "SUBSCRIPTION"]) || concurrently()
                    }
                    "REINDEX" => second_is(&["DATABASE", "SYSTEM"]) || concurrently(),
                    "ALTER" => second_is(&["SYSTEM"]),
                    _ => false,
                };
                if outside {
                    TxEffect::NoTransaction
                } else {
                    TxEffect::Other
                }
            }
            DbKind::Sqlite => {
                if verb == "VACUUM" {
                    TxEffect::NoTransaction
                } else {
                    TxEffect::Other
                }
            }
            DbKind::SqlServer => {
                let outside = match verb {
                    "BACKUP" | "RESTORE" | "RECONFIGURE" => true,
                    "CREATE" | "ALTER" | "DROP" => second_is(&["DATABASE"]),
                    _ => false,
                };
                if outside {
                    TxEffect::NoTransaction
                } else {
                    TxEffect::Other
                }
            }
        }
    }
}

/// After T-SQL `TOP (n) [PERCENT]` or `TOP n` at `index`.
fn after_top(body: &[Tok], index: usize) -> usize {
    let mut next = if body
        .get(index + 1)
        .is_some_and(|token| token.is_symbol("("))
    {
        closing(body, index + 1) + 1
    } else {
        index + 2
    };
    if body.get(next).is_some_and(|token| token.is("PERCENT")) {
        next += 1;
    }
    next
}

/// The T-SQL statements of one part: cut at the words that start a statement, outside
/// parentheses and `CASE … END`, unless the statement before takes that word (`UPDATE … SET`,
/// `INSERT … SELECT`, `UNION SELECT`, `FOR UPDATE`, `ON DELETE`). A routine, `MERGE` (which
/// ends at `;`) and `GRANT`, `REVOKE`, `DENY` (which list verbs) are never cut.
fn tsql_statements<'t, 'a>(tokens: &'t [Tok<'a>]) -> Vec<&'t [Tok<'a>]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut parens = 0usize;
    let mut cases = 0usize;
    // `WITH …`: the verb of the statement the CTEs lead to, once read.
    let mut main_verb: Option<usize> = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.is_symbol("(") {
            parens += 1;
            continue;
        }
        if token.is_symbol(")") {
            parens = parens.saturating_sub(1);
            continue;
        }
        if token.is("CASE") {
            cases += 1;
            continue;
        }
        if cases > 0 {
            if token.is("END") {
                cases -= 1;
            }
            continue;
        }
        if parens > 0 || token.kind != TokenKind::Word {
            continue;
        }
        let next = tokens.get(index + 1);
        let starts = token.is_any(TSQL_STARTERS)
            || TSQL_UNRESERVED_STARTERS
                .iter()
                .any(|(first, second)| token.is(first) && next.is_some_and(|t| t.is(second)));
        let first = tokens[start..]
            .iter()
            .position(|token| !token.is_symbol("("))
            .map(|offset| start + offset);
        if !starts || first.is_none_or(|first| first >= index) {
            continue;
        }
        let previous = &tokens[index - 1];
        if previous.is_any(&["FOR", "UNION", "EXCEPT", "INTERSECT", "ALL", "ON", "BULK"])
            || (token.is("FETCH") && previous.is_any(&["ROW", "ROWS"]))
        {
            continue;
        }
        let head = &tokens[first.unwrap_or(start)..index];
        let mut verb = head[0];
        if verb.is("WITH") {
            match main_verb {
                Some(main) => verb = tokens[main],
                None => {
                    main_verb = Some(index);
                    continue;
                }
            }
        }
        let takes = if verb.is_any(&["MERGE", "GRANT", "REVOKE", "DENY"])
            || (verb.is_any(&["CREATE", "ALTER"]) && tsql_routine(head))
        {
            true
        } else if verb.is("INSERT") {
            token.is_any(&["SELECT", "EXEC", "EXECUTE"])
        } else if verb.is("UPDATE") || verb.is("CREATE") {
            token.is("SET")
        } else if verb.is("ALTER") {
            token.is_any(&["SET", "ALTER", "DROP"]) || drop_if_exists(tokens, index)
        } else if verb.is("DROP") {
            drop_if_exists(tokens, index)
        } else {
            false
        };
        if !takes {
            out.push(&tokens[start..index]);
            start = index;
            main_verb = None;
        }
    }
    out.push(&tokens[start..]);
    out
}

/// `DROP … IF EXISTS name`, not `IF EXISTS (query)`.
fn drop_if_exists(tokens: &[Tok], index: usize) -> bool {
    tokens[index].is("IF")
        && tokens
            .get(index + 1)
            .is_some_and(|token| token.is("EXISTS"))
        && !tokens
            .get(index + 2)
            .is_some_and(|token| token.is_symbol("("))
}

/// `CREATE`, `ALTER` or `CREATE OR ALTER` of a procedure, function, trigger or view.
fn tsql_routine(head: &[Tok]) -> bool {
    let object = if head.get(1).is_some_and(|token| token.is("OR")) {
        head.get(3)
    } else {
        head.get(1)
    };
    object.is_some_and(|token| token.is_any(&TSQL_ROUTINES))
}

struct Assigned {
    read: ReadCheck,
    effect: TxEffect,
}

fn class(verb: &str, read: ReadCheck, transaction: TxEffect) -> Class {
    Class {
        verb: verb.to_owned(),
        danger: None,
        read,
        transaction,
    }
}

fn with_danger(mut out: Class, danger: Option<Danger>) -> Class {
    out.danger = danger;
    out
}

/// The CTEs of `WITH … <statement>`, and where the statement they lead to starts.
pub(crate) struct WithParts {
    pub ctes: Vec<std::ops::Range<usize>>,
    pub main: usize,
}

/// `WITH [RECURSIVE] name [(columns)] AS [[NOT] MATERIALIZED] (body) [SEARCH …] [CYCLE …], …`;
/// `None` when the text does not have that shape.
pub(crate) fn with_parts(body: &[Tok]) -> Option<WithParts> {
    let mut index = 1;
    if body.get(index).is_some_and(|token| token.is("RECURSIVE")) {
        index += 1;
    }
    let mut ctes = Vec::new();
    loop {
        let name = body.get(index)?;
        if !matches!(name.kind, TokenKind::Word | TokenKind::QuotedIdentifier) {
            return None;
        }
        index += 1;
        if body.get(index)?.is_symbol("(") {
            index = closing(body, index) + 1;
        }
        if !body.get(index)?.is("AS") {
            return None;
        }
        index += 1;
        if body.get(index)?.is("NOT") {
            index += 1;
        }
        if body.get(index)?.is("MATERIALIZED") {
            index += 1;
        }
        if !body.get(index)?.is_symbol("(") {
            return None;
        }
        let close = closing(body, index);
        ctes.push(index + 1..close.min(body.len()));
        index = close + 1;
        if body
            .get(index)
            .is_some_and(|token| token.is_any(&["SEARCH", "CYCLE"]))
        {
            while let Some(token) = body.get(index) {
                if token.is_symbol(",") || token.is_any(&QUERY_WORDS) || token.is("MERGE") {
                    break;
                }
                index += 1;
            }
        }
        if body.get(index).is_some_and(|token| token.is_symbol(",")) {
            index += 1;
            continue;
        }
        return Some(WithParts {
            ctes,
            main: index.min(body.len()),
        });
    }
}

/// The index of the `)` closing the `(` at `open`, or the length when it is not closed.
pub(crate) fn closing(tokens: &[Tok], open: usize) -> usize {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.is_symbol("(") {
            depth += 1;
        } else if token.is_symbol(")") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return index;
            }
        }
    }
    tokens.len()
}

/// Indexes of the tokens outside every parenthesis the tokens open.
pub(crate) fn top_level<'s>(tokens: &'s [Tok<'s>]) -> impl Iterator<Item = usize> + 's {
    let mut depth = 0usize;
    tokens.iter().enumerate().filter_map(move |(index, token)| {
        if token.is_symbol("(") {
            depth += 1;
            None
        } else if token.is_symbol(")") {
            depth = depth.saturating_sub(1);
            None
        } else {
            (depth == 0).then_some(index)
        }
    })
}

fn has_word_at_top(tokens: &[Tok], word: &str) -> bool {
    top_level(tokens).any(|index| tokens[index].is(word))
}

fn split_top_level<'t, 'a>(tokens: &'t [Tok<'a>], symbol: &str) -> Vec<&'t [Tok<'a>]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let cuts: Vec<usize> = top_level(tokens)
        .filter(|&index| tokens[index].is_symbol(symbol))
        .collect();
    for cut in cuts {
        parts.push(&tokens[start..cut]);
        start = cut + 1;
    }
    parts.push(&tokens[start..]);
    parts
}

/// `READ WRITE` anywhere: the transaction modes of `BEGIN`, `START TRANSACTION`,
/// `SET [SESSION] TRANSACTION`, `SET SESSION CHARACTERISTICS AS TRANSACTION`.
fn has_read_write(tokens: &[Tok]) -> bool {
    tokens
        .windows(2)
        .any(|pair| pair[0].is("READ") && pair[1].is("WRITE"))
}

/// PostgreSQL `set_config(name, …)` anywhere, unless its first argument is one plain string that
/// names no read-only variable. A string with `\` may spell the name with escapes.
fn set_config_turns_off(tokens: &[Tok]) -> bool {
    tokens.iter().enumerate().any(|(index, token)| {
        let call = token.loose_name().as_deref() == Some("set_config")
            && tokens.get(index + 1).is_some_and(|t| t.is_symbol("("));
        if !call {
            return false;
        }
        let argument = tokens.get(index + 2);
        let plain = argument.is_some_and(|argument| {
            argument.kind == TokenKind::String
                && !argument.text.contains('\\')
                && !argument.text.to_ascii_lowercase().contains("read_only")
        });
        let alone = tokens.get(index + 3).is_some_and(|t| t.is_symbol(","));
        !(plain && alone)
    })
}

/// `EXPLAIN (ANALYZE [true | on | 1], …)`: `ANALYZE false`, `off`, `0` do not run the statement.
fn options_analyze(options: &[Tok]) -> bool {
    split_top_level(options, ",").iter().any(|option| {
        option
            .first()
            .is_some_and(|name| name.is_any(&["ANALYZE", "ANALYSE"]))
            && !is_off(&option[1..])
    })
}

/// A value of one token that turns a setting on.
fn is_on(value: &[Tok]) -> bool {
    matches!(value, [token] if ["on", "true", "yes", "1"].contains(&unquoted(token).as_str()))
}

/// A value of one token that turns a setting off. An empty value is neither on nor off.
fn is_off(value: &[Tok]) -> bool {
    matches!(value, [token] if ["off", "false", "no", "0"].contains(&unquoted(token).as_str()))
}

fn unquoted(token: &Tok) -> String {
    let text = match token.kind {
        TokenKind::String => token
            .text
            .get(1..token.text.len().saturating_sub(1))
            .unwrap_or_default(),
        _ => token.text,
    };
    text.to_ascii_lowercase()
}

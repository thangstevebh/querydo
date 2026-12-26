use qd_core::DbKind;

use crate::token::{TokenKind, tokenize};

/// Whether the history must not keep the text: `password` or `passwd` anywhere, in any case, so in
/// a word, a quoted name, a string or a comment; or the word `IDENTIFIED`.
pub fn contains_password(text: &str, kind: DbKind) -> bool {
    if names_password(text) {
        return true;
    }
    text.to_ascii_lowercase().contains("identified")
        && tokenize(text, kind).iter().any(|token| {
            token.kind == TokenKind::Word
                && text[token.range.clone()].eq_ignore_ascii_case("identified")
        })
}

/// As [`contains_password`], of a text that is no SQL.
pub fn names_password(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("password") || lower.contains("passwd")
}

/// Whether running `statement` may change the schema, so the metadata cache must go: its first word
/// is `CREATE`, `ALTER`, `DROP`, `RENAME` or `COMMENT`. `TRUNCATE` changes rows only. A MySQL
/// `/*! … */` at the start counts by the first word inside it.
pub fn changes_schema(statement: &str, kind: DbKind) -> bool {
    const WORDS: [&str; 5] = ["CREATE", "ALTER", "DROP", "RENAME", "COMMENT"];
    let tokens = tokenize(statement, kind);
    let Some(first) = tokens.iter().find(|token| !token.kind.is_trivia()) else {
        return false;
    };
    let text = &statement[first.range.clone()];
    let word = match first.kind {
        TokenKind::Word => text,
        TokenKind::ExecutableComment => {
            let inner = text
                .trim_start_matches("/*M!")
                .trim_start_matches("/*!")
                .trim_start_matches(|c: char| c.is_ascii_digit());
            inner
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .find(|part| !part.is_empty())
                .unwrap_or("")
        }
        _ => return false,
    };
    WORDS.iter().any(|w| w.eq_ignore_ascii_case(word))
}

/// Whether running `statement` makes its session see what a new session of the same connection does
/// not: `USE` (MySQL, SQL Server); `SET search_path`, `SET SCHEMA` or
/// `set_config('search_path', …)` (PostgreSQL); `CREATE TEMP…`, `CREATE TEMPORARY…`, `INTO TEMP…`;
/// any name that starts with `#` (SQL Server); `ATTACH` (SQLite). By words, at the start of each
/// statement where it matters.
pub fn changes_session_view(statement: &str, kind: DbKind) -> bool {
    let tokens: Vec<(TokenKind, &str)> = tokenize(statement, kind)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .map(|token| (token.kind, &statement[token.range]))
        .collect();
    let word = |index: usize, wanted: &str| {
        tokens.get(index).is_some_and(|(token_kind, text)| {
            *token_kind == TokenKind::Word && text.eq_ignore_ascii_case(wanted)
        })
    };
    let any = |index: usize, wanted: &[&str]| wanted.iter().any(|w| word(index, w));
    let mut start = true;
    for (index, (token_kind, text)) in tokens.iter().enumerate() {
        if matches!(token_kind, TokenKind::Delimiter | TokenKind::BatchSeparator) {
            start = true;
            continue;
        }
        let at_start = std::mem::replace(&mut start, false);
        let found = match kind {
            DbKind::SqlServer => {
                (*token_kind == TokenKind::Word && text.starts_with('#'))
                    || (word(index, "use") && !any(index + 1, &["plan", "hint"]))
            }
            DbKind::MySql => at_start && word(index, "use"),
            DbKind::Postgres => {
                let set = at_start && word(index, "set");
                let after = index + 1 + usize::from(set && any(index + 1, &["session", "local"]));
                (set && any(after, &["search_path", "schema"]))
                    || (*token_kind == TokenKind::String
                        && text.trim_matches('\'').eq_ignore_ascii_case("search_path")
                        && index >= 2
                        && word(index - 2, "set_config"))
            }
            DbKind::Sqlite => at_start && word(index, "attach"),
        };
        if found || (at_start && word(index, "create") && creates_temporary(&word, index + 1)) {
            return true;
        }
        if word(index, "into") && any(index + 1, &["temp", "temporary"]) {
            return true;
        }
    }
    false
}

/// After `CREATE`: `[OR REPLACE | OR ALTER] [GLOBAL | LOCAL] TEMP | TEMPORARY`.
fn creates_temporary(word: &impl Fn(usize, &str) -> bool, mut index: usize) -> bool {
    if word(index, "or") && (word(index + 1, "replace") || word(index + 1, "alter")) {
        index += 2;
    }
    if word(index, "global") || word(index, "local") {
        index += 1;
    }
    word(index, "temp") || word(index, "temporary")
}

/// The words that name the kind of `statement`, in capitals, for a reason that names it: `USE`,
/// `PRAGMA`; with `CREATE`, `ALTER` or `DROP`, up to the name of the object: `CREATE VIEW`,
/// `CREATE OR ALTER PROCEDURE`. `None` when it does not start with a word.
pub fn leading_words(statement: &str, kind: DbKind) -> Option<String> {
    let words: Vec<String> = tokenize(statement, kind)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .take_while(|token| token.kind == TokenKind::Word)
        .take(5)
        .map(|token| statement[token.range].to_uppercase())
        .collect();
    let first = words.first()?;
    if !matches!(first.as_str(), "CREATE" | "ALTER" | "DROP") {
        return Some(first.clone());
    }
    let mut taken = vec![first.clone()];
    for word in &words[1..] {
        taken.push(word.clone());
        if !matches!(word.as_str(), "OR" | "ALTER" | "REPLACE") {
            break;
        }
    }
    Some(taken.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [DbKind; 3] = [DbKind::Postgres, DbKind::MySql, DbKind::Sqlite];

    #[test]
    fn statements_with_a_password_are_caught() {
        let caught = [
            "ALTER ROLE app PASSWORD 'secret'",
            "alter user 'app'@'%' identified by 'secret'",
            "CREATE USER app IDENTIFIED WITH caching_sha2_password BY 'x'",
            "SET PASSWORD FOR 'app'@'%' = 'secret'",
            "CHANGE REPLICATION SOURCE TO SOURCE_PASSWORD = 'secret'",
            "create user mapping for app server s options (user 'u', password 'p')",
            "select dblink('host=h dbname=d passwd=x', 'select 1')",
            "select * from users -- the Password column",
            "select \"PassWord\" from users",
            "select password_hash from users",
            "select '1' /* passwd */",
        ];
        for sql in caught {
            for kind in KINDS {
                assert!(contains_password(sql, kind), "{kind:?}: {sql}");
            }
        }
    }

    #[test]
    fn other_statements_are_kept() {
        let kept = [
            "select * from orders",
            "select pass, word from t",
            "update t set is_identified_by = 1",
            "select 'identified' from t",
            "create server s foreign data wrapper postgres_fdw options (host 'h')",
        ];
        for sql in kept {
            for kind in KINDS {
                assert!(!contains_password(sql, kind), "{kind:?}: {sql}");
            }
        }
    }

    #[test]
    fn schema_changes_by_first_word() {
        for sql in [
            "create table t (x int)",
            "  -- note\n ALTER TABLE t ADD y int",
            "/* c */ drop view v",
            "rename table a to b",
            "comment on table t is 'x'",
        ] {
            for kind in KINDS {
                assert!(changes_schema(sql, kind), "{kind:?}: {sql}");
            }
        }
        for sql in [
            "truncate t",
            "select 1",
            "insert into t values (1)",
            "",
            "-- create table t",
            "'create'",
            "with x as (select 1) select * from x",
        ] {
            for kind in KINDS {
                assert!(!changes_schema(sql, kind), "{kind:?}: {sql}");
            }
        }
    }

    #[test]
    fn mysql_executable_comment_counts_by_its_first_word() {
        assert!(changes_schema(
            "/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER t AFTER INSERT ON x FOR EACH ROW SET @a = 1 */",
            DbKind::MySql
        ));
        assert!(changes_schema(
            "/*!40000 ALTER TABLE `t` DISABLE KEYS */",
            DbKind::MySql
        ));
        assert!(!changes_schema(
            "/*!40101 SET NAMES utf8mb4 */",
            DbKind::MySql
        ));
        assert!(changes_schema("/*M!100100 DROP TABLE t */", DbKind::MySql));
    }

    #[test]
    fn statements_that_change_what_the_session_sees() {
        let seen = [
            (DbKind::MySql, "use shop"),
            (DbKind::MySql, "-- note\nUSE `shop`"),
            (DbKind::MySql, "select 1; use shop"),
            (DbKind::MySql, "create temporary table t (x int)"),
            (DbKind::SqlServer, "use shop"),
            (DbKind::SqlServer, "select 1 use shop"),
            (DbKind::SqlServer, "create table #t (x int)"),
            (DbKind::SqlServer, "select * into #t from orders"),
            (DbKind::SqlServer, "insert into ##t values (1)"),
            (DbKind::SqlServer, "select * from #t"),
            (DbKind::Postgres, "set search_path to shop"),
            (DbKind::Postgres, "SET SESSION search_path = shop, public"),
            (DbKind::Postgres, "set local search_path to shop"),
            (DbKind::Postgres, "set schema 'shop'"),
            (
                DbKind::Postgres,
                "select set_config('search_path', 'shop', false)",
            ),
            (DbKind::Postgres, "create temp table t (x int)"),
            (
                DbKind::Postgres,
                "create local temporary table t as select 1",
            ),
            (
                DbKind::Postgres,
                "create or replace temp view v as select 1",
            ),
            (DbKind::Postgres, "select * into temp t from orders"),
            (
                DbKind::Postgres,
                "select * into temporary table t from orders",
            ),
            (DbKind::Sqlite, "attach 'other.db' as other"),
            (DbKind::Sqlite, "ATTACH DATABASE ':memory:' AS m"),
            (DbKind::Sqlite, "create temp table t (x)"),
            (DbKind::Sqlite, "create temporary view v as select 1"),
        ];
        for (kind, sql) in seen {
            assert!(changes_session_view(sql, kind), "{kind:?}: {sql}");
        }
    }

    #[test]
    fn statements_that_leave_what_the_session_sees() {
        let kept = [
            (DbKind::MySql, "select * from t use index (i)"),
            (DbKind::MySql, "select 'use shop'"),
            (DbKind::MySql, "select 1 -- use shop"),
            (DbKind::MySql, "select 1 # use shop"),
            (DbKind::MySql, "create table temp (x int)"),
            (DbKind::MySql, "create table t (temporary int)"),
            (
                DbKind::SqlServer,
                "select * from t option (use hint ('DISABLE_OPTIMIZER_ROWGOAL'))",
            ),
            (
                DbKind::SqlServer,
                "select * from t option (use plan N'<xml/>')",
            ),
            (DbKind::SqlServer, "select '#t' from t"),
            (DbKind::SqlServer, "select [#t] from t"),
            (DbKind::Postgres, "show search_path"),
            (DbKind::Postgres, "reset search_path"),
            (DbKind::Postgres, "set statement_timeout = 0"),
            (DbKind::Postgres, "select current_setting('search_path')"),
            (DbKind::Postgres, "create table temp (x int)"),
            (DbKind::Postgres, "select * into t from orders"),
            (DbKind::Postgres, "select search_path from t"),
            (DbKind::Sqlite, "select 'attach'"),
            (DbKind::Sqlite, "detach other"),
            (DbKind::Sqlite, "create table t (temp)"),
        ];
        for (kind, sql) in kept {
            assert!(!changes_session_view(sql, kind), "{kind:?}: {sql}");
        }
        for kind in [
            DbKind::Postgres,
            DbKind::MySql,
            DbKind::Sqlite,
            DbKind::SqlServer,
        ] {
            for sql in [
                "",
                "select 1",
                "-- create temp table t",
                "insert into t values (1)",
            ] {
                assert!(!changes_session_view(sql, kind), "{kind:?}: {sql}");
            }
        }
    }

    #[test]
    fn the_words_that_name_the_statement() {
        let words = |sql| leading_words(sql, DbKind::SqlServer);
        assert_eq!(
            words("create view v as select 1").as_deref(),
            Some("CREATE VIEW")
        );
        assert_eq!(
            words("Create Or Alter Procedure p as select 1").as_deref(),
            Some("CREATE OR ALTER PROCEDURE")
        );
        assert_eq!(
            words("-- note\nalter function f() returns int").as_deref(),
            Some("ALTER FUNCTION")
        );
        assert_eq!(words("create schema s").as_deref(), Some("CREATE SCHEMA"));
        assert_eq!(
            leading_words("pragma foreign_keys = on", DbKind::Sqlite).as_deref(),
            Some("PRAGMA")
        );
        assert_eq!(
            leading_words("use qd_test", DbKind::MySql).as_deref(),
            Some("USE")
        );
        assert_eq!(
            leading_words("lock tables t read", DbKind::MySql).as_deref(),
            Some("LOCK")
        );
        assert_eq!(words("(select 1)"), None);
        assert_eq!(words(""), None);
    }
}

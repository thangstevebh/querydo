//! Whether the account may see a table's triggers. MySQL and MariaDB list a trigger only to an
//! account with `TRIGGER` on its table. `information_schema.*_privileges` leaves out what a role
//! grants; `SHOW GRANTS` without `FOR` has it: MySQL folds the active roles into the account's
//! lines, MariaDB adds lines for the current role.

/// Whether the lines of `SHOW GRANTS` give `TRIGGER` on `namespace.relation`. A line it cannot
/// read gives nothing.
pub(crate) fn may_see_triggers(lines: &[String], namespace: &str, relation: &str) -> bool {
    let mut global = false;
    let mut revoked = false;
    let mut granted = false;
    for line in lines {
        let Some(grant) = Grant::parse(line) else {
            continue;
        };
        if !grant.gives_trigger() {
            continue;
        }
        match (&grant.schema, &grant.table) {
            (Scope::All, _) => global |= grant.grants,
            // `partial_revokes` takes a global privilege back from one database, by its exact name.
            (Scope::Named(schema), None) if !grant.grants => revoked |= schema == namespace,
            (Scope::Named(schema), None) => granted |= like(schema, namespace),
            (Scope::Named(schema), Some(table)) => {
                granted |= grant.grants && schema == namespace && table == relation;
            }
        }
    }
    granted || (global && !revoked)
}

#[derive(Debug, PartialEq, Eq)]
enum Scope {
    All,
    Named(String),
}

#[derive(Debug, PartialEq, Eq)]
struct Grant {
    /// `GRANT`; otherwise `REVOKE`.
    grants: bool,
    /// Upper case, words of one privilege joined by a space: `ALL PRIVILEGES`, `DELETE HISTORY`.
    privileges: Vec<String>,
    schema: Scope,
    /// `None` for `db.*` and `*.*`.
    table: Option<String>,
}

impl Grant {
    /// `GRANT <privileges> ON <object> TO …` or `REVOKE <privileges> ON <object> FROM …`;
    /// `None` for a role grant, `PROXY`, a routine, or what does not read.
    fn parse(line: &str) -> Option<Self> {
        let tokens = tokens(line)?;
        let mut at = tokens.iter().peekable();
        let grants = match at.next()? {
            Token::Word(word) if word.eq_ignore_ascii_case("GRANT") => true,
            Token::Word(word) if word.eq_ignore_ascii_case("REVOKE") => false,
            _ => return None,
        };
        let mut privileges = Vec::new();
        let mut words: Vec<String> = Vec::new();
        let mut depth = 0usize;
        loop {
            match at.next()? {
                Token::Open => depth += 1,
                Token::Close => depth = depth.checked_sub(1)?,
                _ if depth > 0 => {}
                Token::Word(word) if word.eq_ignore_ascii_case("ON") => break,
                Token::Word(word) if word.eq_ignore_ascii_case("TO") => return None,
                Token::Word(word) => words.push(word.to_ascii_uppercase()),
                Token::Comma => privileges.push(std::mem::take(&mut words).join(" ")),
                _ => return None,
            }
        }
        if depth != 0 || words.is_empty() {
            return None;
        }
        privileges.push(words.join(" "));
        if let Some(Token::Word(kind)) = at.peek() {
            if kind.eq_ignore_ascii_case("TABLE") {
                at.next();
            } else if ["PROCEDURE", "FUNCTION", "PACKAGE"]
                .iter()
                .any(|routine| kind.eq_ignore_ascii_case(routine))
            {
                return None;
            }
        }
        let schema = match at.next()? {
            Token::Star => Scope::All,
            Token::Quoted(name) | Token::Word(name) => Scope::Named(name.clone()),
            _ => return None,
        };
        if at.next()? != &Token::Dot {
            return None;
        }
        let table = match at.next()? {
            Token::Star => None,
            Token::Quoted(name) | Token::Word(name) => Some(name.clone()),
            _ => return None,
        };
        if schema == Scope::All && table.is_some() {
            return None;
        }
        match at.next()? {
            Token::Word(word) if word.eq_ignore_ascii_case(if grants { "TO" } else { "FROM" }) => {}
            _ => return None,
        }
        Some(Self {
            grants,
            privileges,
            schema,
            table,
        })
    }

    fn gives_trigger(&self) -> bool {
        self.privileges
            .iter()
            .any(|p| p == "TRIGGER" || p == "ALL" || p == "ALL PRIVILEGES")
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    /// A name in backticks, with doubled backticks made single.
    Quoted(String),
    /// A string in single or double quotes: a user or host, a password hash.
    Text,
    Star,
    Dot,
    Comma,
    Open,
    Close,
    /// `@` and whatever else stands alone.
    Other,
}

/// `None` when a quote does not close.
fn tokens(line: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let token = match c {
            c if c.is_whitespace() => continue,
            '`' => {
                let mut name = String::new();
                loop {
                    match chars.next()? {
                        '`' if chars.peek() == Some(&'`') => {
                            chars.next();
                            name.push('`');
                        }
                        '`' => break,
                        c => name.push(c),
                    }
                }
                Token::Quoted(name)
            }
            '\'' | '"' => {
                loop {
                    match chars.next()? {
                        '\\' => {
                            chars.next()?;
                        }
                        q if q == c && chars.peek() == Some(&c) => {
                            chars.next();
                        }
                        q if q == c => break,
                        _ => {}
                    }
                }
                Token::Text
            }
            '*' => Token::Star,
            '.' => Token::Dot,
            ',' => Token::Comma,
            '(' => Token::Open,
            ')' => Token::Close,
            c if c.is_alphanumeric() || c == '_' || c == '$' => {
                let mut word = String::from(c);
                while let Some(&next) = chars.peek() {
                    if next.is_alphanumeric() || next == '_' || next == '$' {
                        word.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                Token::Word(word)
            }
            _ => Token::Other,
        };
        tokens.push(token);
    }
    Some(tokens)
}

/// `name` against a database name of a grant, where `%` and `_` stand for any characters and
/// `\` takes the next one as it is (`` `qd\_test`.* ``).
fn like(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    // `matched[j]`: the pattern so far matches the first `j` characters of `name`.
    let mut matched = vec![false; name.len() + 1];
    matched[0] = true;
    let mut i = 0;
    while i < pattern.len() {
        let mut next = vec![false; name.len() + 1];
        match pattern[i] {
            '%' => {
                let mut any = false;
                for j in 0..=name.len() {
                    any |= matched[j];
                    next[j] = any;
                }
            }
            c => {
                let (literal, one) = if c == '\\' && i + 1 < pattern.len() {
                    i += 1;
                    (Some(pattern[i]), false)
                } else {
                    (Some(c), c == '_')
                };
                for j in 0..name.len() {
                    next[j + 1] = matched[j] && (one || literal == Some(name[j]));
                }
            }
        }
        matched = next;
        i += 1;
    }
    matched[name.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| (*line).to_owned()).collect()
    }

    fn sees(text: &[&str]) -> bool {
        may_see_triggers(&lines(text), "qd_test", "gauge")
    }

    #[test]
    fn a_select_only_account_does_not_see_triggers() {
        assert!(!sees(&[
            "GRANT USAGE ON *.* TO `qd_ro_account`@`%`",
            "GRANT SELECT, SHOW VIEW ON `qd_test`.* TO `qd_ro_account`@`%`",
        ]));
    }

    #[test]
    fn trigger_on_the_table_the_database_or_the_server_counts() {
        assert!(sees(&[
            "GRANT SELECT, TRIGGER ON `qd_test`.`gauge` TO `u`@`%`"
        ]));
        assert!(sees(&["GRANT TRIGGER ON `qd_test`.* TO `u`@`%`"]));
        assert!(sees(&[
            "GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, RELOAD, TRIGGER, \
             CREATE TABLESPACE ON *.* TO `root`@`%` WITH GRANT OPTION"
        ]));
    }

    #[test]
    fn all_privileges_counts() {
        assert!(sees(&[
            "GRANT ALL PRIVILEGES ON *.* TO `root`@`%` IDENTIFIED BY PASSWORD '*C94656' \
             WITH GRANT OPTION"
        ]));
        assert!(sees(&["GRANT ALL PRIVILEGES ON `qd_test`.* TO `qd`@`%`"]));
        assert!(sees(&["GRANT ALL ON `qd_test`.`gauge` TO `qd`@`%`"]));
    }

    #[test]
    fn another_table_or_database_does_not_count() {
        assert!(!sees(&["GRANT TRIGGER ON `qd_test`.`parent` TO `u`@`%`"]));
        assert!(!sees(&["GRANT TRIGGER ON `qd_other`.* TO `u`@`%`"]));
        assert!(!sees(&[
            "GRANT ALL PRIVILEGES ON `qd_other`.`gauge` TO `u`@`%`"
        ]));
    }

    #[test]
    fn a_database_name_with_wildcards_matches_like_the_server() {
        assert!(sees(&["GRANT ALL PRIVILEGES ON `qd\\_test`.* TO `qd`@`%`"]));
        assert!(sees(&["GRANT TRIGGER ON `qd%`.* TO `u`@`%`"]));
        assert!(sees(&["GRANT TRIGGER ON `qd_tes_`.* TO `u`@`%`"]));
        assert!(!sees(&["GRANT TRIGGER ON `qd\\_tes`.* TO `u`@`%`"]));
        assert!(
            !may_see_triggers(
                &lines(&["GRANT TRIGGER ON `qd\\_test`.* TO `u`@`%`"]),
                "qdXtest",
                "gauge"
            ),
            "an escaped _ is only itself"
        );
    }

    #[test]
    fn a_table_grant_takes_names_as_they_are() {
        assert!(!sees(&["GRANT TRIGGER ON `qd_test`.`gaug_` TO `u`@`%`"]));
        assert!(!sees(&["GRANT TRIGGER ON `qd%`.`gauge` TO `u`@`%`"]));
        assert!(!sees(&["GRANT TRIGGER ON `qd_test`.`Gauge` TO `u`@`%`"]));
    }

    #[test]
    fn roles_count_as_mysql_and_mariadb_print_them() {
        // MySQL folds the active role into the account's line.
        assert!(sees(&[
            "GRANT USAGE ON *.* TO `qd_priv_a`@`%`",
            "GRANT SELECT, TRIGGER ON `qd_test`.* TO `qd_priv_a`@`%`",
            "GRANT `qd_priv_role`@`%` TO `qd_priv_a`@`%`",
        ]));
        // MariaDB prints the current role's lines.
        assert!(sees(&[
            "GRANT `qd_priv_role` TO `qd_priv_a`@`%`",
            "GRANT SELECT ON `qd_test`.* TO `qd_priv_a`@`%`",
            "GRANT USAGE ON *.* TO `qd_priv_role`",
            "GRANT TRIGGER ON `qd_test`.* TO `qd_priv_role`",
        ]));
        // A granted role that is not active prints only its grant.
        assert!(!sees(&[
            "GRANT SELECT ON `qd_test`.* TO `qd_priv_a`@`%`",
            "GRANT `qd_priv_role`@`%` TO `qd_priv_a`@`%`",
        ]));
    }

    #[test]
    fn a_partial_revoke_takes_the_global_privilege_back() {
        let global = "GRANT TRIGGER ON *.* TO `u`@`%`";
        assert!(!sees(&[
            global,
            "REVOKE TRIGGER ON `qd_test`.* FROM `u`@`%`"
        ]));
        assert!(!sees(&[
            global,
            "REVOKE ALL PRIVILEGES ON `qd_test`.* FROM `u`@`%`"
        ]));
        assert!(sees(&[
            global,
            "REVOKE TRIGGER ON `qd_other`.* FROM `u`@`%`"
        ]));
        assert!(sees(&[global, "REVOKE INSERT ON `qd_test`.* FROM `u`@`%`"]));
        assert!(
            sees(&[
                global,
                "REVOKE TRIGGER ON `qd_test`.* FROM `u`@`%`",
                "GRANT TRIGGER ON `qd_test`.`gauge` TO `u`@`%`",
            ]),
            "a grant on the table still counts"
        );
    }

    #[test]
    fn column_lists_do_not_read_as_privileges() {
        assert!(!sees(&[
            "GRANT SELECT (`trigger`, `all`), INSERT (`TRIGGER`) ON `qd_test`.`gauge` TO `u`@`%`"
        ]));
        assert!(sees(&[
            "GRANT SELECT (`a`, `b`), TRIGGER ON `qd_test`.`gauge` TO `u`@`%`"
        ]));
    }

    #[test]
    fn routines_proxy_and_dynamic_privileges_give_nothing() {
        assert!(!sees(&[
            "GRANT EXECUTE, ALTER ROUTINE ON PROCEDURE `qd_test`.`gauge` TO `u`@`%`",
            "GRANT ALL ON FUNCTION `qd_test`.`gauge` TO `u`@`%`",
            "GRANT PROXY ON ``@`%` TO `root`@`%` WITH GRANT OPTION",
            "GRANT PROXY ON ''@'' TO 'root'@'%' WITH GRANT OPTION",
            "GRANT APPLICATION_PASSWORD_ADMIN,AUDIT_ABORT_EXEMPT,AUDIT_ADMIN ON *.* TO `root`@`%`",
            "GRANT DELETE HISTORY, SET USER ON *.* TO `u`@`%`",
        ]));
    }

    #[test]
    fn names_with_quotes_dots_and_keywords_read_whole() {
        assert!(may_see_triggers(
            &lines(&["GRANT TRIGGER ON `we``ird db`.`a.b ON c TO d` TO `u`@`%`"]),
            "we`ird db",
            "a.b ON c TO d"
        ));
        assert!(may_see_triggers(
            &lines(&["GRANT TRIGGER ON `qd_test`.`gauge` TO `it's`@`%`"]),
            "qd_test",
            "gauge"
        ));
    }

    #[test]
    fn lines_that_do_not_read_give_nothing() {
        assert!(!sees(&[
            "",
            "GRANT",
            "GRANT TRIGGER",
            "GRANT TRIGGER ON",
            "GRANT TRIGGER ON `qd_test",
            "GRANT TRIGGER ON `qd_test`.`gauge`",
            "GRANT TRIGGER ON `qd_test`.`gauge` FROM `u`@`%`",
            "GRANT TRIGGER ON *.`gauge` TO `u`@`%`",
            "GRANT (TRIGGER ON `qd_test`.* TO `u`@`%`",
            "GRANT TRIGGER) ON `qd_test`.* TO `u`@`%`",
            "SHOW TRIGGER ON `qd_test`.* TO `u`@`%`",
            "GRANT , ON `qd_test`.* TO `u`@`%`",
        ]));
    }

    #[test]
    fn like_follows_the_server() {
        assert!(like("qd\\_test", "qd_test"));
        assert!(!like("qd\\_test", "qdXtest"));
        assert!(like("qd_test", "qdXtest"));
        assert!(like("%", ""));
        assert!(like("q%t", "qd_test"));
        assert!(like("%test%", "qd_test"));
        assert!(!like("q%x", "qd_test"));
        assert!(like("qd\\%", "qd%"));
        assert!(!like("qd\\%", "qd_x"));
        assert!(like("qd\\", "qd\\"));
        assert!(like("ä_ö", "äxö"));
        assert!(!like("", "a"));
    }
}

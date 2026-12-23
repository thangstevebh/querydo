//! The table again in another database: the server's own `SHOW CREATE TABLE`, cut by its tokens.
//! Foreign keys come out of it, to go in after the rows; so do the counter of `AUTO_INCREMENT`,
//! which the rows set again, and the partitions.

use std::collections::BTreeMap;
use std::ops::Range;

use qd_core::{ColumnInfo, DbKind, Result};
use qd_driver::{
    Cells, KeyScript, KeyTarget, Loses, Session, TableFacts, TableScript, read_rows, unexpected,
};
use qd_sql::{TokenKind, tokenize};

use crate::introspect::{identifier, literal};

/// `ddl` is what `SHOW CREATE TABLE` gives for `namespace.relation`.
pub(crate) fn script(
    ddl: &str,
    columns: Vec<ColumnInfo>,
    namespace: &str,
    relation: &str,
    into: &str,
) -> Result<TableScript> {
    let parts = parts(ddl).ok_or_else(|| unexpected("a CREATE TABLE"))?;
    let table = format!("{}.{}", identifier(into), identifier(relation));
    let foreign_keys = parts
        .keys
        .into_iter()
        .map(|key| {
            let namespace = match key.namespace {
                Some(other) if other != namespace => other,
                _ => into.to_owned(),
            };
            KeyScript {
                sql: vec![format!(
                    "alter table {table} add {}{}.{}{}",
                    key.before,
                    identifier(&namespace),
                    identifier(&key.relation),
                    key.after
                )],
                name: key.name,
                namespace,
                relation: key.relation,
            }
        })
        .collect();
    Ok(TableScript {
        columns,
        table: vec![format!(
            "CREATE TABLE {table} (\n  {}\n){}",
            parts.items.join(",\n  "),
            parts.options
        )],
        foreign_keys,
        ..TableScript::default()
    })
}

struct Parts<'a> {
    /// Columns, keys and checks.
    items: Vec<&'a str>,
    keys: Vec<Key<'a>>,
    /// What follows the closing parenthesis.
    options: String,
}

struct Key<'a> {
    name: String,
    /// Up to the name of the table it points at, and from there on.
    before: &'a str,
    namespace: Option<String>,
    relation: String,
    after: &'a str,
}

fn parts(ddl: &str) -> Option<Parts<'_>> {
    let tokens: Vec<(TokenKind, Range<usize>)> = tokenize(ddl, DbKind::MySql)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .map(|token| (token.kind, token.range))
        .collect();
    let text = |at: usize| tokens.get(at).map_or("", |(_, range)| &ddl[range.clone()]);
    let open = (0..tokens.len()).find(|&at| text(at) == "(")?;
    let mut depth = 0;
    let mut starts = open + 1;
    let mut spans = Vec::new();
    let mut close = None;
    for at in open..tokens.len() {
        match text(at) {
            "(" => depth += 1,
            ")" => depth -= 1,
            "," if depth == 1 => {
                spans.push(starts..at);
                starts = at + 1;
            }
            _ => {}
        }
        if depth == 0 {
            spans.push(starts..at);
            close = Some(at);
            break;
        }
    }
    let close = close?;
    let mut items = Vec::new();
    let mut keys = Vec::new();
    for span in spans {
        if span.is_empty() {
            return None;
        }
        let whole = tokens[span.start].1.start..tokens[span.end - 1].1.end;
        let foreign = text(span.start).eq_ignore_ascii_case("CONSTRAINT")
            && text(span.start + 2).eq_ignore_ascii_case("FOREIGN");
        if !foreign {
            items.push(&ddl[whole]);
            continue;
        }
        let references = span.clone().find(|&at| {
            tokens[at].0 == TokenKind::Word && text(at).eq_ignore_ascii_case("REFERENCES")
        })?;
        let first = references + 1;
        let (namespace, last) = if text(first + 1) == "." {
            (Some(unquoted(text(first))), first + 2)
        } else {
            (None, first)
        };
        keys.push(Key {
            name: unquoted(text(span.start + 1)),
            before: &ddl[whole.start..tokens[first].1.start],
            namespace,
            relation: unquoted(text(last)),
            after: &ddl[tokens[last].1.end..whole.end],
        });
    }
    let mut options = String::new();
    let mut from = tokens[close].1.end;
    let mut at = close + 1;
    while at < tokens.len() {
        let (kind, range) = &tokens[at];
        let word = text(at);
        let partitions = match kind {
            TokenKind::Word => {
                word.eq_ignore_ascii_case("PARTITION") && text(at + 1).eq_ignore_ascii_case("BY")
            }
            // `/*!50100 PARTITION BY …`
            TokenKind::ExecutableComment => word
                .trim_start_matches(|c: char| !c.is_alphabetic())
                .starts_with("PARTITION BY"),
            _ => false,
        };
        if partitions {
            options.push_str(ddl[from..range.start].trim_end());
            return Some(Parts {
                items,
                keys,
                options,
            });
        }
        if *kind == TokenKind::Word
            && word.eq_ignore_ascii_case("AUTO_INCREMENT")
            && text(at + 1) == "="
        {
            options.push_str(ddl[from..range.start].trim_end());
            from = tokens.get(at + 2)?.1.end;
            at += 2;
        }
        at += 1;
    }
    options.push_str(&ddl[from..]);
    Some(Parts {
        items,
        keys,
        options,
    })
}

/// A name as `SHOW CREATE TABLE` writes it, always in backticks.
fn unquoted(name: &str) -> String {
    name.strip_prefix('`')
        .and_then(|name| name.strip_suffix('`'))
        .unwrap_or(name)
        .replace("``", "`")
}

pub(crate) async fn table_facts(
    session: &mut dyn Session,
    namespace: &str,
) -> Result<BTreeMap<String, TableFacts>> {
    let mut facts: BTreeMap<String, TableFacts> = BTreeMap::new();
    let schema = literal(namespace);
    let sql = format!(
        "select distinct table_schema, table_name, constraint_name, referenced_table_schema, \
           referenced_table_name \
         from information_schema.key_column_usage \
         where table_schema = {schema} and referenced_table_name is not null \
         order by table_name, constraint_name"
    );
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace {
            continue;
        }
        let relation = cells.text()?;
        let key = KeyTarget {
            name: cells.text()?,
            namespace: cells.text()?,
            relation: cells.text()?,
        };
        facts.entry(relation).or_default().foreign_keys.push(key);
    }
    let sql = format!(
        "select table_schema, table_name from information_schema.tables \
         where table_schema = {schema} and create_options like '%partitioned%'"
    );
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? == namespace {
            facts.entry(cells.text()?).or_default().loses = Some(Loses::Partitions);
        }
    }
    Ok(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(ddl: &str) -> TableScript {
        script(ddl, Vec::new(), "shop", "odd`t", "dev").unwrap()
    }

    #[test]
    fn keys_the_counter_and_partitions_come_out() {
        let script = made(
            "CREATE TABLE `odd``t` (\n  `id` bigint unsigned NOT NULL AUTO_INCREMENT,\n  \
             `e` enum('a,b','c''d','(x)') DEFAULT 'a,b',\n  \
             `s` varchar(20) DEFAULT 'x),\\n y' COMMENT 'it''s a, \\'q\\' ) and `tick`',\n  \
             PRIMARY KEY (`id`),\n  KEY `k1` (`s`(5) DESC,`id`),\n  \
             CONSTRAINT `to``s` FOREIGN KEY (`id`, `e`) REFERENCES `parent` (`id`, `e`) \
             ON DELETE CASCADE ON UPDATE SET NULL,\n  \
             CONSTRAINT `away` FOREIGN KEY (`id`) REFERENCES `other`.`t,)` (`id`),\n  \
             CONSTRAINT `chk` CHECK ((`s` <> _utf8mb4'CONSTRAINT `a` FOREIGN KEY ('))\n\
             ) ENGINE=InnoDB AUTO_INCREMENT=1000 DEFAULT CHARSET=utf8mb4 \
             COMMENT='AUTO_INCREMENT=5 PARTITION BY'\n\
             /*!50100 PARTITION BY HASH (`id`)\nPARTITIONS 4 */",
        );
        assert_eq!(
            script.table,
            [
                "CREATE TABLE `dev`.`odd``t` (\n  `id` bigint unsigned NOT NULL AUTO_INCREMENT,\n  \
              `e` enum('a,b','c''d','(x)') DEFAULT 'a,b',\n  \
              `s` varchar(20) DEFAULT 'x),\\n y' COMMENT 'it''s a, \\'q\\' ) and `tick`',\n  \
              PRIMARY KEY (`id`),\n  KEY `k1` (`s`(5) DESC,`id`),\n  \
              CONSTRAINT `chk` CHECK ((`s` <> _utf8mb4'CONSTRAINT `a` FOREIGN KEY ('))\n\
              ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='AUTO_INCREMENT=5 PARTITION BY'"
            ]
        );
        let keys: Vec<(&str, &str, &str, &str)> = script
            .foreign_keys
            .iter()
            .map(|key| {
                (
                    key.name.as_str(),
                    key.namespace.as_str(),
                    key.relation.as_str(),
                    key.sql[0].as_str(),
                )
            })
            .collect();
        assert_eq!(
            keys,
            [
                (
                    "to`s",
                    "dev",
                    "parent",
                    "alter table `dev`.`odd``t` add CONSTRAINT `to``s` FOREIGN KEY (`id`, `e`) \
                     REFERENCES `dev`.`parent` (`id`, `e`) ON DELETE CASCADE ON UPDATE SET NULL"
                ),
                (
                    "away",
                    "other",
                    "t,)",
                    "alter table `dev`.`odd``t` add CONSTRAINT `away` FOREIGN KEY (`id`) \
                     REFERENCES `other`.`t,)` (`id`)"
                ),
            ]
        );
    }

    #[test]
    fn mariadb_writes_partitions_bare() {
        let script = made(
            "CREATE TABLE `t` (\n  `a` int(11) DEFAULT NULL\n) ENGINE=InnoDB \
             AUTO_INCREMENT=7\n PARTITION BY RANGE (`a`)\n(PARTITION `p` VALUES LESS THAN (5))",
        );
        assert_eq!(
            script.table,
            ["CREATE TABLE `dev`.`odd``t` (\n  `a` int(11) DEFAULT NULL\n) ENGINE=InnoDB"]
        );
    }

    #[test]
    fn a_plain_table_stays_as_it_is() {
        let script = made(
            "CREATE TABLE `t` (\n  `partition` int DEFAULT NULL\n) ENGINE=InnoDB \
             DEFAULT CHARSET=utf8mb4 /*!80016 DEFAULT ENCRYPTION='N' */",
        );
        assert_eq!(
            script.table,
            [
                "CREATE TABLE `dev`.`odd``t` (\n  `partition` int DEFAULT NULL\n) ENGINE=InnoDB \
              DEFAULT CHARSET=utf8mb4 /*!80016 DEFAULT ENCRYPTION='N' */"
            ]
        );
        assert!(script.foreign_keys.is_empty());
    }

    #[test]
    fn a_view_is_not_a_table() {
        let view = "CREATE ALGORITHM=UNDEFINED VIEW `v` AS select 1 AS `1`";
        assert!(script(view, Vec::new(), "shop", "v", "dev").is_err());
    }
}

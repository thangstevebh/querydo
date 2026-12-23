//! What SQLite keeps only in the `CREATE` text of `sqlite_schema.sql`: constraint names, check
//! expressions, deferred foreign keys, a column's collation, `autoincrement` and generated
//! expression, the expressions and `where` of an index, when and on what a trigger fires. Read
//! with the `qd-sql` tokenizer, never parsed in full: text it does not follow yields less, not an
//! error.

use qd_core::{DbKind, Deferrable, TriggerEvent, TriggerTiming};
use qd_sql::{TokenKind, tokenize};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TableConstraints {
    pub primary: Option<Constraint>,
    pub unique: Vec<Constraint>,
    /// `columns` are the referencing ones.
    pub foreign: Vec<Constraint>,
    pub checks: Vec<Check>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Constraint {
    pub name: Option<String>,
    pub columns: Vec<String>,
    /// Foreign keys only.
    pub deferrable: Option<Deferrable>,
}

/// What a column definition of a `CREATE TABLE` says beyond its type and constraints.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ColumnClauses {
    pub name: String,
    /// As written after `COLLATE`.
    pub collation: Option<String>,
    pub autoincrement: bool,
    /// The expression of `GENERATED ALWAYS AS (…)` or `AS (…)`.
    pub generated: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TableColumns {
    pub columns: Vec<ColumnClauses>,
    pub without_rowid: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Check {
    pub name: Option<String>,
    pub expression: String,
    /// The column a column constraint sits on; empty for a table constraint.
    pub columns: Vec<String>,
}

struct Tok<'a> {
    kind: TokenKind,
    text: &'a str,
    start: usize,
    end: usize,
}

impl Tok<'_> {
    fn is_word(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(word)
    }

    fn is(&self, punctuation: &str) -> bool {
        self.kind == TokenKind::Other && self.text == punctuation
    }
}

fn tokens(sql: &str) -> Vec<Tok<'_>> {
    tokenize(sql, DbKind::Sqlite)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .map(|token| Tok {
            kind: token.kind,
            text: &sql[token.range.clone()],
            start: token.range.start,
            end: token.range.end,
        })
        .collect()
}

/// The token that closes the group `open` starts, or the end when it never closes.
fn close_of(toks: &[Tok], open: usize) -> usize {
    let mut depth = 0;
    for (i, tok) in toks.iter().enumerate().skip(open) {
        if tok.is("(") {
            depth += 1;
        } else if tok.is(")") {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    toks.len()
}

/// Token ranges of the comma-separated items between `open` and `close`.
fn items(toks: &[Tok], open: usize, close: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = open + 1;
    let mut i = start;
    while i < close {
        if toks[i].is("(") {
            i = close_of(toks, i);
        } else if toks[i].is(",") {
            out.push((start, i));
            start = i + 1;
        }
        i += 1;
    }
    if start < close {
        out.push((start, close));
    }
    out.retain(|(start, end)| start < end);
    out
}

/// A name as SQLite reads it: `"a""b"`, `` `a` ``, `[a]`, `'a'` or a bare word.
fn unquote(tok: &Tok) -> String {
    let text = tok.text;
    let inner = |quote: char| {
        let body = text.strip_prefix(quote).unwrap_or(text);
        let body = body.strip_suffix(quote).unwrap_or(body);
        body.replace(&format!("{quote}{quote}"), &quote.to_string())
    };
    match tok.kind {
        TokenKind::QuotedIdentifier if text.starts_with('[') => {
            let body = &text[1..];
            body.strip_suffix(']').unwrap_or(body).to_owned()
        }
        TokenKind::QuotedIdentifier if text.starts_with('`') => inner('`'),
        TokenKind::QuotedIdentifier => inner('"'),
        TokenKind::String => inner('\''),
        _ => text.to_owned(),
    }
}

fn text_between(sql: &str, toks: &[Tok], from: usize, to: usize) -> String {
    if from >= to {
        return String::new();
    }
    sql[toks[from].start..toks[to - 1].end].to_owned()
}

/// The first column of each item: `a collate nocase desc` names `a`.
fn column_names(toks: &[Tok], open: usize) -> (Vec<String>, usize) {
    let close = close_of(toks, open);
    let names = items(toks, open, close)
        .into_iter()
        .map(|(start, _)| unquote(&toks[start]))
        .collect();
    (names, close)
}

const TABLE_CONSTRAINTS: [&str; 5] = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"];

/// The constraints of a `CREATE TABLE … (…)`. A table made `AS SELECT`, or a virtual table, has
/// none here.
pub(crate) fn table_constraints(sql: &str) -> TableConstraints {
    let toks = tokens(sql);
    let mut out = TableConstraints::default();
    let Some(open) = toks.iter().position(|tok| tok.is("(")) else {
        return out;
    };
    if toks[..open]
        .iter()
        .any(|tok| tok.is_word("AS") || tok.is_word("VIRTUAL"))
    {
        return out;
    }
    let close = close_of(&toks, open);
    for (start, end) in items(&toks, open, close) {
        let first = &toks[start];
        if TABLE_CONSTRAINTS.iter().any(|word| first.is_word(word)) {
            scan(sql, &toks, start, end, None, &mut out);
        } else {
            let column = unquote(first);
            scan(sql, &toks, start + 1, end, Some(&column), &mut out);
        }
    }
    out
}

/// Constraints in `toks[start..end]`: those of `column`, or table constraints when `None`.
/// SQLite takes table constraints with no comma between them, so one item may hold several.
fn scan(
    sql: &str,
    toks: &[Tok],
    start: usize,
    end: usize,
    column: Option<&str>,
    out: &mut TableConstraints,
) {
    let own: Vec<String> = column.into_iter().map(str::to_owned).collect();
    let mut name: Option<String> = None;
    let group_at = |i: usize| i < end && toks[i].is("(");
    let mut i = start;
    while i < end {
        let tok = &toks[i];
        if tok.is("(") {
            i = close_of(toks, i) + 1;
            continue;
        }
        if tok.kind != TokenKind::Word {
            i += 1;
            continue;
        }
        let word = tok.text.to_ascii_uppercase();
        match word.as_str() {
            "CONSTRAINT" => {
                name = toks.get(i + 1).filter(|_| i + 1 < end).map(unquote);
                i += 2;
                continue;
            }
            "PRIMARY" | "UNIQUE" => {
                let mut next = i + 1;
                if next < end && toks[next].is_word("KEY") {
                    next += 1;
                }
                let columns = if column.is_none() && group_at(next) {
                    let (names, close) = column_names(toks, next);
                    next = close + 1;
                    names
                } else {
                    own.clone()
                };
                let constraint = Constraint {
                    name: name.take(),
                    columns,
                    deferrable: None,
                };
                if word == "PRIMARY" {
                    out.primary = Some(constraint);
                } else {
                    out.unique.push(constraint);
                }
                i = next;
                continue;
            }
            "CHECK" if group_at(i + 1) => {
                let close = close_of(toks, i + 1);
                out.checks.push(Check {
                    name: name.take(),
                    expression: text_between(sql, toks, i + 2, close.min(end)),
                    columns: own.clone(),
                });
                i = close + 1;
                continue;
            }
            "FOREIGN" => {
                let mut next = i + 1;
                if next < end && toks[next].is_word("KEY") {
                    next += 1;
                }
                let mut columns = Vec::new();
                if group_at(next) {
                    let (names, close) = column_names(toks, next);
                    columns = names;
                    next = close + 1;
                }
                out.foreign.push(Constraint {
                    name: name.take(),
                    columns,
                    deferrable: None,
                });
                if next < end && toks[next].is_word("REFERENCES") {
                    next += 1;
                }
                i = next;
                continue;
            }
            "REFERENCES" if column.is_some() => out.foreign.push(Constraint {
                name: name.take(),
                columns: own.clone(),
                deferrable: None,
            }),
            // Only a foreign key clause takes it; `NOT DEFERRABLE` is the default.
            "DEFERRABLE" if i == start || !toks[i - 1].is_word("NOT") => {
                let deferred = i + 2 < end
                    && toks[i + 1].is_word("INITIALLY")
                    && toks[i + 2].is_word("DEFERRED");
                if let Some(key) = out.foreign.last_mut() {
                    key.deferrable = Some(if deferred {
                        Deferrable::InitiallyDeferred
                    } else {
                        Deferrable::InitiallyImmediate
                    });
                }
            }
            "NOT" | "NULL" | "DEFAULT" | "COLLATE" | "GENERATED" | "AS" => name = None,
            _ => {}
        }
        i += 1;
    }
}

/// The column definitions of a `CREATE TABLE … (…)`, in order, and whether it is `WITHOUT ROWID`.
/// A table made `AS SELECT`, or a virtual table, has none here.
pub(crate) fn table_columns(sql: &str) -> TableColumns {
    let toks = tokens(sql);
    let mut out = TableColumns::default();
    let Some(open) = toks.iter().position(|tok| tok.is("(")) else {
        return out;
    };
    if toks[..open]
        .iter()
        .any(|tok| tok.is_word("AS") || tok.is_word("VIRTUAL"))
    {
        return out;
    }
    let close = close_of(&toks, open);
    for (start, end) in items(&toks, open, close) {
        if TABLE_CONSTRAINTS
            .iter()
            .any(|word| toks[start].is_word(word))
        {
            continue;
        }
        let mut column = ColumnClauses {
            name: unquote(&toks[start]),
            ..ColumnClauses::default()
        };
        let mut i = start + 1;
        while i < end {
            let tok = &toks[i];
            if tok.is("(") {
                i = close_of(&toks, i) + 1;
                continue;
            }
            if tok.is_word("COLLATE") && i + 1 < end {
                column.collation = Some(unquote(&toks[i + 1]));
                i += 2;
                continue;
            }
            if tok.is_word("AUTOINCREMENT") {
                column.autoincrement = true;
            }
            if tok.is_word("AS") && i + 1 < end && toks[i + 1].is("(") {
                let group = close_of(&toks, i + 1);
                column.generated = Some(text_between(sql, &toks, i + 2, group.min(end)));
                i = group + 1;
                continue;
            }
            i += 1;
        }
        out.columns.push(column);
    }
    out.without_rowid = toks[close.min(toks.len())..]
        .windows(2)
        .any(|pair| pair[0].is_word("WITHOUT") && pair[1].is_word("ROWID"));
    out
}

/// The `where` of a `CREATE INDEX … ON t (…) WHERE …`.
pub(crate) fn index_predicate(sql: &str) -> Option<String> {
    let toks = tokens(sql);
    let on = toks.iter().position(|tok| tok.is_word("ON"))?;
    let open = (on..toks.len()).find(|&i| toks[i].is("("))?;
    let close = close_of(&toks, open);
    let at = (close..toks.len()).find(|&i| toks[i].is_word("WHERE"))?;
    let predicate = text_between(sql, &toks, at + 1, toks.len());
    Some(predicate.trim_end_matches(';').trim_end().to_owned()).filter(|p| !p.is_empty())
}

/// When a `CREATE TRIGGER` fires, `BEFORE` when it does not say, and on what.
pub(crate) fn trigger_head(sql: &str) -> Option<(TriggerTiming, Vec<TriggerEvent>)> {
    let toks = tokens(sql);
    let mut i = toks.iter().position(|tok| tok.is_word("TRIGGER"))? + 1;
    if toks.get(i).is_some_and(|tok| tok.is_word("IF")) {
        i += 3;
    }
    i += 1;
    if toks.get(i).is_some_and(|tok| tok.is(".")) {
        i += 2;
    }
    let mut timing = TriggerTiming::Before;
    let mut events = Vec::new();
    while let Some(tok) = toks.get(i) {
        if tok.is_word("ON") && !events.is_empty() {
            return Some((timing, events));
        }
        if tok.kind == TokenKind::Word {
            match tok.text.to_ascii_uppercase().as_str() {
                "BEFORE" => timing = TriggerTiming::Before,
                "AFTER" => timing = TriggerTiming::After,
                "INSTEAD" => timing = TriggerTiming::InsteadOf,
                "INSERT" => events.push(TriggerEvent::Insert),
                "UPDATE" => events.push(TriggerEvent::Update),
                "DELETE" => events.push(TriggerEvent::Delete),
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// The text of each term of a `CREATE INDEX … ON t (…)`, without `COLLATE` and `ASC`/`DESC`.
pub(crate) fn index_terms(sql: &str) -> Vec<String> {
    let toks = tokens(sql);
    let Some(on) = toks.iter().position(|tok| tok.is_word("ON")) else {
        return Vec::new();
    };
    let Some(open) = (on..toks.len()).find(|&i| toks[i].is("(")) else {
        return Vec::new();
    };
    let close = close_of(&toks, open);
    items(&toks, open, close)
        .into_iter()
        .map(|(start, mut end)| {
            if end - start > 1 && (toks[end - 1].is_word("ASC") || toks[end - 1].is_word("DESC")) {
                end -= 1;
            }
            if end - start > 2 && toks[end - 2].is_word("COLLATE") {
                end -= 2;
            }
            text_between(sql, &toks, start, end)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, columns: &[&str]) -> Constraint {
        Constraint {
            name: Some(name.to_owned()),
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            deferrable: None,
        }
    }

    fn unnamed(columns: &[&str]) -> Constraint {
        Constraint {
            name: None,
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            deferrable: None,
        }
    }

    fn clauses(name: &str) -> ColumnClauses {
        ColumnClauses {
            name: name.to_owned(),
            ..ColumnClauses::default()
        }
    }

    #[test]
    fn deferred_foreign_keys() {
        let sql = "create table t (
            a int references p (a) on delete cascade deferrable initially deferred,
            b int references p (b) not deferrable initially deferred,
            c int, d int,
            constraint t_c foreign key (c) references p (c) deferrable initially immediate,
            foreign key (d) references p (d) deferrable
        )";
        let deferrable: Vec<Option<Deferrable>> = table_constraints(sql)
            .foreign
            .into_iter()
            .map(|key| key.deferrable)
            .collect();
        assert_eq!(
            deferrable,
            [
                Some(Deferrable::InitiallyDeferred),
                None,
                Some(Deferrable::InitiallyImmediate),
                Some(Deferrable::InitiallyImmediate),
            ]
        );
    }

    #[test]
    fn column_clauses() {
        let sql = r#"CREATE TABLE "g" (
            id integer constraint g_pk primary key autoincrement,
            label varchar(30) collate nocase not null check (label collate binary <> ''),
            "Price" numeric(8,3) default (cast(1 as numeric)),
            doubled numeric generated always as (price * 2) stored,
            half as ("Price" / 2) virtual collate "rtrim",
            constraint g_check check (id > 0)
        ) strict, without rowid"#;
        let parsed = table_columns(sql);
        assert_eq!(
            parsed.columns,
            [
                ColumnClauses {
                    autoincrement: true,
                    ..clauses("id")
                },
                ColumnClauses {
                    collation: Some("nocase".to_owned()),
                    ..clauses("label")
                },
                clauses("Price"),
                ColumnClauses {
                    generated: Some("price * 2".to_owned()),
                    ..clauses("doubled")
                },
                ColumnClauses {
                    generated: Some(r#""Price" / 2"#.to_owned()),
                    collation: Some("rtrim".to_owned()),
                    ..clauses("half")
                },
            ]
        );
        assert!(parsed.without_rowid);
        assert!(!table_columns("create table t (a int) strict").without_rowid);
        for sql in [
            "create table t as select 1 as x",
            "create virtual table t using fts5(a)",
        ] {
            assert_eq!(table_columns(sql), TableColumns::default(), "{sql}");
        }
    }

    #[test]
    fn index_predicates() {
        assert_eq!(
            index_predicate("CREATE INDEX i ON t (lower(a), b desc) WHERE b IS NOT NULL")
                .as_deref(),
            Some("b IS NOT NULL")
        );
        assert_eq!(index_predicate(r#"create index "where" on t (a)"#), None);
        assert_eq!(index_predicate("create index i on t (a) where"), None);
    }

    #[test]
    fn trigger_heads() {
        use TriggerEvent::*;
        use TriggerTiming::*;
        let head = |sql| trigger_head(sql).unwrap_or_else(|| panic!("{sql}"));
        assert_eq!(
            head("CREATE TRIGGER t AFTER UPDATE OF a, b ON x BEGIN SELECT 1; END"),
            (After, vec![Update])
        );
        assert_eq!(
            head("create temp trigger if not exists main.t instead of delete on v begin end"),
            (InsteadOf, vec![Delete])
        );
        assert_eq!(
            head(r#"create trigger "after" insert on x for each row begin select 1; end"#),
            (Before, vec![Insert])
        );
        assert_eq!(trigger_head("create trigger t"), None);
    }

    #[test]
    fn column_constraints() {
        let sql = "CREATE TABLE child (
            id integer constraint child_pk primary key autoincrement,
            parent_id integer not null constraint child_parent_fk references parent (id) on delete set null,
            name varchar(40) constraint nn not null default ('no' || 'ne') unique,
            amount numeric(10,2) constraint child_amount_check check (amount >= 0),
            mood text check (mood in ('ok', 'bad')) constraint mood_ref references moods
        )";
        let parsed = table_constraints(sql);
        assert_eq!(parsed.primary, Some(named("child_pk", &["id"])));
        assert_eq!(parsed.unique, [unnamed(&["name"])]);
        assert_eq!(
            parsed.foreign,
            [
                named("child_parent_fk", &["parent_id"]),
                named("mood_ref", &["mood"])
            ]
        );
        assert_eq!(
            parsed.checks,
            [
                Check {
                    name: Some("child_amount_check".to_owned()),
                    expression: "amount >= 0".to_owned(),
                    columns: vec!["amount".to_owned()],
                },
                Check {
                    name: None,
                    expression: "mood in ('ok', 'bad')".to_owned(),
                    columns: vec!["mood".to_owned()],
                },
            ]
        );
    }

    #[test]
    fn table_constraints_with_and_without_commas() {
        let sql = r#"create table "t ""x""" (
            "a b" int, [c] text, `d` int,
            constraint t_pk primary key ("a b" desc, [c] collate nocase)
            unique (d),
            constraint "t ""fk""" foreign key (d, c) references other (x, y),
            check (d > 0 and (c <> ','))
        ) without rowid"#;
        let parsed = table_constraints(sql);
        assert_eq!(parsed.primary, Some(named("t_pk", &["a b", "c"])));
        assert_eq!(parsed.unique, [unnamed(&["d"])]);
        assert_eq!(parsed.foreign, [named(r#"t "fk""#, &["d", "c"])]);
        assert_eq!(
            parsed.checks,
            [Check {
                name: None,
                expression: "d > 0 and (c <> ',')".to_owned(),
                columns: Vec::new(),
            }]
        );
    }

    #[test]
    fn nothing_to_read() {
        for sql in [
            "create table t as select 1 as x",
            "create virtual table t using fts5(a, b)",
            "create table t (a int, b",
            "",
        ] {
            let parsed = table_constraints(sql);
            assert_eq!(parsed.primary, None, "{sql}");
            assert!(
                parsed.unique.is_empty() && parsed.foreign.is_empty(),
                "{sql}"
            );
        }
    }

    #[test]
    fn index_terms_drop_order_and_collation() {
        assert_eq!(
            index_terms(
                "CREATE INDEX child_lower_name ON child (lower(name), amount DESC, \
                 substr(note, 1, 2) collate nocase asc) where note is not null"
            ),
            ["lower(name)", "amount", "substr(note, 1, 2)"]
        );
        assert_eq!(
            index_terms(r#"create unique index "on" on t ("x y")"#),
            [r#""x y""#]
        );
        assert!(index_terms("create index i").is_empty());
    }
}

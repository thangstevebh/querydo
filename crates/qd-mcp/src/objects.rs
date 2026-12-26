//! `find_objects` and `describe_objects` of a SQL database: tables and views, close to how
//! `CREATE TABLE` writes them, from the metadata connection.

use std::sync::Arc;

use qd_core::{
    AutoKind, ColumnInfo, DbKind, Error, FkAction, IndexInfo, KeyInfo, KeyKind, Namespace,
    NamespaceKind, Reference, Relation, RelationDetails, RelationKind,
};
use qd_engine::{Metadata, Node};
use qd_sql::{TokenKind, same_name};

use crate::text::{
    MAX_ANSWER_CHARS, chars, count, full_name, name, names, nearest, one_line, one_line_of,
};
use crate::tools::Answer;

/// A view is of no use without the end of its query, so it gets more room than other text.
pub const MAX_DEFINITION_CHARS: usize = 2_000;
/// Left for the names an answer has no room for.
const NOTE_ROOM: usize = 2_000;

pub async fn find(
    metadata: &Metadata,
    kind: DbKind,
    schema: Option<&str>,
    part: Option<&str>,
) -> Result<Answer, Error> {
    let namespaces = match schema {
        None => metadata.namespaces().await?.as_ref().clone(),
        Some(wanted) => match namespace(metadata, kind, wanted).await? {
            Some(found) => vec![found],
            None => {
                let all = metadata.namespaces().await?;
                let near = nearest(wanted, all.iter().map(|one| (one.name.as_str(), ())));
                let near: Vec<String> = near.iter().map(|(one, ())| name(one, kind)).collect();
                return Ok(Answer::error(format!(
                    "no {} `{}`{}",
                    word(kind),
                    one_line(wanted),
                    suggested(&near)
                )));
            }
        },
    };
    let wanted = part.map(|part| unquoted(part, kind).to_lowercase());
    let mut groups = Vec::new();
    let mut every_name = Vec::new();
    for one in &namespaces {
        let heading = format!("{} {}", word(kind), name(&one.name, kind));
        let relations = match metadata.relations(&one.name).await {
            Ok(relations) => relations,
            Err(error @ Error::ConnectionLost { .. }) => return Err(error),
            Err(error) => {
                let why = one_line(&error.to_string());
                groups.push((heading, 0, vec![format!("(cannot be listed: {why})")]));
                continue;
            }
        };
        let found: Vec<String> = relations
            .iter()
            .filter(|relation| {
                wanted
                    .as_ref()
                    .is_none_or(|part| relation.name.to_lowercase().contains(part))
            })
            .map(|relation| listed(relation, kind))
            .collect();
        if !found.is_empty() {
            groups.push((heading, found.len(), found));
        } else if wanted.is_some() {
            every_name.push((one.name.clone(), relations));
        }
    }
    if groups.is_empty() {
        return Ok(Answer::ok(match part {
            Some(part) => format!(
                "no table or view has {:?} in its name{}",
                one_line(part),
                suggested(&near_relations(part, &every_name, kind))
            ),
            None => "there are no tables or views".to_owned(),
        }));
    }
    let text = groups
        .iter()
        .map(|(heading, _, lines)| format!("{heading}:\n{}", lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n");
    if chars(&text) <= MAX_ANSWER_CHARS {
        return Ok(Answer::ok(text));
    }
    Ok(Answer::ok(counted(&groups, "tables and views", word(kind))))
}

/// In place of a list that is too long: how many there are, and where.
/// `word` is what each heading starts with.
pub fn counted(groups: &[(String, usize, Vec<String>)], what: &str, word: &str) -> String {
    const ROOM: usize = 10_000;
    let total: usize = groups.iter().map(|(_, found, _)| found).sum();
    let many = format!("{} {what}; too many to list.", count(total));
    if let [(heading, ..)] = groups {
        return format!("{heading}: {many} Give a part of the name.");
    }
    let mut sizes: Vec<(&str, usize)> = groups
        .iter()
        .map(|(heading, found, _)| {
            let name = heading.split_once(' ').map_or("", |(_, name)| name);
            (name, *found)
        })
        .collect();
    sizes.sort_by(|a, b| (b.1, a.0).cmp(&(a.1, b.0)));
    let mut listed = String::new();
    for (index, (name, found)) in sizes.iter().enumerate() {
        if listed.len() > ROOM {
            listed.push_str(&format!(", and {} more", count(sizes.len() - index)));
            break;
        }
        if index > 0 {
            listed.push_str(", ");
        }
        listed.push_str(&format!("{name} {}", count(*found)));
    }
    format!("{many} By {word}: {listed}\nGive a {word}, or a part of the name.")
}

fn listed(relation: &Relation, kind: DbKind) -> String {
    let mut line = name(&relation.name, kind);
    line.push_str(kind_note(relation.kind));
    push_comment(&mut line, relation.comment.as_deref());
    line
}

pub async fn describe(
    metadata: &Metadata,
    kind: DbKind,
    wanted: &[String],
) -> Result<Answer, Error> {
    let mut pieces = Pieces::new(wanted);
    let mut refreshed = false;
    for one in wanted {
        let piece = match relation(metadata, kind, one, &mut refreshed).await? {
            Lookup::Found(namespace, relation) => {
                match object(metadata, kind, &namespace, &relation).await {
                    Ok(object) => {
                        pieces.found();
                        object.written(pieces.room())
                    }
                    Err(error @ Error::ConnectionLost { .. }) => return Err(error),
                    Err(error) => format!(
                        "{}: cannot be read: {}",
                        full_name(&namespace, &relation.name, kind),
                        one_line(&error.to_string())
                    ),
                }
            }
            Lookup::Missing(near) => {
                format!("no table or view `{}`{}", one_line(one), suggested(&near))
            }
        };
        if !pieces.push(&piece) {
            break;
        }
    }
    Ok(pieces.answer())
}

/// The parts of a `describe_objects` answer, as many as fit.
pub struct Pieces<'a> {
    wanted: &'a [String],
    text: String,
    written: usize,
    found: usize,
}

impl<'a> Pieces<'a> {
    pub fn new(wanted: &'a [String]) -> Self {
        Self {
            wanted,
            text: String::new(),
            written: 0,
            found: 0,
        }
    }

    /// The part being written is about an object that exists.
    pub fn found(&mut self) {
        self.found += 1;
    }

    /// For the first part: it is shown even when it has to be cut. Those after it wait for
    /// another call instead.
    pub fn room(&self) -> usize {
        if self.text.is_empty() {
            MAX_ANSWER_CHARS - NOTE_ROOM
        } else {
            usize::MAX
        }
    }

    /// False when there is no room for `piece`, nor for the ones after it.
    pub fn push(&mut self, piece: &str) -> bool {
        if self.text.is_empty() {
            self.text.push_str(piece);
        } else if chars(&self.text) + chars(piece) + 1 > MAX_ANSWER_CHARS - NOTE_ROOM {
            return false;
        } else {
            self.text.push('\n');
            self.text.push_str(piece);
        }
        self.written += 1;
        true
    }

    pub fn answer(self) -> Answer {
        if self.found == 0 {
            return Answer::error(self.text);
        }
        let mut text = self.text;
        let left = &self.wanted[self.written..];
        if !left.is_empty() {
            let left = one_line_of(&left.join(", "), NOTE_ROOM - 200);
            text.push_str(&format!(
                "\nNot shown, because the answer would be too long: {left}. Ask for them in \
                 another call."
            ));
        }
        Answer::ok(text)
    }
}

enum Lookup {
    Found(String, Relation),
    /// The names most like the one asked for, as SQL writes them.
    Missing(Vec<String>),
}

/// The relation the agent means: a name as SQL writes it, or as it is, with its schema or in the
/// default one. One that is not there is looked for again on the server, once a call: the agent
/// may have just made it.
async fn relation(
    metadata: &Metadata,
    kind: DbKind,
    wanted: &str,
    refreshed: &mut bool,
) -> Result<Lookup, Error> {
    loop {
        for (namespace_name, name) in readings(wanted, kind) {
            let namespaces = metadata.namespaces().await?;
            let namespace = match &namespace_name {
                Some(wanted) => named(&namespaces, |one| &one.name, wanted, kind),
                None => namespaces.iter().find(|one| one.is_default),
            };
            if let Some(namespace) = namespace {
                let relations = metadata.relations(&namespace.name).await?;
                if let Some(found) = named(&relations, |one| &one.name, &name, kind) {
                    return Ok(Lookup::Found(namespace.name.clone(), found.clone()));
                }
            }
        }
        if std::mem::replace(refreshed, true) {
            break;
        }
        metadata.refresh(Node::Connection).await?;
    }
    let mut all = Vec::new();
    for namespace in metadata.namespaces().await?.iter() {
        match metadata.relations(&namespace.name).await {
            Ok(relations) => all.push((namespace.name.clone(), relations)),
            Err(error @ Error::ConnectionLost { .. }) => return Err(error),
            Err(_) => {}
        }
    }
    let last = readings(wanted, kind).into_iter().next();
    let name = last.map_or_else(|| wanted.to_owned(), |(_, name)| name);
    Ok(Lookup::Missing(near_relations(&name, &all, kind)))
}

/// What `text` may name, likeliest first: read as SQL, then letter for letter, whole or around
/// each dot. `find_objects` writes names as SQL does, and an agent also writes them bare.
fn readings(text: &str, kind: DbKind) -> Vec<(Option<String>, String)> {
    let mut readings = Vec::new();
    match qd_sql::parse_name(text, kind).as_deref() {
        Some([name]) => readings.push((None, name.clone())),
        Some([namespace, name]) => readings.push((Some(namespace.clone()), name.clone())),
        _ => {}
    }
    readings.push((None, text.to_owned()));
    for (at, _) in text.match_indices('.') {
        readings.push((Some(text[..at].to_owned()), text[at + 1..].to_owned()));
    }
    readings
}

async fn namespace(
    metadata: &Metadata,
    kind: DbKind,
    wanted: &str,
) -> Result<Option<Namespace>, Error> {
    let as_sql = qd_sql::parse_name(wanted, kind).unwrap_or_default();
    let find = |all: &[Namespace]| {
        let mut found = named(all, |one| &one.name, wanted, kind);
        if let ([name], None) = (as_sql.as_slice(), found) {
            found = named(all, |one| &one.name, name, kind);
        }
        found.cloned()
    };
    if let Some(found) = find(&metadata.namespaces().await?) {
        return Ok(Some(found));
    }
    metadata.refresh(Node::Connection).await?;
    Ok(find(&metadata.namespaces().await?))
}

/// The one named exactly so, else the one the server takes for the same name.
fn named<'a, T>(
    all: &'a [T],
    name: impl Fn(&T) -> &String,
    wanted: &str,
    kind: DbKind,
) -> Option<&'a T> {
    all.iter()
        .find(|one| name(one) == wanted)
        .or_else(|| all.iter().find(|one| same_name(name(one), wanted, kind)))
}

/// A single name without its quotes, or the text as it is.
fn unquoted(text: &str, kind: DbKind) -> String {
    match qd_sql::parse_name(text, kind).as_deref() {
        Some([name]) if text.starts_with(['"', '`', '[']) => name.clone(),
        _ => text.to_owned(),
    }
}

fn near_relations(wanted: &str, all: &[(String, Arc<Vec<Relation>>)], kind: DbKind) -> Vec<String> {
    let every = all.iter().flat_map(|(namespace, relations)| {
        relations
            .iter()
            .map(move |relation| (relation.name.as_str(), namespace))
    });
    nearest(wanted, every)
        .into_iter()
        .map(|(relation, namespace)| full_name(namespace, relation, kind))
        .collect()
}

fn suggested(near: &[String]) -> String {
    if near.is_empty() {
        "; find_objects lists what there is".to_owned()
    } else {
        format!("; the nearest: {}", near.join(", "))
    }
}

/// `schema` or `database`, as users of the database say.
fn word(kind: DbKind) -> &'static str {
    match kind.capabilities().namespace {
        NamespaceKind::Schema => "schema",
        NamespaceKind::Database => "database",
    }
}

fn kind_note(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Table => "",
        RelationKind::View => " (view)",
        RelationKind::MaterializedView => " (materialized view)",
        RelationKind::ForeignTable => " (foreign table)",
    }
}

fn push_comment(line: &mut String, comment: Option<&str>) {
    let comment = one_line(comment.unwrap_or(""));
    if !comment.is_empty() {
        line.push_str(" -- ");
        line.push_str(&comment);
    }
}

/// One table or view, in lines.
struct Object {
    head: String,
    columns: Vec<String>,
    /// Keys, indexes, what points here, the definition of a view.
    rest: Vec<String>,
}

impl Object {
    fn written(&self, room: usize) -> String {
        let lines = self.columns.iter().chain(&self.rest);
        let whole = lines.fold(self.head.clone(), |text, line| text + "\n" + line);
        if chars(&whole) <= room {
            return whole;
        }
        let room = room.saturating_sub(chars(&self.head) + 200);
        // Keys first: an agent that joins needs them more than the last columns.
        let rest = first(&self.rest, room / 2, "keys, indexes and references");
        let columns = first(&self.columns, room - chars(&rest), "columns");
        format!("{}{columns}{rest}", self.head)
    }
}

/// The first of `lines` that fit in `room`, and how many of them do not.
fn first(lines: &[String], room: usize, what: &str) -> String {
    let mut text = String::new();
    let mut used = 0;
    for (index, line) in lines.iter().enumerate() {
        used += chars(line) + 1;
        if used > room {
            let left = count(lines.len() - index);
            text.push_str(&format!(
                "\n  … {left} more {what} do not fit in one answer"
            ));
            break;
        }
        text.push('\n');
        text.push_str(line);
    }
    text
}

async fn object(
    metadata: &Metadata,
    kind: DbKind,
    namespace: &str,
    relation: &Relation,
) -> Result<Object, Error> {
    let mut head = full_name(namespace, &relation.name, kind);
    head.push_str(kind_note(relation.kind));
    push_comment(&mut head, relation.comment.as_deref());
    let Some(details) = metadata.details(namespace, &relation.name).await? else {
        head.push_str("\n  it was dropped a moment ago");
        return Ok(Object {
            head,
            columns: Vec::new(),
            rest: Vec::new(),
        });
    };
    let mut rest: Vec<String> = details.keys.iter().map(|key| key_line(key, kind)).collect();
    rest.extend(
        details
            .indexes
            .iter()
            .filter(|index| !is_of_a_key(index, &details))
            .map(|index| index_line(index, &details, kind)),
    );
    if relation.kind == RelationKind::Table {
        match metadata.references(namespace, &relation.name).await {
            Ok(references) => rest.extend(
                references
                    .iter()
                    .flat_map(|references| references.iter())
                    .map(|reference| reference_line(reference, kind)),
            ),
            Err(error @ Error::ConnectionLost { .. }) => return Err(error),
            Err(error) => rest.push(format!(
                "  (which tables refer to it cannot be read: {})",
                one_line(&error.to_string())
            )),
        }
    }
    if matches!(
        relation.kind,
        RelationKind::View | RelationKind::MaterializedView
    ) {
        match metadata.ddl(namespace, &relation.name).await {
            Ok(Some(ddl)) => rest.push(format!(
                "  definition: {}",
                one_line_of(&without_comments(&ddl, kind), MAX_DEFINITION_CHARS)
            )),
            Ok(None) => {}
            Err(error @ Error::ConnectionLost { .. }) => return Err(error),
            Err(error) => rest.push(format!(
                "  (the definition cannot be read: {})",
                one_line(&error.to_string())
            )),
        }
    }
    let columns = details.columns.iter();
    Ok(Object {
        head,
        columns: columns.map(|column| column_line(column, kind)).collect(),
        rest,
    })
}

/// On one line, a `--` would hide the rest of the statement.
fn without_comments(sql: &str, kind: DbKind) -> String {
    let mut out = String::with_capacity(sql.len());
    for token in qd_sql::tokenize(sql, kind) {
        match token.kind {
            TokenKind::LineComment | TokenKind::BlockComment => out.push(' '),
            _ => out.push_str(&sql[token.range]),
        }
    }
    out
}

fn column_line(column: &ColumnInfo, kind: DbKind) -> String {
    let mut line = format!(
        "  {} {}",
        name(&column.name, kind),
        one_line(&column.type_name)
    );
    if !column.nullable {
        line.push_str(" not null");
    }
    if let Some(default) = &column.default {
        line.push_str(&format!(" default {}", one_line(default)));
    }
    match column.auto {
        Some(AutoKind::Identity { always: true }) => {
            line.push_str(" generated always as identity");
        }
        Some(AutoKind::Identity { always: false }) => line.push_str(" identity"),
        Some(AutoKind::Serial) => line.push_str(" serial"),
        Some(AutoKind::AutoIncrement) => line.push_str(" auto_increment"),
        Some(AutoKind::RowId) => line.push_str(" filled by the database"),
        None => {}
    }
    if let Some(generated) = &column.generated {
        match &generated.expression {
            Some(expression) => {
                line.push_str(&format!(
                    " generated as {}",
                    enclosed(&one_line(expression))
                ));
            }
            None => line.push_str(" generated"),
        }
    }
    push_comment(&mut line, column.comment.as_deref());
    line
}

fn key_line(key: &KeyInfo, kind: DbKind) -> String {
    let columns = names(&key.columns, kind);
    match &key.kind {
        KeyKind::Primary => format!("  primary key ({columns})"),
        KeyKind::Unique => format!("  unique ({columns})"),
        KeyKind::Foreign {
            namespace,
            relation,
            columns: referenced,
            on_delete,
            ..
        } => format!(
            "  foreign key ({columns}) -> {} ({}){}",
            full_name(namespace, relation, kind),
            names(referenced, kind),
            on_delete_note(*on_delete)
        ),
        KeyKind::Check { expression, .. } if expression.is_empty() => {
            "  check (hidden from this account)".to_owned()
        }
        KeyKind::Check { expression, .. } => {
            format!("  check {}", enclosed(&one_line(expression)))
        }
    }
}

/// What happens to these rows when the row they point at goes; nothing for the usual refusal.
fn on_delete_note(action: Option<FkAction>) -> &'static str {
    match action {
        Some(FkAction::Cascade) => " on delete cascade",
        Some(FkAction::SetNull) => " on delete set null",
        Some(FkAction::SetDefault) => " on delete set default",
        Some(FkAction::NoAction | FkAction::Restrict) | None => "",
    }
}

fn reference_line(reference: &Reference, kind: DbKind) -> String {
    format!(
        "  referenced by {} ({}) -> ({}){}",
        full_name(&reference.namespace, &reference.relation, kind),
        names(&reference.columns, kind),
        names(&reference.referenced, kind),
        on_delete_note(reference.on_delete)
    )
}

/// The index behind a key says nothing the key does not.
fn is_of_a_key(index: &IndexInfo, details: &RelationDetails) -> bool {
    index.primary
        || (index.unique
            && index.predicate.is_none()
            && details
                .keys
                .iter()
                .any(|key| key.kind == KeyKind::Unique && key.columns == index.columns))
}

fn index_line(index: &IndexInfo, details: &RelationDetails, kind: DbKind) -> String {
    let columns: Vec<String> = index
        .columns
        .iter()
        .enumerate()
        .map(|(at, column)| {
            let is_column = details.columns.iter().any(|one| one.name == *column);
            // An index may be on an expression, which is SQL already.
            let mut written = if is_column {
                name(column, kind)
            } else {
                one_line(column)
            };
            if index.descending.get(at) == Some(&true) {
                written.push_str(" desc");
            }
            written
        })
        .collect();
    let mut line = format!(
        "  {}index {} ({})",
        if index.unique { "unique " } else { "" },
        name(&index.name, kind),
        columns.join(", ")
    );
    let plain = |method: &&String| {
        !["btree", "nonclustered", "clustered"]
            .iter()
            .any(|usual| method.eq_ignore_ascii_case(usual))
    };
    if let Some(method) = index.method.as_ref().filter(plain) {
        line.push_str(&format!(" using {}", one_line(method)));
    }
    if !index.include.is_empty() {
        line.push_str(&format!(" include ({})", names(&index.include, kind)));
    }
    if let Some(predicate) = &index.predicate {
        line.push_str(&format!(" where {}", one_line(predicate)));
    }
    if !index.usable {
        line.push_str(" (not in use)");
    }
    line
}

/// `expression` in one pair of parentheses; servers give it with and without.
fn enclosed(expression: &str) -> String {
    let mut depth = 0_i32;
    let closes_last = expression.char_indices().all(|(at, c)| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        depth > 0 || at + c.len_utf8() == expression.len()
    });
    if expression.starts_with('(') && closes_last {
        expression.to_owned()
    } else {
        format!("({expression})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_read_as_sql_and_letter_for_letter() {
        let postgres = |text| readings(text, DbKind::Postgres);
        let some = |namespace: &str, name: &str| (Some(namespace.to_owned()), name.to_owned());
        let bare = |name: &str| (None, name.to_owned());
        assert_eq!(postgres("Orders"), [bare("orders"), bare("Orders")]);
        assert_eq!(
            postgres("sales.\"order notes\"")[0],
            some("sales", "order notes")
        );
        assert_eq!(
            postgres("sales.order notes"),
            [bare("sales.order notes"), some("sales", "order notes")]
        );
        assert_eq!(
            postgres("a.b.c"),
            [bare("a.b.c"), some("a", "b.c"), some("a.b", "c")]
        );
        assert_eq!(
            readings("[dbo].[Order Details]", DbKind::SqlServer)[0],
            some("dbo", "Order Details")
        );
    }

    #[test]
    fn an_expression_gets_one_pair_of_parentheses() {
        for (given, written) in [
            ("total > 0", "(total > 0)"),
            ("(total > 0)", "(total > 0)"),
            ("((total > 0))", "((total > 0))"),
            ("(a) or (b)", "((a) or (b))"),
            ("", "()"),
        ] {
            assert_eq!(enclosed(given), written);
        }
    }

    #[test]
    fn a_definition_on_one_line_is_still_the_statement() {
        let sql =
            "-- made by hand\nCREATE VIEW v AS\n  SELECT 'a -- b' /* why */, id -- key\nFROM t;";
        assert_eq!(
            one_line(&without_comments(sql, DbKind::Postgres)),
            "CREATE VIEW v AS SELECT 'a -- b'  , id FROM t;"
        );
    }

    #[test]
    fn a_table_too_long_keeps_its_keys() {
        let object = Object {
            head: "app.wide".to_owned(),
            columns: (0..5_000)
                .map(|n| format!("  column_{n} integer"))
                .collect(),
            rest: vec!["  primary key (column_0)".to_owned()],
        };
        let written = object.written(MAX_ANSWER_CHARS - NOTE_ROOM);
        assert!(chars(&written) <= MAX_ANSWER_CHARS - NOTE_ROOM);
        assert!(written.ends_with("\n  primary key (column_0)"));
        assert!(written.contains("more columns do not fit in one answer\n"));
        assert!(written.contains("column_600 integer"));
        assert_eq!(object.written(usize::MAX).lines().count(), 5_002);
    }
}

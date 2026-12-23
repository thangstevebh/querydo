use std::collections::HashSet;

use qd_core::{KeyInfo, KeyKind, Reference};

use super::alias::next_alias;
use super::kind::Target;
use super::model::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, Join, JoinKind, Op, Operand, Query,
    Sort, Source, SourceBody, SourceId, Table, Test,
};
use super::scope::operands;

/// A table that a foreign key links with a box of the canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub source: SourceId,
    pub namespace: String,
    pub table: String,
    /// A column of the box, and the column of the table it equals.
    pub columns: Vec<(String, String)>,
    /// The key is the box's and points at the table; otherwise the table's, pointing at the box.
    pub outgoing: bool,
}

/// The foreign keys of the boxes and those that point at them, box by box, without the ones a
/// join of the canvas already follows. `keys` gives what the server says of a table: its own
/// keys, and the keys of others that point at it.
pub fn links<'a>(
    query: &Query,
    keys: impl Fn(&Table) -> (&'a [KeyInfo], &'a [Reference]),
) -> Vec<Link> {
    let mut links = Vec::new();
    for source in &query.sources {
        let SourceBody::Table(table) = &source.body else {
            continue;
        };
        let (own, references) = keys(table);
        let outgoing = own.iter().filter_map(|key| match &key.kind {
            KeyKind::Foreign {
                namespace,
                relation,
                columns,
                ..
            } => Some((namespace, relation, &key.columns, columns, true)),
            _ => None,
        });
        let incoming = references.iter().map(|reference| {
            (
                &reference.namespace,
                &reference.relation,
                &reference.referenced,
                &reference.columns,
                false,
            )
        });
        for (namespace, relation, here, there, outgoing) in outgoing.chain(incoming) {
            if here.is_empty() || here.len() != there.len() {
                continue;
            }
            let link = Link {
                source: source.id,
                namespace: namespace.clone(),
                table: relation.clone(),
                columns: here.iter().cloned().zip(there.iter().cloned()).collect(),
                outgoing,
            };
            if !links.contains(&link) && !is_followed(query, &link) {
                links.push(link);
            }
        }
    }
    links
}

/// Whether a join already matches the columns of `link` with a box of its table.
fn is_followed(query: &Query, link: &Link) -> bool {
    let boxes = query.sources.iter().filter(|source| {
        matches!(&source.body, SourceBody::Table(table)
            if table.namespace == link.namespace && table.name == link.table)
    });
    boxes.into_iter().any(|other| {
        link.columns.iter().all(|(here, there)| {
            let (here, there) = (
                ColumnRef::new(link.source, here),
                ColumnRef::new(other.id, there),
            );
            query
                .joins
                .iter()
                .any(|join| equates(&join.on, &here, &there))
        })
    })
}

fn equates(group: &Group, one: &ColumnRef, other: &ColumnRef) -> bool {
    group.items.iter().any(|item| match item {
        Condition::Test {
            column,
            test:
                Test::Compare {
                    op: Op::Eq,
                    right: Operand::Column(right),
                },
        } => (column == one && right == other) || (column == other && right == one),
        _ => false,
    })
}

/// Adds a box of `table`, joined to nothing yet.
pub fn add_table(query: &mut Query, table: Table, target: &Target) -> SourceId {
    let id = SourceId(query.max_id().map_or(1, |id| id.0 + 1));
    let alias = next_alias(query, &table.name, target);
    query.sources.push(Source {
        id,
        alias,
        body: SourceBody::Table(table),
    });
    id
}

/// Adds a box of the table `link` leads to, with an Inner join on the key's columns.
pub fn add_linked(query: &mut Query, link: &Link, table: Table, target: &Target) -> SourceId {
    let id = add_table(query, table, target);
    let on = link
        .columns
        .iter()
        .map(|(here, there)| equal(ColumnRef::new(id, there), ColumnRef::new(link.source, here)))
        .collect();
    query.joins.push(Join {
        source: id,
        kind: JoinKind::Inner,
        on: Group::all(on),
    });
    id
}

/// Matches two columns of different boxes: a new join when nothing joined the boxes before, else
/// one more condition of the join between them. Returns the box whose join it is, or `None` when
/// the columns are of one box.
///
/// The boxes joined to the base table stay as they are; those reached through the other column
/// turn to hang from it, a Left join seen from its other side becoming a Right one.
pub fn connect(query: &mut Query, one: &ColumnRef, other: &ColumnRef) -> Option<SourceId> {
    if one.source == other.source
        || query.source(one.source).is_none()
        || query.source(other.source).is_none()
    {
        return None;
    }
    let base = query.sources.first().map(|source| source.id);
    let (one_root, other_root) = (root(query, one.source), root(query, other.source));
    if one_root != other_root {
        let (child, parent) = if Some(other_root) == base {
            (one, other)
        } else {
            (other, one)
        };
        hang(query, child.source);
        query.joins.push(Join {
            source: child.source,
            kind: JoinKind::Inner,
            on: Group::all(vec![equal(child.clone(), parent.clone())]),
        });
        return Some(child.source);
    }
    let (child, parent) = if needs(query, one.source, other.source) {
        (one, other)
    } else {
        (other, one)
    };
    let join = query
        .joins
        .iter_mut()
        .find(|join| join.source == child.source)?;
    if !equates(&join.on, child, parent) {
        join.on.items.push(equal(child.clone(), parent.clone()));
    }
    Some(child.source)
}

/// Removes a box with its joins, its Result rows and the conditions that use it. The base table
/// stays. Whether it was removed.
pub fn remove_source(query: &mut Query, id: SourceId) -> bool {
    if query.sources.first().is_none_or(|base| base.id == id) || query.source(id).is_none() {
        return false;
    }
    query.sources.retain(|source| source.id != id);
    query.joins.retain(|join| join.source != id);
    query
        .fields
        .retain(|field| !matches!(&field.value, FieldValue::Column(column) if column.source == id));
    forget(query, id);
    query.joins.retain(|join| !join.on.items.is_empty());
    close_ranks(query);
    true
}

/// Sorts a row of the Result box, `None` to stop. A row newly sorted comes after the others; one
/// that stops lets those after it move up, so the ranks read 1, 2, 3.
pub fn set_sort(query: &mut Query, field: usize, descending: Option<bool>) {
    let last = query
        .fields
        .iter()
        .filter_map(|field| field.sort.map(|sort| sort.rank))
        .max()
        .unwrap_or(0);
    let Some(row) = query.fields.get_mut(field) else {
        return;
    };
    row.sort = match (descending, row.sort) {
        (None, _) => None,
        (Some(descending), Some(sort)) => Some(Sort { descending, ..sort }),
        (Some(descending), None) => Some(Sort {
            descending,
            rank: last + 1,
        }),
    };
    close_ranks(query);
}

/// Removes a row of the Result box.
pub fn remove_field(query: &mut Query, field: usize) {
    if field < query.fields.len() {
        query.fields.remove(field);
        close_ranks(query);
    }
}

/// The ranks of the sorted rows as 1, 2, 3, in the order they had.
fn close_ranks(query: &mut Query) {
    let mut sorted: Vec<(u32, usize)> = query
        .fields
        .iter()
        .enumerate()
        .filter_map(|(at, field)| field.sort.map(|sort| (sort.rank, at)))
        .collect();
    sorted.sort();
    for (rank, (_, at)) in sorted.into_iter().enumerate() {
        if let Some(sort) = &mut query.fields[at].sort {
            sort.rank = rank as u32 + 1;
        }
    }
}

/// Whether a shown row of the Result box has `column` as it is or in a total: its tick.
pub fn is_ticked(query: &Query, column: &ColumnRef) -> bool {
    query
        .fields
        .iter()
        .any(|field| field.show && field.value.is(column))
}

/// Ticks `column`: its hidden rows show, or it gets a row. Unticked, its rows go, but a row that
/// also filters or sorts only hides.
pub fn tick(query: &mut Query, column: &ColumnRef, on: bool) {
    if !on {
        query.fields.retain_mut(|field| {
            if !field.value.is(column) {
                return true;
            }
            field.show = false;
            field.filter.is_some() || field.sort.is_some()
        });
        return;
    }
    let mut found = false;
    for field in &mut query.fields {
        if field.value.is(column) {
            field.show = true;
            found = true;
        }
    }
    if !found {
        query.fields.push(Field::of_column(column.clone()));
    }
}

/// The boxes whose place in the statement waits for `id`: a join of `id` on one of them could
/// never be written.
pub fn hanging_from(query: &Query, id: SourceId) -> HashSet<SourceId> {
    query
        .sources
        .iter()
        .map(|source| source.id)
        .filter(|other| *other != id && needs(query, *other, id))
        .collect()
}

impl ColumnRef {
    pub fn new(source: SourceId, column: impl Into<String>) -> Self {
        Self {
            source,
            column: column.into(),
        }
    }
}

impl Field {
    /// The row a ticked column gets.
    pub fn of_column(column: ColumnRef) -> Self {
        Self {
            value: FieldValue::Column(column),
            name: String::new(),
            show: true,
            sort: None,
            group: Grouping::None,
            filter: None,
        }
    }
}

impl FieldValue {
    fn is(&self, column: &ColumnRef) -> bool {
        matches!(self, Self::Column(own) if own == column)
    }
}

fn equal(column: ColumnRef, right: ColumnRef) -> Condition {
    Condition::Test {
        column,
        test: Test::Compare {
            op: Op::Eq,
            right: Operand::Column(right),
        },
    }
}

/// The boxes a group names, in the order it names them.
fn named(group: &Group, into: &mut Vec<SourceId>) {
    for item in &group.items {
        match item {
            Condition::Test { column, test } => {
                into.push(column.source);
                into.extend(
                    operands(test)
                        .into_iter()
                        .filter_map(|operand| match operand {
                            Operand::Column(column) => Some(column.source),
                            Operand::Value(_) => None,
                        }),
                );
            }
            Condition::Group(group) => named(group, into),
            Condition::Exists { .. } | Condition::Custom(_) => {}
        }
    }
}

/// The other boxes the join of `id` names.
fn parents(query: &Query, id: SourceId) -> Vec<SourceId> {
    let mut names = Vec::new();
    if let Some(join) = query.joins.iter().find(|join| join.source == id) {
        named(&join.on, &mut names);
    }
    names.retain(|other| *other != id && query.source(*other).is_some());
    names
}

/// The box at the end of the joins from `id`: the base table, or one nothing joins yet.
fn root(query: &Query, id: SourceId) -> SourceId {
    let mut seen = HashSet::from([id]);
    let mut at = id;
    while let Some(&up) = parents(query, at).first() {
        if !seen.insert(up) {
            break;
        }
        at = up;
    }
    at
}

/// Whether `id` can only be written after `other`.
fn needs(query: &Query, id: SourceId, other: SourceId) -> bool {
    let mut seen = HashSet::from([id]);
    let mut left = vec![id];
    while let Some(at) = left.pop() {
        for up in parents(query, at) {
            if up == other {
                return true;
            }
            if seen.insert(up) {
                left.push(up);
            }
        }
    }
    false
}

/// Turns the joins between `id` and the end of its chain around, so that `id` has none and can
/// take a new one.
fn hang(query: &mut Query, id: SourceId) {
    let mut at = id;
    let mut up = parents(query, at).first().copied();
    let mut turning = take_join(query, at);
    let mut seen = HashSet::from([id]);
    while let (Some(join), Some(parent)) = (turning, up) {
        if !seen.insert(parent) {
            break;
        }
        at = parent;
        up = parents(query, at).first().copied();
        turning = take_join(query, at);
        query.joins.push(Join {
            source: at,
            kind: join.kind.turned(),
            on: join.on,
        });
    }
}

fn take_join(query: &mut Query, id: SourceId) -> Option<Join> {
    let at = query.joins.iter().position(|join| join.source == id)?;
    Some(query.joins.remove(at))
}

impl JoinKind {
    /// The same join, written from its other side.
    fn turned(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Inner | Self::Full => self,
        }
    }
}

/// Drops the conditions on `id` everywhere in `query`, Has rows in included, and the groups left
/// with nothing.
fn forget(query: &mut Query, id: SourceId) {
    for join in &mut query.joins {
        forget_in(&mut join.on, id);
    }
    forget_in(&mut query.filter, id);
    for field in &mut query.fields {
        if field.filter.as_ref().is_some_and(|test| compares(test, id)) {
            field.filter = None;
        }
        if matches!(&field.group, Grouping::CountIf(test) if compares(test, id)) {
            field.group = Grouping::None;
        }
    }
}

fn forget_in(group: &mut Group, id: SourceId) {
    group.items.retain_mut(|item| match item {
        Condition::Test { column, test } => column.source != id && !compares(test, id),
        Condition::Group(inner) => {
            let had = !inner.items.is_empty();
            forget_in(inner, id);
            !(had && inner.items.is_empty())
        }
        Condition::Exists { query, .. } => {
            forget(query, id);
            true
        }
        Condition::Custom(_) => true,
    });
}

fn compares(test: &Test, id: SourceId) -> bool {
    operands(test)
        .into_iter()
        .any(|operand| matches!(operand, Operand::Column(column) if column.source == id))
}

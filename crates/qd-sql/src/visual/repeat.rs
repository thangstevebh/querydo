use std::collections::{HashMap, HashSet};

use super::check::{ConditionAt, Owner, Place, Spot, Step};
use super::kind::Target;
use super::model::{
    Condition, FieldValue, Group, Grouping, Op, Operand, Query, Source, SourceBody, SourceId, Test,
};
use super::scope::{named_sources, output_name};
use crate::{TokenKind, tokenize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub at: Place,
    pub kind: WarningKind,
}

/// What the app warns of under a Result row; the statement is still written (5.4 s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarningKind {
    /// The row totals values of `source`, whose rows repeat once for each matching row of `by`.
    RowsRepeat { source: SourceId, by: SourceId },
}

/// A warning for each Sum, Avg, Count, Count if or List row whose values may count more than once
/// because a join repeats rows. Each query of the tree on its own.
pub fn warnings(query: &Query, target: &Target) -> Vec<Warning> {
    let mut found = Vec::new();
    walk(query, &[], target, &mut found);
    found
}

fn walk(query: &Query, path: &[Step], target: &Target, found: &mut Vec<Warning>) {
    rows_repeat(query, path, target, found);
    for source in &query.sources {
        if let SourceBody::Subquery(inner) = &source.body {
            let mut down = path.to_vec();
            down.push(Step::Subquery(source.id));
            walk(inner, &down, target, found);
        }
    }
    for join in &query.joins {
        let mut at = Vec::new();
        each_exists(
            &join.on,
            Owner::Join(join.source),
            &mut at,
            &mut |condition, inner| {
                let mut down = path.to_vec();
                down.push(Step::Exists(condition));
                walk(inner, &down, target, found);
            },
        );
    }
    let mut at = Vec::new();
    each_exists(
        &query.filter,
        Owner::Filter,
        &mut at,
        &mut |condition, inner| {
            let mut down = path.to_vec();
            down.push(Step::Exists(condition));
            walk(inner, &down, target, found);
        },
    );
}

fn each_exists(
    group: &Group,
    owner: Owner,
    at: &mut Vec<usize>,
    visit: &mut impl FnMut(ConditionAt, &Query),
) {
    for (index, item) in group.items.iter().enumerate() {
        at.push(index);
        match item {
            Condition::Exists { query, .. } => visit(
                ConditionAt {
                    owner,
                    path: at.clone(),
                },
                query,
            ),
            Condition::Group(inner) => each_exists(inner, owner, at, visit),
            Condition::Test { .. } | Condition::Custom(_) => {}
        }
        at.pop();
    }
}

/// One join line between two boxes of the query, with the columns each side names in the
/// `=` tests `and`-ed at the top of the join's condition.
struct Edge {
    a: SourceId,
    b: SourceId,
    a_columns: HashSet<String>,
    b_columns: HashSet<String>,
}

fn rows_repeat(query: &Query, path: &[Step], target: &Target, found: &mut Vec<Warning>) {
    let own: HashSet<SourceId> = query.sources.iter().map(|source| source.id).collect();
    let mut edges = Vec::new();
    for join in &query.joins {
        if !own.contains(&join.source) {
            continue;
        }
        let mut named = HashSet::new();
        named_sources(&join.on, &mut named);
        let mut others: Vec<SourceId> = named
            .into_iter()
            .filter(|id| *id != join.source && own.contains(id))
            .collect();
        others.sort();
        for other in others {
            edges.push(edge(join.source, other, &join.on));
        }
    }
    if edges.is_empty() {
        return;
    }
    let mut repeated: HashMap<SourceId, SourceId> = HashMap::new();
    for (at, edge) in edges.iter().enumerate() {
        let sides = [
            (edge.a, &edge.a_columns, edge.b),
            (edge.b, &edge.b_columns, edge.a),
        ];
        for (by, columns, far) in sides {
            if covers_key(query, by, columns) {
                continue;
            }
            for id in side(&edges, at, far, by) {
                repeated.entry(id).or_insert(by);
            }
        }
    }
    if repeated.is_empty() {
        return;
    }
    let alias_of: HashMap<String, SourceId> = query
        .sources
        .iter()
        .map(|source| (source.alias.to_ascii_lowercase(), source.id))
        .collect();
    for (at, field) in query.fields.iter().enumerate() {
        let totals = matches!(
            field.group,
            Grouping::Sum | Grouping::Avg | Grouping::Count | Grouping::CountIf(_) | Grouping::List
        );
        if !totals {
            continue;
        }
        let source = match &field.value {
            FieldValue::Column(column) => repeated
                .contains_key(&column.source)
                .then_some(column.source),
            FieldValue::Expression(text) => qualifiers(text, target)
                .into_iter()
                .filter_map(|alias| alias_of.get(&alias).copied())
                .find(|id| repeated.contains_key(id)),
        };
        if let Some(source) = source {
            found.push(Warning {
                at: Place {
                    path: path.to_vec(),
                    spot: Spot::Field(at),
                },
                kind: WarningKind::RowsRepeat {
                    source,
                    by: repeated[&source],
                },
            });
        }
    }
}

fn edge(a: SourceId, b: SourceId, on: &Group) -> Edge {
    let mut edge = Edge {
        a,
        b,
        a_columns: HashSet::new(),
        b_columns: HashSet::new(),
    };
    for condition in top_and(on) {
        let Condition::Test { column, test } = condition else {
            continue;
        };
        let Test::Compare {
            op: Op::Eq,
            right: Operand::Column(right),
        } = test
        else {
            continue;
        };
        let pair = [(column, right), (right, column)];
        for (left, right) in pair {
            if left.source == a && right.source == b {
                edge.a_columns.insert(left.column.clone());
                edge.b_columns.insert(right.column.clone());
            }
        }
    }
    edge
}

/// The conditions `and`-ed at the top of a group, through All of groups in it.
fn top_and(group: &Group) -> Vec<&Condition> {
    if group.any && group.items.len() > 1 {
        return Vec::new();
    }
    let mut items = Vec::new();
    for item in &group.items {
        match item {
            Condition::Group(inner) => items.extend(top_and(inner)),
            item => items.push(item),
        }
    }
    items
}

/// Whether `columns` of box `id` hold all the columns of one of its unique keys.
fn covers_key(query: &Query, id: SourceId, columns: &HashSet<String>) -> bool {
    let Some(source) = query.source(id) else {
        return false;
    };
    source_keys(source)
        .iter()
        .any(|key| key.iter().all(|column| columns.contains(column)))
}

/// The unique keys of a box, by the names its columns go out under.
fn source_keys(source: &Source) -> Vec<Vec<String>> {
    match &source.body {
        SourceBody::Table(table) => table.unique_keys.clone(),
        SourceBody::Subquery(inner) => subquery_keys(inner),
    }
}

/// A grouped subquery is unique by its shown group rows (one row when it has none); a distinct one
/// by all its rows; one of a single box also by each key of that box it shows.
fn subquery_keys(query: &Query) -> Vec<Vec<String>> {
    if query.is_grouped() {
        let keys: Vec<_> = query
            .fields
            .iter()
            .filter(|field| field.group.is_key() || (field.group == Grouping::None && field.show))
            .collect();
        if keys.iter().any(|field| !field.show) {
            return Vec::new();
        }
        vec![keys.into_iter().map(output_name).collect()]
    } else {
        let mut keys = shown_keys(query);
        if query.distinct {
            keys.push(
                query
                    .fields
                    .iter()
                    .filter(|field| field.show)
                    .map(output_name)
                    .collect(),
            );
        }
        keys
    }
}

/// The keys of the only box of an ungrouped query that it shows whole, as plain columns: a
/// filter only drops rows, and with no join nothing repeats them.
fn shown_keys(query: &Query) -> Vec<Vec<String>> {
    let [source] = query.sources.as_slice() else {
        return Vec::new();
    };
    if !query.joins.is_empty() {
        return Vec::new();
    }
    source_keys(source)
        .iter()
        .filter_map(|key| {
            key.iter()
                .map(|column| {
                    query
                        .fields
                        .iter()
                        .find(|field| {
                            field.show
                                && matches!(&field.value, FieldValue::Column(at)
                                    if at.source == source.id && at.column == *column)
                        })
                        .map(output_name)
                })
                .collect()
        })
        .collect()
}

/// The boxes reached from `start` without edge `skip` and without passing `wall`.
fn side(edges: &[Edge], skip: usize, start: SourceId, wall: SourceId) -> Vec<SourceId> {
    let mut seen = HashSet::from([start]);
    let mut queue = vec![start];
    while let Some(id) = queue.pop() {
        for (at, edge) in edges.iter().enumerate() {
            if at == skip {
                continue;
            }
            let next = if edge.a == id {
                edge.b
            } else if edge.b == id {
                edge.a
            } else {
                continue;
            };
            if next != wall && seen.insert(next) {
                queue.push(next);
            }
        }
    }
    let mut ids: Vec<_> = seen.into_iter().collect();
    ids.sort();
    ids
}

/// The words right before a `.` in `text`, in lower case: the aliases a computed column uses.
fn qualifiers(text: &str, target: &Target) -> Vec<String> {
    let tokens = tokenize(text, target.kind());
    tokens
        .iter()
        .enumerate()
        .filter(|(at, token)| {
            token.kind == TokenKind::Word
                && tokens.get(at + 1).is_some_and(|next| {
                    next.kind == TokenKind::Other && &text[next.range.clone()] == "."
                })
        })
        .map(|(_, token)| text[token.range.clone()].to_ascii_lowercase())
        .collect()
}

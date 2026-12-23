//! What the canvas says: each place to fix by its real table and short names, with how to fix it,
//! what a join keeps, and values as the app will write them. A name between `**` shows in bold.

use gpui_kit::SharedString;
use qd_sql::Dialect;
use qd_sql::visual::{
    AliasProblem, ColumnRef, Condition, FieldValue, Group, Grouping, JoinKind, Op, Operand, Owner,
    Problem, ProblemKind, Query, SourceBody, SourceId, Spot, Step, Target, Test, ValueKind,
    ValueProblem, Warning, WarningKind, check_value, is_bare, output_columns, value_kind,
};
use rust_i18n::t;

use super::board::{condition_at, is_subquery, query_at};

/// `o.status`; a box that is gone leaves `?`.
pub fn column(query: &Query, column: &ColumnRef) -> String {
    let alias = query
        .source(column.source)
        .map_or("?", |source| source.alias.as_str());
    format!("{alias}.{}", column.column)
}

pub fn box_name(query: &Query, id: SourceId) -> String {
    match query.source(id) {
        Some(source) => match &source.body {
            SourceBody::Table(table) => format!("{} {}", table.name, source.alias),
            SourceBody::Subquery(_) => source.alias.clone(),
        },
        None => "?".to_owned(),
    }
}

/// The name of the table of a box, for a sentence.
pub fn table_name(query: &Query, id: SourceId) -> String {
    match query.source(id) {
        Some(source) => match &source.body {
            SourceBody::Table(table) => table.name.clone(),
            SourceBody::Subquery(_) => source.alias.clone(),
        },
        None => "?".to_owned(),
    }
}

pub fn field_label(query: &Query, ix: usize) -> String {
    match query.fields.get(ix).map(|field| &field.value) {
        Some(FieldValue::Column(of)) => column(query, of),
        Some(FieldValue::Expression(text)) if !text.trim().is_empty() => text.trim().to_owned(),
        _ => t!("visual.row", number = ix + 1).into_owned(),
    }
}

/// The box a join came to last, and the one it leans on: `orders → customers`.
pub fn join_ends(query: &Query, id: SourceId) -> (Option<SourceId>, SourceId) {
    let other = query
        .joins
        .iter()
        .find(|join| join.source == id)
        .and_then(|join| {
            join.on
                .items
                .iter()
                .flat_map(columns_of)
                .map(|column| column.source)
                .find(|source| *source != id)
        });
    (other, id)
}

pub fn join_title(query: &Query, id: SourceId) -> String {
    let joined = table_name(query, id);
    match join_ends(query, id).0 {
        Some(other) => format!("{} → {joined}", table_name(query, other)),
        None => joined,
    }
}

pub fn columns_of(condition: &Condition) -> Vec<&ColumnRef> {
    match condition {
        Condition::Test { column, test } => {
            let operands = match test {
                Test::Compare { right, .. } => vec![right],
                Test::Between { low, high } => vec![low, high],
                Test::In { .. } | Test::Null { .. } => Vec::new(),
            };
            let others = operands.into_iter().filter_map(|operand| match operand {
                Operand::Column(column) => Some(column),
                Operand::Value(_) => None,
            });
            std::iter::once(column).chain(others).collect()
        }
        Condition::Group(group) => group.items.iter().flat_map(columns_of).collect(),
        Condition::Exists { .. } | Condition::Custom(_) => Vec::new(),
    }
}

pub fn kind_name(kind: JoinKind) -> SharedString {
    match kind {
        JoinKind::Inner => t!("visual.join.inner"),
        JoinKind::Left => t!("visual.join.left"),
        JoinKind::Right => t!("visual.join.right"),
        JoinKind::Full => t!("visual.join.full"),
    }
    .into()
}

/// Which rows the join keeps, by the names of its tables.
pub fn explain(query: &Query, id: SourceId, kind: JoinKind) -> SharedString {
    let (other, joined) = join_ends(query, id);
    let joined = table_name(query, joined);
    let Some(other) = other.or(query.sources.first().map(|base| base.id)) else {
        return SharedString::default();
    };
    let other = table_name(query, other);
    match kind {
        JoinKind::Inner => t!("visual.join.inner_keeps", one = other, other = joined),
        JoinKind::Left => t!("visual.join.left_keeps", one = other, other = joined),
        JoinKind::Right => t!("visual.join.right_keeps", one = other, other = joined),
        JoinKind::Full => t!("visual.join.full_keeps", one = other, other = joined),
    }
    .into()
}

/// The comparisons of a condition, in the order of the menu. They are SQL, not words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sign {
    Compare(Op),
    Between,
    In { negated: bool },
    Null { negated: bool },
}

impl Sign {
    pub const ALL: [Sign; 13] = [
        Sign::Compare(Op::Eq),
        Sign::Compare(Op::Ne),
        Sign::Compare(Op::Lt),
        Sign::Compare(Op::Le),
        Sign::Compare(Op::Gt),
        Sign::Compare(Op::Ge),
        Sign::Between,
        Sign::Compare(Op::Like),
        Sign::Compare(Op::NotDistinct),
        Sign::In { negated: false },
        Sign::In { negated: true },
        Sign::Null { negated: false },
        Sign::Null { negated: true },
    ];

    pub fn of(test: &Test) -> Self {
        match test {
            Test::Compare { op, .. } => Sign::Compare(*op),
            Test::Between { .. } => Sign::Between,
            Test::In { negated, .. } => Sign::In { negated: *negated },
            Test::Null { negated } => Sign::Null { negated: *negated },
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Sign::Compare(Op::Eq) => "=",
            Sign::Compare(Op::Ne) => "<>",
            Sign::Compare(Op::Lt) => "<",
            Sign::Compare(Op::Le) => "<=",
            Sign::Compare(Op::Gt) => ">",
            Sign::Compare(Op::Ge) => ">=",
            Sign::Compare(Op::Like) => "like",
            Sign::Compare(Op::NotDistinct) => "is not distinct from",
            Sign::Between => "between",
            Sign::In { negated: false } => "in",
            Sign::In { negated: true } => "not in",
            Sign::Null { negated: false } => "is null",
            Sign::Null { negated: true } => "is not null",
        }
    }

    /// `test` with this comparison: what was compared with stays where it has a place.
    pub fn apply(self, test: &Test) -> Test {
        let (first, second) = match test {
            Test::Compare { right, .. } => (Some(right.clone()), None),
            Test::Between { low, high } => (Some(low.clone()), Some(high.clone())),
            Test::In { values, .. } => (values.first().cloned().map(Operand::Value), None),
            Test::Null { .. } => (None, None),
        };
        let blank = || Operand::Value(String::new());
        match self {
            Sign::Compare(op) => Test::Compare {
                op,
                right: first.unwrap_or_else(blank),
            },
            Sign::Between => Test::Between {
                low: first.unwrap_or_else(blank),
                high: second.unwrap_or_else(blank),
            },
            Sign::In { negated } => Test::In {
                values: match test {
                    Test::In { values, .. } => values.clone(),
                    _ => match first {
                        Some(Operand::Value(text)) if !text.trim().is_empty() => vec![text],
                        _ => Vec::new(),
                    },
                },
                negated,
            },
            Sign::Null { negated } => Test::Null { negated },
        }
    }
}

/// A test as it reads after what it tests: `> 100`, `in ('VN', 'TH')`, `between 1 and 5`.
pub fn test_text(query: &Query, test: &Test, kind: ValueKind) -> String {
    let operand = |operand: &Operand| match operand {
        Operand::Column(of) => column(query, of),
        Operand::Value(text) => shown_value(text, kind),
    };
    let sign = Sign::of(test).text();
    let text = match test {
        Test::Compare { right, .. } => format!("{sign} {}", operand(right)),
        Test::Between { low, high } => format!("{sign} {} and {}", operand(low), operand(high)),
        Test::In { values, .. } => {
            let values: Vec<String> = values
                .iter()
                .map(|value| shown_value(value, kind))
                .collect();
            format!("{sign} ({})", values.join(", "))
        }
        Test::Null { .. } => sign.to_owned(),
    };
    // A value not typed yet leaves nothing after the sign.
    text.trim_end().to_owned()
}

/// A condition as it reads: `c.country in ('VN', 'TH')`; Custom as typed.
pub fn condition_text(query: &Query, item: &Condition, dialect: Dialect) -> String {
    match item {
        Condition::Test { column: of, test } => {
            let kind = kind_of(query, of, dialect);
            format!("{} {}", column(query, of), test_text(query, test, kind))
        }
        Condition::Custom(sql) => sql.split_whitespace().collect::<Vec<_>>().join(" "),
        Condition::Exists {
            query: inner,
            negated,
        } => {
            let (head, name, on) = exists_parts(query, inner, *negated, dialect);
            match on {
                Some(on) => format!("{head} {name} {} {on}", t!("visual.exists.where")),
                None => format!("{head} {name}"),
            }
        }
        Condition::Group(_) => "(…)".to_owned(),
    }
}

/// The boxes the conditions of a Has rows in name: its own table, then those of the canvas.
pub fn scope(outer: &Query, inner: &Query) -> Query {
    let mut sources = inner.sources.clone();
    sources.extend(outer.sources.iter().cloned());
    Query {
        sources,
        ..Query::default()
    }
}

/// A Has rows in as the Filter box reads it: `Has rows in`, `payments pa`, and its conditions,
/// `pa.order_id = o.id and pa.status = 'paid'`, when it has some.
pub fn exists_parts(
    outer: &Query,
    inner: &Query,
    negated: bool,
    dialect: Dialect,
) -> (String, String, Option<String>) {
    let head = if negated {
        t!("visual.exists.has_no")
    } else {
        t!("visual.exists.has")
    };
    let name = inner
        .sources
        .first()
        .map_or_else(|| "?".to_owned(), |source| box_name(inner, source.id));
    let on = (!inner.filter.items.is_empty()).then(|| {
        let scope = scope(outer, inner);
        let joiner = if inner.filter.any {
            t!("visual.join.or")
        } else {
            t!("visual.join.and")
        };
        let items: Vec<String> = inner
            .filter
            .items
            .iter()
            .map(|item| condition_text(&scope, item, dialect))
            .collect();
        items.join(&format!(" {joiner} "))
    });
    (head.into_owned(), name, on)
}

/// What a Has rows in keeps. `names` is its `scope`. The rows are of the box its conditions compare
/// with, when that is one box of the canvas.
pub fn exists_note(names: &Query, own: SourceId, on: &Group, negated: bool) -> SharedString {
    if on.items.is_empty() {
        let table = table_name(names, own);
        return if negated {
            t!("visual.exists.keeps_empty", table = table).into()
        } else {
            t!("visual.exists.keeps_any", table = table).into()
        };
    }
    let table = name_apart(names, own);
    match (compared_with(on, own), negated) {
        (Some(outer), false) => t!(
            "visual.exists.keeps_of",
            outer = name_apart(names, outer),
            table = table
        ),
        (Some(outer), true) => t!(
            "visual.exists.keeps_none_of",
            outer = name_apart(names, outer),
            table = table
        ),
        (None, false) => t!("visual.exists.keeps", table = table),
        (None, true) => t!("visual.exists.keeps_none", table = table),
    }
    .into()
}

/// The one other box `on` names. `None` when it names none or several, or has SQL typed by hand,
/// which may name any.
fn compared_with(on: &Group, own: SourceId) -> Option<SourceId> {
    fn typed(item: &Condition) -> bool {
        match item {
            Condition::Custom(_) | Condition::Exists { .. } => true,
            Condition::Group(group) => group.items.iter().any(typed),
            Condition::Test { .. } => false,
        }
    }
    if on.items.iter().any(typed) {
        return None;
    }
    let mut others = on
        .items
        .iter()
        .flat_map(columns_of)
        .map(|column| column.source)
        .filter(|source| *source != own);
    let first = others.next()?;
    others.all(|other| other == first).then_some(first)
}

/// The name of the table of a box, with its short name when another box has that table name.
fn name_apart(names: &Query, id: SourceId) -> String {
    let name = table_name(names, id);
    let twice = names
        .sources
        .iter()
        .any(|source| source.id != id && table_name(names, source.id) == name);
    if twice { box_name(names, id) } else { name }
}

/// A grouping as the Group menu names it.
pub fn grouping_name(group: &Grouping) -> SharedString {
    match group {
        Grouping::None => t!("visual.group.none"),
        Grouping::GroupBy => t!("visual.group.group_by"),
        Grouping::Day => t!("visual.group.day"),
        Grouping::Month => t!("visual.group.month"),
        Grouping::Year => t!("visual.group.year"),
        Grouping::Count => t!("visual.group.count"),
        Grouping::CountDistinct => t!("visual.group.count_distinct"),
        Grouping::CountIf(_) => t!("visual.group.count_if"),
        Grouping::Sum => t!("visual.group.sum"),
        Grouping::Avg => t!("visual.group.avg"),
        Grouping::Min => t!("visual.group.min"),
        Grouping::Max => t!("visual.group.max"),
        Grouping::List => t!("visual.group.list"),
    }
    .into()
}

/// The warning under a total whose rows repeat, by the names of the tables: what repeats, and what
/// to do instead.
pub fn warning_note(query: &Query, warning: &Warning) -> [SharedString; 2] {
    let WarningKind::RowsRepeat { source, by } = &warning.kind;
    let group = match warning.at.spot {
        Spot::Field(ix) => query.fields.get(ix).map(|field| &field.group),
        _ => None,
    };
    let total = group.map_or_else(SharedString::default, grouping_name);
    let (source, by) = (table_name(query, *source), table_name(query, *by));
    let fix = match group {
        Some(Grouping::Count | Grouping::CountIf(_)) => {
            t!("visual.warning.count_fix", source = source)
        }
        Some(Grouping::List) => t!("visual.warning.list_fix", source = source),
        _ => t!("visual.warning.total_fix", source = source),
    };
    let repeat = match group {
        Some(Grouping::List) => t!("visual.warning.repeat_list", source = source, by = by),
        _ => t!(
            "visual.warning.repeat",
            source = source,
            by = by,
            total = total
        ),
    };
    [repeat.into(), fix.into()]
}

/// A test left without what it compares with: a condition is not made of it.
pub fn is_blank(test: &Test) -> bool {
    let blank =
        |operand: &Operand| matches!(operand, Operand::Value(text) if text.trim().is_empty());
    match test {
        Test::Compare { right, .. } => blank(right),
        Test::Between { low, high } => blank(low) && blank(high),
        Test::In { values, .. } => values.is_empty(),
        Test::Null { .. } => false,
    }
}

/// The kind of the values of `column`, `Unknown` when the box or the column is gone. A total
/// of a subquery has no server type, so its kind comes from the total.
pub fn kind_of(query: &Query, column: &ColumnRef, dialect: Dialect) -> ValueKind {
    let found = query
        .source(column.source)
        .and_then(|source| match &source.body {
            SourceBody::Table(table) => table
                .column(&column.column)
                .map(|found| value_kind(&found.type_name, dialect)),
            SourceBody::Subquery(inner) => output_columns(inner, dialect)
                .into_iter()
                .find(|output| output.name == column.column)
                .map(|output| output.kind),
        });
    found.unwrap_or(ValueKind::Unknown)
}

/// A typed value as the app will write it: text in quotes, numbers without. One that does not fit
/// its column stays as typed, so the user sees what is wrong with it.
pub fn shown_value(text: &str, kind: ValueKind) -> String {
    if check_value(text, kind).is_err() {
        return text.to_owned();
    }
    let text = text.trim();
    if is_bare(text, kind) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "''"))
    }
}

fn value_note(problem: ValueProblem) -> SharedString {
    match problem {
        ValueProblem::Missing => t!("visual.value.missing"),
        ValueProblem::NotNumber => t!("visual.value.number"),
        ValueProblem::NotDate => t!("visual.value.date"),
        ValueProblem::NotDateTime => t!("visual.value.datetime"),
        ValueProblem::NotBool => t!("visual.value.bool"),
    }
    .into()
}

/// Why a short name was not taken, under the head of its box.
pub fn alias_note(
    query: &Query,
    id: SourceId,
    alias: &str,
    problem: AliasProblem,
    target: &Target,
) -> SharedString {
    match problem {
        AliasProblem::Empty => t!("visual.alias.empty"),
        AliasProblem::Invalid => t!("visual.alias.invalid"),
        AliasProblem::TooLong => t!("visual.alias.too_long"),
        AliasProblem::Reserved => t!(
            "visual.alias.reserved",
            name = alias,
            product = target.dialect.product()
        ),
        AliasProblem::Taken => {
            let other = query
                .sources
                .iter()
                .find(|source| source.id != id && source.alias.eq_ignore_ascii_case(alias))
                .map(|source| table_name(query, source.id));
            match other {
                Some(table) => t!("visual.alias.taken", table = table, name = alias),
                None => t!("visual.alias.taken_below", name = alias),
            }
        }
    }
    .into()
}

/// What to fix, for the place itself: the box, the row, the condition.
pub fn note(query: &Query, problem: &Problem, target: &Target) -> SharedString {
    match &problem.kind {
        ProblemKind::NoTable => t!("visual.problem.no_table").into(),
        ProblemKind::NotJoined => t!("visual.problem.not_joined").into(),
        ProblemKind::JoinWithoutCondition => t!("visual.problem.no_condition").into(),
        ProblemKind::FullJoin => t!(
            "visual.problem.full_join",
            product = target.dialect.product()
        )
        .into(),
        ProblemKind::UnknownSource => t!("visual.problem.unknown_source").into(),
        ProblemKind::ColumnNotFound { .. } => t!("visual.problem.column_not_found").into(),
        ProblemKind::TableNotFound => t!("visual.problem.table_not_found").into(),
        ProblemKind::Value { problem, .. } => value_note(*problem),
        ProblemKind::EmptyList => t!("visual.problem.empty_list").into(),
        ProblemKind::EmptyCustom => t!("visual.problem.empty_custom").into(),
        ProblemKind::EmptyExpression => t!("visual.problem.empty_expression").into(),
        ProblemKind::NothingShown => t!("visual.problem.nothing_shown").into(),
        ProblemKind::NotNumber => t!("visual.problem.not_number").into(),
        ProblemKind::NotDate => t!("visual.problem.not_date").into(),
        ProblemKind::ListUnsupported => t!("visual.problem.list_unsupported").into(),
        ProblemKind::SortNotGrouped => t!("visual.problem.sort_not_grouped").into(),
        ProblemKind::DistinctGrouped => t!("visual.problem.distinct_grouped").into(),
        ProblemKind::DistinctSortHidden => t!("visual.problem.distinct_sort_hidden").into(),
        ProblemKind::NoName => t!("visual.problem.no_name").into(),
        ProblemKind::DuplicateName(name) => t!("visual.problem.duplicate_name", name = name).into(),
        ProblemKind::Alias(alias) => {
            let id = match problem.at.spot {
                Spot::Source(id) => id,
                _ => SourceId(0),
            };
            let name = query.source(id).map_or("", |source| source.alias.as_str());
            alias_note(query, id, name, *alias, target)
        }
        ProblemKind::TooDeep => t!("visual.problem.too_deep").into(),
        ProblemKind::OffsetWithoutLimit => t!("visual.problem.offset_without_limit").into(),
        ProblemKind::OffsetWithoutSort => t!("visual.problem.offset_without_sort").into(),
    }
}

/// The same with what it is about first, for the list of places to fix: "**payments pa** is
/// not joined. …".
pub fn line(query: &Query, problem: &Problem, target: &Target) -> String {
    let note = note(query, problem, target);
    match &problem.kind {
        ProblemKind::NotJoined => {
            let Spot::Source(id) = problem.at.spot else {
                return note.to_string();
            };
            t!(
                "visual.problem.not_joined_line",
                name = plain(&box_name(query, id))
            )
            .into_owned()
        }
        ProblemKind::TableNotFound => {
            let Spot::Source(id) = problem.at.spot else {
                return note.to_string();
            };
            t!(
                "visual.problem.table_not_found_line",
                name = plain(&box_name(query, id))
            )
            .into_owned()
        }
        ProblemKind::ColumnNotFound { source, column } => {
            let name = format!("{}.{column}", table_name(query, *source));
            t!("visual.problem.column_not_found_line", name = plain(&name)).into_owned()
        }
        ProblemKind::Value {
            text,
            problem: what,
        } if *what != ValueProblem::Missing => {
            let (name, text) = (subject(query, &problem.at.spot), plain(text.trim()));
            match what {
                ValueProblem::NotNumber => {
                    t!("visual.value.number_line", name = name, text = text)
                }
                ValueProblem::NotBool => t!("visual.value.bool_line", name = name, text = text),
                _ => t!(
                    "visual.value.date_line",
                    name = name,
                    text = text,
                    note = note
                ),
            }
            .into_owned()
        }
        _ => match problem.at.spot {
            Spot::Query | Spot::Limit | Spot::Offset => note.to_string(),
            _ => format!("**{}**: {note}", subject(query, &problem.at.spot)),
        },
    }
}

/// The canvases a place is in, from the main one: "**lp** › Has rows in **payments**". `None`
/// on the main canvas.
pub fn inside(query: &Query, path: &[Step]) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let mut at = query;
    for step in path {
        let next = query_at(at, std::slice::from_ref(step))?;
        let base = next.sources.first().map(|source| source.id);
        parts.push(match step {
            Step::Subquery(id) => format!("**{}**", plain(&box_name(at, *id))),
            Step::Exists(place) => {
                let group = match place.owner {
                    Owner::Filter => Some(&at.filter),
                    Owner::Join(id) => at
                        .joins
                        .iter()
                        .find(|join| join.source == id)
                        .map(|join| &join.on),
                };
                let negated = matches!(
                    group.and_then(|group| condition_at(group, &place.path)),
                    Some(Condition::Exists { negated: true, .. })
                );
                let table = plain(&base.map_or_else(|| "?".to_owned(), |id| table_name(next, id)));
                if negated {
                    t!("visual.problem.in_no_rows", table = table).into_owned()
                } else {
                    t!("visual.problem.in_rows", table = table).into_owned()
                }
            }
        });
        at = next;
    }
    Some(parts.join(" › "))
}

/// A name from the database may hold `**` of its own, which would end the bold early.
fn plain(name: &str) -> String {
    name.replace("**", "*")
}

fn subject(query: &Query, spot: &Spot) -> String {
    plain(&match spot {
        Spot::Source(id) => box_name(query, *id),
        Spot::Join(id) => join_title(query, *id),
        Spot::Field(ix) | Spot::FieldFilter(ix) | Spot::CountIf(ix) => field_label(query, *ix),
        Spot::Condition(at) => {
            let mut items = match at.owner {
                Owner::Filter => Some(&query.filter.items),
                Owner::Join(id) => query
                    .joins
                    .iter()
                    .find(|join| join.source == id)
                    .map(|join| &join.on.items),
            };
            let mut found = None;
            for ix in &at.path {
                found = items.and_then(|items| items.get(*ix));
                items = match found {
                    Some(Condition::Group(group)) => Some(&group.items),
                    _ => None,
                };
            }
            match (found, at.owner) {
                (Some(Condition::Test { column: of, .. }), _) => column(query, of),
                (_, Owner::Join(id)) => join_title(query, id),
                _ => t!("visual.filter").into_owned(),
            }
        }
        Spot::Query | Spot::Limit | Spot::Offset => String::new(),
    })
}

/// The band over a canvas with parts the database no longer has, each part once, from any canvas of
/// the statement: `query` is the main one.
pub fn drifted(query: &Query, problems: &[Problem]) -> Option<String> {
    const NAMED: usize = 5;
    let mut parts: Vec<String> = Vec::new();
    for problem in problems {
        let Some(query) = query_at(query, &problem.at.path) else {
            continue;
        };
        let part = match (&problem.kind, &problem.at.spot) {
            (ProblemKind::TableNotFound, Spot::Source(id)) => {
                t!("visual.drift.table", name = plain(&table_name(query, *id)))
            }
            (ProblemKind::ColumnNotFound { source, .. }, _) if is_subquery(query, *source) => {
                continue;
            }
            (ProblemKind::ColumnNotFound { source, column }, _) => {
                let name = format!("{}.{column}", table_name(query, *source));
                t!("visual.drift.column", name = plain(&name))
            }
            _ => continue,
        }
        .into_owned();
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    let count = parts.len();
    if count == 0 {
        return None;
    }
    if count > NAMED {
        parts.truncate(NAMED);
        parts.push(t!("visual.drift.more", count = count - NAMED).into_owned());
    }
    let last = parts.pop()?;
    let list = if parts.is_empty() {
        last
    } else {
        t!("visual.drift.and", first = parts.join(", "), last = last).into_owned()
    };
    Some(
        if count == 1 {
            t!("visual.drift.one", parts = list)
        } else {
            t!("visual.drift.many", count = count, parts = list)
        }
        .into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use qd_core::DbKind;
    use qd_sql::visual::{ConditionAt, Field, Join, Place, Source, SourceColumn, Table, problems};

    use super::*;

    fn target(kind: DbKind) -> Target {
        Target::of(kind, None, "public").unwrap()
    }

    fn table(name: &str, columns: &[(&str, &str)]) -> Table {
        Table {
            namespace: "public".into(),
            name: name.into(),
            columns: columns
                .iter()
                .map(|(name, type_name)| SourceColumn {
                    name: (*name).into(),
                    type_name: (*type_name).into(),
                })
                .collect(),
            unique_keys: Vec::new(),
            missing: false,
        }
    }

    fn canvas() -> Query {
        let mut query = Query::of_table(
            SourceId(1),
            "o",
            table("orders", &[("id", "int8"), ("total", "numeric")]),
        );
        query.sources.push(Source {
            id: SourceId(2),
            alias: "c".into(),
            body: SourceBody::Table(table("customers", &[("id", "int8"), ("status", "text")])),
        });
        query
            .fields
            .push(Field::of_column(ColumnRef::new(SourceId(1), "total")));
        query
    }

    fn join(on: Vec<Condition>) -> Join {
        Join {
            source: SourceId(2),
            kind: JoinKind::Left,
            on: Group::all(on),
        }
    }

    fn test(source: u32, column: &str, op: Op, right: Operand) -> Condition {
        Condition::Test {
            column: ColumnRef::new(SourceId(source), column),
            test: Test::Compare { op, right },
        }
    }

    fn lines(query: &Query) -> Vec<String> {
        let target = target(DbKind::Postgres);
        problems(query, &target)
            .iter()
            .map(|problem| line(query, problem, &target))
            .collect()
    }

    #[test]
    fn a_box_not_joined_is_named_with_how_to_join_it() {
        assert_eq!(
            lines(&canvas()),
            [
                "**customers c** is not joined. Drag one of its columns onto a column of another \
                 table."
            ]
        );
    }

    #[test]
    fn a_bad_value_is_named_by_its_column() {
        let mut query = canvas();
        query.joins.push(join(vec![
            test(
                2,
                "id",
                Op::Eq,
                Operand::Column(ColumnRef::new(SourceId(1), "id")),
            ),
            test(1, "total", Op::Gt, Operand::Value("1,5".into())),
            test(2, "status", Op::Eq, Operand::Value(" ".into())),
        ]));
        assert_eq!(
            lines(&query),
            [
                "**o.total**: 1,5 is not a number. Use a dot for decimals: 1.5",
                "**c.status**: Type a value.",
            ]
        );
    }

    #[test]
    fn a_join_is_named_by_its_tables() {
        let mut query = canvas();
        query.joins.push(join(vec![test(
            2,
            "id",
            Op::Eq,
            Operand::Column(ColumnRef::new(SourceId(1), "id")),
        )]));
        assert_eq!(join_title(&query, SourceId(2)), "orders → customers");
        assert_eq!(
            explain(&query, SourceId(2), JoinKind::Left),
            "Left keeps every row of orders. Rows with no match in customers show its columns \
             as empty."
        );
        query.joins[0].on.items.clear();
        assert_eq!(join_title(&query, SourceId(2)), "customers");
        assert_eq!(
            lines(&query),
            ["**customers**: This join has no condition. Add one, or remove the join."]
        );
    }

    #[test]
    fn the_band_names_each_lost_part_once() {
        let mut query = canvas();
        let target = target(DbKind::Postgres);
        query.joins.push(join(vec![
            test(
                2,
                "id",
                Op::Eq,
                Operand::Column(ColumnRef::new(SourceId(1), "coupon")),
            ),
            test(1, "coupon", Op::Gt, Operand::Value("1".into())),
        ]));
        let one = problems(&query, &target);
        assert_eq!(
            drifted(&query, &one).unwrap(),
            "1 part of this canvas is not in the database any more: column **orders.coupon**. \
             Remove it or pick another to make the query."
        );
        if let Some(SourceBody::Table(table)) =
            query.source_mut(SourceId(2)).map(|source| &mut source.body)
        {
            table.missing = true;
        }
        let two = problems(&query, &target);
        let band = drifted(&query, &two).unwrap();
        assert!(
            band.starts_with("2 parts of this canvas are not in the database any more: "),
            "{band}"
        );
        assert!(band.contains("table **customers**") && band.contains("column **orders.coupon**"));
        assert_eq!(drifted(&query, &[]), None);
    }

    #[test]
    fn every_problem_has_words() {
        let query = canvas();
        let target = target(DbKind::Postgres);
        let kinds = [
            ProblemKind::NoTable,
            ProblemKind::NotJoined,
            ProblemKind::JoinWithoutCondition,
            ProblemKind::FullJoin,
            ProblemKind::UnknownSource,
            ProblemKind::ColumnNotFound {
                source: SourceId(1),
                column: "x".into(),
            },
            ProblemKind::TableNotFound,
            ProblemKind::EmptyList,
            ProblemKind::EmptyCustom,
            ProblemKind::EmptyExpression,
            ProblemKind::NothingShown,
            ProblemKind::NotNumber,
            ProblemKind::NotDate,
            ProblemKind::ListUnsupported,
            ProblemKind::SortNotGrouped,
            ProblemKind::DistinctGrouped,
            ProblemKind::DistinctSortHidden,
            ProblemKind::NoName,
            ProblemKind::DuplicateName("x".into()),
            ProblemKind::Alias(AliasProblem::Taken),
            ProblemKind::TooDeep,
            ProblemKind::OffsetWithoutLimit,
            ProblemKind::OffsetWithoutSort,
        ];
        let spots = [
            Spot::Query,
            Spot::Source(SourceId(1)),
            Spot::Source(SourceId(99)),
            Spot::Join(SourceId(2)),
            Spot::Field(0),
            Spot::Field(99),
            Spot::Condition(ConditionAt {
                owner: Owner::Join(SourceId(2)),
                path: vec![4, 2],
            }),
        ];
        for kind in kinds {
            for spot in &spots {
                let problem = Problem {
                    at: Place {
                        path: Vec::new(),
                        spot: spot.clone(),
                    },
                    kind: kind.clone(),
                };
                let text = line(&query, &problem, &target);
                assert!(text.ends_with('.'), "{kind:?} at {spot:?}: {text}");
                assert!(!text.contains("%{"), "{text}");
                let (_, bold) = crate::safety::bold(&text);
                assert!(bold.len() <= 1, "{text}");
            }
        }
    }

    #[test]
    fn values_show_as_the_app_will_write_them() {
        assert_eq!(shown_value("active", ValueKind::Text), "'active'");
        assert_eq!(shown_value("O'Brien", ValueKind::Text), "'O''Brien'");
        assert_eq!(shown_value(" 100 ", ValueKind::Number), "100");
        assert_eq!(shown_value("1,5", ValueKind::Number), "1,5");
        assert_eq!(shown_value("2026-01-02", ValueKind::Date), "'2026-01-02'");
        assert_eq!(shown_value("01/02/2026", ValueKind::Date), "01/02/2026");
        assert_eq!(shown_value("true", ValueKind::Bool), "true");
        assert_eq!(shown_value("", ValueKind::Text), "");
    }

    #[test]
    fn another_comparison_keeps_what_was_typed() {
        let eq = |text: &str| Test::Compare {
            op: Op::Eq,
            right: Operand::Value(text.into()),
        };
        let between = Sign::Between.apply(&eq("1"));
        assert_eq!(
            between,
            Test::Between {
                low: Operand::Value("1".into()),
                high: Operand::Value(String::new()),
            }
        );
        assert_eq!(Sign::Compare(Op::Eq).apply(&between), eq("1"));
        let list = Sign::In { negated: false }.apply(&eq("a"));
        assert_eq!(
            list,
            Test::In {
                values: vec!["a".into()],
                negated: false
            }
        );
        assert_eq!(
            Sign::In { negated: true }.apply(&list),
            Test::In {
                values: vec!["a".into()],
                negated: true
            }
        );
        assert_eq!(
            Sign::In { negated: false }.apply(&eq("")),
            Test::In {
                values: Vec::new(),
                negated: false
            }
        );
        let null = Sign::Null { negated: false }.apply(&list);
        assert_eq!(null, Test::Null { negated: false });
        assert_eq!(Sign::Compare(Op::Eq).apply(&null), eq(""));
        for sign in Sign::ALL {
            assert_eq!(Sign::of(&sign.apply(&eq("1"))), sign);
        }
    }
    #[test]
    fn has_rows_in_reads_with_its_table_and_conditions() {
        let outer = canvas();
        let mut inner = Query::of_table(
            SourceId(3),
            "p",
            table("payments", &[("order_id", "int8"), ("status", "text")]),
        );
        let item = |negated: bool, inner: &Query| {
            condition_text(
                &outer,
                &Condition::Exists {
                    negated,
                    query: Box::new(inner.clone()),
                },
                Dialect::Postgres,
            )
        };
        assert_eq!(item(false, &inner), "Has rows in payments p");
        inner.filter = Group {
            any: true,
            items: vec![
                test(
                    3,
                    "order_id",
                    Op::Eq,
                    Operand::Column(ColumnRef::new(SourceId(1), "id")),
                ),
                test(3, "status", Op::Eq, Operand::Value("paid".into())),
            ],
        };
        assert_eq!(
            item(true, &inner),
            "Has no rows in payments p where p.order_id = o.id or p.status = 'paid'"
        );
        let scope = scope(&outer, &inner);
        let aliases: Vec<&str> = scope.sources.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(aliases, ["p", "o", "c"], "its own table first");
    }

    #[test]
    fn a_has_rows_in_says_whose_rows_it_keeps() {
        let mut outer = canvas();
        let own = SourceId(3);
        let payments = table("payments", &[("order_id", "int8"), ("status", "text")]);
        let inner = Query::of_table(own, "p", payments);
        let with = |source: u32, column: &str| {
            let right = Operand::Column(ColumnRef::new(SourceId(source), column));
            test(3, "order_id", Op::Eq, right)
        };
        let paid = test(3, "status", Op::Eq, Operand::Value("paid".into()));
        let note = |outer: &Query, inner: &Query, items: &[Condition], negated| {
            let on = Group::all(items.to_vec());
            exists_note(&scope(outer, inner), own, &on, negated).to_string()
        };

        let linked = [with(1, "id"), paid.clone()];
        assert_eq!(
            note(&outer, &inner, &linked, false),
            "Keeps rows of orders that have at least one matching row in payments."
        );
        assert_eq!(
            note(&outer, &inner, &linked, true),
            "Keeps rows of orders that have no matching row in payments."
        );
        let grouped = [Condition::Group(Group {
            any: true,
            items: linked.to_vec(),
        })];
        assert!(note(&outer, &inner, &grouped, false).starts_with("Keeps rows of orders"));

        // None, several, or SQL that may name any.
        let any = "Keeps the rows that have at least one matching row in payments.";
        assert_eq!(note(&outer, &inner, &[paid], false), any);
        assert_eq!(
            note(&outer, &inner, &[with(1, "id"), with(2, "id")], false),
            any
        );
        let typed = Condition::Custom("p.status = c.status".into());
        assert_eq!(note(&outer, &inner, &[with(1, "id"), typed], false), any);
        assert_eq!(
            note(&outer, &inner, &[], false),
            "Keeps every row when payments has at least one row."
        );
        assert_eq!(
            note(&outer, &inner, &[], true),
            "Keeps every row when payments has no rows."
        );

        // The same table twice is told apart by short names: on the canvas, or inside and out.
        outer.sources.push(Source {
            id: SourceId(4),
            alias: "o2".into(),
            body: SourceBody::Table(table("orders", &[("id", "int8")])),
        });
        assert_eq!(
            note(&outer, &inner, &[with(4, "id")], false),
            "Keeps rows of orders o2 that have at least one matching row in payments."
        );
        let customers = Query::of_table(own, "c2", table("customers", &[("id", "int8")]));
        assert_eq!(
            note(&outer, &customers, &[with(2, "id")], true),
            "Keeps rows of customers c that have no matching row in customers c2."
        );
    }

    #[test]
    fn a_total_of_a_subquery_has_the_kind_of_its_values() {
        let mut inner = Query::of_table(
            SourceId(1),
            "oi",
            table("order_items", &[("order_id", "int8"), ("note", "text")]),
        );
        let field = |column: &str, group: Grouping, name: &str| Field {
            value: FieldValue::Column(ColumnRef::new(SourceId(1), column)),
            name: name.into(),
            show: true,
            sort: None,
            group,
            filter: None,
        };
        inner.fields = vec![
            field("order_id", Grouping::GroupBy, ""),
            field("order_id", Grouping::Sum, "units"),
            field("note", Grouping::Count, ""),
            field("note", Grouping::List, ""),
            field("note", Grouping::Max, ""),
        ];
        let mut outer = canvas();
        outer.sources.push(Source {
            id: SourceId(3),
            alias: "sq".into(),
            body: SourceBody::Subquery(Box::new(inner)),
        });
        let kind = |name: &str| {
            kind_of(
                &outer,
                &ColumnRef::new(SourceId(3), name),
                Dialect::Postgres,
            )
        };
        assert_eq!(kind("order_id"), ValueKind::Number);
        assert_eq!(kind("units"), ValueKind::Number, "a Sum has no server type");
        assert_eq!(kind("count_note"), ValueKind::Number);
        assert_eq!(kind("list_note"), ValueKind::Text);
        assert_eq!(kind("max_note"), ValueKind::Text);
        assert_eq!(kind("gone"), ValueKind::Unknown);
        assert_eq!(
            kind_of(
                &outer,
                &ColumnRef::new(SourceId(9), "id"),
                Dialect::Postgres
            ),
            ValueKind::Unknown
        );
        assert_eq!(
            shown_value("5", kind("units")),
            "5",
            "a number is written without quotes"
        );
    }

    /// Only the server knows a computed column's type, and the statement writes digits bare.
    #[test]
    fn a_value_for_a_computed_column_shows_as_the_statement_writes_it() {
        let mut inner = Query::of_table(
            SourceId(1),
            "o",
            table("orders", &[("id", "int8"), ("total", "numeric")]),
        );
        inner.fields = vec![Field {
            value: FieldValue::Expression("rank() over (order by o.total desc)".into()),
            name: "rnk".into(),
            show: true,
            sort: None,
            group: Grouping::None,
            filter: None,
        }];
        let mut outer = Query {
            sources: vec![Source {
                id: SourceId(2),
                alias: "sq".into(),
                body: SourceBody::Subquery(Box::new(inner)),
            }],
            ..Query::default()
        };
        let rnk = ColumnRef::new(SourceId(2), "rnk");
        outer.fields.push(Field::of_column(rnk.clone()));
        assert_eq!(kind_of(&outer, &rnk, Dialect::Postgres), ValueKind::Unknown);
        for (typed, written) in [
            ("1", "1"),
            (" -2.5 ", "-2.5"),
            ("3e2", "3e2"),
            ("abc", "'abc'"),
            ("1,5", "'1,5'"),
        ] {
            outer.filter = Group::all(vec![Condition::Test {
                column: rnk.clone(),
                test: Test::Compare {
                    op: Op::Le,
                    right: Operand::Value(typed.into()),
                },
            }]);
            let shown = condition_text(&outer, &outer.filter.items[0], Dialect::Postgres);
            assert_eq!(shown, format!("sq.rnk <= {written}"));
            let sql = qd_sql::visual::sql(&outer, &target(DbKind::Postgres)).unwrap();
            assert!(sql.contains(&format!("where sq.rnk <= {written}")), "{sql}");
        }
    }

    #[test]
    fn what_it_says_of_each_product() {
        let query = canvas();
        let mut said = String::new();
        for dialect in Dialect::ALL {
            let target = Target {
                dialect,
                ..target(DbKind::Postgres)
            };
            said.push_str(&format!("{dialect:?}\n"));
            for what in [
                ProblemKind::FullJoin,
                ProblemKind::ListUnsupported,
                ProblemKind::Alias(AliasProblem::Reserved),
            ] {
                let problem = Problem {
                    at: Place {
                        path: Vec::new(),
                        spot: Spot::Source(SourceId(1)),
                    },
                    kind: what,
                };
                said.push_str(&format!("  {}\n", line(&query, &problem, &target)));
            }
        }
        insta::assert_snapshot!(said);
    }
}

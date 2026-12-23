use std::collections::HashSet;

use super::kind::{ValueKind, sqlserver_integer, value_kind};
use super::model::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, Join, Operand, Query, Source,
    SourceBody, SourceId, Test,
};
use crate::Dialect;

/// The queries whose sources a condition may name: the query itself, and for a Has rows in the
/// queries around it. A subquery in `from` sees only its own.
#[derive(Clone)]
pub(crate) struct Scope<'a> {
    queries: Vec<&'a Query>,
}

/// What a column reference reaches.
pub(crate) enum Reach {
    Column(Facts),
    /// No source of that id in reach.
    NoSource,
    /// The source has no such column.
    NoColumn,
    /// The source is a table the server no longer has: reported once, at its box.
    Lost,
}

/// What the checks and the writer need to know of a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Facts {
    pub kind: ValueKind,
    /// The server's type of a column; empty for a computed value.
    pub type_name: String,
}

impl Facts {
    pub fn unknown() -> Self {
        Self {
            kind: ValueKind::Unknown,
            type_name: String::new(),
        }
    }

    fn of(kind: ValueKind) -> Self {
        Self {
            kind,
            type_name: String::new(),
        }
    }
}

/// A shown row of a Result box as a column of the query: what a box of a subquery lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputColumn {
    pub name: String,
    pub kind: ValueKind,
    /// The column's server type when the row shows a column as it is, or its Min or Max.
    pub type_name: String,
}

impl<'a> Scope<'a> {
    pub fn root(query: &'a Query) -> Self {
        Self {
            queries: vec![query],
        }
    }

    pub fn inner(&self, query: &'a Query) -> Self {
        let mut queries = self.queries.clone();
        queries.push(query);
        Self { queries }
    }

    pub fn query(&self) -> &'a Query {
        self.queries[self.queries.len() - 1]
    }

    pub fn source(&self, id: SourceId) -> Option<&'a Source> {
        self.queries.iter().rev().find_map(|query| query.source(id))
    }

    /// Whether `id` is a source of a query around this one.
    pub fn is_outer(&self, id: SourceId) -> bool {
        self.queries[..self.queries.len() - 1]
            .iter()
            .any(|query| query.source(id).is_some())
    }

    pub fn reach(&self, column: &ColumnRef, dialect: Dialect) -> Reach {
        let Some(source) = self.source(column.source) else {
            return Reach::NoSource;
        };
        match &source.body {
            SourceBody::Table(table) if table.missing => Reach::Lost,
            SourceBody::Table(table) => match table.column(&column.column) {
                Some(found) => Reach::Column(Facts {
                    kind: value_kind(&found.type_name, dialect),
                    type_name: found.type_name.clone(),
                }),
                None => Reach::NoColumn,
            },
            SourceBody::Subquery(query) => {
                match output_columns(query, dialect)
                    .into_iter()
                    .find(|output| output.name == column.column)
                {
                    Some(output) => Reach::Column(Facts {
                        kind: output.kind,
                        type_name: output.type_name,
                    }),
                    None => Reach::NoColumn,
                }
            }
        }
    }

    pub fn facts(&self, column: &ColumnRef, dialect: Dialect) -> Option<Facts> {
        match self.reach(column, dialect) {
            Reach::Column(facts) => Some(facts),
            _ => None,
        }
    }

    /// The value a row shows before any total: a column, or the text of a computed column.
    pub fn value_facts(&self, value: &FieldValue, dialect: Dialect) -> Facts {
        match value {
            FieldValue::Column(column) => {
                self.facts(column, dialect).unwrap_or_else(Facts::unknown)
            }
            FieldValue::Expression(_) => Facts::unknown(),
        }
    }

    /// What a row's filter tests: its value, or the total of it. A total's type is known where
    /// SQL Server needs it: a Sum or Avg over a count of a subquery.
    pub fn shown_facts(&self, field: &Field, dialect: Dialect) -> Facts {
        let value = self.value_facts(&field.value, dialect);
        match field.group {
            Grouping::None | Grouping::GroupBy | Grouping::Min | Grouping::Max => value,
            Grouping::Day | Grouping::Month | Grouping::Year => Facts::of(ValueKind::Date),
            Grouping::Count | Grouping::CountDistinct | Grouping::CountIf(_) => Facts {
                kind: ValueKind::Number,
                type_name: match dialect {
                    Dialect::SqlServer => "int",
                    Dialect::Sqlite => "integer",
                    Dialect::Postgres | Dialect::MySql | Dialect::MariaDb => "bigint",
                }
                .to_owned(),
            },
            Grouping::Sum
                if dialect == Dialect::SqlServer
                    && sqlserver_integer(&value.type_name).is_some() =>
            {
                Facts {
                    kind: ValueKind::Number,
                    type_name: "bigint".to_owned(),
                }
            }
            Grouping::Sum | Grouping::Avg => Facts::of(ValueKind::Number),
            Grouping::List => Facts::of(ValueKind::Text),
        }
    }
}

/// The kind of what a row's Filter tests, as the canvas checks its values: a total's, or the row's
/// own.
pub fn shown_kind(query: &Query, field: usize, dialect: Dialect) -> ValueKind {
    query.fields.get(field).map_or(ValueKind::Unknown, |field| {
        Scope::root(query).shown_facts(field, dialect).kind
    })
}

/// The columns a box of `query` as a subquery lists: its shown rows, by name.
pub fn output_columns(query: &Query, dialect: Dialect) -> Vec<OutputColumn> {
    let scope = Scope::root(query);
    query
        .fields
        .iter()
        .filter(|field| field.show)
        .map(|field| {
            let facts = scope.shown_facts(field, dialect);
            OutputColumn {
                name: output_name(field),
                kind: facts.kind,
                type_name: facts.type_name,
            }
        })
        .collect()
}

/// The name a row gets when its Name is empty (5.4 p): the column, with the grouping before or
/// after it. A computed column has none.
pub fn default_name(field: &Field) -> String {
    let FieldValue::Column(column) = &field.value else {
        return String::new();
    };
    let name = &column.column;
    match field.group {
        Grouping::None | Grouping::GroupBy => name.clone(),
        Grouping::Day => format!("{name}_day"),
        Grouping::Month => format!("{name}_month"),
        Grouping::Year => format!("{name}_year"),
        Grouping::Count => format!("count_{name}"),
        Grouping::CountDistinct => format!("count_distinct_{name}"),
        Grouping::CountIf(_) => format!("count_if_{name}"),
        Grouping::Sum => format!("sum_{name}"),
        Grouping::Avg => format!("avg_{name}"),
        Grouping::Min => format!("min_{name}"),
        Grouping::Max => format!("max_{name}"),
        Grouping::List => format!("list_{name}"),
    }
}

/// The name a row's column has in the result.
pub fn output_name(field: &Field) -> String {
    let name = field.name.trim();
    if name.is_empty() {
        default_name(field)
    } else {
        name.to_owned()
    }
}

/// Whether a row with no grouping of its own groups because another row totals.
pub fn is_auto(query: &Query, field: usize) -> bool {
    query
        .fields
        .get(field)
        .is_some_and(|field| field.group == Grouping::None && field.show && query.is_grouped())
}

/// The sources a group names, outside Has rows in.
pub(crate) fn named_sources(group: &Group, into: &mut HashSet<SourceId>) {
    for item in &group.items {
        match item {
            Condition::Test { column, test } => {
                into.insert(column.source);
                for operand in operands(test) {
                    if let Operand::Column(column) = operand {
                        into.insert(column.source);
                    }
                }
            }
            Condition::Group(group) => named_sources(group, into),
            Condition::Exists { .. } | Condition::Custom(_) => {}
        }
    }
}

pub(crate) fn operands(test: &Test) -> Vec<&Operand> {
    match test {
        Test::Compare { right, .. } => vec![right],
        Test::Between { low, high } => vec![low, high],
        Test::In { .. } | Test::Null { .. } => Vec::new(),
    }
}

/// The joins in the order they can be written: each after the sources its condition names.
/// Second, the sources no join connects to the base table, in their order on the canvas.
pub(crate) fn join_order<'a>(scope: &Scope<'a>) -> (Vec<&'a Join>, Vec<SourceId>) {
    let query = scope.query();
    let Some(base) = query.sources.first() else {
        return (Vec::new(), Vec::new());
    };
    let mut placed: HashSet<SourceId> = HashSet::from([base.id]);
    let mut pending: Vec<&Join> = query
        .joins
        .iter()
        .filter(|join| join.source != base.id && query.source(join.source).is_some())
        .collect();
    let mut order = Vec::new();
    loop {
        let next = pending.iter().position(|join| {
            if placed.contains(&join.source) {
                return false;
            }
            let mut named = HashSet::new();
            named_sources(&join.on, &mut named);
            let connects = named.iter().any(|id| placed.contains(id));
            let ready = named
                .iter()
                .all(|id| *id == join.source || placed.contains(id) || scope.is_outer(*id));
            connects && ready
        });
        let Some(at) = next else { break };
        let join = pending.remove(at);
        placed.insert(join.source);
        order.push(join);
    }
    let unjoined = query
        .sources
        .iter()
        .skip(1)
        .map(|source| source.id)
        .filter(|id| !placed.contains(id))
        .collect();
    (order, unjoined)
}

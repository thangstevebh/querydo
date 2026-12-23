use std::collections::HashSet;

use qd_core::RelationDetails;

use super::alias::{AliasProblem, check_alias};
use super::kind::{Target, ValueKind};
use super::model::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, Op, Operand, Query, SourceBody,
    SourceId, Table, Test,
};
use super::scope::{Facts, Reach, Scope, join_order, output_name};
use super::value::{ValueProblem, check_value};
use super::write::live_items;
use crate::Dialect;

/// Subqueries below the canvas, in `from` or under Has rows in.
pub const MAX_DEPTH: usize = 3;

/// Where on the canvas something is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The way down from the canvas to the query it is in; empty for the canvas itself.
    pub path: Vec<Step>,
    pub spot: Spot,
}

/// One level down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Into the box of a subquery in `from`.
    Subquery(SourceId),
    /// Into a Has rows in or Has no rows in.
    Exists(ConditionAt),
}

/// A condition, by the group it is in and its index at each level of groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionAt {
    pub owner: Owner,
    pub path: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// The Filter box.
    Filter,
    /// The join that brings this source.
    Join(SourceId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    /// The query as a whole.
    Query,
    /// A box.
    Source(SourceId),
    /// The join line to a box.
    Join(SourceId),
    /// A row of the Result box.
    Field(usize),
    /// The Filter cell of a row.
    FieldFilter(usize),
    /// The condition of a row's Count if.
    CountIf(usize),
    Condition(ConditionAt),
    Limit,
    Offset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub at: Place,
    pub kind: ProblemKind,
}

/// Why the canvas cannot become a statement yet (5.4 h).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemKind {
    /// A query with no box.
    NoTable,
    /// No join connects the box to the base table (no cross join).
    NotJoined,
    JoinWithoutCondition,
    /// MySQL and MariaDB have no `full join`.
    FullJoin,
    /// A condition or row names a box that is gone, or one a subquery in `from` cannot see.
    UnknownSource,
    /// The box has no such column: gone from the table, or no longer shown by the subquery.
    ColumnNotFound {
        source: SourceId,
        column: String,
    },
    /// The server no longer has the table (`drift`).
    TableNotFound,
    /// A typed value that does not fit its column.
    Value {
        text: String,
        problem: ValueProblem,
    },
    EmptyList,
    EmptyCustom,
    EmptyExpression,
    NothingShown,
    /// Sum or Avg of a column that is not a number.
    NotNumber,
    /// Day, Month or Year of a column that is not a date.
    NotDate,
    /// SQL Server before 2017 has no `string_agg`.
    ListUnsupported,
    /// A grouped query sorted by a row that neither groups nor totals.
    SortNotGrouped,
    DistinctGrouped,
    /// Distinct sorted by a hidden row: MariaDB and SQLite sort by any value of it.
    DistinctSortHidden,
    /// A shown computed column with no name.
    NoName,
    /// A second shown row with this name, case aside.
    DuplicateName(String),
    Alias(AliasProblem),
    /// Deeper than `MAX_DEPTH`.
    TooDeep,
    OffsetWithoutLimit,
    OffsetWithoutSort,
}

/// Every place the canvas is not yet complete, in canvas order: each query's boxes, joins,
/// Result rows, then its Filter box, a subquery where its box or condition is.
pub fn problems(query: &Query, target: &Target) -> Vec<Problem> {
    let mut checker = Checker {
        target,
        dialect: target.dialect,
        aliases: HashSet::new(),
        found: Vec::new(),
    };
    checker.query(&Scope::root(query), &[], false, 0);
    checker.found
}

/// Reads the tables of the canvas again: a table the server no longer has is marked missing,
/// the others take the server's columns and keys now. Returns where the canvas no longer fits
/// the server: missing tables, and columns it still uses that are gone (5.3).
pub fn drift(
    query: &mut Query,
    target: &Target,
    mut details: impl FnMut(&str, &str) -> Option<RelationDetails>,
) -> Vec<Problem> {
    query.each_query_mut(&mut |query| {
        for source in &mut query.sources {
            if let SourceBody::Table(table) = &mut source.body {
                match details(&table.namespace, &table.name) {
                    Some(found) => {
                        *table = Table::from_details(&table.namespace, &table.name, &found)
                    }
                    None => table.missing = true,
                }
            }
        }
    });
    problems(query, target)
        .into_iter()
        .filter(|problem| {
            matches!(
                problem.kind,
                ProblemKind::TableNotFound | ProblemKind::ColumnNotFound { .. }
            )
        })
        .collect()
}

struct Checker<'t> {
    target: &'t Target,
    dialect: Dialect,
    /// Every alias seen so far in the tree, in lower case.
    aliases: HashSet<String>,
    found: Vec<Problem>,
}

impl Checker<'_> {
    fn report(&mut self, path: &[Step], spot: Spot, kind: ProblemKind) {
        self.found.push(Problem {
            at: Place {
                path: path.to_vec(),
                spot,
            },
            kind,
        });
    }

    fn query(&mut self, scope: &Scope, path: &[Step], exists: bool, depth: usize) {
        let query = scope.query();
        if query.sources.is_empty() {
            self.report(path, Spot::Query, ProblemKind::NoTable);
        }
        self.sources(scope, path, depth);
        self.joins(scope, path, depth);
        if !exists {
            self.fields(scope, path);
            self.paging(query, path);
        }
        let mut at = Vec::new();
        self.group(&query.filter, scope, path, Owner::Filter, &mut at, depth);
    }

    fn sources(&mut self, scope: &Scope, path: &[Step], depth: usize) {
        for source in &scope.query().sources {
            let spot = || Spot::Source(source.id);
            let problem = match check_alias(&source.alias, self.target) {
                Err(problem) => Some(problem),
                Ok(()) if !self.aliases.insert(source.alias.to_ascii_lowercase()) => {
                    Some(AliasProblem::Taken)
                }
                Ok(()) => None,
            };
            if let Some(problem) = problem {
                self.report(path, spot(), ProblemKind::Alias(problem));
            }
            match &source.body {
                SourceBody::Table(table) if table.missing => {
                    self.report(path, spot(), ProblemKind::TableNotFound);
                }
                SourceBody::Table(_) => {}
                SourceBody::Subquery(_) if depth >= MAX_DEPTH => {
                    self.report(path, spot(), ProblemKind::TooDeep);
                }
                SourceBody::Subquery(inner) => {
                    let mut down = path.to_vec();
                    down.push(Step::Subquery(source.id));
                    self.query(&Scope::root(inner), &down, false, depth + 1);
                }
            }
        }
    }

    fn joins(&mut self, scope: &Scope, path: &[Step], depth: usize) {
        let query = scope.query();
        let (_, unjoined) = join_order(scope);
        for source in query.sources.iter().skip(1) {
            let join = query.joins.iter().find(|join| join.source == source.id);
            let Some(join) = join else {
                self.report(path, Spot::Source(source.id), ProblemKind::NotJoined);
                continue;
            };
            if live_items(&join.on) == 0 {
                self.report(
                    path,
                    Spot::Join(source.id),
                    ProblemKind::JoinWithoutCondition,
                );
            } else if unjoined.contains(&source.id) {
                self.report(path, Spot::Source(source.id), ProblemKind::NotJoined);
            }
            let full = join.kind == super::model::JoinKind::Full;
            if full && !self.dialect.has_full_join() {
                self.report(path, Spot::Join(source.id), ProblemKind::FullJoin);
            }
            let mut at = Vec::new();
            self.group(
                &join.on,
                scope,
                path,
                Owner::Join(source.id),
                &mut at,
                depth,
            );
        }
    }

    fn fields(&mut self, scope: &Scope, path: &[Step]) {
        let query = scope.query();
        let grouped = query.is_grouped();
        if !query.fields.iter().any(|field| field.show) {
            self.report(path, Spot::Query, ProblemKind::NothingShown);
        }
        if query.distinct && grouped {
            self.report(path, Spot::Query, ProblemKind::DistinctGrouped);
        }
        let mut names: HashSet<String> = HashSet::new();
        for (at, field) in query.fields.iter().enumerate() {
            let facts = self.value(field, scope, path, at);
            self.grouping(field, &facts, scope, path, at);
            if let Some(test) = &field.filter {
                let shown = scope.shown_facts(field, self.dialect);
                self.test(test, Some(&shown), scope, path, Spot::FieldFilter(at));
            }
            if field.sort.is_some() && !field.show {
                if grouped && field.group == Grouping::None {
                    self.report(path, Spot::Field(at), ProblemKind::SortNotGrouped);
                }
                if query.distinct {
                    self.report(path, Spot::Field(at), ProblemKind::DistinctSortHidden);
                }
            }
            if field.show {
                let name = output_name(field);
                if name.is_empty() {
                    self.report(path, Spot::Field(at), ProblemKind::NoName);
                } else if !names.insert(name.to_lowercase()) {
                    self.report(path, Spot::Field(at), ProblemKind::DuplicateName(name));
                }
            }
        }
    }

    /// The row's value, and what it is when it can be read.
    fn value(&mut self, field: &Field, scope: &Scope, path: &[Step], at: usize) -> Option<Facts> {
        match &field.value {
            FieldValue::Column(column) => self.column(column, scope, path, Spot::Field(at)),
            FieldValue::Expression(text) => {
                if text.trim().is_empty() {
                    self.report(path, Spot::Field(at), ProblemKind::EmptyExpression);
                }
                Some(Facts::unknown())
            }
        }
    }

    fn grouping(
        &mut self,
        field: &Field,
        facts: &Option<Facts>,
        scope: &Scope,
        path: &[Step],
        at: usize,
    ) {
        let kind = facts.as_ref().map(|facts| facts.kind);
        match &field.group {
            Grouping::Sum | Grouping::Avg if kind.is_some_and(is_not_number) => {
                self.report(path, Spot::Field(at), ProblemKind::NotNumber);
            }
            Grouping::Day | Grouping::Month | Grouping::Year
                if kind.is_some_and(|kind| {
                    matches!(kind, ValueKind::Number | ValueKind::Text | ValueKind::Bool)
                }) =>
            {
                self.report(path, Spot::Field(at), ProblemKind::NotDate);
            }
            Grouping::List
                if self.dialect == Dialect::SqlServer
                    && self.target.version.is_some_and(|(major, _)| major < 14) =>
            {
                self.report(path, Spot::Field(at), ProblemKind::ListUnsupported);
            }
            Grouping::CountIf(test) => {
                self.test(test, facts.as_ref(), scope, path, Spot::CountIf(at));
            }
            _ => {}
        }
    }

    fn paging(&mut self, query: &Query, path: &[Step]) {
        if query.offset.is_none() {
            return;
        }
        if query.limit.is_none() {
            self.report(path, Spot::Offset, ProblemKind::OffsetWithoutLimit);
        }
        if !query.fields.iter().any(|field| field.sort.is_some()) {
            self.report(path, Spot::Offset, ProblemKind::OffsetWithoutSort);
        }
    }

    fn group(
        &mut self,
        group: &Group,
        scope: &Scope,
        path: &[Step],
        owner: Owner,
        at: &mut Vec<usize>,
        depth: usize,
    ) {
        for (index, item) in group.items.iter().enumerate() {
            at.push(index);
            let spot = || {
                Spot::Condition(ConditionAt {
                    owner,
                    path: at.clone(),
                })
            };
            match item {
                Condition::Test { column, test } => {
                    let facts = self.column(column, scope, path, spot());
                    self.test(test, facts.as_ref(), scope, path, spot());
                }
                Condition::Exists { .. } if depth >= MAX_DEPTH => {
                    self.report(path, spot(), ProblemKind::TooDeep);
                }
                Condition::Exists { query, .. } => {
                    let mut down = path.to_vec();
                    down.push(Step::Exists(ConditionAt {
                        owner,
                        path: at.clone(),
                    }));
                    self.query(&scope.inner(query), &down, true, depth + 1);
                }
                Condition::Custom(text) if text.trim().is_empty() => {
                    self.report(path, spot(), ProblemKind::EmptyCustom);
                }
                Condition::Custom(_) => {}
                Condition::Group(inner) => self.group(inner, scope, path, owner, at, depth),
            }
            at.pop();
        }
    }

    /// What `column` reaches; reports it where it is used when it reaches nothing.
    fn column(
        &mut self,
        column: &ColumnRef,
        scope: &Scope,
        path: &[Step],
        spot: Spot,
    ) -> Option<Facts> {
        match scope.reach(column, self.dialect) {
            Reach::Column(facts) => Some(facts),
            Reach::NoSource => {
                self.report(path, spot, ProblemKind::UnknownSource);
                None
            }
            Reach::NoColumn => {
                let kind = ProblemKind::ColumnNotFound {
                    source: column.source,
                    column: column.column.clone(),
                };
                self.report(path, spot, kind);
                None
            }
            Reach::Lost => None,
        }
    }

    /// The test's columns and values, against `facts` of what it tests when known.
    fn test(
        &mut self,
        test: &Test,
        facts: Option<&Facts>,
        scope: &Scope,
        path: &[Step],
        spot: Spot,
    ) {
        let kind = facts.map_or(ValueKind::Unknown, |facts| facts.kind);
        let operands: Vec<(&Operand, ValueKind)> = match test {
            Test::Compare {
                op: Op::Like,
                right,
            } => vec![(right, ValueKind::Text)],
            Test::Compare { right, .. } => vec![(right, kind)],
            Test::Between { low, high } => vec![(low, kind), (high, kind)],
            Test::In { values, .. } => {
                if values.is_empty() {
                    self.report(path, spot.clone(), ProblemKind::EmptyList);
                }
                for value in values {
                    self.value_text(value, kind, path, &spot);
                }
                Vec::new()
            }
            Test::Null { .. } => Vec::new(),
        };
        for (operand, kind) in operands {
            match operand {
                Operand::Column(column) => {
                    self.column(column, scope, path, spot.clone());
                }
                Operand::Value(text) => self.value_text(text, kind, path, &spot),
            }
        }
    }

    fn value_text(&mut self, text: &str, kind: ValueKind, path: &[Step], spot: &Spot) {
        if let Err(problem) = check_value(text, kind) {
            let kind = ProblemKind::Value {
                text: text.to_owned(),
                problem,
            };
            self.report(path, spot.clone(), kind);
        }
    }
}

/// A kind whose Sum is an error, or a silent 0 on MySQL, MariaDB and SQLite.
fn is_not_number(kind: ValueKind) -> bool {
    matches!(
        kind,
        ValueKind::Text
            | ValueKind::Date
            | ValueKind::DateTime
            | ValueKind::Instant
            | ValueKind::Bool
    )
}

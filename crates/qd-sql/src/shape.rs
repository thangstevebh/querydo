use qd_core::DbKind;

use crate::Dialect;
use crate::complete::{RelationRef, statement_relations};
use crate::safety::{Tok, significant, with_parts};
use crate::token::{TokenKind, tokenize};

/// What a statement's words say about where its columns come from, for deciding whether its result
/// can be edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectShape {
    /// A query: `SELECT`, or `WITH … SELECT`, in parentheses or not.
    pub select: bool,
    /// `UNION`, `INTERSECT` or `EXCEPT` joining the query's own parts.
    pub set_operation: bool,
    /// The same inside parentheses: in a subquery, a derived table or a CTE.
    pub nested_set_operation: bool,
    /// A `WITH` clause, at the start or in a subquery.
    pub ctes: bool,
    /// A subquery after `FROM`, `JOIN`, `LATERAL` or a `,` of a `FROM` list.
    pub derived_tables: bool,
    /// Relations after `FROM`, `JOIN`, `UPDATE` and `INTO`, at any depth.
    pub relations: Vec<RelationRef>,
}

const SET_OPERATIONS: [&str; 3] = ["UNION", "INTERSECT", "EXCEPT"];

/// Words that start a clause; a `,` after `FROM` and before the next of these lists relations.
const CLAUSES: [&str; 13] = [
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP",
    "HAVING",
    "WINDOW",
    "ORDER",
    "LIMIT",
    "OFFSET",
    "FETCH",
    "UNION",
    "INTERSECT",
    "EXCEPT",
];

/// Never fails, whatever the text.
pub fn select_shape(statement: &str, kind: DbKind) -> SelectShape {
    let all = significant(statement, kind);
    let tokens = unwrap_parentheses(&all);
    let (set_operation, nested_set_operation) = set_operations(tokens);
    SelectShape {
        select: is_query(tokens),
        set_operation,
        nested_set_operation,
        ctes: tokens.iter().enumerate().any(|(index, token)| {
            token.is("WITH") && (index == 0 || tokens[index - 1].is_symbol("("))
        }),
        derived_tables: has_derived_table(tokens),
        relations: statement_relations(statement, kind),
    }
}

/// What in a query makes the table a server names behind a result column the wrong one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FalseOrigin {
    /// Every row is said to come from one part's table. `operator` is `UNION`, `INTERSECT` or
    /// `EXCEPT`, as the first one in the statement.
    SetOperation {
        operator: String,
    },
    /// MariaDB names a column of a CTE, or of a derived table, as a column of a table with the
    /// CTE's name or the alias.
    Cte,
    DerivedTable,
}

/// Why the server's word on where the result's columns come from cannot be taken, for a `statement`
/// of this `shape`. SQLite names the first part's table for every row of a set operation, at any
/// depth.
pub fn false_origin(shape: &SelectShape, statement: &str, dialect: Dialect) -> Option<FalseOrigin> {
    if shape.set_operation || (dialect == Dialect::Sqlite && shape.nested_set_operation) {
        return Some(FalseOrigin::SetOperation {
            operator: first_set_operator(statement, dialect.kind()),
        });
    }
    if dialect == Dialect::MariaDb {
        if shape.ctes {
            return Some(FalseOrigin::Cte);
        }
        if shape.derived_tables {
            return Some(FalseOrigin::DerivedTable);
        }
    }
    None
}

fn first_set_operator(statement: &str, kind: DbKind) -> String {
    tokenize(statement, kind)
        .iter()
        .filter(|token| token.kind == TokenKind::Word)
        .map(|token| &statement[token.range.clone()])
        .find(|word| {
            SET_OPERATIONS
                .iter()
                .any(|operator| word.eq_ignore_ascii_case(operator))
        })
        .map_or_else(|| "UNION".to_owned(), str::to_ascii_uppercase)
}

/// `((select …))` as `select …`.
fn unwrap_parentheses<'s, 'a>(tokens: &'s [Tok<'a>]) -> &'s [Tok<'a>] {
    let mut closes = vec![usize::MAX; tokens.len()];
    let mut open = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.is_symbol("(") {
            open.push(index);
        } else if token.is_symbol(")")
            && let Some(start) = open.pop()
        {
            closes[start] = index;
        }
    }
    let (mut start, mut end) = (0, tokens.len());
    while start < end && closes[start] == end - 1 {
        start += 1;
        end -= 1;
    }
    &tokens[start..end]
}

fn is_query(tokens: &[Tok]) -> bool {
    let start = tokens
        .iter()
        .position(|token| !token.is_symbol("("))
        .unwrap_or(tokens.len());
    let body = &tokens[start..];
    match body.first() {
        Some(token) if token.is("SELECT") => true,
        Some(token) if token.is("WITH") => {
            with_parts(body).is_some_and(|parts| is_query(&body[parts.main..]))
        }
        _ => false,
    }
}

/// Whether a set operation joins parts outside every parenthesis, and inside one.
fn set_operations(tokens: &[Tok]) -> (bool, bool) {
    let mut depth = 0usize;
    let (mut outer, mut nested) = (false, false);
    for token in tokens {
        if token.is_symbol("(") {
            depth += 1;
        } else if token.is_symbol(")") {
            depth = depth.saturating_sub(1);
        } else if token.is_any(&SET_OPERATIONS) {
            if depth == 0 {
                outer = true;
            } else {
                nested = true;
            }
        }
    }
    (outer, nested)
}

fn has_derived_table(tokens: &[Tok]) -> bool {
    let mut clauses: Vec<Option<String>> = vec![None];
    for (index, token) in tokens.iter().enumerate() {
        if token.is_symbol("(") {
            let previous = index.checked_sub(1).map(|i| tokens[i]);
            let in_from = clauses
                .last()
                .is_some_and(|clause| clause.as_deref() == Some("FROM"));
            let opens_from = previous.is_some_and(|previous| {
                previous.is_any(&["FROM", "JOIN", "STRAIGHT_JOIN", "LATERAL"])
                    || (previous.is_symbol(",") && in_from)
            });
            let subquery = tokens.get(index + 1).is_some_and(|next| {
                next.is_any(&["SELECT", "WITH", "VALUES", "TABLE"]) || next.is_symbol("(")
            });
            if opens_from && subquery {
                return true;
            }
            clauses.push(None);
        } else if token.is_symbol(")") {
            if clauses.len() > 1 {
                clauses.pop();
            }
        } else if token.is_any(&CLAUSES)
            && let Some(clause) = clauses.last_mut()
        {
            *clause = Some(token.text.to_ascii_uppercase());
        }
    }
    false
}

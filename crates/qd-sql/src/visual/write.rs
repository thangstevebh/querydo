use super::check::{Problem, problems};
use super::kind::{IntegerWidth, Target, sqlserver_integer};
use super::model::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, JoinKind, Op, Operand, Query, Source,
    SourceBody, Test,
};
use super::scope::{Facts, Scope, join_order, output_name};
use super::value::{literal, text_literal};
use crate::{Dialect, TokenKind, quote_identifier, tokenize};

/// A subquery or `exists` whose text is at most this long goes on the line of its parent.
const INLINE: usize = 80;
/// A `select` list longer than this puts one row per line (5.4 l).
const SELECT_LINE: usize = 100;
/// 1 GB: MySQL and MariaDB cut List at 1 KB and 1 MB without an error (5.4 f).
const LIST_LIMIT: &str = "group_concat_max_len = 1073741824";

/// The statement of `query` for `target`, or every place the canvas is not yet complete.
pub fn sql(query: &Query, target: &Target) -> Result<String, Vec<Problem>> {
    let problems = problems(query, target);
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Writer::new(query, target).statement(query))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nest {
    Root,
    From,
    Exists,
}

/// How a condition stands among the others of its group: one alone needs no brackets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Among {
    Alone,
    And,
    Or,
}

/// Lines of SQL. A line holds a line break only inside a string literal.
type Lines = Vec<String>;

/// A condition of `where` or `having`, and whether it needs brackets next to another.
type Item = (Lines, bool);

struct Writer<'t> {
    target: &'t Target,
    dialect: Dialect,
    list: bool,
}

impl<'t> Writer<'t> {
    fn new(query: &Query, target: &'t Target) -> Self {
        let mut list = false;
        query.each_query(&mut |query| {
            list |= query
                .fields
                .iter()
                .any(|field| field.group == Grouping::List);
        });
        Self {
            target,
            dialect: target.dialect,
            list,
        }
    }

    fn statement(&self, query: &Query) -> String {
        let mut lines = Vec::new();
        if self.list && self.dialect == Dialect::MariaDb {
            lines.push(format!("set statement {LIST_LIMIT} for"));
        }
        lines.extend(self.query(&Scope::root(query), Nest::Root));
        if let Some(last) = lines.last_mut() {
            last.push(';');
        }
        lines.join("\n")
    }

    fn query(&self, scope: &Scope, nest: Nest) -> Lines {
        let query = scope.query();
        let mut lines = self.select(scope, nest);
        if let Some(base) = query.sources.first() {
            place(&mut lines, "from ", self.source(base), 0);
        }
        let (joins, _) = join_order(scope);
        for join in joins {
            let Some(source) = query.source(join.source) else {
                continue;
            };
            let word = match join.kind {
                JoinKind::Inner => "join ",
                JoinKind::Left => "left join ",
                JoinKind::Right => "right join ",
                JoinKind::Full => "full join ",
            };
            let mut text = self.source(source);
            let on = self.group(&join.on, scope);
            if let Some(last) = text.last_mut() {
                last.push_str(" on ");
                last.push_str(&on);
            }
            place(&mut lines, word, text, 0);
        }
        let grouped = query.is_grouped() && nest != Nest::Exists;
        let (wheres, havings) = self.filters(scope, nest);
        clause(&mut lines, "where ", wheres);
        if grouped {
            let keys = self.group_keys(scope);
            if !keys.is_empty() {
                lines.push(format!("group by {}", keys.join(", ")));
            }
            clause(&mut lines, "having ", havings);
        }
        let ordered = nest == Nest::Root || (nest == Nest::From && query.limit.is_some());
        if ordered {
            let order = self.order(scope);
            if !order.is_empty() {
                lines.push(format!("order by {}", order.join(", ")));
            }
        }
        if nest != Nest::Exists
            && let Some(limit) = query.limit
        {
            match (self.dialect, query.offset) {
                (Dialect::SqlServer, Some(offset)) => {
                    lines.push(format!("offset {offset} rows fetch next {limit} rows only"));
                }
                (Dialect::SqlServer, None) => {}
                (_, Some(offset)) => lines.push(format!("limit {limit} offset {offset}")),
                (_, None) => lines.push(format!("limit {limit}")),
            }
        }
        lines
    }

    fn select(&self, scope: &Scope, nest: Nest) -> Lines {
        let query = scope.query();
        let mut head = String::from("select");
        if nest == Nest::Root && self.list && self.dialect == Dialect::MySql {
            head.push_str(&format!(" /*+ SET_VAR({LIST_LIMIT}) */"));
        }
        if nest == Nest::Exists {
            return vec![format!("{head} 1")];
        }
        if query.distinct {
            head.push_str(" distinct");
        }
        if self.dialect == Dialect::SqlServer
            && query.offset.is_none()
            && let Some(limit) = query.limit
        {
            head.push_str(&format!(" top ({limit})"));
        }
        let items: Vec<String> = query
            .fields
            .iter()
            .filter(|field| field.show)
            .map(|field| self.shown(field, scope))
            .collect();
        let one_line = format!("{head} {}", items.join(", "));
        if one_line.chars().count() <= SELECT_LINE {
            return vec![one_line];
        }
        let count = items.len();
        let mut lines = vec![head];
        for (at, item) in items.into_iter().enumerate() {
            let comma = if at + 1 < count { "," } else { "" };
            lines.push(format!("  {item}{comma}"));
        }
        lines
    }

    /// A shown row with its name: `c.country`, `sum(oi.quantity) as units`.
    fn shown(&self, field: &Field, scope: &Scope) -> String {
        let expression = self.field(field, scope);
        let name = output_name(field);
        let named = matches!(&field.value, FieldValue::Column(column) if column.column == name);
        if is_plain(field) && named {
            expression
        } else {
            format!(
                "{expression} as {}",
                quote_identifier(&name, self.target.kind())
            )
        }
    }

    /// A row's value with its grouping: `c.country`, `sum(oi.quantity)`.
    fn field(&self, field: &Field, scope: &Scope) -> String {
        let (x, facts) = self.value(&field.value, scope);
        match &field.group {
            Grouping::None | Grouping::GroupBy => x,
            Grouping::Day | Grouping::Month | Grouping::Year => self.bucket(&field.group, &x),
            Grouping::Count => format!("count({x})"),
            Grouping::CountDistinct => format!("count(distinct {x})"),
            Grouping::CountIf(test) => {
                let left = term(&field.value, &x);
                format!(
                    "sum(case when {} then 1 else 0 end)",
                    self.test(&left, &facts, test, scope)
                )
            }
            Grouping::Sum => match self.sqlserver_integer(&facts) {
                Some(IntegerWidth::Narrow) => format!("sum(cast({x} as bigint))"),
                _ => format!("sum({x})"),
            },
            Grouping::Avg => {
                let integer = self.sqlserver_integer(&facts).is_some()
                    || (self.dialect == Dialect::SqlServer && facts.type_name.is_empty());
                if integer {
                    format!("avg(cast({x} as decimal(38, 6)))")
                } else {
                    format!("avg({x})")
                }
            }
            Grouping::Min => format!("min({x})"),
            Grouping::Max => format!("max({x})"),
            Grouping::List => self.list(&x, &field.value),
        }
    }

    fn sqlserver_integer(&self, facts: &Facts) -> Option<IntegerWidth> {
        if self.dialect == Dialect::SqlServer {
            sqlserver_integer(&facts.type_name)
        } else {
            None
        }
    }

    /// The first day of the day, month or year, as a `date` on every database.
    fn bucket(&self, group: &Grouping, x: &str) -> String {
        match (self.dialect, group) {
            (Dialect::Sqlite, Grouping::Day) => format!("date({x})"),
            (_, Grouping::Day) => format!("cast({x} as date)"),
            (Dialect::Postgres, Grouping::Month) => format!("date_trunc('month', {x})::date"),
            (Dialect::Postgres, _) => format!("date_trunc('year', {x})::date"),
            (Dialect::MySql | Dialect::MariaDb, Grouping::Month) => {
                format!("cast(date_format({x}, '%Y-%m-01') as date)")
            }
            (Dialect::MySql | Dialect::MariaDb, _) => {
                format!("cast(date_format({x}, '%Y-01-01') as date)")
            }
            (Dialect::SqlServer, Grouping::Month) => {
                format!("datefromparts(year({x}), month({x}), 1)")
            }
            (Dialect::SqlServer, _) => format!("datefromparts(year({x}), 1, 1)"),
            (Dialect::Sqlite, Grouping::Month) => format!("strftime('%Y-%m-01', {x})"),
            (Dialect::Sqlite, _) => format!("strftime('%Y-01-01', {x})"),
        }
    }

    /// The values joined by `, ` in their own order, `NULL` left out (5.4 g).
    fn list(&self, x: &str, value: &FieldValue) -> String {
        match self.dialect {
            Dialect::Postgres => format!("string_agg({}::text, ', ' order by {x})", term(value, x)),
            Dialect::MySql | Dialect::MariaDb => {
                format!("group_concat({x} order by {x} separator ', ')")
            }
            Dialect::SqlServer => {
                format!("string_agg(cast({x} as nvarchar(max)), ', ') within group (order by {x})")
            }
            Dialect::Sqlite => format!("group_concat({x}, ', ' order by {x})"),
        }
    }

    fn value(&self, value: &FieldValue, scope: &Scope) -> (String, Facts) {
        match value {
            FieldValue::Column(column) => (
                self.column(column, scope),
                scope
                    .facts(column, self.dialect)
                    .unwrap_or_else(Facts::unknown),
            ),
            FieldValue::Expression(text) => (one_line(text, self.target), Facts::unknown()),
        }
    }

    fn column(&self, column: &ColumnRef, scope: &Scope) -> String {
        let alias = scope
            .source(column.source)
            .map(|source| source.alias.as_str())
            .unwrap_or("");
        format!(
            "{alias}.{}",
            quote_identifier(&column.column, self.target.kind())
        )
    }

    /// A table or a subquery with its alias. A subquery in `from` sees only its own sources.
    fn source(&self, source: &Source) -> Lines {
        match &source.body {
            SourceBody::Table(table) => {
                let kind = self.target.kind();
                let name = quote_identifier(&table.name, kind);
                let qualified = if table.namespace.is_empty()
                    || table.namespace == self.target.default_namespace
                {
                    name.into_owned()
                } else {
                    format!("{}.{name}", quote_identifier(&table.namespace, kind))
                };
                vec![format!("{qualified} {}", source.alias)]
            }
            SourceBody::Subquery(query) => wrap(
                self.query(&Scope::root(query), Nest::From),
                &format!(" {}", source.alias),
            ),
        }
    }

    /// The conditions before grouping and those after it: the rows' own filters in Result order,
    /// then the Filter box. Each comes with whether it needs brackets among others.
    fn filters(&self, scope: &Scope, nest: Nest) -> (Vec<Item>, Vec<Item>) {
        let query = scope.query();
        let mut wheres = Vec::new();
        let mut havings = Vec::new();
        if nest != Nest::Exists {
            for field in &query.fields {
                let Some(test) = &field.filter else {
                    continue;
                };
                let shown = scope.shown_facts(field, self.dialect);
                let expression = self.field(field, scope);
                let left = if is_plain(field) {
                    term(&field.value, &expression)
                } else {
                    expression
                };
                let text = vec![self.test(&left, &shown, test, scope)];
                if field.group.is_total() {
                    havings.push((text, false));
                } else {
                    wheres.push((text, false));
                }
            }
        }
        if query.filter.any {
            let live = live_items(&query.filter);
            if live > 0 {
                wheres.push((vec![self.group(&query.filter, scope)], live > 1));
            }
        } else {
            for item in top_level(&query.filter) {
                let Some(text) = self.condition(item, scope, Among::Alone) else {
                    continue;
                };
                let loose = match item {
                    Condition::Custom(custom) => {
                        has_or(&one_line(custom, self.target), self.target)
                    }
                    Condition::Group(group) => live_items(group) > 1,
                    Condition::Test { .. } | Condition::Exists { .. } => false,
                };
                wheres.push((text, loose));
            }
        }
        (wheres, havings)
    }

    fn group_keys(&self, scope: &Scope) -> Vec<String> {
        let query = scope.query();
        let mut keys: Vec<String> = Vec::new();
        for field in &query.fields {
            if field.group.is_key() || (field.group == Grouping::None && field.show) {
                let text = self.field(field, scope);
                if !keys.contains(&text) {
                    keys.push(text);
                }
            }
        }
        keys
    }

    /// By rank: a column as it is, another shown row by its name, a hidden one by its value
    /// (5.4 d).
    fn order(&self, scope: &Scope) -> Vec<String> {
        let query = scope.query();
        let mut sorted: Vec<(usize, &Field)> = query
            .fields
            .iter()
            .enumerate()
            .filter(|(_, field)| field.sort.is_some())
            .collect();
        sorted.sort_by_key(|(at, field)| (field.sort.map(|sort| sort.rank), *at));
        sorted
            .into_iter()
            .map(|(_, field)| {
                let column = is_plain(field) && matches!(field.value, FieldValue::Column(_));
                let text = if column || !field.show {
                    self.field(field, scope)
                } else {
                    quote_identifier(&output_name(field), self.target.kind()).into_owned()
                };
                match field.sort {
                    Some(sort) if sort.descending => format!("{text} desc"),
                    _ => text,
                }
            })
            .collect()
    }

    /// The items of `group` joined by its `and` or `or`, on one line.
    fn group(&self, group: &Group, scope: &Scope) -> String {
        let among = if live_items(group) <= 1 {
            Among::Alone
        } else if group.any {
            Among::Or
        } else {
            Among::And
        };
        let joiner = if group.any { " or " } else { " and " };
        group
            .items
            .iter()
            .filter_map(|item| self.condition(item, scope, among))
            .map(|lines| joined(&lines))
            .collect::<Vec<_>>()
            .join(joiner)
    }

    /// One condition; `None` for an empty group.
    fn condition(&self, condition: &Condition, scope: &Scope, among: Among) -> Option<Lines> {
        match condition {
            Condition::Test { column, test } => {
                let left = self.column(column, scope);
                let facts = scope
                    .facts(column, self.dialect)
                    .unwrap_or_else(Facts::unknown);
                Some(vec![self.test(&left, &facts, test, scope)])
            }
            Condition::Exists { negated, query } => {
                let word = if *negated { "not exists " } else { "exists " };
                let mut lines = Vec::new();
                place(
                    &mut lines,
                    word,
                    wrap(self.query(&scope.inner(query), Nest::Exists), ""),
                    0,
                );
                Some(lines)
            }
            Condition::Custom(text) => {
                let text = one_line(text, self.target);
                if among == Among::And && has_or(&text, self.target) {
                    Some(vec![format!("({text})")])
                } else {
                    Some(vec![text])
                }
            }
            Condition::Group(group) => {
                let live = live_items(group);
                if live == 0 {
                    return None;
                }
                let text = self.group(group, scope);
                let bracket = live > 1
                    && match among {
                        Among::Alone => false,
                        Among::And => group.any,
                        Among::Or => !group.any,
                    };
                Some(vec![if bracket { format!("({text})") } else { text }])
            }
        }
    }

    fn test(&self, left: &str, facts: &Facts, test: &Test, scope: &Scope) -> String {
        match test {
            Test::Compare { op, right } => {
                let right = match right {
                    Operand::Value(text) if *op == Op::Like => text_literal(text, self.target),
                    _ => self.operand(right, facts, scope),
                };
                match op {
                    Op::Eq => format!("{left} = {right}"),
                    Op::Ne => format!("{left} <> {right}"),
                    Op::Lt => format!("{left} < {right}"),
                    Op::Le => format!("{left} <= {right}"),
                    Op::Gt => format!("{left} > {right}"),
                    Op::Ge => format!("{left} >= {right}"),
                    Op::Like => format!("{left} like {right}"),
                    Op::NotDistinct => self.not_distinct(left, &right),
                }
            }
            Test::Between { low, high } => format!(
                "{left} between {} and {}",
                self.operand(low, facts, scope),
                self.operand(high, facts, scope)
            ),
            Test::In { values, negated } => {
                let values: Vec<String> = values
                    .iter()
                    .map(|value| literal(value, facts.kind, &facts.type_name, self.target))
                    .collect();
                let word = if *negated { "not in" } else { "in" };
                format!("{left} {word} ({})", values.join(", "))
            }
            Test::Null { negated: false } => format!("{left} is null"),
            Test::Null { negated: true } => format!("{left} is not null"),
        }
    }

    fn operand(&self, operand: &Operand, facts: &Facts, scope: &Scope) -> String {
        match operand {
            Operand::Column(column) => self.column(column, scope),
            Operand::Value(text) => literal(text, facts.kind, &facts.type_name, self.target),
        }
    }

    /// Equal, `NULL` equal to `NULL` (5.4 e).
    fn not_distinct(&self, left: &str, right: &str) -> String {
        match self.dialect {
            Dialect::MySql | Dialect::MariaDb => format!("{left} <=> {right}"),
            Dialect::SqlServer if !self.target.at_least(16) => {
                format!("({left} = {right} or ({left} is null and {right} is null))")
            }
            Dialect::Postgres | Dialect::Sqlite | Dialect::SqlServer => {
                format!("{left} is not distinct from {right}")
            }
        }
    }
}

/// A row that shows its value as it is: no total, no day, month or year.
fn is_plain(field: &Field) -> bool {
    matches!(field.group, Grouping::None | Grouping::GroupBy)
}

/// `prefix` on the first line of `piece`, `indent` spaces before the others.
fn place(lines: &mut Lines, prefix: &str, piece: Lines, indent: usize) {
    let pad = " ".repeat(indent);
    for (at, line) in piece.into_iter().enumerate() {
        if at == 0 {
            lines.push(format!("{prefix}{line}"));
        } else {
            lines.push(format!("{pad}{line}"));
        }
    }
}

/// `where a` then `  and b`; with more than one, an item that needs them gets brackets.
fn clause(lines: &mut Lines, word: &str, items: Vec<Item>) {
    let several = items.len() > 1;
    for (at, (mut piece, loose)) in items.into_iter().enumerate() {
        if several && loose {
            if let Some(first) = piece.first_mut() {
                first.insert(0, '(');
            }
            if let Some(last) = piece.last_mut() {
                last.push(')');
            }
        }
        if at == 0 {
            place(lines, word, piece, 2);
        } else {
            place(lines, "  and ", piece, 2);
        }
    }
}

/// A subquery in brackets, then `after`: on one line when short, else over its own lines, two
/// spaces in.
fn wrap(inner: Lines, after: &str) -> Lines {
    let one_line = joined(&inner);
    if one_line.chars().count() <= INLINE {
        return vec![format!("({one_line}){after}")];
    }
    let mut lines = vec!["(".to_owned()];
    lines.extend(inner.into_iter().map(|line| format!("  {line}")));
    lines.push(format!("){after}"));
    lines
}

/// Lines on one line.
fn joined(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The items `and`-ed at the top of `group`: its own, and those of All of groups in it.
fn top_level(group: &Group) -> Vec<&Condition> {
    let mut items = Vec::new();
    for item in &group.items {
        match item {
            Condition::Group(inner) if !inner.any => items.extend(top_level(inner)),
            item => items.push(item),
        }
    }
    items
}

/// Items that write something: not empty groups.
pub(crate) fn live_items(group: &Group) -> usize {
    group
        .items
        .iter()
        .filter(|item| match item {
            Condition::Group(inner) => live_items(inner) > 0,
            _ => true,
        })
        .count()
}

/// A computed column in brackets where an operator after it could take part of it:
/// `(oi.quantity * oi.price) > 100`. A column, or one call or bracket, stays as it is.
fn term(value: &FieldValue, text: &str) -> String {
    match value {
        FieldValue::Expression(_) if !is_one_term(text) => format!("({text})"),
        FieldValue::Column(_) | FieldValue::Expression(_) => text.to_owned(),
    }
}

fn is_one_term(text: &str) -> bool {
    let name_end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .unwrap_or(text.len());
    let starts_plain = text
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if name_end == text.len() {
        return starts_plain;
    }
    let open = match text[name_end..].chars().next() {
        Some('(') if starts_plain || name_end == 0 => name_end,
        _ => return false,
    };
    let mut depth = 0usize;
    for (at, c) in text[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return open + at + 1 == text.len();
                }
            }
            _ => {}
        }
    }
    false
}

/// SQL the user typed, on one line: a line comment becomes a block comment so that what
/// follows on the line still runs; line breaks outside strings become spaces.
pub(crate) fn one_line(text: &str, target: &Target) -> String {
    let mut out = String::with_capacity(text.len());
    for token in tokenize(text, target.kind()) {
        let piece = &text[token.range.clone()];
        match token.kind {
            TokenKind::LineComment => {
                let body = piece
                    .strip_prefix("--")
                    .or_else(|| piece.strip_prefix('#'))
                    .unwrap_or(piece)
                    .trim()
                    .replace("*/", "* /");
                out.push_str(&format!("/* {body} */"));
            }
            TokenKind::Whitespace if piece.contains(['\n', '\r']) => out.push(' '),
            _ => out.push_str(piece),
        }
    }
    out.trim().to_owned()
}

/// Whether `text` has an `or` outside brackets, strings and comments, which an `and` next to it
/// would bind before. MySQL's `||` is an `or` too.
fn has_or(text: &str, target: &Target) -> bool {
    let mut depth = 0i32;
    tokenize(text, target.kind()).iter().any(|token| {
        let piece = &text[token.range.clone()];
        match token.kind {
            TokenKind::Other if piece == "(" => depth += 1,
            TokenKind::Other if piece == ")" => depth -= 1,
            TokenKind::Other if piece.starts_with('|') => return depth == 0,
            TokenKind::Word => {
                return depth == 0
                    && (piece.eq_ignore_ascii_case("or") || piece.eq_ignore_ascii_case("xor"));
            }
            _ => {}
        }
        false
    })
}

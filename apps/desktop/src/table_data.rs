//! What Data of a table tab says and writes, apart from the window: the words for text that does
//! not fit its field, the arrows the ORDER BY gives the grid's heads, and the text a click on a
//! head or Filter… puts in the fields.

use std::ops::Range;

use qd_core::{DbKind, FilterField, FilterProblem, FilterProblemKind};
use qd_sql::{CellValue, Comparison, TextOp, TokenKind, ValueOp};
use rust_i18n::t;

use crate::filter::{Condition, Kind, Op};
use crate::order::{Direction, SortBy};

/// Words that cut the rows short: Data reads in batches, so the user never needs them.
const SHORTENING: [&str; 3] = ["LIMIT", "OFFSET", "FETCH"];

/// The line under the fields for text the app did not send, and whether the user would rather
/// write the whole statement in a SQL tab (`;`, another clause).
pub fn problem_text(text: &str, problem: &FilterProblem) -> (String, bool) {
    let at = character(text, problem.at.start);
    let field = field_name(problem.field);
    let token = text
        .get(problem.at.clone())
        .unwrap_or_default()
        .trim()
        .to_owned();
    match &problem.kind {
        FilterProblemKind::EndsStatement => {
            let sentence = match problem.field {
                FilterField::Where => t!("data.problem.ends_where", token = token, at = at),
                FilterField::OrderBy => t!("data.problem.ends_order", token = token, at = at),
            };
            (sentence.into(), true)
        }
        FilterProblemKind::Clause(word) => {
            let only = match problem.field {
                FilterField::Where => t!("data.problem.where_only"),
                FilterField::OrderBy => t!("data.problem.order_only"),
            };
            let why = if SHORTENING.contains(&word.as_str()) {
                t!("data.problem.batches", word = word)
            } else {
                t!("data.problem.clause", word = word, at = at)
            };
            (format!("{only} {why}"), true)
        }
        FilterProblemKind::ParenthesisNotClosed => {
            (t!("data.problem.paren_open", at = at).into(), false)
        }
        FilterProblemKind::ParenthesisNotOpened => {
            (t!("data.problem.paren_close", at = at).into(), false)
        }
        FilterProblemKind::NotClosed => {
            let sentence = match token.chars().next() {
                Some('\'') => t!("data.problem.string", at = at),
                Some('-' | '/' | '#') => t!("data.problem.comment", at = at),
                _ => t!("data.problem.quoted", at = at),
            };
            (sentence.into(), false)
        }
        FilterProblemKind::ExecutableComment => (
            t!("data.problem.executable", at = at, field = field).into(),
            false,
        ),
        FilterProblemKind::NotARead => (t!("data.problem.not_a_read").into(), false),
    }
}

/// What to mark of the field: from a `;` or another clause to the end, as that part is what does
/// not belong; otherwise the token the check names.
pub fn problem_range(text: &str, problem: &FilterProblem) -> Range<usize> {
    match problem.kind {
        FilterProblemKind::EndsStatement | FilterProblemKind::Clause(_) => {
            problem.at.start..text.trim_end().len().max(problem.at.end)
        }
        _ => problem.at.clone(),
    }
}

pub fn field_name(field: FilterField) -> &'static str {
    match field {
        FilterField::Where => "WHERE",
        FilterField::OrderBy => "ORDER BY",
    }
}

/// The character `byte` is at, counted from 1 as people count.
pub fn character(text: &str, byte: usize) -> usize {
    text.get(..byte.min(text.len()))
        .map_or(1, |head| head.chars().count() + 1)
}

/// What to mark of a field for an error of the server at `byte`: the token there, or the last
/// one when the error is past the text.
pub fn mark_at(text: &str, byte: usize, kind: DbKind) -> Range<usize> {
    let tokens = qd_sql::tokenize(text, kind);
    tokens
        .iter()
        .find(|token| token.range.contains(&byte) && !token.kind.is_trivia())
        .or_else(|| {
            tokens
                .iter()
                .rfind(|token| !token.kind.is_trivia() && token.range.start <= byte)
        })
        .map_or(0..text.len(), |token| token.range.clone())
}

/// Each part of an ORDER BY between top-level commas: the column it sorts by when it is a column
/// name alone or with `asc` or `desc`, else `None` (an expression, `nulls last`).
pub fn order_terms(order: &str, columns: &[String], kind: DbKind) -> Vec<Option<SortBy>> {
    let mut terms = Vec::new();
    let mut term: Vec<(TokenKind, &str)> = Vec::new();
    let mut depth = 0usize;
    for token in qd_sql::tokenize(order, kind) {
        if token.kind.is_trivia() {
            continue;
        }
        let text = &order[token.range.clone()];
        if token.kind == TokenKind::Other {
            match text {
                "(" => depth += 1,
                ")" => depth = depth.saturating_sub(1),
                "," if depth == 0 => {
                    terms.push(simple_term(&term, columns));
                    term.clear();
                    continue;
                }
                _ => {}
            }
        }
        term.push((token.kind, text));
    }
    if !term.is_empty() {
        terms.push(simple_term(&term, columns));
    }
    terms
}

fn simple_term(term: &[(TokenKind, &str)], columns: &[String]) -> Option<SortBy> {
    let (name, direction) = match term {
        [name] => (name, Direction::Ascending),
        [name, (TokenKind::Word, word)] if word.eq_ignore_ascii_case("asc") => {
            (name, Direction::Ascending)
        }
        [name, (TokenKind::Word, word)] if word.eq_ignore_ascii_case("desc") => {
            (name, Direction::Descending)
        }
        _ => return None,
    };
    let col = match name {
        (TokenKind::Word, word) => {
            columns
                .iter()
                .position(|column| column == word)
                .or_else(|| {
                    columns
                        .iter()
                        .position(|column| column.eq_ignore_ascii_case(word))
                })?
        }
        (TokenKind::QuotedIdentifier, quoted) => {
            let name = unquote(quoted);
            columns.iter().position(|column| *column == name)?
        }
        _ => return None,
    };
    Some(SortBy { col, direction })
}

/// `"a""b"`, `` `a``b` `` and `[a]]b]` as the name they quote.
pub fn unquote(quoted: &str) -> String {
    let mut chars = quoted.chars();
    let (Some(open), Some(_)) = (chars.next(), chars.next_back()) else {
        return quoted.to_owned();
    };
    let close = match open {
        '[' => ']',
        other => other,
    };
    let inner = &quoted[open.len_utf8()..quoted.len() - close.len_utf8()];
    inner.replace(&format!("{close}{close}"), &close.to_string())
}

/// The arrows of the heads: the parts of the ORDER BY that are a column.
pub fn arrows(order: &str, columns: &[String], kind: DbKind) -> Vec<SortBy> {
    let mut seen = Vec::new();
    for sort in order_terms(order, columns, kind).into_iter().flatten() {
        if !seen.iter().any(|old: &SortBy| old.col == sort.col) {
            seen.push(sort);
        }
    }
    seen
}

/// The ORDER BY after a click on the head of `col`, the way a click sorts the loaded rows of a SQL
/// tab: alone, by that column ascending, descending, then not at all; with Shift, the column joins
/// the order or turns in its place. Text with more than column names is replaced, or, with Shift,
/// the column goes at its end.
pub fn clicked_order(
    order: &str,
    columns: &[String],
    col: usize,
    shift: bool,
    kind: DbKind,
) -> String {
    let Some(name) = columns.get(col) else {
        return order.to_owned();
    };
    let terms = order_terms(order, columns, kind);
    let Some(mut by) = terms.into_iter().collect::<Option<Vec<_>>>() else {
        let asc = qd_sql::order_text(name, false, kind);
        return if shift {
            qd_sql::add_order(order, &asc, kind)
        } else {
            asc
        };
    };
    let next = |direction: Option<Direction>| match direction {
        None => Some(Direction::Ascending),
        Some(Direction::Ascending) => Some(Direction::Descending),
        Some(Direction::Descending) => None,
    };
    let at = by.iter().position(|sort| sort.col == col);
    let now = at.map(|at| by[at].direction);
    match (shift, at, next(now)) {
        (true, Some(at), Some(direction)) => by[at].direction = direction,
        (true, Some(at), None) => {
            by.remove(at);
        }
        (true, None, _) => by.push(SortBy {
            col,
            direction: Direction::Ascending,
        }),
        (false, _, Some(direction)) => by = vec![SortBy { col, direction }],
        (false, _, None) => by.clear(),
    }
    order_text(&by, columns, kind)
}

/// Sort Ascending, Sort Descending (one column, in place of the text) and Clear Sort (`None`) of a
/// column's menu in Data.
pub fn sorted_order(name: &str, direction: Option<Direction>, kind: DbKind) -> String {
    match direction {
        Some(direction) => qd_sql::order_text(name, direction == Direction::Descending, kind),
        None => String::new(),
    }
}

fn order_text(by: &[SortBy], columns: &[String], kind: DbKind) -> String {
    by.iter()
        .filter_map(|sort| {
            let name = columns.get(sort.col)?;
            Some(qd_sql::order_text(
                name,
                sort.direction == Direction::Descending,
                kind,
            ))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The WHERE after Apply of Filter… on `name`: the condition joins the text with `and`.
pub fn filtered(
    filter: &str,
    name: &str,
    type_name: &str,
    condition: &Condition,
    kind: DbKind,
) -> String {
    let text = qd_sql::condition(name, type_name, &comparison(condition), kind);
    qd_sql::add_condition(filter, &text, kind)
}

/// Filter… of the grid as the server's comparison.
pub fn comparison(condition: &Condition) -> Comparison {
    let value = |ix: usize| -> String { condition.values.get(ix).cloned().unwrap_or_default() };
    let cell = |ix: usize| match condition.kind {
        Kind::Number => CellValue::Number(value(ix)),
        _ => CellValue::Text(value(ix)),
    };
    let text = |op| Comparison::Text {
        op,
        text: value(0),
        match_case: condition.match_case,
    };
    let compare = |op| Comparison::Value { op, value: cell(0) };
    let ordered = !matches!(condition.kind, Kind::Text | Kind::Bool);
    match condition.op {
        Op::Null => Comparison::Null,
        Op::NotNull => Comparison::NotNull,
        Op::True => Comparison::True,
        Op::False => Comparison::False,
        Op::Empty => Comparison::Empty,
        Op::NotEmpty => Comparison::NotEmpty,
        Op::Equals if ordered => compare(ValueOp::Equals),
        Op::NotEquals if ordered => compare(ValueOp::NotEquals),
        Op::Equals => text(TextOp::Equals),
        Op::NotEquals => text(TextOp::NotEquals),
        Op::Contains => text(TextOp::Contains),
        Op::NotContains => text(TextOp::NotContains),
        Op::StartsWith => text(TextOp::StartsWith),
        Op::EndsWith => text(TextOp::EndsWith),
        Op::Greater => compare(ValueOp::Greater),
        Op::AtLeast => compare(ValueOp::AtLeast),
        Op::Less => compare(ValueOp::Less),
        Op::AtMost => compare(ValueOp::AtMost),
        Op::Between => Comparison::Between {
            low: cell(0),
            high: cell(1),
        },
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{DbKind, FilterField, FilterProblem, FilterProblemKind};
    use qd_sql::{TableQuery, table_select};

    use super::*;
    use crate::filter::{Condition, Kind, Op};

    fn problem(filter: &str, order: &str, kind: DbKind) -> (String, bool) {
        let query = TableQuery {
            namespace: Some("public".into()),
            relation: "orders".into(),
            filter: filter.into(),
            order: order.into(),
        };
        let found: FilterProblem = table_select(&query, kind).unwrap_err();
        let text = match found.field {
            FilterField::Where => filter,
            FilterField::OrderBy => order,
        };
        problem_text(text, &found)
    }

    #[test]
    fn text_that_does_not_fit_says_where_and_why() {
        let pg = DbKind::Postgres;
        assert_eq!(
            problem("status = 'paid'; delete from orders", "", pg),
            (
                "Only a condition fits in WHERE. The ; at character 16 would end it and start \
                 another statement."
                    .to_owned(),
                true
            )
        );
        assert_eq!(
            problem("", "total desc limit 10", pg),
            (
                "ORDER BY takes columns and directions only. Rows load in batches as you \
                 scroll, so LIMIT is not needed here."
                    .to_owned(),
                true
            )
        );
        assert_eq!(
            problem("", "total; drop table orders", pg).0,
            "Only columns and directions fit in ORDER BY. The ; at character 6 would end it \
             and start another statement."
        );
        assert_eq!(
            problem("id > 0 union select * from users", "", pg).0,
            "WHERE takes a condition only. UNION at character 8 starts another clause."
        );
        assert_eq!(
            problem("status in ('paid', 'shipped'", "", pg),
            (
                "The parenthesis at character 11 is not closed.".to_owned(),
                false
            )
        );
        assert_eq!(
            problem("id = 1) or (1 = 1", "", pg).0,
            "The ) at character 7 has no ( before it."
        );
        assert_eq!(
            problem("note = 'it''s", "", pg).0,
            "The string at character 8 is not closed."
        );
        assert_eq!(
            problem("id = 1 /* why", "", pg).0,
            "The comment at character 8 is not closed."
        );
        assert_eq!(
            problem("\"Total > 0", "", pg).0,
            "The quoted name at character 1 is not closed."
        );
        assert_eq!(
            problem("id = 1 /*!50000 or 1 */", "", DbKind::MySql).0,
            "The comment at character 8 runs on the server, so it cannot go in WHERE."
        );
        // Characters, not bytes: "ü" is two bytes.
        assert_eq!(
            problem("name = 'ü'; x", "", pg).0,
            "Only a condition fits in WHERE. The ; at character 11 would end it and start \
             another statement."
        );
        let go = problem("id = 1\nGO\n", "", DbKind::SqlServer);
        assert!(go.0.contains("The GO at character 8"), "{go:?}");
        assert!(go.1);
    }

    #[test]
    fn a_problem_of_no_read_says_table_data_only_reads() {
        let found = FilterProblem {
            field: FilterField::Where,
            kind: FilterProblemKind::NotARead,
            at: 0..1,
        };
        assert_eq!(
            problem_text("x", &found),
            (
                "With this text the statement would do more than read. Table data only reads."
                    .to_owned(),
                false
            )
        );
    }

    #[test]
    fn a_statement_end_or_another_clause_is_marked_to_the_end() {
        let marked = |filter: &str, order: &str| {
            let query = TableQuery {
                namespace: Some("public".into()),
                relation: "orders".into(),
                filter: filter.into(),
                order: order.into(),
            };
            let found = table_select(&query, DbKind::Postgres).unwrap_err();
            let text = match found.field {
                FilterField::Where => filter,
                FilterField::OrderBy => order,
            };
            text[problem_range(text, &found)].to_owned()
        };
        assert_eq!(
            marked("status = 'paid'; delete from orders", ""),
            "; delete from orders"
        );
        assert_eq!(marked("status = 'paid'", "total desc limit 10"), "limit 10");
        assert_eq!(marked("id > 1 union select 1", ""), "union select 1");
        assert_eq!(marked("status in ('paid', 'shipped'", ""), "(");
        assert_eq!(marked("id >> 1 or (x", ""), "(");
        assert_eq!(marked("note = 'open", ""), "'open");
    }

    #[test]
    fn an_error_of_the_server_marks_its_token() {
        let pg = DbKind::Postgres;
        let text = "status = 'paid' and totl > 100";
        assert_eq!(&text[mark_at(text, 20, pg)], "totl");
        assert_eq!(&text[mark_at(text, 22, pg)], "totl");
        assert_eq!(&text[mark_at(text, 9, pg)], "'paid'");
        // Past the text, or on a space: the token before.
        assert_eq!(&text[mark_at(text, 999, pg)], "100");
        assert_eq!(&text[mark_at(text, 26, pg)], ">");
        assert_eq!(mark_at("", 0, pg), 0..0);
        assert_eq!(character("aü b", 4), 4);
        assert_eq!(character("abc", 99), 4);
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn by(col: usize, direction: Direction) -> SortBy {
        SortBy { col, direction }
    }

    #[test]
    fn the_arrows_follow_the_column_names_of_the_order_by() {
        use Direction::{Ascending, Descending};
        let pg = DbKind::Postgres;
        let columns = names(&["id", "Placed At", "total", "Status"]);
        assert_eq!(
            arrows("total desc, id", &columns, pg),
            [by(2, Descending), by(0, Ascending)]
        );
        assert_eq!(
            arrows(r#""Placed At" ASC , TOTAL"#, &columns, pg),
            [by(1, Ascending), by(2, Ascending)]
        );
        // Case counts for a quoted name, not for a plain one; a plain name equal in case wins.
        assert_eq!(arrows(r#""status""#, &columns, pg), []);
        assert_eq!(arrows("status desc", &columns, pg), [by(3, Descending)]);
        // Expressions, NULLS and names of no column have no arrow; the rest keep theirs.
        assert_eq!(
            arrows(
                "lower(\"Status\"), total nulls last, id desc, nope, id",
                &columns,
                pg
            ),
            [by(0, Descending)]
        );
        assert_eq!(
            order_terms("coalesce(a, b), id -- the id", &columns, pg),
            [None, Some(by(0, Ascending))]
        );
        assert_eq!(arrows("", &columns, pg), []);
        assert_eq!(
            arrows("`Placed At` desc", &columns, DbKind::MySql),
            [by(1, Descending)]
        );
        assert_eq!(
            arrows("[Placed At]", &columns, DbKind::SqlServer),
            [by(1, Ascending)]
        );
        assert_eq!(
            arrows(r#""a""b""#, &names(&["a\"b"]), pg),
            [by(0, Ascending)]
        );
    }

    #[test]
    fn a_click_on_a_head_writes_the_order_by() {
        let pg = DbKind::Postgres;
        let columns = names(&["id", "placed_at", "Total", "order"]);
        let click = |order: &str, col, shift| clicked_order(order, &columns, col, shift, pg);
        assert_eq!(click("", 1, false), "placed_at");
        assert_eq!(click("placed_at", 1, false), "placed_at desc");
        assert_eq!(click("placed_at desc", 1, false), "");
        assert_eq!(click("placed_at desc", 0, false), "id");
        assert_eq!(click("id", 2, false), "\"Total\"");
        assert_eq!(click("id", 3, false), "\"order\"");
        assert_eq!(click("id desc", 1, true), "id desc, placed_at");
        assert_eq!(
            click("id desc, placed_at", 1, true),
            "id desc, placed_at desc"
        );
        assert_eq!(click("id desc, placed_at desc", 0, true), "placed_at desc");
        assert_eq!(click("ID", 0, false), "id desc");
        assert_eq!(click("ID DESC", 0, false), "");
        // An expression: a click puts the column in its place, Shift adds it at the end.
        assert_eq!(click("lower(status), id", 1, false), "placed_at");
        assert_eq!(
            click("lower(status) -- first", 1, true),
            "lower(status), placed_at -- first"
        );
        assert_eq!(click("id", 9, false), "id");
        assert_eq!(
            sorted_order("Total", Some(Direction::Descending), pg),
            "\"Total\" desc"
        );
        assert_eq!(
            sorted_order("total", Some(Direction::Ascending), pg),
            "total"
        );
        assert_eq!(sorted_order("total", None, pg), "");
        assert_eq!(
            sorted_order("placed at", Some(Direction::Ascending), DbKind::MySql),
            "`placed at`"
        );
    }

    #[test]
    fn filter_adds_its_condition_to_the_where() {
        let pg = DbKind::Postgres;
        let total = Condition::new(2, Kind::Number, Op::Greater, &["100"], false).unwrap();
        assert_eq!(
            filtered("", "total", "numeric", &total, pg),
            "\"total\" > 100"
        );
        assert_eq!(
            filtered("status = 'paid'", "total", "numeric", &total, pg),
            "status = 'paid' and \"total\" > 100"
        );
        assert_eq!(
            filtered("a = 1 or b = 2", "total", "numeric", &total, pg),
            "(a = 1 or b = 2) and \"total\" > 100"
        );
        let paid = Condition::new(1, Kind::Text, Op::Equals, &["paid"], true).unwrap();
        assert_eq!(
            comparison(&paid),
            Comparison::Text {
                op: TextOp::Equals,
                text: "paid".into(),
                match_case: true
            }
        );
        let between = Condition::new(0, Kind::Number, Op::Between, &["1", "9"], false).unwrap();
        assert_eq!(
            comparison(&between),
            Comparison::Between {
                low: CellValue::Number("1".into()),
                high: CellValue::Number("9".into())
            }
        );
        let null = Condition::new(0, Kind::Text, Op::Null, &[], false).unwrap();
        assert_eq!(comparison(&null), Comparison::Null);
        let day = Condition::new(
            0,
            Kind::Moment(crate::date_text::Kind::Date),
            Op::AtLeast,
            &["2026-12-01"],
            false,
        )
        .unwrap();
        assert_eq!(
            comparison(&day),
            Comparison::Value {
                op: ValueOp::AtLeast,
                value: CellValue::Text("2026-12-01".into())
            }
        );
        let yes = Condition::new(0, Kind::Bool, Op::True, &[], false).unwrap();
        assert_eq!(comparison(&yes), Comparison::True);
    }
}

//! Filtering the loaded rows of a result: the kind of a column, the comparisons each kind has,
//! reading the values typed, which rows pass, and the text of a filter's chip.
//!
//! A column's kind is the one of its first loaded value that is not NULL; a column of NULLs
//! alone filters as text. Values compare as the sort orders them (`order`): numbers exactly,
//! never through `f64`, so `12` equals `12.0`; dates and times by the instant, a value with an
//! offset taken to UTC first; text as Copy writes it, case ignored unless Match case is on.
//! NULL passes `is NULL` alone, as in a `WHERE`; the empty string is not NULL. A value not
//! readable as its column's kind (`NaN`, text in a number column of SQLite) passes `does not
//! equal` and `is not NULL` only.
//!
//! A column has one condition; a row shows when it passes the conditions of every column. The rows
//! are tested on every core (`rayon`), as the sort is.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use chrono::FixedOffset;
use qd_core::Value;
use qd_engine::ResultBuffer;
use qd_export::value_text;
use rayon::prelude::*;
use rust_i18n::t;

use crate::date_text;
use crate::order::{self, Key, Num, Time};

/// Rows read from the buffer in one go, by one thread.
const CHUNK: usize = 20_000;

/// What the values of a column are, for the comparisons and the field of its filter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// JSON, binary, arrays and the types the app does not know filter as text too.
    Text,
    Number,
    /// A date or a timestamp: the value is typed into the date and time picker of this kind,
    /// the offset of a zoned one taken from the column's first value.
    Moment(date_text::Kind),
    /// A time of day, typed as `HH:MM:SS`.
    Clock,
    Bool,
}

impl Kind {
    /// The kind of a column whose first loaded value that is not NULL is `value`.
    pub fn of(value: Option<&Value>) -> Kind {
        match value {
            Some(
                Value::Int(_)
                | Value::UInt(_)
                | Value::Float32(_)
                | Value::Float64(_)
                | Value::Decimal(_),
            ) => Kind::Number,
            Some(Value::Date(_)) => Kind::Moment(date_text::Kind::Date),
            Some(Value::Timestamp(_)) => Kind::Moment(date_text::Kind::DateTime),
            Some(Value::TimestampTz(text)) => Kind::Moment(date_text::Kind::Zoned(offset_of(text))),
            Some(Value::Time(_)) => Kind::Clock,
            Some(Value::Bool(_)) => Kind::Bool,
            _ => Kind::Text,
        }
    }

    /// The kind of the column `col` of the rows loaded.
    pub fn of_column(buffer: &ResultBuffer, col: usize) -> Kind {
        Kind::of(order::like(buffer, col).as_ref())
    }

    /// The comparisons of its menu, in order.
    pub fn ops(self) -> &'static [Op] {
        match self {
            Kind::Text => &TEXT_OPS,
            Kind::Number | Kind::Moment(_) | Kind::Clock => &ORDER_OPS,
            Kind::Bool => &BOOL_OPS,
        }
    }

    /// The comparison a filter of this kind starts with.
    pub fn first_op(self) -> Op {
        self.ops()[0]
    }

    /// Text, dates and times go in quotes on a chip; numbers do not.
    fn quoted(self) -> bool {
        !matches!(self, Kind::Number)
    }
}

/// The offset `text` is written in; UTC when it has none that reads.
fn offset_of(text: &str) -> FixedOffset {
    let utc = FixedOffset::east_opt(0).expect("no offset is an offset");
    date_text::read(text, date_text::Kind::Zoned(utc))
        .ok()
        .flatten()
        .and_then(|moment| moment.offset)
        .unwrap_or(utc)
}

/// A comparison of a filter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Equals,
    NotEquals,
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
    Greater,
    AtLeast,
    Less,
    AtMost,
    Between,
    Empty,
    NotEmpty,
    Null,
    NotNull,
    True,
    False,
}

const TEXT_OPS: [Op; 10] = [
    Op::Equals,
    Op::NotEquals,
    Op::Contains,
    Op::NotContains,
    Op::StartsWith,
    Op::EndsWith,
    Op::Empty,
    Op::NotEmpty,
    Op::Null,
    Op::NotNull,
];

const ORDER_OPS: [Op; 9] = [
    Op::Equals,
    Op::NotEquals,
    Op::Greater,
    Op::AtLeast,
    Op::Less,
    Op::AtMost,
    Op::Between,
    Op::Null,
    Op::NotNull,
];

const BOOL_OPS: [Op; 3] = [Op::True, Op::False, Op::Null];

impl Op {
    /// The values it takes: none, one, or two for `is between`.
    pub fn values(self) -> usize {
        match self {
            Op::Between => 2,
            Op::Empty | Op::NotEmpty | Op::Null | Op::NotNull | Op::True | Op::False => 0,
            _ => 1,
        }
    }

    /// Match case applies to it.
    pub fn has_case(self) -> bool {
        matches!(
            self,
            Op::Equals
                | Op::NotEquals
                | Op::Contains
                | Op::NotContains
                | Op::StartsWith
                | Op::EndsWith
        )
    }

    /// It starts the second group of the menu of `kind`, under a line.
    pub fn after_rule(self, kind: Kind) -> bool {
        match kind {
            Kind::Text => self == Op::Empty,
            Kind::Number | Kind::Moment(_) | Kind::Clock => self == Op::Null,
            Kind::Bool => false,
        }
    }

    /// Its name in the menu.
    pub fn name(self) -> String {
        match self {
            Op::Equals => t!("filter.equals"),
            Op::NotEquals => t!("filter.not_equals"),
            Op::Contains => t!("filter.contains"),
            Op::NotContains => t!("filter.not_contains"),
            Op::StartsWith => t!("filter.starts_with"),
            Op::EndsWith => t!("filter.ends_with"),
            Op::Greater => t!("filter.greater"),
            Op::AtLeast => t!("filter.at_least"),
            Op::Less => t!("filter.less"),
            Op::AtMost => t!("filter.at_most"),
            Op::Between => t!("filter.between"),
            Op::Empty => t!("filter.empty"),
            Op::NotEmpty => t!("filter.not_empty"),
            Op::Null => t!("filter.null"),
            Op::NotNull => t!("filter.not_null"),
            Op::True => t!("filter.true"),
            Op::False => t!("filter.false"),
        }
        .into()
    }

    fn sign(self) -> Option<&'static str> {
        match self {
            Op::Equals => Some("="),
            Op::NotEquals => Some("≠"),
            Op::Greater => Some(">"),
            Op::AtLeast => Some("≥"),
            Op::Less => Some("<"),
            Op::AtMost => Some("≤"),
            _ => None,
        }
    }
}

/// Why the values typed make no filter: the field says it under itself, and Apply is off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Problem {
    /// A field is empty: nothing to say yet.
    Missing,
    Number,
    Clock,
    /// The date and time picker says it.
    Moment(date_text::Problem),
    /// `is between` with the first value over the second.
    Over,
}

impl Problem {
    /// What the line under the field says.
    pub fn text(self, kind: Kind) -> Option<String> {
        match self {
            Problem::Missing => None,
            Problem::Number => Some(t!("filter.not_number").into()),
            Problem::Clock => Some(t!("filter.not_time").into()),
            Problem::Moment(problem) => Some(problem.text(match kind {
                Kind::Moment(kind) => kind,
                _ => date_text::Kind::DateTime,
            })),
            Problem::Over => Some(t!("filter.over").into()),
        }
    }
}

/// The filter on one column.
#[derive(Clone, PartialEq, Debug)]
pub struct Condition {
    /// Of the result's columns, from 0.
    pub col: usize,
    pub kind: Kind,
    pub op: Op,
    /// As typed, for the chip and for Filter… opened again: as many as the comparison takes. A
    /// date or a time is as the picker writes it.
    pub values: Vec<String>,
    pub match_case: bool,
    test: Test,
}

/// A condition as the rows are tested.
#[derive(Clone, PartialEq, Debug)]
enum Test {
    /// `is NULL`, or `is not NULL`.
    Null(bool),
    Bool(bool),
    /// `is empty`, or `is not empty`.
    Empty(bool),
    /// The text folded to lower case unless `case`.
    Text {
        op: Op,
        text: Box<str>,
        case: bool,
    },
    Num {
        op: Op,
        low: Num,
        high: Option<Num>,
    },
    /// `clock`: times of day; else dates and timestamps.
    Time {
        op: Op,
        low: Time,
        high: Option<Time>,
        clock: bool,
    },
}

/// What a filter reads a value into, kept between the rows a thread tests.
#[derive(Default)]
pub struct Scratch {
    text: String,
    folded: String,
}

impl Condition {
    /// A filter on `col` from the values typed: `values` holds as many as `op` takes. A problem
    /// comes with the field it is in, the second for the order of the two.
    pub fn new(
        col: usize,
        kind: Kind,
        op: Op,
        values: &[&str],
        match_case: bool,
    ) -> Result<Self, (usize, Problem)> {
        let count = op.values();
        let typed: Vec<&str> = (0..count)
            .map(|ix| values.get(ix).copied().unwrap_or(""))
            .collect();
        let mut kept: Vec<String> = Vec::with_capacity(count);
        let test = match op {
            Op::Null => Test::Null(true),
            Op::NotNull => Test::Null(false),
            Op::True => Test::Bool(true),
            Op::False => Test::Bool(false),
            Op::Empty => Test::Empty(true),
            Op::NotEmpty => Test::Empty(false),
            _ => match kind {
                Kind::Text | Kind::Bool => {
                    let text = typed[0];
                    kept.push(text.to_owned());
                    let mut folded = String::new();
                    let text = if match_case {
                        text.into()
                    } else {
                        fold(text, &mut folded).into()
                    };
                    Test::Text {
                        op,
                        text,
                        case: match_case,
                    }
                }
                Kind::Number => {
                    let mut read = Vec::with_capacity(count);
                    for (ix, text) in typed.iter().enumerate() {
                        let text = text.trim();
                        if text.is_empty() {
                            return Err((ix, Problem::Missing));
                        }
                        read.push(order::number(text).ok_or((ix, Problem::Number))?);
                        kept.push(text.to_owned());
                    }
                    let mut read = read.into_iter();
                    let low = read.next().expect("one value at least");
                    let high = read.next();
                    if high.as_ref().is_some_and(|high| low > *high) {
                        return Err((1, Problem::Over));
                    }
                    Test::Num { op, low, high }
                }
                Kind::Moment(moment) => {
                    let mut read = Vec::with_capacity(count);
                    for (ix, text) in typed.iter().enumerate() {
                        let value = date_text::read(text, moment)
                            .map_err(|problem| (ix, Problem::Moment(problem)))?
                            .ok_or((ix, Problem::Missing))?;
                        let text = value.text(moment);
                        let time = order::instant(&text)
                            .ok_or((ix, Problem::Moment(date_text::Problem::Form)))?;
                        read.push(time);
                        kept.push(text);
                    }
                    time_test(op, read, false)?
                }
                Kind::Clock => {
                    let mut read = Vec::with_capacity(count);
                    for (ix, text) in typed.iter().enumerate() {
                        let text = text.trim();
                        if text.is_empty() {
                            return Err((ix, Problem::Missing));
                        }
                        read.push(order::time_of_day(text).ok_or((ix, Problem::Clock))?);
                        kept.push(text.to_owned());
                    }
                    time_test(op, read, true)?
                }
            },
        };
        Ok(Self {
            col,
            kind,
            op,
            values: kept,
            match_case: match_case && op.has_case(),
            test,
        })
    }

    /// Whether a cell that shows `value` passes.
    pub fn passes(&self, value: &Value, scratch: &mut Scratch) -> bool {
        if matches!(value, Value::Null) {
            return matches!(self.test, Test::Null(true));
        }
        let Scratch { text, folded } = scratch;
        match &self.test {
            Test::Null(is) => !is,
            Test::Bool(want) => bool_of(value, text) == Some(*want),
            Test::Empty(is) => value_text(value, text).is_empty() == *is,
            Test::Text {
                op,
                text: wanted,
                case,
            } => {
                let cell = value_text(value, text);
                let cell = if *case { cell } else { fold(cell, folded) };
                let wanted = &**wanted;
                match op {
                    Op::Equals => cell == wanted,
                    Op::NotEquals => cell != wanted,
                    Op::Contains => cell.contains(wanted),
                    Op::NotContains => !cell.contains(wanted),
                    Op::StartsWith => cell.starts_with(wanted),
                    Op::EndsWith => cell.ends_with(wanted),
                    _ => false,
                }
            }
            Test::Num { op, low, high } => match num_of(value, text) {
                Some(num) => holds(*op, &num, low, high.as_ref()),
                None => *op == Op::NotEquals,
            },
            Test::Time {
                op,
                low,
                high,
                clock,
            } => {
                let cell = value_text(value, text);
                let read = if *clock {
                    order::time_of_day(cell)
                } else {
                    order::instant(cell)
                };
                match read {
                    Some(time) => holds(*op, &time, low, high.as_ref()),
                    None => *op == Op::NotEquals,
                }
            }
        }
    }

    /// The text of its chip: `status = 'open'`, `amount between 100 and 200`.
    pub fn chip(&self, column: &str) -> String {
        let quote = |text: &str| {
            if self.kind.quoted() {
                format!("'{}'", text.replace('\'', "''"))
            } else {
                text.to_owned()
            }
        };
        let value = self.values.first().map(|value| quote(value));
        let value = value.as_deref().unwrap_or("");
        let text: String = match (self.op, self.op.sign()) {
            (_, Some(sign)) => format!("{column} {sign} {value}"),
            (Op::Contains, _) => t!("filter.chip_contains", column = column, value = value).into(),
            (Op::NotContains, _) => {
                t!("filter.chip_not_contains", column = column, value = value).into()
            }
            (Op::StartsWith, _) => {
                t!("filter.chip_starts_with", column = column, value = value).into()
            }
            (Op::EndsWith, _) => t!("filter.chip_ends_with", column = column, value = value).into(),
            (Op::Between, _) => {
                let high = self.values.get(1).map(|value| quote(value));
                t!(
                    "filter.chip_between",
                    column = column,
                    low = value,
                    high = high.as_deref().unwrap_or("")
                )
                .into()
            }
            (Op::Empty, _) => t!("filter.chip_empty", column = column).into(),
            (Op::NotEmpty, _) => t!("filter.chip_not_empty", column = column).into(),
            (Op::Null, _) => t!("filter.chip_null", column = column).into(),
            (Op::NotNull, _) => t!("filter.chip_not_null", column = column).into(),
            (Op::True, _) => t!("filter.chip_true", column = column).into(),
            (Op::False, _) => t!("filter.chip_false", column = column).into(),
            _ => column.to_owned(),
        };
        if self.match_case {
            t!("filter.chip_match_case", filter = text).into()
        } else {
            text
        }
    }
}

fn time_test(op: Op, read: Vec<Time>, clock: bool) -> Result<Test, (usize, Problem)> {
    let mut read = read.into_iter();
    let low = read.next().expect("one value at least");
    let high = read.next();
    if high.is_some_and(|high| low > high) {
        return Err((1, Problem::Over));
    }
    Ok(Test::Time {
        op,
        low,
        high,
        clock,
    })
}

/// `value` against the values of a comparison, by the order of the sort: a decimal equals the
/// integer of its value whichever way each was read.
fn holds<T: Ord>(op: Op, value: &T, low: &T, high: Option<&T>) -> bool {
    let to_low = value.cmp(low);
    match op {
        Op::Equals => to_low == Ordering::Equal,
        Op::NotEquals => to_low != Ordering::Equal,
        Op::Greater => to_low == Ordering::Greater,
        Op::AtLeast => to_low != Ordering::Less,
        Op::Less => to_low == Ordering::Less,
        Op::AtMost => to_low != Ordering::Greater,
        Op::Between => to_low != Ordering::Less && high.is_some_and(|high| value <= high),
        _ => false,
    }
}

fn num_of(value: &Value, scratch: &mut String) -> Option<Num> {
    match value {
        Value::Int(value) => Some(Num::Int(*value)),
        Value::UInt(_) | Value::Float32(_) | Value::Float64(_) | Value::Decimal(_) => {
            match Key::of(value) {
                Key::Num(num) => Some(num),
                _ => None,
            }
        }
        value => order::number(value_text(value, scratch)),
    }
}

/// A boolean, or the text typed into a boolean cell, as the sort reads it.
fn bool_of(value: &Value, scratch: &mut String) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        value => match value_text(value, scratch)
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "true" | "t" | "1" => Some(true),
            "false" | "f" | "0" => Some(false),
            _ => None,
        },
    }
}

/// `text` in lower case, into `into`.
fn fold<'a>(text: &str, into: &'a mut String) -> &'a str {
    into.clear();
    if text.is_ascii() {
        into.push_str(text);
        into.make_ascii_lowercase();
    } else {
        into.extend(text.chars().flat_map(char::to_lowercase));
    }
    into
}

/// Whether a row passes every condition: `value` gives the value a cell of it shows, by column.
pub fn passes_all(conditions: &[Condition], value: impl Fn(usize) -> Option<Value>) -> bool {
    let mut scratch = Scratch::default();
    conditions.iter().all(|condition| {
        let value = value(condition.col).unwrap_or(Value::Null);
        condition.passes(&value, &mut scratch)
    })
}

/// The rows of `rows` that pass every condition, as loaded and in that order, tested as the
/// cells show: `shown` holds the values of edited and saved cells, by row as loaded and column.
/// The rows of `kept` pass whatever they hold.
pub fn passing(
    buffer: &ResultBuffer,
    rows: Range<usize>,
    conditions: &[Condition],
    shown: &HashMap<(usize, usize), Value>,
    kept: &HashSet<usize>,
) -> Vec<u32> {
    if conditions.is_empty() {
        return (rows.start as u32..rows.end as u32).collect();
    }
    let starts: Vec<usize> = rows.clone().step_by(CHUNK).collect();
    let parts: Vec<Vec<u32>> = starts
        .into_par_iter()
        .map(|start| {
            let end = (start + CHUNK).min(rows.end);
            let mut scratch = Scratch::default();
            let mut part = Vec::new();
            for (offset, row) in buffer.rows(start..end).iter().enumerate() {
                let at = start + offset;
                let pass = kept.contains(&at)
                    || conditions.iter().all(|condition| {
                        let edited = (!shown.is_empty())
                            .then(|| shown.get(&(at, condition.col)))
                            .flatten();
                        let value = edited
                            .or_else(|| row.get(condition.col))
                            .unwrap_or(&Value::Null);
                        condition.passes(value, &mut scratch)
                    });
                if pass {
                    part.push(at as u32);
                }
            }
            part
        })
        .collect();
    parts.concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::date_text::Kind as Picker;

    fn ict() -> FixedOffset {
        FixedOffset::east_opt(7 * 3600).unwrap()
    }

    fn condition(kind: Kind, op: Op, values: &[&str]) -> Condition {
        Condition::new(0, kind, op, values, false).unwrap()
    }

    /// The values of `cells` that pass.
    fn kept(condition: &Condition, cells: &[Value]) -> Vec<Value> {
        let mut scratch = Scratch::default();
        cells
            .iter()
            .filter(|value| condition.passes(value, &mut scratch))
            .cloned()
            .collect()
    }

    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    #[test]
    fn the_kind_comes_from_the_first_value() {
        assert_eq!(Kind::of(Some(&Value::Int(1))), Kind::Number);
        assert_eq!(Kind::of(Some(&Value::Decimal("1.5".into()))), Kind::Number);
        assert_eq!(Kind::of(Some(&Value::Float64(0.5))), Kind::Number);
        assert_eq!(
            Kind::of(Some(&Value::Date("2026-12-04".into()))),
            Kind::Moment(Picker::Date)
        );
        assert_eq!(
            Kind::of(Some(&Value::Timestamp("2026-12-04 10:31:00".into()))),
            Kind::Moment(Picker::DateTime)
        );
        assert_eq!(
            Kind::of(Some(&Value::TimestampTz("2026-12-04 10:31:00+07".into()))),
            Kind::Moment(Picker::Zoned(ict()))
        );
        assert_eq!(
            Kind::of(Some(&Value::TimestampTz(
                "2026-12-04 10:31:00.250 -03:30".into()
            ))),
            Kind::Moment(Picker::Zoned(
                FixedOffset::west_opt(3 * 3600 + 1800).unwrap()
            ))
        );
        assert_eq!(
            Kind::of(Some(&Value::TimestampTz("infinity".into()))),
            Kind::Moment(Picker::Zoned(FixedOffset::east_opt(0).unwrap())),
            "an offset that does not read is UTC"
        );
        assert_eq!(Kind::of(Some(&Value::Time("10:31".into()))), Kind::Clock);
        assert_eq!(Kind::of(Some(&Value::Bool(true))), Kind::Bool);
        for value in [
            text("open"),
            Value::Uuid("6f1c…".into()),
            Value::Json("{}".into()),
            Value::Bytes(vec![1, 2]),
        ] {
            assert_eq!(Kind::of(Some(&value)), Kind::Text, "{value:?}");
        }
        assert_eq!(Kind::of(None), Kind::Text, "a column of NULLs");
    }

    #[test]
    fn each_kind_has_its_comparisons() {
        assert_eq!(Kind::Text.ops().len(), 10);
        assert_eq!(Kind::Number.ops(), Kind::Clock.ops());
        assert_eq!(Kind::Number.ops(), Kind::Moment(Picker::Date).ops());
        assert_eq!(Kind::Bool.ops(), [Op::True, Op::False, Op::Null]);
        let rules: Vec<Op> = Kind::Text
            .ops()
            .iter()
            .copied()
            .filter(|op| op.after_rule(Kind::Text))
            .collect();
        assert_eq!(rules, [Op::Empty]);
        assert!(Op::Null.after_rule(Kind::Number));
        assert_eq!(Op::Between.values(), 2);
        assert_eq!(Op::Null.values(), 0);
        assert_eq!(Op::Greater.values(), 1);
        assert_eq!(Op::NotEquals.name(), "does not equal");
        assert_eq!(Op::AtLeast.name(), "is greater than or equal to");
    }

    #[test]
    fn text_ignores_case_unless_asked() {
        let cells = [
            text("Open"),
            text("open"),
            text("reopened"),
            text(""),
            Value::Null,
        ];
        assert_eq!(
            kept(&condition(Kind::Text, Op::Equals, &["OPEN"]), &cells),
            [text("Open"), text("open")]
        );
        let case = Condition::new(0, Kind::Text, Op::Equals, &["open"], true).unwrap();
        assert_eq!(kept(&case, &cells), [text("open")]);
        assert_eq!(
            kept(&condition(Kind::Text, Op::Contains, &["OPEN"]), &cells),
            [text("Open"), text("open"), text("reopened")]
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::StartsWith, &["re"]), &cells),
            [text("reopened")]
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::EndsWith, &["NED"]), &cells),
            [text("reopened")]
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::NotContains, &["open"]), &cells),
            [text("")],
            "NULL passes no comparison, as in a WHERE"
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::NotEquals, &["open"]), &cells),
            [text("reopened"), text("")]
        );
        let accents = [
            text("Český Těšín"),
            text("český těšín"),
            text("Cesky Tesin"),
        ];
        assert_eq!(
            kept(
                &condition(Kind::Text, Op::Equals, &["ČESKÝ TĚŠÍN"]),
                &accents
            ),
            [text("Český Těšín"), text("český těšín")]
        );
    }

    #[test]
    fn empty_is_not_null() {
        let cells = [text(""), text("x"), Value::Null];
        assert_eq!(
            kept(&condition(Kind::Text, Op::Empty, &[]), &cells),
            [text("")]
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::NotEmpty, &[]), &cells),
            [text("x")]
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::Null, &[]), &cells),
            [Value::Null]
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::NotNull, &[]), &cells),
            [text(""), text("x")]
        );
    }

    #[test]
    fn numbers_compare_exactly() {
        let cells = [
            Value::Int(12),
            Value::Decimal("12.0".into()),
            Value::Decimal("12.000000000000000001".into()),
            Value::Float64(11.5),
            Value::UInt(u64::MAX),
            Value::Float64(f64::NAN),
            text("12"),
            Value::Null,
        ];
        assert_eq!(
            kept(&condition(Kind::Number, Op::Equals, &["12"]), &cells),
            [Value::Int(12), Value::Decimal("12.0".into()), text("12")],
            "12 equals 12.0, and text that reads as 12, but not 12.000000000000000001"
        );
        assert_eq!(
            kept(&condition(Kind::Number, Op::Greater, &["12"]), &cells),
            [
                Value::Decimal("12.000000000000000001".into()),
                Value::UInt(u64::MAX)
            ]
        );
        assert_eq!(
            kept(&condition(Kind::Number, Op::Less, &["1.2e1"]), &cells),
            [Value::Float64(11.5)]
        );
        assert_eq!(
            kept(&condition(Kind::Number, Op::AtMost, &["11.5"]), &cells),
            [Value::Float64(11.5)]
        );
        assert_eq!(
            kept(&condition(Kind::Number, Op::AtLeast, &["12"]), &cells).len(),
            5
        );
        let not = kept(&condition(Kind::Number, Op::NotEquals, &["12"]), &cells);
        assert_eq!(not.len(), 4, "NaN does not equal 12; NULL is left out");
        assert!(
            not.iter()
                .any(|value| matches!(value, Value::Float64(v) if v.is_nan()))
        );
        let big = Value::Int(1_000_000_000_000_000_000);
        assert_eq!(
            kept(
                &condition(Kind::Number, Op::Equals, &["1000000000000000000"]),
                std::slice::from_ref(&big)
            ),
            [big],
            "19 digits read as a decimal still equal the integer"
        );
    }

    #[test]
    fn between_takes_both_ends() {
        let cells: Vec<Value> = [99, 100, 150, 200, 201].map(Value::Int).to_vec();
        assert_eq!(
            kept(
                &condition(Kind::Number, Op::Between, &["100", "200"]),
                &cells
            ),
            [100, 150, 200].map(Value::Int)
        );
        assert_eq!(
            Condition::new(0, Kind::Number, Op::Between, &["200", "100"], false),
            Err((1, Problem::Over))
        );
        assert!(Condition::new(0, Kind::Number, Op::Between, &["5", "5"], false).is_ok());
    }

    #[test]
    fn a_value_of_the_wrong_kind_says_so() {
        assert_eq!(
            Condition::new(0, Kind::Number, Op::Equals, &["abc"], false),
            Err((0, Problem::Number))
        );
        assert_eq!(
            Condition::new(0, Kind::Number, Op::Between, &["1", "x"], false),
            Err((1, Problem::Number))
        );
        assert_eq!(
            Condition::new(0, Kind::Number, Op::Equals, &["  "], false),
            Err((0, Problem::Missing))
        );
        assert_eq!(
            Condition::new(0, Kind::Clock, Op::Equals, &["9:75"], false),
            Err((0, Problem::Clock))
        );
        assert!(
            Condition::new(0, Kind::Clock, Op::Equals, &["838:59:59"], false).is_ok(),
            "MySQL's TIME goes past 24 hours"
        );
        assert_eq!(
            Condition::new(
                0,
                Kind::Moment(Picker::Date),
                Op::Equals,
                &["2026-02-30"],
                false
            ),
            Err((
                0,
                Problem::Moment(date_text::Problem::DayOfMonth {
                    year: 2026,
                    month: 2
                })
            ))
        );
        assert_eq!(
            Condition::new(0, Kind::Moment(Picker::Date), Op::Equals, &[""], false),
            Err((0, Problem::Missing))
        );
        assert!(
            Condition::new(0, Kind::Text, Op::Equals, &[""], false).is_ok(),
            "text may be empty"
        );
        assert!(Condition::new(0, Kind::Number, Op::Null, &[], false).is_ok());
        assert_eq!(Problem::Number.text(Kind::Number).unwrap(), "Not a number.");
        assert_eq!(
            Problem::Clock.text(Kind::Clock).unwrap(),
            "Not a time: write it as HH:MM:SS."
        );
        assert_eq!(
            Problem::Over.text(Kind::Number).unwrap(),
            "The first value is over the second."
        );
        assert_eq!(Problem::Missing.text(Kind::Number), None);
        assert_eq!(
            Problem::Moment(date_text::Problem::Month)
                .text(Kind::Moment(Picker::Date))
                .unwrap(),
            "Not a date: the month is 1 to 12."
        );
    }

    #[test]
    fn times_compare_by_the_instant() {
        let zoned = Kind::Moment(Picker::Zoned(ict()));
        let cells = [
            Value::TimestampTz("2026-12-04 10:31:00+07".into()),
            Value::TimestampTz("2026-12-04 03:31:00+00".into()),
            Value::TimestampTz("2026-12-04 10:32:00+07".into()),
            Value::Null,
        ];
        let at = condition(zoned, Op::Equals, &["2026-12-04 10:31"]);
        assert_eq!(
            at.values,
            ["2026-12-04 10:31:00 +07:00"],
            "as the picker writes it"
        );
        assert_eq!(kept(&at, &cells), cells[..2]);
        let utc = condition(zoned, Op::Equals, &["2026-12-04 03:31:00 Z"]);
        assert_eq!(kept(&utc, &cells), cells[..2], "an offset typed counts");
        let between = condition(
            zoned,
            Op::Between,
            &["2026-12-04 10:31:00", "2026-12-04 10:32:00"],
        );
        assert_eq!(kept(&between, &cells), cells[..3]);
        let dates = [
            Value::Date("2026-12-03".into()),
            Value::Date("2026-12-04".into()),
            Value::Date("2026-12-05".into()),
        ];
        assert_eq!(
            kept(
                &condition(Kind::Moment(Picker::Date), Op::Greater, &["2026-12-04"]),
                &dates
            ),
            dates[2..]
        );
        let stamps = [
            Value::Timestamp("2026-12-04 09:00:00".into()),
            Value::Timestamp("2026-12-04 09:00:00.5".into()),
        ];
        assert_eq!(
            kept(
                &condition(
                    Kind::Moment(Picker::DateTime),
                    Op::Equals,
                    &["2026-12-04 09:00"]
                ),
                &stamps
            ),
            stamps[..1],
            "to the second, and the fraction counts"
        );
        let clocks = [
            Value::Time("08:59:59".into()),
            Value::Time("09:00:00".into()),
            Value::Time("17:30:00".into()),
        ];
        assert_eq!(
            kept(&condition(Kind::Clock, Op::AtLeast, &["9:00"]), &clocks),
            clocks[1..]
        );
        assert_eq!(
            kept(&condition(Kind::Clock, Op::Less, &["09:00:00"]), &clocks),
            clocks[..1]
        );
        let edited = text("2026-12-04 11:00:00+07");
        assert!(
            condition(zoned, Op::Greater, &["2026-12-04 10:32"])
                .passes(&edited, &mut Scratch::default()),
            "text typed into a cell reads as the column's kind"
        );
    }

    #[test]
    fn booleans_and_text_typed_into_them() {
        let cells = [
            Value::Bool(true),
            Value::Bool(false),
            text("TRUE"),
            text("f"),
            Value::Null,
        ];
        assert_eq!(
            kept(&condition(Kind::Bool, Op::True, &[]), &cells),
            [Value::Bool(true), text("TRUE")]
        );
        assert_eq!(
            kept(&condition(Kind::Bool, Op::False, &[]), &cells),
            [Value::Bool(false), text("f")]
        );
        assert_eq!(
            kept(&condition(Kind::Bool, Op::Null, &[]), &cells),
            [Value::Null]
        );
    }

    #[test]
    fn json_and_binary_filter_as_the_text_copy_writes() {
        let cells = [
            Value::Json(r#"{"tier": "gold"}"#.into()),
            Value::Bytes(vec![0x89, 0x50]),
        ];
        assert_eq!(
            kept(&condition(Kind::Text, Op::Contains, &["GOLD"]), &cells),
            cells[..1]
        );
        assert_eq!(
            kept(&condition(Kind::Text, Op::StartsWith, &["\\x8950"]), &cells),
            cells[1..]
        );
    }

    #[test]
    fn chips_read_as_a_where() {
        let chip = |kind, op, values: &[&str], case| {
            Condition::new(0, kind, op, values, case)
                .unwrap()
                .chip("col")
        };
        assert_eq!(
            chip(Kind::Text, Op::Equals, &["open"], false),
            "col = 'open'"
        );
        assert_eq!(
            chip(Kind::Text, Op::NotEquals, &["it's"], false),
            "col ≠ 'it''s'"
        );
        assert_eq!(
            chip(Kind::Number, Op::AtLeast, &[" 100 "], false),
            "col ≥ 100"
        );
        assert_eq!(
            chip(Kind::Number, Op::Greater, &["100"], false),
            "col > 100"
        );
        assert_eq!(chip(Kind::Number, Op::Less, &["1"], false), "col < 1");
        assert_eq!(chip(Kind::Number, Op::AtMost, &["1"], false), "col ≤ 1");
        assert_eq!(
            chip(Kind::Number, Op::Between, &["100", "200"], false),
            "col between 100 and 200"
        );
        assert_eq!(
            chip(Kind::Text, Op::Contains, &["op"], true),
            "col contains 'op', match case"
        );
        assert_eq!(
            chip(Kind::Text, Op::NotContains, &["op"], false),
            "col does not contain 'op'"
        );
        assert_eq!(
            chip(Kind::Text, Op::StartsWith, &["a"], false),
            "col starts with 'a'"
        );
        assert_eq!(
            chip(Kind::Text, Op::EndsWith, &["a"], false),
            "col ends with 'a'"
        );
        assert_eq!(chip(Kind::Text, Op::Empty, &[], true), "col is empty");
        assert_eq!(
            chip(Kind::Text, Op::NotEmpty, &[], false),
            "col is not empty"
        );
        assert_eq!(chip(Kind::Number, Op::Null, &[], false), "col is NULL");
        assert_eq!(
            chip(Kind::Number, Op::NotNull, &[], false),
            "col is not NULL"
        );
        assert_eq!(chip(Kind::Bool, Op::True, &[], false), "col is true");
        assert_eq!(chip(Kind::Bool, Op::False, &[], false), "col is false");
        assert_eq!(
            chip(Kind::Clock, Op::Equals, &["09:00"], false),
            "col = '09:00'"
        );
        assert_eq!(
            chip(
                Kind::Moment(Picker::Zoned(ict())),
                Op::Between,
                &["2026-12-01", "2026-12-05 23:59"],
                false
            ),
            "col between '2026-12-01 00:00:00 +07:00' and '2026-12-05 23:59:00 +07:00'"
        );
    }
}

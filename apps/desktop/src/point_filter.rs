//! The conditions of the filter form of a collection: the comparisons a key takes by its kind, the
//! text of its chip, and the condition the fields of a box make. The server's words for them are
//! the driver's.

use std::borrow::Cow;

use qd_core::{Column, Condition, FilterKey, FilterOp, IndexKind, PointId, Range, TextMatch};
use qd_core::{Value, ValueKind};
use rust_i18n::t;

/// The column of point ids, first in the grid.
pub const ID: &str = "id";
/// The column of the keys past the first hundred.
pub const OTHER_KEYS: &str = "other keys";
/// A payload key named as a column of the driver's own has the column `payload.<key>`.
const PREFIX: &str = "payload.";
const TAKEN: [&str; 3] = [ID, "score", OTHER_KEYS];

/// The payload key the column `name` shows.
pub fn key_of_column(name: &str) -> &str {
    name.strip_prefix(PREFIX)
        .filter(|key| TAKEN.contains(key))
        .unwrap_or(name)
}

/// The column that shows the payload key `key`.
pub fn column_of_key(key: &str) -> Cow<'_, str> {
    if TAKEN.contains(&key) {
        Cow::Owned(format!("{PREFIX}{key}"))
    } else {
        Cow::Borrowed(key)
    }
}

/// The column of a condition's key, and what the form calls the key.
pub fn column_name(key: &FilterKey) -> String {
    match key {
        FilterKey::Id => ID.to_owned(),
        FilterKey::Payload { .. } => column_of_key(&key.name()).into_owned(),
    }
}

/// A key as the form compares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub key: FilterKey,
    /// It holds arrays: a condition is about each of their values (has, does not have).
    pub array: bool,
}

impl Key {
    pub fn id() -> Self {
        Self {
            key: FilterKey::Id,
            array: false,
        }
    }

    pub fn payload(path: Vec<String>, kind: ValueKind, array: bool) -> Self {
        Self {
            key: FilterKey::Payload { path, kind },
            array,
        }
    }

    pub fn name(&self) -> String {
        column_name(&self.key)
    }

    pub fn kind(&self) -> Option<ValueKind> {
        match &self.key {
            FilterKey::Id => None,
            FilterKey::Payload { kind, .. } => Some(*kind),
        }
    }
}

/// What Filter… of a column opens with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Guess {
    Known(Key),
    /// Its kind is not known from the column: the box asks for it.
    Ask {
        path: Vec<String>,
        array: bool,
    },
    /// The box of Add Condition, the key to type, starting with `prefix`: an object's keys
    /// are inside it, and `other keys` holds many.
    Add {
        prefix: String,
    },
}

/// The form's key for a column: by the index of its key, else by the type the first page shows
/// (`keyword · index`, `text`, `array`), and for an array by the values loaded.
pub fn guess<'a>(
    column: &Column,
    index: Option<&IndexKind>,
    values: impl Iterator<Item = &'a Value>,
) -> Guess {
    let name = column.name.as_str();
    if name == ID {
        return Guess::Known(Key::id());
    }
    if name == OTHER_KEYS {
        return Guess::Add {
            prefix: String::new(),
        };
    }
    let key = key_of_column(name);
    let path = vec![key.to_owned()];
    if let Some(kind) = index.and_then(index_kind) {
        let array = column.type_name.starts_with("array");
        return Guess::Known(Key::payload(path, kind, array));
    }
    let seen = column
        .type_name
        .split(" · ")
        .next()
        .unwrap_or_default()
        .to_owned();
    let kind = match seen.as_str() {
        "text" => Some(ValueKind::Text),
        "integer" => Some(ValueKind::Integer),
        "float" => Some(ValueKind::Float),
        "bool" => Some(ValueKind::Bool),
        "datetime" => Some(ValueKind::Datetime),
        "object" => {
            return Guess::Add {
                prefix: format!("{key}."),
            };
        }
        "array" => match element_kind(values) {
            Some(kind) => return Guess::Known(Key::payload(path, kind, true)),
            None => return Guess::Ask { path, array: true },
        },
        _ => None,
    };
    match kind {
        Some(kind) => Guess::Known(Key::payload(path, kind, false)),
        None => Guess::Ask { path, array: false },
    }
}

fn index_kind(kind: &IndexKind) -> Option<ValueKind> {
    Some(match kind {
        IndexKind::Keyword | IndexKind::Text | IndexKind::Uuid => ValueKind::Text,
        IndexKind::Integer => ValueKind::Integer,
        IndexKind::Float => ValueKind::Float,
        IndexKind::Bool => ValueKind::Bool,
        IndexKind::Datetime => ValueKind::Datetime,
        IndexKind::Geo | IndexKind::Other(_) => return None,
    })
}

/// The kind of every value of the arrays loaded, when they agree: Qdrant does not say it.
fn element_kind<'a>(values: impl Iterator<Item = &'a Value>) -> Option<ValueKind> {
    let mut found: Option<ValueKind> = None;
    for value in values {
        let Value::Json(text) = value else {
            continue;
        };
        let Ok(serde_json::Value::Array(items)) = serde_json::from_str(text) else {
            return None;
        };
        for item in items {
            let kind = match item {
                serde_json::Value::String(_) => ValueKind::Text,
                serde_json::Value::Bool(_) => ValueKind::Bool,
                serde_json::Value::Number(number) if number.is_f64() => ValueKind::Float,
                serde_json::Value::Number(_) => ValueKind::Integer,
                _ => return None,
            };
            found = Some(match (found, kind) {
                (None, kind) => kind,
                (Some(old), new) if old == new => old,
                (Some(ValueKind::Integer), ValueKind::Float)
                | (Some(ValueKind::Float), ValueKind::Integer) => ValueKind::Float,
                _ => return None,
            });
        }
    }
    found
}

/// Qdrant cannot name a key with a double quote in a filter.
pub fn can_filter(path: &[String]) -> bool {
    !path.iter().any(|part| part.contains('"'))
}

/// A key typed in Add Condition: `size.w` is `w` inside `size`.
pub fn path_of(text: &str) -> Vec<String> {
    text.trim().split('.').map(str::to_owned).collect()
}

/// The ends `is between` leaves out. Its menu item takes both; a filter typed by hand can leave out
/// one, `>= 1` and `< 5`, and keeps it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    pub low: bool,
    pub high: bool,
}

impl LeftOut {
    pub fn of(range: &Range) -> Self {
        Self {
            low: range.gt.is_some(),
            high: range.lt.is_some(),
        }
    }

    pub fn range(self, low: String, high: String) -> Range {
        let mut range = Range::default();
        match self.low {
            true => range.gt = Some(low),
            false => range.gte = Some(low),
        }
        match self.high {
            true => range.lt = Some(high),
            false => range.lte = Some(high),
        }
        range
    }

    pub fn note(self) -> Cow<'static, str> {
        match (self.low, self.high) {
            (false, false) => t!("filter.both_ends"),
            (true, false) => t!("filter.first_left_out"),
            (false, true) => t!("filter.second_left_out"),
            (true, true) => t!("filter.both_left_out"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Equals,
    NotEquals,
    OneOf,
    NoneOf,
    Contains,
    Greater,
    AtLeast,
    Less,
    AtMost,
    Between,
    Has,
    HasNot,
    HasAny,
    True,
    False,
    Empty,
    NotEmpty,
}

/// How many values a comparison takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Values {
    None,
    One,
    Two,
    /// A list, one field for each, with Add Value.
    Many,
}

impl Op {
    /// The comparisons Qdrant can make on the key, each tried on 1.10.1 and 1.20.4: no *starts
    /// with* or *ends with*.
    pub fn of(key: &Key) -> &'static [Op] {
        use Op::*;
        match key.kind() {
            None => &[OneOf],
            Some(_) if key.array => &[Has, HasNot, HasAny, Empty, NotEmpty],
            Some(ValueKind::Text) => &[Equals, NotEquals, OneOf, NoneOf, Contains, Empty, NotEmpty],
            Some(ValueKind::Bool) => &[True, False, Empty, NotEmpty],
            Some(ValueKind::Integer | ValueKind::Float | ValueKind::Datetime) => &[
                Equals, NotEquals, Greater, AtLeast, Less, AtMost, Between, Empty, NotEmpty,
            ],
        }
    }

    pub fn first(key: &Key) -> Op {
        Self::of(key)[0]
    }

    pub fn values(self) -> Values {
        match self {
            Op::OneOf | Op::NoneOf | Op::HasAny => Values::Many,
            Op::Between => Values::Two,
            Op::True | Op::False | Op::Empty | Op::NotEmpty => Values::None,
            _ => Values::One,
        }
    }

    /// The comparisons of no value come after a rule in the menu.
    pub fn after_rule(self, key: &Key) -> bool {
        self == Op::Empty && Self::of(key).len() > 1
    }

    /// `contains` reads as the server finds text.
    pub fn name(self, text: TextMatch) -> String {
        match self {
            Op::Equals => t!("filter.equals"),
            Op::NotEquals => t!("filter.not_equals"),
            Op::OneOf => t!("point_filter.one_of"),
            Op::NoneOf => t!("point_filter.none_of"),
            Op::Contains => match text {
                TextMatch::Words => t!("point_filter.contains_words"),
                TextMatch::Letters => t!("filter.contains"),
            },
            Op::Greater => t!("filter.greater"),
            Op::AtLeast => t!("filter.at_least"),
            Op::Less => t!("filter.less"),
            Op::AtMost => t!("filter.at_most"),
            Op::Between => t!("filter.between"),
            Op::Has => t!("point_filter.has"),
            Op::HasNot => t!("point_filter.has_not"),
            Op::HasAny => t!("point_filter.has_any"),
            Op::True => t!("filter.true"),
            Op::False => t!("filter.false"),
            Op::Empty => t!("filter.empty"),
            Op::NotEmpty => t!("filter.not_empty"),
        }
        .into_owned()
    }
}

/// Why the fields of a box make no condition: the field, and the words under it when there are
/// any. An empty field has none: Apply is off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub field: usize,
    pub text: Option<String>,
}

/// The condition the box makes: the values are checked against the key's kind first, as the server
/// finds no point for a value of another kind and says nothing.
pub fn condition(
    key: &Key,
    op: Op,
    texts: &[&str],
    left_out: LeftOut,
) -> Result<Condition, Problem> {
    let wanted = match op.values() {
        Values::None => 0,
        Values::One => 1,
        Values::Two => 2,
        Values::Many => texts.len().max(1),
    };
    let mut values = Vec::with_capacity(wanted);
    for field in 0..wanted {
        let text = texts.get(field).map_or("", |text| text.trim());
        if text.is_empty() {
            return Err(Problem { field, text: None });
        }
        let fits = match key.kind() {
            None => PointId::parse(text)
                .map(|_| ())
                .ok_or(t!("point_filter.not_id").into_owned()),
            Some(kind) => kind.check(text).map_err(str::to_owned),
        };
        if let Err(text) = fits {
            return Err(Problem {
                field,
                text: Some(text),
            });
        }
        values.push(text.to_owned());
    }
    if op == Op::Between && over(key.kind(), &values[0], &values[1]) {
        return Err(Problem {
            field: 1,
            text: Some(t!("filter.over").into_owned()),
        });
    }
    let one = || values[0].clone();
    let range = |range: Range| FilterOp::Range(range);
    let op = match op {
        Op::Equals | Op::Has => FilterOp::Equals(one()),
        Op::NotEquals | Op::HasNot => FilterOp::NotEquals(one()),
        Op::OneOf | Op::HasAny => FilterOp::OneOf(values.clone()),
        Op::NoneOf => FilterOp::NoneOf(values.clone()),
        Op::Contains => FilterOp::Contains(one()),
        Op::Greater => range(Range {
            gt: Some(one()),
            ..Range::default()
        }),
        Op::AtLeast => range(Range {
            gte: Some(one()),
            ..Range::default()
        }),
        Op::Less => range(Range {
            lt: Some(one()),
            ..Range::default()
        }),
        Op::AtMost => range(Range {
            lte: Some(one()),
            ..Range::default()
        }),
        Op::Between => range(left_out.range(one(), values[1].clone())),
        Op::True => FilterOp::Equals("true".into()),
        Op::False => FilterOp::Equals("false".into()),
        Op::Empty => FilterOp::Empty,
        Op::NotEmpty => FilterOp::NotEmpty,
    };
    Ok(Condition {
        key: key.key.clone(),
        op,
    })
}

/// The first end of `is between` past the second; dates are not compared, as their zones
/// may differ.
fn over(kind: Option<ValueKind>, low: &str, high: &str) -> bool {
    match kind {
        Some(ValueKind::Integer | ValueKind::Float) => {
            matches!((low.parse::<f64>(), high.parse::<f64>()), (Ok(low), Ok(high)) if low > high)
        }
        _ => false,
    }
}

/// The comparison and the values a condition shows with in its box; [`LeftOut::of`] has the ends of
/// a range.
pub fn op_of(condition: &Condition, array: bool) -> (Op, Vec<String>) {
    let bool_key = matches!(
        condition.key,
        FilterKey::Payload {
            kind: ValueKind::Bool,
            ..
        }
    );
    match &condition.op {
        FilterOp::Equals(value) if bool_key && !array => (
            if value == "false" {
                Op::False
            } else {
                Op::True
            },
            vec![],
        ),
        FilterOp::Equals(value) => (
            if array { Op::Has } else { Op::Equals },
            vec![value.clone()],
        ),
        FilterOp::NotEquals(value) => (
            if array { Op::HasNot } else { Op::NotEquals },
            vec![value.clone()],
        ),
        FilterOp::OneOf(values) => (if array { Op::HasAny } else { Op::OneOf }, values.clone()),
        FilterOp::NoneOf(values) => (Op::NoneOf, values.clone()),
        FilterOp::Contains(value) => (Op::Contains, vec![value.clone()]),
        FilterOp::Empty => (Op::Empty, vec![]),
        FilterOp::NotEmpty => (Op::NotEmpty, vec![]),
        FilterOp::Range(range) => {
            let low = range.gt.clone().or_else(|| range.gte.clone());
            let high = range.lt.clone().or_else(|| range.lte.clone());
            match (low, high) {
                (Some(low), Some(high)) => (Op::Between, vec![low, high]),
                (Some(low), None) if range.gt.is_some() => (Op::Greater, vec![low]),
                (Some(low), None) => (Op::AtLeast, vec![low]),
                (None, Some(high)) if range.lt.is_some() => (Op::Less, vec![high]),
                (None, Some(high)) => (Op::AtMost, vec![high]),
                (None, None) => (Op::NotEmpty, vec![]),
            }
        }
    }
}

/// The words of a chip: `country = 'VN'`, `price >= 500`.
pub fn chip(condition: &Condition, array: bool, text: TextMatch) -> String {
    let key = column_name(&condition.key);
    let kind = match &condition.key {
        FilterKey::Id => None,
        FilterKey::Payload { kind, .. } => Some(*kind),
    };
    let value = |value: &str| match kind {
        Some(ValueKind::Text | ValueKind::Datetime) => format!("'{value}'"),
        _ => value.to_owned(),
    };
    let list = |values: &[String]| {
        values
            .iter()
            .map(|one| value(one))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (op, values) = op_of(condition, array);
    let one = || values.first().map(|one| value(one)).unwrap_or_default();
    let bounds = |range: &Range| {
        [
            (&range.gt, ">"),
            (&range.gte, ">="),
            (&range.lt, "<"),
            (&range.lte, "<="),
        ]
        .into_iter()
        .filter_map(|(end, sign)| end.as_ref().map(|end| format!("{sign} {}", value(end))))
        .collect::<Vec<_>>()
        .join(" and ")
    };
    match (op, &condition.op) {
        (Op::Equals, _) => t!("point_filter.chip_equals", key = key, value = one()),
        (Op::NotEquals, _) => t!("point_filter.chip_not_equals", key = key, value = one()),
        (Op::HasAny, _) => t!(
            "point_filter.chip_has_any",
            key = key,
            values = list(&values)
        ),
        (Op::OneOf, _) => t!(
            "point_filter.chip_one_of",
            key = key,
            values = list(&values)
        ),
        (Op::NoneOf, _) => t!(
            "point_filter.chip_none_of",
            key = key,
            values = list(&values)
        ),
        (Op::Contains, _) => t!(
            "point_filter.chip_contains",
            key = key,
            op = Op::Contains.name(text),
            value = one()
        ),
        (Op::Has, _) => t!("point_filter.chip_has", key = key, value = one()),
        (Op::HasNot, _) => t!("point_filter.chip_has_not", key = key, value = one()),
        (Op::Between, FilterOp::Range(range)) if range.gte.is_some() && range.lte.is_some() => {
            t!(
                "point_filter.chip_between",
                key = key,
                low = value(&values[0]),
                high = value(&values[1])
            )
        }
        (_, FilterOp::Range(range)) => {
            t!("point_filter.chip_range", key = key, range = bounds(range))
        }
        (Op::True, _) => t!("filter.chip_true", column = key),
        (Op::False, _) => t!("filter.chip_false", column = key),
        (Op::Empty, _) => t!("filter.chip_empty", column = key),
        _ => t!("filter.chip_not_empty", column = key),
    }
    .into_owned()
}

/// The line under the fields that says what the comparison finds, when it is not plain.
pub fn note(key: &Key, op: Op, left_out: LeftOut, text: TextMatch, first: &str) -> Option<String> {
    let name = key.name();
    Some(match (op, key.kind()) {
        (Op::Between, Some(ValueKind::Datetime)) => {
            format!("{} {}", left_out.note(), t!("point_filter.date_note"))
        }
        (Op::Between, _) => left_out.note().into(),
        (Op::Contains, _) => match text {
            TextMatch::Words => t!("point_filter.words_note").into(),
            TextMatch::Letters => t!("point_filter.letters_note").into(),
        },
        (Op::NotEquals | Op::NoneOf | Op::HasNot, _) => {
            t!("point_filter.without_key", key = name).into()
        }
        (Op::Has, _) if !first.trim().is_empty() => {
            t!("point_filter.has_note", value = first.trim()).into()
        }
        (_, Some(ValueKind::Datetime)) if op != Op::Empty && op != Op::NotEmpty => {
            t!("point_filter.date_note").into()
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: type_name.into(),
            nullable: Some(true),
            origin: None,
        }
    }

    fn text_key(name: &str) -> Key {
        Key::payload(vec![name.into()], ValueKind::Text, false)
    }

    fn condition(key: &Key, op: Op, texts: &[&str]) -> Result<Condition, Problem> {
        super::condition(key, op, texts, LeftOut::default())
    }

    #[test]
    fn a_key_named_as_a_column_of_the_driver_has_a_column_of_its_own() {
        for (key, column) in [
            ("id", "payload.id"),
            ("score", "payload.score"),
            ("other keys", "payload.other keys"),
            ("price", "price"),
            ("payload.price", "payload.price"),
        ] {
            assert_eq!(super::column_of_key(key), column);
            assert_eq!(super::key_of_column(column), key);
        }
        let key = FilterKey::Payload {
            path: vec!["id".into()],
            kind: ValueKind::Text,
        };
        assert_eq!(super::column_name(&key), "payload.id");
        assert_eq!(super::column_name(&FilterKey::Id), "id");
    }

    #[test]
    fn a_column_is_compared_by_its_index_then_by_what_the_first_page_shows() {
        let none = std::iter::empty();
        assert_eq!(
            guess(&column("id", "integer"), None, none.clone()),
            Guess::Known(Key::id())
        );
        assert_eq!(
            guess(
                &column("country", "keyword · index"),
                Some(&IndexKind::Keyword),
                none.clone()
            ),
            Guess::Known(text_key("country"))
        );
        assert_eq!(
            guess(
                &column("created", "datetime · index"),
                Some(&IndexKind::Datetime),
                none.clone()
            ),
            Guess::Known(Key::payload(
                vec!["created".into()],
                ValueKind::Datetime,
                false
            ))
        );
        assert_eq!(
            guess(&column("qty", "integer"), None, none.clone()),
            Guess::Known(Key::payload(vec!["qty".into()], ValueKind::Integer, false))
        );
        assert_eq!(
            guess(&column("size", "object"), None, none.clone()),
            Guess::Add {
                prefix: "size.".into()
            }
        );
        assert_eq!(
            guess(&column("other keys", "json"), None, none.clone()),
            Guess::Add {
                prefix: String::new()
            }
        );
        for seen in ["mixed", "null"] {
            assert_eq!(
                guess(&column("x", seen), None, none.clone()),
                Guess::Ask {
                    path: vec!["x".into()],
                    array: false
                },
                "{seen}"
            );
        }
    }

    #[test]
    fn the_kind_of_an_array_comes_from_the_values_loaded() {
        let tags = column("tags", "array");
        let words = [
            Value::Json(r#"["new","sale"]"#.into()),
            Value::Null,
            Value::Json("[]".into()),
        ];
        assert_eq!(
            guess(&tags, None, words.iter()),
            Guess::Known(Key::payload(vec!["tags".into()], ValueKind::Text, true))
        );
        let numbers = [Value::Json("[5, 1, 9]".into()), Value::Json("[2.5]".into())];
        assert_eq!(
            guess(&tags, None, numbers.iter()),
            Guess::Known(Key::payload(vec!["tags".into()], ValueKind::Float, true))
        );
        for unknown in [
            vec![Value::Json(r#"["a", 1]"#.into())],
            vec![Value::Json(r#"[{"w": 1}]"#.into())],
            vec![Value::Json("[]".into())],
            vec![],
        ] {
            assert_eq!(
                guess(&tags, None, unknown.iter()),
                Guess::Ask {
                    path: vec!["tags".into()],
                    array: true
                },
                "{unknown:?}"
            );
        }
    }

    #[test]
    fn each_kind_has_the_comparisons_qdrant_can_make() {
        let names = |key: &Key| -> Vec<String> {
            Op::of(key)
                .iter()
                .map(|op| op.name(TextMatch::Words))
                .collect()
        };
        assert_eq!(
            names(&text_key("country")),
            [
                "equals",
                "does not equal",
                "is one of",
                "is none of",
                "contains words",
                "is empty",
                "is not empty"
            ]
        );
        assert_eq!(Op::Contains.name(TextMatch::Letters), "contains");
        let price = Key::payload(vec!["price".into()], ValueKind::Float, false);
        assert_eq!(names(&price).len(), 9);
        assert!(names(&price).contains(&"is between".to_owned()));
        let tags = Key::payload(vec!["tags".into()], ValueKind::Text, true);
        assert_eq!(
            names(&tags),
            [
                "has",
                "does not have",
                "has any of",
                "is empty",
                "is not empty"
            ]
        );
        assert_eq!(names(&Key::id()), ["is one of"]);
        let flag = Key::payload(vec!["flag".into()], ValueKind::Bool, false);
        assert_eq!(
            names(&flag),
            ["is true", "is false", "is empty", "is not empty"]
        );
        assert!(Op::Empty.after_rule(&price));
        assert!(!Op::Empty.after_rule(&Key::id()));
    }

    #[test]
    fn values_are_checked_against_the_kind_before_anything_is_sent() {
        let price = Key::payload(vec!["price".into()], ValueKind::Float, false);
        assert_eq!(
            condition(&price, Op::Equals, &["5OO"]),
            Err(Problem {
                field: 0,
                text: Some("Not a number.".into())
            })
        );
        assert_eq!(
            condition(&price, Op::Equals, &[" "]),
            Err(Problem {
                field: 0,
                text: None
            })
        );
        assert_eq!(
            condition(&price, Op::Between, &["1000", "500"]),
            Err(Problem {
                field: 1,
                text: Some("The first value is over the second.".into())
            })
        );
        assert_eq!(
            condition(&price, Op::Between, &["500", "1000"]).unwrap().op,
            FilterOp::Range(Range {
                gte: Some("500".into()),
                lte: Some("1000".into()),
                ..Range::default()
            })
        );
        assert_eq!(
            condition(&Key::id(), Op::OneOf, &["7", "nope"]),
            Err(Problem {
                field: 1,
                text: Some("Not a point id: a whole number or a UUID.".into())
            })
        );
        let tags = Key::payload(vec!["tags".into()], ValueKind::Text, true);
        assert_eq!(
            condition(&tags, Op::HasAny, &["a", "b"]).unwrap().op,
            FilterOp::OneOf(vec!["a".into(), "b".into()])
        );
        let flag = Key::payload(vec!["flag".into()], ValueKind::Bool, false);
        assert_eq!(
            condition(&flag, Op::False, &[]).unwrap().op,
            FilterOp::Equals("false".into())
        );
    }

    #[test]
    fn a_condition_opens_its_box_with_the_comparison_it_was_made_with() {
        let price = Key::payload(vec!["price".into()], ValueKind::Float, false);
        for op in [
            Op::Equals,
            Op::NotEquals,
            Op::Greater,
            Op::AtLeast,
            Op::Less,
            Op::AtMost,
        ] {
            let made = condition(&price, op, &["5"]).unwrap();
            assert_eq!(op_of(&made, false), (op, vec!["5".to_owned()]), "{op:?}");
        }
        let tags = Key::payload(vec!["tags".into()], ValueKind::Text, true);
        for op in [Op::Has, Op::HasNot] {
            let made = condition(&tags, op, &["sale"]).unwrap();
            assert_eq!(op_of(&made, true).0, op);
        }
        let read = Condition {
            key: price.key.clone(),
            op: FilterOp::Range(Range {
                gt: Some("1".into()),
                lt: Some("5".into()),
                ..Range::default()
            }),
        };
        assert_eq!(
            op_of(&read, false),
            (Op::Between, vec!["1".to_owned(), "5".to_owned()])
        );
        let FilterOp::Range(range) = &read.op else {
            unreachable!()
        };
        let again = super::condition(&price, Op::Between, &["1", "5"], LeftOut::of(range));
        assert_eq!(again, Ok(read.clone()), "its ends stay left out");
        assert_eq!(chip(&read, false, TextMatch::Words), "price > 1 and < 5");
    }

    #[test]
    fn a_chip_reads_as_the_condition() {
        let chip_of = |key: &Key, op: Op, values: &[&str]| {
            chip(
                &condition(key, op, values).unwrap(),
                key.array,
                TextMatch::Words,
            )
        };
        let country = text_key("country");
        let price = Key::payload(vec!["price".into()], ValueKind::Float, false);
        assert_eq!(chip_of(&country, Op::Equals, &["VN"]), "country = 'VN'");
        assert_eq!(chip_of(&price, Op::AtLeast, &["500"]), "price >= 500");
        assert_eq!(
            chip_of(&country, Op::OneOf, &["VN", "FR"]),
            "country in ('VN', 'FR')"
        );
        assert_eq!(
            chip_of(&country, Op::NoneOf, &["VN"]),
            "country not in ('VN')"
        );
        assert_eq!(
            chip_of(&price, Op::Between, &["500", "1000"]),
            "price between 500 and 1000"
        );
        assert_eq!(
            chip_of(&country, Op::Contains, &["do deště"]),
            "country contains words 'do deště'"
        );
        let tags = Key::payload(vec!["tags".into()], ValueKind::Text, true);
        assert_eq!(chip_of(&tags, Op::Has, &["sale"]), "tags has 'sale'");
        assert_eq!(
            chip_of(&tags, Op::HasAny, &["a", "b"]),
            "tags has any of ('a', 'b')"
        );
        assert_eq!(chip_of(&Key::id(), Op::OneOf, &["1", "2"]), "id in (1, 2)");
        assert_eq!(chip_of(&price, Op::Empty, &[]), "price is empty");
        let nested = Key::payload(vec!["size".into(), "w".into()], ValueKind::Float, false);
        assert_eq!(chip_of(&nested, Op::Greater, &["20"]), "size.w > 20");
    }

    #[test]
    fn a_key_with_a_double_quote_cannot_be_filtered() {
        assert!(can_filter(&path_of("size.w")));
        assert!(!can_filter(&path_of(r#"say "hi""#)));
        assert_eq!(path_of(" size.w "), ["size", "w"]);
    }
}

//! The filter form in Qdrant's words, and back when the form can show it.

use qd_core::{
    CollectionInfo, Condition, FilterKey, FilterOp, FormFilter, IndexKind, NotForm, PointId, Range,
    TextMatch, ValueKind,
};
use serde_json::value::RawValue;

use crate::json::{self, Entries, Kind, string};

/// Whole words from 1.19.1, or with a text index; the same letters before.
pub(crate) fn text_match(version: &str, info: &CollectionInfo, key: &str) -> TextMatch {
    let indexed = info
        .index(key)
        .is_some_and(|index| index.kind == IndexKind::Text);
    if indexed || crate::version(version).is_some_and(|found| found >= (1, 19, 1)) {
        TextMatch::Words
    } else {
        TextMatch::Letters
    }
}

/// Each condition is one condition of Qdrant, a negated one inside `must_not`; all of them go
/// in `must`, any of them in `should`.
pub(crate) fn to_json(form: &FormFilter) -> String {
    let conditions: Vec<String> = form.conditions.iter().map(condition).collect();
    let clause = if form.any { "should" } else { "must" };
    format!("{{\"{clause}\":[{}]}}", conditions.join(","))
}

fn condition(condition: &Condition) -> String {
    match &condition.key {
        FilterKey::Id => id_condition(&condition.op),
        FilterKey::Payload { path, kind } => {
            payload_condition(&string(&key_path(path)), *kind, &condition.op)
        }
    }
}

/// The id takes equality and lists; anything else matches no point.
fn id_condition(op: &FilterOp) -> String {
    let has = |ids: &[String]| {
        let ids: Vec<String> = ids.iter().map(|id| id_json(id)).collect();
        format!("{{\"has_id\":[{}]}}", ids.join(","))
    };
    match op {
        FilterOp::Equals(id) => has(std::slice::from_ref(id)),
        FilterOp::NotEquals(id) => not(has(std::slice::from_ref(id))),
        FilterOp::OneOf(ids) => has(ids),
        FilterOp::NoneOf(ids) => not(has(ids)),
        _ => has(&[]),
    }
}

fn id_json(text: &str) -> String {
    match PointId::parse(text) {
        Some(PointId::Number(number)) => number.to_string(),
        Some(PointId::Uuid(uuid)) => string(&uuid),
        None => string(text),
    }
}

fn payload_condition(key: &str, kind: ValueKind, op: &FilterOp) -> String {
    match op {
        FilterOp::Equals(value) => equals(key, kind, value),
        FilterOp::NotEquals(value) => not(equals(key, kind, value)),
        FilterOp::OneOf(values) => one_of(key, kind, values),
        FilterOp::NoneOf(values) => not(one_of(key, kind, values)),
        FilterOp::Contains(text) => {
            format!("{{\"key\":{key},\"match\":{{\"text\":{}}}}}", string(text))
        }
        FilterOp::Empty => empty(key),
        FilterOp::NotEmpty => not(empty(key)),
        FilterOp::Range(range) => ranged(key, kind, range),
    }
}

fn not(condition: String) -> String {
    format!("{{\"must_not\":[{condition}]}}")
}

fn empty(key: &str) -> String {
    format!("{{\"is_empty\":{{\"key\":{key}}}}}")
}

/// Qdrant refuses `match` on a float, and a datetime is a point in time however it is
/// written: both become a range with two equal ends.
fn equals(key: &str, kind: ValueKind, value: &str) -> String {
    match kind {
        ValueKind::Float | ValueKind::Datetime => ranged(
            key,
            kind,
            &Range {
                gte: Some(value.to_owned()),
                lte: Some(value.to_owned()),
                ..Range::default()
            },
        ),
        ValueKind::Text | ValueKind::Integer | ValueKind::Bool => {
            format!(
                "{{\"key\":{key},\"match\":{{\"value\":{}}}}}",
                literal(kind, value)
            )
        }
    }
}

/// `match.any` takes text and whole numbers only.
fn one_of(key: &str, kind: ValueKind, values: &[String]) -> String {
    match kind {
        ValueKind::Text | ValueKind::Integer => {
            let values: Vec<String> = values.iter().map(|value| literal(kind, value)).collect();
            format!(
                "{{\"key\":{key},\"match\":{{\"any\":[{}]}}}}",
                values.join(",")
            )
        }
        _ => {
            let each: Vec<String> = values
                .iter()
                .map(|value| equals(key, kind, value))
                .collect();
            format!("{{\"should\":[{}]}}", each.join(","))
        }
    }
}

fn ranged(key: &str, kind: ValueKind, range: &Range) -> String {
    let ends: Vec<String> = [
        ("gt", &range.gt),
        ("gte", &range.gte),
        ("lt", &range.lt),
        ("lte", &range.lte),
    ]
    .into_iter()
    .filter_map(|(name, end)| {
        end.as_ref()
            .map(|end| format!("\"{name}\":{}", literal(kind, end)))
    })
    .collect();
    format!("{{\"key\":{key},\"range\":{{{}}}}}", ends.join(","))
}

/// Numbers digit for digit. A value that does not fit its kind goes as text, which the server
/// refuses or matches nowhere; the form checks before it sends.
fn literal(kind: ValueKind, text: &str) -> String {
    let fits = kind.check(text.trim()).is_ok();
    match kind {
        ValueKind::Integer | ValueKind::Float | ValueKind::Bool if fits => text.trim().to_owned(),
        ValueKind::Datetime if fits => string(&datetime(text.trim())),
        _ => string(text),
    }
}

/// RFC 3339 in full: a date alone is 00:00 UTC, a time without a zone is UTC.
fn datetime(text: &str) -> String {
    let (date, time) = match text.split_once(['T', 't', ' ']) {
        Some((date, time)) => (date, time),
        None => return format!("{text}T00:00:00Z"),
    };
    let (clock, zone) = match time.find(['Z', 'z', '+', '-']) {
        Some(at) => time.split_at(at),
        None => (time, ""),
    };
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let seconds = if clock.matches(':').count() == 1 {
        ":00"
    } else {
        ""
    };
    let zone = match zone {
        "" | "z" | "Z" => "Z",
        offset => offset,
    };
    let dot = if fraction.is_empty() { "" } else { "." };
    format!("{date}T{clock}{seconds}{dot}{fraction}{zone}")
}

/// A key of Qdrant: `size.w`, with a segment in double quotes when it holds more than ASCII
/// letters, digits and `_`.
pub(crate) fn key_path(path: &[String]) -> String {
    let segments: Vec<String> = path
        .iter()
        .map(|segment| {
            let plain = !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if plain {
                segment.clone()
            } else {
                format!("\"{segment}\"")
            }
        })
        .collect();
    segments.join(".")
}

/// The segments of a key, or `None` for one the form has no field for: `tags[]`, `a[0]`.
fn parse_path(key: &str) -> Option<Vec<String>> {
    let mut segments = Vec::new();
    let mut rest = key;
    loop {
        let (segment, after) = match rest.strip_prefix('"') {
            Some(quoted) => {
                let end = quoted.find('"')?;
                (&quoted[..end], &quoted[end + 1..])
            }
            None => {
                let end = rest.find('.').unwrap_or(rest.len());
                let segment = &rest[..end];
                if segment.is_empty() || segment.contains(['[', ']', '"']) {
                    return None;
                }
                (segment, &rest[end..])
            }
        };
        segments.push(segment.to_owned());
        if after.is_empty() {
            return Some(segments);
        }
        rest = after.strip_prefix('.')?;
    }
}

/// The JSON tab's text as the form: one level, `must` and `must_not` or `should` alone.
pub(crate) fn to_form(info: &CollectionInfo, text: &str) -> Result<FormFilter, NotForm> {
    let top = json::object(text).map_err(NotForm::Json)?;
    let mut any = None;
    let mut conditions = Vec::new();
    for (clause, raw) in &top.0 {
        let should = match clause.as_str() {
            "must" | "must_not" => false,
            "should" => true,
            "min_should" => return Err(NotForm::Levels),
            other => return Err(NotForm::Condition(other.to_owned())),
        };
        if any.is_some_and(|any| any != should) {
            return Err(NotForm::Levels);
        }
        any = Some(should);
        for raw in list(raw)? {
            let read = read(info, raw)?;
            conditions.push(if clause == "must_not" {
                negate(read)?
            } else {
                read
            });
        }
    }
    Ok(FormFilter {
        any: any == Some(true),
        conditions,
    })
}

fn list(raw: &RawValue) -> Result<Vec<&RawValue>, NotForm> {
    match Kind::of(raw) {
        Kind::Null => Ok(Vec::new()),
        Kind::Object => Ok(vec![raw]),
        Kind::Array => serde_json::from_str(raw.get()).map_err(|_| NotForm::Levels),
        _ => Err(NotForm::Levels),
    }
}

fn negate(condition: Condition) -> Result<Condition, NotForm> {
    let op = match condition.op {
        FilterOp::Equals(value) => FilterOp::NotEquals(value),
        FilterOp::OneOf(values) => FilterOp::NoneOf(values),
        FilterOp::Empty => FilterOp::NotEmpty,
        _ => return Err(NotForm::Levels),
    };
    Ok(Condition { op, ..condition })
}

const CLAUSES: [&str; 4] = ["must", "should", "must_not", "min_should"];

fn read(info: &CollectionInfo, raw: &RawValue) -> Result<Condition, NotForm> {
    let entries: Entries<'_> =
        serde_json::from_str(raw.get()).map_err(|_| NotForm::Condition(raw.get().to_owned()))?;
    let names: Vec<&str> = entries.0.iter().map(|(name, _)| name.as_str()).collect();
    if names.iter().any(|name| CLAUSES.contains(name)) {
        return match (names.as_slice(), entries.get("must_not").map(list)) {
            (["must_not"], Some(Ok(inner))) if inner.len() == 1 => negate(read(info, inner[0])?),
            _ => Err(NotForm::Levels),
        };
    }
    if let Some(ids) = entries.get("has_id") {
        only(&names, &["has_id"])?;
        let ids: Vec<&RawValue> =
            serde_json::from_str(ids.get()).map_err(|_| condition_named("has_id"))?;
        return Ok(Condition {
            key: FilterKey::Id,
            op: FilterOp::OneOf(ids.into_iter().map(text_of).collect()),
        });
    }
    if let Some(inner) = entries.get("is_empty") {
        only(&names, &["is_empty"])?;
        let inner: Entries<'_> =
            serde_json::from_str(inner.get()).map_err(|_| condition_named("is_empty"))?;
        let key = key_of(&inner, "is_empty")?;
        only(
            &inner.0.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            &["key"],
        )?;
        return Ok(Condition {
            key: payload(info, &key, ValueKind::Text, false)?,
            op: FilterOp::Empty,
        });
    }
    let Some(_) = entries.get("key") else {
        return Err(condition_named(names.first().copied().unwrap_or("{}")));
    };
    let key = key_of(&entries, "key")?;
    if let Some(found) = entries.get("match") {
        only(&names, &["key", "match"])?;
        return matched(info, &key, found);
    }
    if let Some(found) = entries.get("range") {
        only(&names, &["key", "range"])?;
        return ranged_back(info, &key, found);
    }
    let other = names.iter().find(|name| **name != "key").copied();
    Err(condition_named(other.unwrap_or("key")))
}

fn only(names: &[&str], allowed: &[&str]) -> Result<(), NotForm> {
    match names.iter().find(|name| !allowed.contains(name)) {
        Some(extra) => Err(condition_named(extra)),
        None => Ok(()),
    }
}

fn condition_named(name: &str) -> NotForm {
    NotForm::Condition(name.to_owned())
}

fn key_of(entries: &Entries<'_>, condition: &str) -> Result<String, NotForm> {
    entries
        .get("key")
        .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
        .ok_or_else(|| condition_named(condition))
}

/// The kind the index gives the key, else `found`. A range compares as the index does; a
/// match compares the value written, so only a text index makes it text.
fn payload(
    info: &CollectionInfo,
    key: &str,
    found: ValueKind,
    range: bool,
) -> Result<FilterKey, NotForm> {
    let path = parse_path(key).ok_or_else(|| condition_named(key))?;
    let kind = match (info.index(key).map(|index| &index.kind), range) {
        (Some(IndexKind::Integer), true) => ValueKind::Integer,
        (Some(IndexKind::Float), true) => ValueKind::Float,
        (Some(IndexKind::Datetime), true) => ValueKind::Datetime,
        (Some(IndexKind::Keyword | IndexKind::Text | IndexKind::Uuid), false) => ValueKind::Text,
        _ => found,
    };
    Ok(FilterKey::Payload { path, kind })
}

fn matched(info: &CollectionInfo, key: &str, found: &RawValue) -> Result<Condition, NotForm> {
    let inner: Entries<'_> =
        serde_json::from_str(found.get()).map_err(|_| condition_named("match"))?;
    let [(name, value)] = inner.0.as_slice() else {
        return Err(condition_named("match"));
    };
    let (op, kind) = match name.as_str() {
        "value" => (FilterOp::Equals(text_of(value)), kind_of(value)?),
        "any" => {
            let values: Vec<&RawValue> =
                serde_json::from_str(value.get()).map_err(|_| condition_named("any"))?;
            let kind = values.first().map(|value| kind_of(value)).transpose()?;
            (
                FilterOp::OneOf(values.into_iter().map(text_of).collect()),
                kind.unwrap_or(ValueKind::Text),
            )
        }
        "text" => (FilterOp::Contains(text_of(value)), ValueKind::Text),
        other => return Err(condition_named(other)),
    };
    Ok(Condition {
        key: payload(info, key, kind, false)?,
        op,
    })
}

fn ranged_back(info: &CollectionInfo, key: &str, found: &RawValue) -> Result<Condition, NotForm> {
    let inner: Entries<'_> =
        serde_json::from_str(found.get()).map_err(|_| condition_named("range"))?;
    let mut range = Range::default();
    let mut kind = ValueKind::Float;
    for (name, value) in &inner.0 {
        let end = match name.as_str() {
            "gt" => &mut range.gt,
            "gte" => &mut range.gte,
            "lt" => &mut range.lt,
            "lte" => &mut range.lte,
            other => return Err(condition_named(other)),
        };
        if Kind::of(value) == Kind::Text {
            kind = ValueKind::Datetime;
        }
        *end = Some(text_of(value));
    }
    let key = payload(info, key, kind, true)?;
    let kind = match &key {
        FilterKey::Payload { kind, .. } => *kind,
        FilterKey::Id => kind,
    };
    let op = match range {
        Range {
            gt: None,
            gte: Some(low),
            lt: None,
            lte: Some(high),
        } if low == high && matches!(kind, ValueKind::Float | ValueKind::Datetime) => {
            FilterOp::Equals(low)
        }
        range => FilterOp::Range(range),
    };
    Ok(Condition { key, op })
}

fn kind_of(raw: &RawValue) -> Result<ValueKind, NotForm> {
    Ok(match Kind::of(raw) {
        Kind::Text => ValueKind::Text,
        Kind::Integer => ValueKind::Integer,
        Kind::Float => ValueKind::Float,
        Kind::Bool => ValueKind::Bool,
        Kind::Null | Kind::Array | Kind::Object => {
            return Err(NotForm::Condition(raw.get().to_owned()));
        }
    })
}

/// A value as the form's field shows it: text without its quotes, numbers as written.
fn text_of(raw: &RawValue) -> String {
    serde_json::from_str::<String>(raw.get()).unwrap_or_else(|_| raw.get().trim().to_owned())
}

#[cfg(test)]
mod tests {
    use qd_core::PayloadIndex;

    use super::*;

    fn info() -> CollectionInfo {
        let index = |key: &str, kind| PayloadIndex {
            key: key.into(),
            kind,
            points: None,
        };
        CollectionInfo {
            name: "products".into(),
            points: Some(50_000),
            status: None,
            created: None,
            vectors: Vec::new(),
            indexes: vec![
                index("country", IndexKind::Keyword),
                index("created", IndexKind::Datetime),
                index("price", IndexKind::Float),
                index("qty", IndexKind::Integer),
                index("body", IndexKind::Text),
            ],
            max_limit: None,
            json: "{}".into(),
        }
    }

    fn key(path: &[&str], kind: ValueKind) -> FilterKey {
        FilterKey::Payload {
            path: path.iter().map(|s| s.to_string()).collect(),
            kind,
        }
    }

    fn all(conditions: Vec<Condition>) -> FormFilter {
        FormFilter {
            any: false,
            conditions,
        }
    }

    fn when(key: FilterKey, op: FilterOp) -> Condition {
        Condition { key, op }
    }

    #[test]
    fn a_filter_of_several_kinds_is_what_the_form_writes() {
        let form = all(vec![
            when(
                key(&["country"], ValueKind::Text),
                FilterOp::Equals("VN".into()),
            ),
            when(
                key(&["price"], ValueKind::Float),
                FilterOp::Range(Range {
                    gte: Some("500".into()),
                    ..Range::default()
                }),
            ),
        ]);
        let text = to_json(&form);
        assert_eq!(
            text,
            r#"{"must":[{"key":"country","match":{"value":"VN"}},{"key":"price","range":{"gte":500}}]}"#
        );
        assert_eq!(to_form(&info(), &text).unwrap(), form);
    }

    #[test]
    fn every_operation_goes_there_and_back() {
        let s = |v: &str| v.to_string();
        let text = key(&["country"], ValueKind::Text);
        let qty = key(&["qty"], ValueKind::Integer);
        let price = key(&["price"], ValueKind::Float);
        let created = key(&["created"], ValueKind::Datetime);
        let cases = [
            (
                when(text.clone(), FilterOp::NotEquals(s("VN"))),
                r#"{"must_not":[{"key":"country","match":{"value":"VN"}}]}"#,
            ),
            (
                when(text.clone(), FilterOp::OneOf(vec![s("VN"), s("JP")])),
                r#"{"key":"country","match":{"any":["VN","JP"]}}"#,
            ),
            (
                when(text.clone(), FilterOp::NoneOf(vec![s("VN")])),
                r#"{"must_not":[{"key":"country","match":{"any":["VN"]}}]}"#,
            ),
            (
                when(text.clone(), FilterOp::Contains(s("jasně červená"))),
                r#"{"key":"country","match":{"text":"jasně červená"}}"#,
            ),
            (
                when(text.clone(), FilterOp::Empty),
                r#"{"is_empty":{"key":"country"}}"#,
            ),
            (
                when(text, FilterOp::NotEmpty),
                r#"{"must_not":[{"is_empty":{"key":"country"}}]}"#,
            ),
            (
                when(qty.clone(), FilterOp::Equals(s("5"))),
                r#"{"key":"qty","match":{"value":5}}"#,
            ),
            (
                when(qty, FilterOp::OneOf(vec![s("1"), s("-2")])),
                r#"{"key":"qty","match":{"any":[1,-2]}}"#,
            ),
            (
                when(price.clone(), FilterOp::Equals(s("907.3038322028689"))),
                r#"{"key":"price","range":{"gte":907.3038322028689,"lte":907.3038322028689}}"#,
            ),
            (
                when(
                    price,
                    FilterOp::Range(Range {
                        gt: Some(s("1")),
                        lt: Some(s("2.5")),
                        ..Range::default()
                    }),
                ),
                r#"{"key":"price","range":{"gt":1,"lt":2.5}}"#,
            ),
            (
                when(
                    created.clone(),
                    FilterOp::Range(Range {
                        gte: Some(s("2026-06-01T00:00:00Z")),
                        lte: Some(s("2026-06-30T23:59:00Z")),
                        ..Range::default()
                    }),
                ),
                r#"{"key":"created","range":{"gte":"2026-06-01T00:00:00Z","lte":"2026-06-30T23:59:00Z"}}"#,
            ),
            (
                when(created, FilterOp::Equals(s("2026-06-01T10:30:00+07:00"))),
                r#"{"key":"created","range":{"gte":"2026-06-01T10:30:00+07:00","lte":"2026-06-01T10:30:00+07:00"}}"#,
            ),
            (
                when(
                    FilterKey::Id,
                    FilterOp::OneOf(vec![s("7"), s("5C6F7A1E2B3D4C5E8F90A1B2C3D4E5F6")]),
                ),
                r#"{"has_id":[7,"5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6"]}"#,
            ),
            (
                when(
                    key(&["size", "w"], ValueKind::Integer),
                    FilterOp::Equals(s("20")),
                ),
                r#"{"key":"size.w","match":{"value":20}}"#,
            ),
            (
                when(
                    key(&["día hábil", "a.b"], ValueKind::Bool),
                    FilterOp::Equals(s("true")),
                ),
                r#"{"key":"\"día hábil\".\"a.b\"","match":{"value":true}}"#,
            ),
        ];
        for (condition, expected) in cases {
            let form = all(vec![condition]);
            let text = to_json(&form);
            assert_eq!(text, format!(r#"{{"must":[{expected}]}}"#));
            let mut back = to_form(&info(), &text).unwrap();
            let first = &mut back.conditions[0];
            if first.key == FilterKey::Id
                && let FilterOp::OneOf(ids) = &mut first.op
            {
                ids[1] = s("5C6F7A1E2B3D4C5E8F90A1B2C3D4E5F6");
            }
            assert_eq!(back, form, "{expected}");
        }
    }

    #[test]
    fn dates_are_sent_in_full_and_values_that_do_not_fit_as_text() {
        for (typed, sent) in [
            ("2026-06-01", "2026-06-01T00:00:00Z"),
            ("2026-06-30 23:59", "2026-06-30T23:59:00Z"),
            ("2026-06-30t23:59:10.5z", "2026-06-30T23:59:10.5Z"),
            ("2026-06-01T10:30-05:00", "2026-06-01T10:30:00-05:00"),
        ] {
            assert_eq!(literal(ValueKind::Datetime, typed), string(sent), "{typed}");
        }
        assert_eq!(literal(ValueKind::Datetime, "yesterday"), r#""yesterday""#);
        assert_eq!(literal(ValueKind::Float, "5OO"), r#""5OO""#);
        assert_eq!(literal(ValueKind::Integer, " 12 "), "12");
        let form = all(vec![when(
            key(&["price"], ValueKind::Float),
            FilterOp::OneOf(vec!["1.5".into(), "2".into()]),
        )]);
        assert_eq!(
            to_json(&form),
            r#"{"must":[{"should":[{"key":"price","range":{"gte":1.5,"lte":1.5}},{"key":"price","range":{"gte":2,"lte":2}}]}]}"#
        );
    }

    #[test]
    fn any_of_is_should_and_mixing_levels_is_not_a_form() {
        let text = r#"{"should":[{"key":"qty","range":{"lt":3}},{"is_empty":{"key":"tags"}}]}"#;
        let form = to_form(&info(), text).unwrap();
        assert!(form.any);
        assert_eq!(to_json(&form), text);
        for text in [
            r#"{"must":[{"key":"a","match":{"value":1}}],"should":[{"key":"b","match":{"value":2}}]}"#,
            r#"{"must":[{"should":[{"key":"a","match":{"value":1}}]}]}"#,
            r#"{"must":[{"must_not":[{"key":"a","range":{"lt":1}}]}]}"#,
            r#"{"min_should":{"conditions":[],"min_count":1}}"#,
        ] {
            assert_eq!(to_form(&info(), text), Err(NotForm::Levels), "{text}");
        }
        let both = r#"{"must":[{"key":"qty","match":{"value":1}}],"must_not":[{"key":"country","match":{"value":"VN"}}]}"#;
        let form = to_form(&info(), both).unwrap();
        assert_eq!(form.conditions[1].op, FilterOp::NotEquals("VN".into()));
        assert_eq!(to_form(&info(), "{}").unwrap(), FormFilter::default());
    }

    #[test]
    fn conditions_without_a_field_are_named() {
        for (text, name) in [
            (
                r#"{"must":[{"key":"loc","geo_radius":{"center":{"lon":0,"lat":0},"radius":1}}]}"#,
                "geo_radius",
            ),
            (
                r#"{"must":[{"key":"tags","values_count":{"gt":1}}]}"#,
                "values_count",
            ),
            (
                r#"{"must":[{"key":"tags[]","match":{"value":"a"}}]}"#,
                "tags[]",
            ),
            (
                r#"{"must":[{"key":"a","match":{"except":["x"]}}]}"#,
                "except",
            ),
            (
                r#"{"must":[{"key":"a","match":{"value":1},"mtach":1}]}"#,
                "mtach",
            ),
            (r#"{"must":[{"nested":{"key":"a","filter":{}}}]}"#, "nested"),
            (r#"{"musst":[]}"#, "musst"),
        ] {
            assert_eq!(
                to_form(&info(), text),
                Err(NotForm::Condition(name.into())),
                "{text}"
            );
        }
        assert!(matches!(to_form(&info(), "{"), Err(NotForm::Json(_))));
    }

    #[test]
    fn index_kinds_win_over_the_values_written() {
        let form = to_form(
            &info(),
            r#"{"must":[{"key":"price","range":{"gte":5}},{"key":"qty","range":{"gte":5,"lte":5}}]}"#,
        )
        .unwrap();
        assert_eq!(form.conditions[0].key, key(&["price"], ValueKind::Float));
        assert_eq!(form.conditions[1].key, key(&["qty"], ValueKind::Integer));
        assert!(matches!(form.conditions[1].op, FilterOp::Range(_)));
    }

    #[test]
    fn words_from_1_19_1_or_with_a_text_index() {
        assert_eq!(text_match("1.20.4", &info(), "name"), TextMatch::Words);
        assert_eq!(text_match("1.19.1", &info(), "name"), TextMatch::Words);
        assert_eq!(text_match("1.19.0", &info(), "name"), TextMatch::Letters);
        assert_eq!(text_match("1.10.1", &info(), "name"), TextMatch::Letters);
        assert_eq!(text_match("1.10.1", &info(), "body"), TextMatch::Words);
    }

    #[test]
    fn keys_are_quoted_only_when_needed() {
        let path = |segments: &[&str]| {
            key_path(&segments.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(path(&["country"]), "country");
        assert_eq!(path(&["size", "w"]), "size.w");
        assert_eq!(path(&["a b"]), "\"a b\"");
        assert_eq!(path(&["a.b"]), "\"a.b\"");
        assert_eq!(path(&["día"]), "\"día\"");
        assert_eq!(path(&["x-y"]), "\"x-y\"");
        assert_eq!(
            parse_path("\"a.b\".c"),
            Some(vec!["a.b".into(), "c".into()])
        );
        assert_eq!(parse_path("size.w"), Some(vec!["size".into(), "w".into()]));
        assert_eq!(parse_path("a[0]"), None);
        assert_eq!(parse_path("a..b"), None);
    }
}

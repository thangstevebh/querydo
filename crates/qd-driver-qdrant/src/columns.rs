//! Payload to columns: `id`, `score` for similar points, a column per top-level key of the first
//! page, `other keys` last.

use std::collections::HashMap;

use qd_core::{CollectionInfo, Column, Row, Value};
use serde_json::value::RawValue;

use crate::json::{self, Entries, Kind, string};

/// The most key columns; the rest go into `other keys`.
pub(crate) const MOST_KEYS: usize = 100;
pub(crate) const OTHER_KEYS: &str = "other keys";

/// One point of an answer, before it is a row.
pub(crate) struct RawPoint<'a> {
    pub id: &'a RawValue,
    pub score: Option<&'a RawValue>,
    pub payload: Entries<'a>,
    pub vector: Option<&'a RawValue>,
}

pub(crate) struct Layout {
    pub columns: Vec<Column>,
    /// The payload key of each key column, in column order.
    keys: Vec<String>,
    at: HashMap<String, usize>,
    similar: bool,
    vectors: bool,
}

impl Layout {
    /// From the first page. Keys with an index always have a column, seen or not.
    pub fn new(
        info: &CollectionInfo,
        first: &[RawPoint<'_>],
        similar: bool,
        vectors: bool,
    ) -> Self {
        let mut met: Vec<(String, usize, Vec<Kind>)> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for point in first {
            for (key, raw) in &point.payload.0 {
                let at = *index.entry(key.clone()).or_insert_with(|| {
                    met.push((key.clone(), 0, Vec::new()));
                    met.len() - 1
                });
                met[at].1 += 1;
                let kind = Kind::of(raw);
                if kind != Kind::Null && !met[at].2.contains(&kind) {
                    met[at].2.push(kind);
                }
            }
        }
        let indexed: Vec<&str> = info
            .indexes
            .iter()
            .map(|index| index.key.as_str())
            .filter(|key| !key.contains(['.', '[', '"']))
            .collect();
        for key in &indexed {
            if !index.contains_key(*key) {
                index.insert((*key).to_owned(), met.len());
                met.push(((*key).to_owned(), 0, Vec::new()));
            }
        }
        let room = MOST_KEYS.saturating_sub(indexed.len());
        let mut others: Vec<usize> = (0..met.len())
            .filter(|at| !indexed.contains(&met[*at].0.as_str()))
            .collect();
        others.sort_by(|a, b| met[*b].1.cmp(&met[*a].1).then(a.cmp(b)));
        others.truncate(room);
        let kept: Vec<usize> = (0..met.len())
            .filter(|at| indexed.contains(&met[*at].0.as_str()) || others.contains(at))
            .collect();

        let reserved: &[&str] = if vectors {
            &["id", "score", OTHER_KEYS, "vector"]
        } else {
            &["id", "score", OTHER_KEYS]
        };
        let mut columns = vec![column("id", id_type(first), false)];
        if similar {
            columns.push(column("score", "float", false));
        }
        let mut keys = Vec::with_capacity(kept.len());
        let mut at = HashMap::with_capacity(kept.len());
        for found in kept {
            let (key, _, kinds) = &met[found];
            let name = if reserved.contains(&key.as_str()) {
                format!("payload.{key}")
            } else {
                key.clone()
            };
            let type_name = match info.index(key) {
                Some(index) => format!("{} · index", index.kind.name()),
                None => kinds_name(kinds).to_owned(),
            };
            columns.push(column(&name, &type_name, true));
            at.insert(key.clone(), keys.len());
            keys.push(key.clone());
        }
        columns.push(column(OTHER_KEYS, "json", true));
        if vectors {
            columns.push(column("vector", "json", true));
        }
        Self {
            columns,
            keys,
            at,
            similar,
            vectors,
        }
    }

    pub fn row(&self, point: &RawPoint<'_>) -> Row {
        let mut row = Vec::with_capacity(self.columns.len());
        row.push(id_value(point.id));
        if self.similar {
            row.push(point.score.map_or(Value::Null, json::value));
        }
        let start = row.len();
        row.resize(start + self.keys.len(), Value::Null);
        let mut other = Vec::new();
        for (key, raw) in &point.payload.0 {
            match self.at.get(key) {
                Some(at) => row[start + at] = json::value(raw),
                None => other.push(format!("{}:{}", string(key), raw.get())),
            }
        }
        row.push(if other.is_empty() {
            Value::Null
        } else {
            Value::Json(format!("{{{}}}", other.join(",")))
        });
        if self.vectors {
            row.push(
                point
                    .vector
                    .map_or(Value::Null, |raw| Value::Json(raw.get().to_owned())),
            );
        }
        row
    }
}

fn column(name: &str, type_name: &str, nullable: bool) -> Column {
    Column {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: Some(nullable),
        origin: None,
    }
}

/// Whole numbers and fractions together are numbers of one key: `float`.
fn kinds_name(kinds: &[Kind]) -> &'static str {
    let numbers = kinds.contains(&Kind::Float) && kinds.contains(&Kind::Integer);
    match kinds {
        [] => "null",
        [kind] => kind.name(),
        [_, _] if numbers => "float",
        _ => "mixed",
    }
}

fn id_type(first: &[RawPoint<'_>]) -> &'static str {
    let uuids = first
        .iter()
        .filter(|point| point.id.get().starts_with('"'))
        .count();
    match uuids {
        0 => "integer",
        n if n == first.len() => "uuid",
        _ => "mixed",
    }
}

fn id_value(raw: &RawValue) -> Value {
    match json::value(raw) {
        Value::Int(id) => Value::UInt(id as u64),
        Value::Text(uuid) => Value::Uuid(uuid),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{IndexKind, PayloadIndex};

    use super::*;

    fn info(indexes: &[(&str, IndexKind)]) -> CollectionInfo {
        CollectionInfo {
            name: "products".into(),
            points: None,
            status: None,
            created: None,
            vectors: Vec::new(),
            indexes: indexes
                .iter()
                .map(|(key, kind)| PayloadIndex {
                    key: (*key).into(),
                    kind: kind.clone(),
                    points: None,
                })
                .collect(),
            max_limit: None,
            json: "{}".into(),
        }
    }

    struct Page(Vec<(String, String)>);

    impl Page {
        fn points(&self) -> Vec<RawPoint<'_>> {
            self.0
                .iter()
                .map(|(id, payload)| RawPoint {
                    id: serde_json::from_str(id).unwrap(),
                    score: None,
                    payload: serde_json::from_str(payload).unwrap(),
                    vector: None,
                })
                .collect()
        }
    }

    fn page(points: &[(&str, &str)]) -> Page {
        Page(
            points
                .iter()
                .map(|(id, payload)| ((*id).to_owned(), (*payload).to_owned()))
                .collect(),
        )
    }

    fn names(layout: &Layout) -> Vec<(&str, &str)> {
        layout
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column.type_name.as_str()))
            .collect()
    }

    #[test]
    fn keys_in_the_order_met_then_indexed_keys_not_seen() {
        let page = page(&[
            ("1", r#"{"name":"a","price":3.5,"tags":["new"]}"#),
            (
                "2",
                r#"{"price":2,"name":"b","size":{"w":20},"id":"x7","qty":null}"#,
            ),
            ("3", r#"{"name":5}"#),
        ]);
        let info = info(&[
            ("price", IndexKind::Float),
            ("created", IndexKind::Datetime),
            ("size.w", IndexKind::Integer),
        ]);
        let layout = Layout::new(&info, &page.points(), false, false);
        assert_eq!(
            names(&layout),
            [
                ("id", "integer"),
                ("name", "mixed"),
                ("price", "float · index"),
                ("tags", "array"),
                ("size", "object"),
                ("payload.id", "text"),
                ("qty", "null"),
                ("created", "datetime · index"),
                ("other keys", "json"),
            ]
        );
        let rows: Vec<Row> = page.points().iter().map(|p| layout.row(p)).collect();
        assert_eq!(
            rows[1],
            [
                Value::UInt(2),
                Value::Text("b".into()),
                Value::Int(2),
                Value::Null,
                Value::Json(r#"{"w":20}"#.into()),
                Value::Text("x7".into()),
                Value::Null,
                Value::Null,
                Value::Null,
            ]
        );
    }

    #[test]
    fn keys_after_the_first_page_go_to_other_keys() {
        let first = page(&[("1", r#"{"a":1}"#)]);
        let layout = Layout::new(&info(&[]), &first.points(), false, false);
        let later = page(&[("9", r#"{"z":"x","a":2,"b":[1, 2]}"#)]);
        assert_eq!(
            layout.row(&later.points()[0]),
            [
                Value::UInt(9),
                Value::Int(2),
                Value::Json(r#"{"z":"x","b":[1, 2]}"#.into())
            ]
        );
    }

    #[test]
    fn at_most_100_key_columns_keeping_keys_most_points_have_and_every_index() {
        let mut points = Vec::new();
        for n in 0..150 {
            let mut payload = vec![format!("\"k{n}\":1")];
            if n % 2 == 0 {
                payload.push("\"often\":1".into());
            }
            points.push((n.to_string(), format!("{{{}}}", payload.join(","))));
        }
        let page = Page(points);
        let layout = Layout::new(
            &info(&[("k149", IndexKind::Keyword), ("never", IndexKind::Uuid)]),
            &page.points(),
            false,
            false,
        );
        let names: Vec<&str> = layout.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names.len(), 1 + MOST_KEYS + 1);
        assert_eq!(names[1..4], ["k0", "often", "k1"]);
        assert!(names.contains(&"k149") && names.contains(&"never"));
        assert!(!names.contains(&"k120"));
    }

    #[test]
    fn similar_points_have_a_score_and_uuids_are_uuids() {
        let page = Page(vec![(
            r#""5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6""#.into(),
            r#"{"score":1}"#.into(),
        )]);
        let mut points = page.points();
        let score = RawValue::from_string("0.98765432101".into()).unwrap();
        points[0].score = Some(&score);
        let layout = Layout::new(&info(&[]), &points, true, false);
        assert_eq!(
            names(&layout),
            [
                ("id", "uuid"),
                ("score", "float"),
                ("payload.score", "integer"),
                ("other keys", "json")
            ]
        );
        assert_eq!(
            layout.row(&points[0])[..2],
            [
                Value::Uuid("5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6".into()),
                Value::Float64(0.98765432101)
            ]
        );
    }

    #[test]
    fn vectors_come_last_when_asked() {
        let page = Page(vec![("1".into(), r#"{"vector":"v"}"#.into())]);
        let mut points = page.points();
        let vector = RawValue::from_string("[0.5,0.25]".into()).unwrap();
        points[0].vector = Some(&vector);
        let layout = Layout::new(&info(&[]), &points, false, true);
        assert_eq!(
            names(&layout),
            [
                ("id", "integer"),
                ("payload.vector", "text"),
                ("other keys", "json"),
                ("vector", "json")
            ]
        );
        assert_eq!(layout.row(&points[0])[3], Value::Json("[0.5,0.25]".into()));
    }
}

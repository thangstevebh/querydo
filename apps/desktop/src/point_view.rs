//! What the value panel shows of a point's vectors: each vector with its size and distance, its
//! numbers as the server wrote them up to [`SHOWN`], and Copy with all of them.

use qd_core::{Point, PointVector, VectorInfo, VectorValues};
use rust_i18n::t;

use crate::result::count;

/// Numbers of one vector shown; Copy copies all of them.
pub const SHOWN: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorText {
    pub name: String,
    /// `4 · Cosine`, `2 × 2 · Cosine`, `sparse · 2 values`.
    pub detail: String,
    pub text: String,
    /// Numbers of the whole vector, when [`Self::text`] shows only the first [`SHOWN`].
    pub cut: Option<usize>,
}

fn info_of<'a>(vector: &PointVector, infos: &'a [VectorInfo]) -> Option<&'a VectorInfo> {
    infos.iter().find(|info| info.name == vector.name)
}

fn name_of(vector: &PointVector) -> String {
    vector
        .name
        .clone()
        .unwrap_or_else(|| t!("tree.default").into_owned())
}

/// Each vector, in the order the server wrote them.
pub fn vectors(point: &Point, infos: &[VectorInfo]) -> Vec<VectorText> {
    point
        .vectors
        .iter()
        .map(|vector| {
            let distance = info_of(vector, infos).and_then(|info| info.distance.clone());
            let with_distance = |size: String| match &distance {
                Some(distance) => format!("{size} · {distance}"),
                None => size,
            };
            let (detail, text, numbers) = match &vector.values {
                VectorValues::Dense(values) => (
                    with_distance(count(values.len())),
                    dense(values),
                    values.len(),
                ),
                VectorValues::Multi(rows) => {
                    let size = rows.first().map_or(0, Vec::len);
                    (
                        with_distance(format!("{} × {}", count(rows.len()), count(size))),
                        multi(rows),
                        rows.iter().map(Vec::len).sum(),
                    )
                }
                VectorValues::Sparse { indices, values } => {
                    let detail = match values.len() {
                        1 => t!("point.sparse_one").into_owned(),
                        n => t!("point.sparse", count = count(n)).into_owned(),
                    };
                    (detail, sparse(indices, values), values.len())
                }
            };
            VectorText {
                name: name_of(vector),
                detail,
                text,
                cut: (numbers > SHOWN).then_some(numbers),
            }
        })
        .collect()
}

fn dense(values: &[String]) -> String {
    let shown = &values[..values.len().min(SHOWN)];
    let more = if values.len() > SHOWN { ", …" } else { "" };
    format!("[{}{more}]", shown.join(", "))
}

fn multi(rows: &[Vec<String>]) -> String {
    let mut left = SHOWN;
    let mut lines = Vec::new();
    for row in rows {
        if left == 0 {
            lines.push("…".to_owned());
            break;
        }
        let shown = &row[..row.len().min(left)];
        left -= shown.len();
        let more = if shown.len() < row.len() { ", …" } else { "" };
        lines.push(format!("[{}{more}]", shown.join(", ")));
    }
    format!("[{}]", lines.join(",\n "))
}

fn sparse(indices: &[u32], values: &[String]) -> String {
    let pairs: Vec<String> = indices
        .iter()
        .zip(values)
        .take(SHOWN)
        .map(|(index, value)| format!("{index}: {value}"))
        .collect();
    let more = if values.len() > SHOWN { ", …" } else { "" };
    format!("{}{more}", pairs.join(", "))
}

/// Some vector of the point is measured by Cosine: the server stored it at length 1.
pub fn cosine(point: &Point, infos: &[VectorInfo]) -> bool {
    point.vectors.iter().any(|vector| {
        !matches!(vector.values, VectorValues::Sparse { .. })
            && info_of(vector, infos)
                .and_then(|info| info.distance.as_deref())
                .is_some_and(|distance| distance.eq_ignore_ascii_case("cosine"))
    })
}

/// All the vectors as JSON, as the server writes them: the one vector without a name alone,
/// else an object of them by name.
pub fn copied(point: &Point) -> Option<String> {
    let json = |values: &VectorValues| match values {
        VectorValues::Dense(values) => format!("[{}]", values.join(",")),
        VectorValues::Multi(rows) => {
            let rows: Vec<String> = rows
                .iter()
                .map(|row| format!("[{}]", row.join(",")))
                .collect();
            format!("[{}]", rows.join(","))
        }
        VectorValues::Sparse { indices, values } => {
            let indices: Vec<String> = indices.iter().map(u32::to_string).collect();
            format!(
                r#"{{"indices":[{}],"values":[{}]}}"#,
                indices.join(","),
                values.join(",")
            )
        }
    };
    match point.vectors.as_slice() {
        [] => None,
        [PointVector { name: None, values }] => Some(json(values)),
        vectors => {
            let named: Vec<String> = vectors
                .iter()
                .map(|vector| {
                    let name = serde_json::to_string(&name_of(vector)).unwrap_or_default();
                    format!("{name}:{}", json(&vector.values))
                })
                .collect();
            Some(format!("{{{}}}", named.join(",")))
        }
    }
}

#[cfg(test)]
mod tests {
    use qd_core::PointId;

    use super::*;

    fn numbers(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn info(name: Option<&str>, distance: Option<&str>) -> VectorInfo {
        VectorInfo {
            name: name.map(str::to_owned),
            size: None,
            distance: distance.map(str::to_owned),
            multi: false,
            sparse: distance.is_none(),
        }
    }

    fn point(vectors: Vec<PointVector>) -> Point {
        Point {
            id: PointId::Number(7),
            payload: "{}".into(),
            keys: 0,
            vectors,
        }
    }

    #[test]
    fn each_vector_shows_its_size_and_distance() {
        let point = point(vec![
            PointVector {
                name: Some("colbert".into()),
                values: VectorValues::Multi(vec![
                    numbers(&["0.94868326", "0.31622776"]),
                    numbers(&["0.06651901", "0.99778515"]),
                ]),
            },
            PointVector {
                name: Some("text".into()),
                values: VectorValues::Dense(numbers(&[
                    "0.15075567",
                    "0.75377834",
                    "0.452267",
                    "0.452267",
                ])),
            },
            PointVector {
                name: Some("words".into()),
                values: VectorValues::Sparse {
                    indices: vec![7, 20],
                    values: numbers(&["1.5", "0.5"]),
                },
            },
        ]);
        let infos = [
            info(Some("colbert"), Some("Cosine")),
            info(Some("text"), Some("Cosine")),
            info(Some("words"), None),
        ];
        let shown = vectors(&point, &infos);
        assert_eq!(shown[0].detail, "2 × 2 · Cosine");
        assert_eq!(
            shown[0].text,
            "[[0.94868326, 0.31622776],\n [0.06651901, 0.99778515]]"
        );
        assert_eq!(shown[1].detail, "4 · Cosine");
        assert_eq!(
            shown[1].text,
            "[0.15075567, 0.75377834, 0.452267, 0.452267]"
        );
        assert_eq!(shown[2].detail, "sparse · 2 values");
        assert_eq!(shown[2].text, "7: 1.5, 20: 0.5");
        assert!(shown.iter().all(|vector| vector.cut.is_none()));
        assert!(cosine(&point, &infos));
        assert_eq!(
            copied(&point).unwrap(),
            r#"{"colbert":[[0.94868326,0.31622776],[0.06651901,0.99778515]],"text":[0.15075567,0.75377834,0.452267,0.452267],"words":{"indices":[7,20],"values":[1.5,0.5]}}"#
        );
    }

    #[test]
    fn a_long_vector_shows_its_first_numbers_and_copies_all() {
        let values: Vec<String> = (0..1536).map(|n| n.to_string()).collect();
        let point = point(vec![PointVector {
            name: None,
            values: VectorValues::Dense(values),
        }]);
        let shown = vectors(&point, &[info(None, Some("Dot"))]);
        assert_eq!(shown[0].name, "default");
        assert_eq!(shown[0].detail, "1,536 · Dot");
        assert_eq!(shown[0].cut, Some(1536));
        assert!(shown[0].text.ends_with("254, 255, …]"));
        assert!(!cosine(&point, &[info(None, Some("Dot"))]));
        let all = copied(&point).unwrap();
        assert!(all.starts_with("[0,1,2,") && all.ends_with(",1535]"));
    }

    #[test]
    fn a_long_multivector_stops_inside_a_row() {
        let rows: Vec<Vec<String>> = (0..3)
            .map(|row| (0..100).map(|n| format!("{row}.{n}")).collect())
            .collect();
        let text = multi(&rows);
        assert!(text.contains("[2.0, 2.1,"));
        assert!(text.ends_with("2.55, …]]"));
        let more: Vec<Vec<String>> = (0..4)
            .map(|_| (0..128).map(|n| n.to_string()).collect())
            .collect();
        assert!(multi(&more).ends_with(",\n …]"));
    }

    #[test]
    fn no_vectors_copy_nothing() {
        let point = point(Vec::new());
        assert!(vectors(&point, &[]).is_empty());
        assert_eq!(copied(&point), None);
        assert!(!cosine(&point, &[]));
    }
}

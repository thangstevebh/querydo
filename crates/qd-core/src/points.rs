//! What a vector database holds and what is asked of it, for its driver and the shells. No I/O and
//! no JSON here: the driver writes a [`FormFilter`] in the words of its server, and reads one back
//! when it can.

use std::fmt;
use std::time::Duration;

/// The id of a point: Qdrant takes an unsigned 64-bit number or a UUID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PointId {
    Number(u64),
    /// Lower case with hyphens, as the server writes it.
    Uuid(String),
}

impl PointId {
    /// A number, or a UUID with or without hyphens and in any case.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
            return text.parse().ok().map(Self::Number);
        }
        let hex: String = text.chars().filter(|c| *c != '-').collect();
        let hyphens = text.len() - hex.len();
        let shape = match hyphens {
            0 => true,
            4 => [8, 13, 18, 23]
                .iter()
                .all(|at| text.as_bytes().get(*at) == Some(&b'-')),
            _ => false,
        };
        if !shape || hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let hex = hex.to_ascii_lowercase();
        Some(Self::Uuid(format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )))
    }
}

impl fmt::Display for PointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(f, "{number}"),
            Self::Uuid(uuid) => f.write_str(uuid),
        }
    }
}

/// One collection, from what the server says of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionInfo {
    pub name: String,
    /// The server's own count, which it calls approximate: *About*.
    pub points: Option<u64>,
    /// `green`, or another word of the server while it works on the collection.
    pub status: Option<String>,
    /// RFC 3339, as the server writes it; older servers do not say.
    pub created: Option<String>,
    pub vectors: Vec<VectorInfo>,
    pub indexes: Vec<PayloadIndex>,
    /// The most points one request may ask for, when the collection sets a limit (strict mode).
    pub max_limit: Option<usize>,
    /// The server's answer, word for word.
    pub json: String,
}

impl CollectionInfo {
    pub fn index(&self, key: &str) -> Option<&PayloadIndex> {
        self.indexes.iter().find(|index| index.key == key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorInfo {
    /// `None` for a collection's one vector without a name: *default*.
    pub name: Option<String>,
    /// Dimensions; `None` for a sparse vector.
    pub size: Option<u64>,
    /// As the server names it: `Cosine`, `Euclid`, `Dot`, `Manhattan`.
    pub distance: Option<String>,
    /// Several vectors of `size` per point.
    pub multi: bool,
    pub sparse: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadIndex {
    /// The key as the index names it, `size.w` for a key inside an object.
    pub key: String,
    pub kind: IndexKind,
    /// The points it holds: those with a value it takes at the key.
    pub points: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexKind {
    Keyword,
    Integer,
    Float,
    Bool,
    Geo,
    /// Full text: a text match finds words in any order.
    Text,
    Datetime,
    Uuid,
    /// A kind this querydo does not know, by the server's name.
    Other(String),
}

impl IndexKind {
    pub fn from_name(name: &str) -> Self {
        match name {
            "keyword" => Self::Keyword,
            "integer" => Self::Integer,
            "float" => Self::Float,
            "bool" => Self::Bool,
            "geo" => Self::Geo,
            "text" => Self::Text,
            "datetime" => Self::Datetime,
            "uuid" => Self::Uuid,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Keyword => "keyword",
            Self::Integer => "integer",
            Self::Float => "float",
            Self::Bool => "bool",
            Self::Geo => "geo",
            Self::Text => "text",
            Self::Datetime => "datetime",
            Self::Uuid => "uuid",
            Self::Other(name) => name,
        }
    }

    /// The server sorts by a key only with one of these.
    pub fn sorts(&self) -> bool {
        matches!(self, Self::Integer | Self::Float | Self::Datetime)
    }
}

/// What to read of one collection: a page at a time, through `PointSession::read`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PointQuery {
    pub filter: Option<PointFilter>,
    /// Points without the key are left out by the server.
    pub order: Option<PointOrder>,
    /// The points nearest to one point, best first, instead of the collection's order.
    pub similar: Option<Similar>,
    /// The most points read in all; `None` reads every one, as `select *` does.
    pub limit: Option<u64>,
    /// Vectors are read only when asked.
    pub with_vectors: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointOrder {
    pub key: String,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Similar {
    pub to: PointId,
    /// Which vector of a collection with several; `None` for its one vector.
    pub vector: Option<String>,
    /// How many points (20 by default, 1 to 1,000).
    pub limit: usize,
    /// Every point compared, not the index's approximate search.
    pub exact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PointFilter {
    Form(FormFilter),
    /// The server's own filter, as the user wrote it. Only this part of a request is theirs.
    Json(String),
}

/// The conditions of the filter form: one level, all of them or any.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FormFilter {
    /// Any of the conditions, instead of all of them.
    pub any: bool,
    pub conditions: Vec<Condition>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub key: FilterKey,
    pub op: FilterOp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterKey {
    /// The point's id: only [`FilterOp::OneOf`].
    Id,
    /// A key of the payload, compared as `kind`: `["size", "w"]` inside an object. A key that
    /// holds an array is compared by each of its values.
    Payload { path: Vec<String>, kind: ValueKind },
}

impl FilterKey {
    /// The form's name for the key: its path with dots.
    pub fn name(&self) -> String {
        match self {
            Self::Id => "id".to_owned(),
            Self::Payload { path, .. } => path.join("."),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueKind {
    Text,
    Integer,
    Float,
    /// RFC 3339; a date alone means 00:00 UTC.
    Datetime,
    Bool,
}

/// Each value is text as typed: [`ValueKind::check`] says whether it fits, and the driver
/// writes it in the server's words, digit for digit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterOp {
    Equals(String),
    /// Points without the key too, unlike `<>` of SQL.
    NotEquals(String),
    OneOf(Vec<String>),
    /// Points without the key too.
    NoneOf(Vec<String>),
    /// Words or letters, as [`TextMatch`] says for the key.
    Contains(String),
    /// No key, `null`, or an empty array.
    Empty,
    NotEmpty,
    /// `is greater than` and the like; `is between` takes both ends, included.
    Range(Range),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Range {
    pub gt: Option<String>,
    pub gte: Option<String>,
    pub lt: Option<String>,
    pub lte: Option<String>,
}

/// What [`FilterOp::Contains`] finds on a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextMatch {
    /// Whole words in any order, capitals or not: *contains words*.
    Words,
    /// The same letters with the same capitals: *contains*.
    Letters,
}

/// What a JSON filter has that the form cannot show, or why it is no filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotForm {
    Json(JsonProblem),
    /// Conditions inside conditions, or both `must` and `should`.
    Levels,
    /// A condition the form has no field for, by its name: `geo_radius`, `values_count`.
    Condition(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonProblem {
    /// `column` counts characters from 1 on `line`.
    Syntax {
        message: String,
        line: usize,
        column: usize,
    },
    NotObject,
}

impl fmt::Display for JsonProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax {
                message,
                line,
                column,
            } => write!(
                f,
                "is not valid JSON: {message} at line {line}, character {column}"
            ),
            Self::NotObject => f.write_str("is not a JSON object"),
        }
    }
}

/// One point, opened with its vectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    pub id: PointId,
    /// As the server wrote it.
    pub payload: String,
    /// Keys at the top of the payload.
    pub keys: usize,
    /// In the order the server wrote them.
    pub vectors: Vec<PointVector>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointVector {
    /// `None` for a collection's one vector without a name.
    pub name: Option<String>,
    pub values: VectorValues,
}

/// Each number as the server wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VectorValues {
    Dense(Vec<String>),
    /// Several vectors of one size.
    Multi(Vec<Vec<String>>),
    Sparse {
        indices: Vec<u32>,
        values: Vec<String>,
    },
}

impl ValueKind {
    /// Why `text` is not a value of this kind, as the form says under its field.
    pub fn check(self, text: &str) -> Result<(), &'static str> {
        let (fits, problem) = match self {
            Self::Text => return Ok(()),
            Self::Integer => (text.parse::<i64>().is_ok(), "Not a whole number."),
            Self::Float => (is_number(text), "Not a number."),
            Self::Bool => (matches!(text, "true" | "false"), "Not true or false."),
            Self::Datetime => (is_datetime(text), "Not a date and time."),
        };
        if fits { Ok(()) } else { Err(problem) }
    }
}

/// A JSON number: what the driver writes as it is.
fn is_number(text: &str) -> bool {
    let rest = text.strip_prefix('-').unwrap_or(text);
    let (int, rest) = split_digits(rest);
    if int.is_empty() || (int.len() > 1 && int.starts_with('0')) {
        return false;
    }
    let rest = match rest.strip_prefix('.') {
        Some(fraction) => {
            let (digits, rest) = split_digits(fraction);
            if digits.is_empty() {
                return false;
            }
            rest
        }
        None => rest,
    };
    match rest.strip_prefix(['e', 'E']) {
        Some(exponent) => {
            let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            let (digits, rest) = split_digits(exponent);
            !digits.is_empty() && rest.is_empty()
        }
        None => rest.is_empty(),
    }
}

fn split_digits(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    text.split_at(end)
}

/// `2026-06-01`, or RFC 3339 with `T` or a space: `2026-06-01T10:30:00Z`, `…10:30:00.5+07:00`.
fn is_datetime(text: &str) -> bool {
    let (date, time) = match text.split_once(['T', 't', ' ']) {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let date: Vec<&str> = date.split('-').collect();
    let ranged = |part: &str, len: usize, low: u32, high: u32| {
        part.len() == len
            && part.bytes().all(|b| b.is_ascii_digit())
            && part.parse::<u32>().is_ok_and(|n| (low..=high).contains(&n))
    };
    let date_fits = matches!(date[..], [year, month, day]
        if ranged(year, 4, 0, 9999) && ranged(month, 2, 1, 12) && ranged(day, 2, 1, 31));
    let Some(time) = time else {
        return date_fits;
    };
    let (clock, zone) = match time.find(['Z', 'z', '+', '-']) {
        Some(at) => time.split_at(at),
        None => (time, ""),
    };
    let zone_fits = match zone {
        "" | "Z" | "z" => true,
        offset => matches!(offset[1..].split(':').collect::<Vec<_>>()[..], [hours, minutes]
            if ranged(hours, 2, 0, 23) && ranged(minutes, 2, 0, 59)),
    };
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, "0"));
    let fraction_fits = !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit());
    let clock_fits = match clock.split(':').collect::<Vec<_>>()[..] {
        [hours, minutes] => ranged(hours, 2, 0, 23) && ranged(minutes, 2, 0, 59),
        [hours, minutes, seconds] => {
            ranged(hours, 2, 0, 23) && ranged(minutes, 2, 0, 59) && ranged(seconds, 2, 0, 60)
        }
        _ => false,
    };
    date_fits && clock_fits && fraction_fits && zone_fits
}

/// What the Visualize part of a collection tab asks for: a sample of points, each with its nearest
/// points among the sample.
#[derive(Debug, Clone, PartialEq)]
pub struct MapQuery {
    pub collection: String,
    /// `None`: the collection's one vector without a name.
    pub vector: Option<String>,
    /// 500, 1,000, 2,000 or 5,000 on the map; 100, 300 or 500 on the graph.
    pub points: usize,
    pub filter: Option<PointFilter>,
}

/// The nearest points the server found in a sample, in its offsets form: entry `e` says
/// `ids[columns[e]]` is among the points nearest to `ids[rows[e]]`, with `scores[e]`. A row's
/// entries come together, nearest first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Neighbours {
    pub ids: Vec<PointId>,
    pub rows: Vec<u32>,
    pub columns: Vec<u32>,
    /// As the server gave them, for the user to read.
    pub scores: Vec<f32>,
    /// Scores that grow as points get nearer (Cosine, Dot, sparse, multivector), not distances
    /// (Euclid, Manhattan).
    pub higher_is_nearer: bool,
}

impl Neighbours {
    /// Smaller is nearer, whatever the score means; may be negative.
    pub fn distance(&self, entry: usize) -> f32 {
        let score = self.scores[entry];
        if self.higher_is_nearer { -score } else { score }
    }

    /// Points in id order, so the same points give the same places whatever order the server drew
    /// them in. Each row keeps its entries nearest first.
    pub fn sorted_by_id(self) -> Self {
        let mut order: Vec<usize> = (0..self.ids.len()).collect();
        order.sort_by(|&a, &b| self.ids[a].cmp(&self.ids[b]));
        let mut place = vec![0u32; self.ids.len()];
        for (new, &old) in order.iter().enumerate() {
            place[old] = new as u32;
        }
        let mut entries: Vec<usize> = (0..self.rows.len()).collect();
        entries.sort_by_key(|&e| place[self.rows[e] as usize]);
        Self {
            ids: order.iter().map(|&old| self.ids[old].clone()).collect(),
            rows: entries
                .iter()
                .map(|&e| place[self.rows[e] as usize])
                .collect(),
            columns: entries
                .iter()
                .map(|&e| place[self.columns[e] as usize])
                .collect(),
            scores: entries.iter().map(|&e| self.scores[e]).collect(),
            higher_is_nearer: self.higher_is_nearer,
        }
    }
}

/// Points placed on a plane, with what was read to place them.
#[derive(Debug, Clone, PartialEq)]
pub struct PointMap {
    /// The sample in id order; its ids are the points'.
    pub neighbours: Neighbours,
    /// One per point, in 0..=1 on the longer axis.
    pub places: Vec<[f32; 2]>,
    /// One per point, as the server wrote it; `{}` for a point without one.
    pub payloads: Vec<String>,
    /// Points that pass the filter, counted exactly.
    pub matching: u64,
    /// Points that pass the filter but have no such vector; `None` when the server cannot say.
    pub without_vector: Option<u64>,
    /// Points asked of the server: the query's, or fewer under the collection's limit.
    pub asked: usize,
    pub read: Duration,
    pub placed: Duration,
}

impl PointMap {
    pub fn ids(&self) -> &[PointId] {
        &self.neighbours.ids
    }
}

/// Why points were not placed, found before or between requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapProblem {
    NoVectors,
    /// Fewer than [`MapProblem::LEAST`] points pass the filter, or have the vector.
    TooFew {
        found: u64,
    },
    /// The collection's limit a request leaves room for fewer than [`MapProblem::LEAST`].
    LimitTooLow {
        most: usize,
    },
}

impl MapProblem {
    /// Fewer points are not placed.
    pub const LEAST: usize = 10;
}

impl fmt::Display for MapProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoVectors => f.write_str("the collection has no vectors to place"),
            Self::TooFew { found } => write!(
                f,
                "{found} {} to place; at least {} are needed",
                if *found == 1 { "point" } else { "points" },
                Self::LEAST
            ),
            Self::LimitTooLow { most } => write!(
                f,
                "the collection allows {most} a request, too few to place {} points",
                Self::LEAST
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Neighbours {
        Neighbours {
            ids: vec![
                PointId::Number(30),
                PointId::Number(10),
                PointId::Number(20),
            ],
            rows: vec![0, 0, 1, 1, 2, 2],
            columns: vec![1, 2, 2, 0, 1, 0],
            scores: vec![0.9, 0.5, 0.8, 0.7, 0.6, 0.4],
            higher_is_nearer: true,
        }
    }

    #[test]
    fn neighbours_in_id_order_keep_each_row_nearest_first() {
        let sorted = sample().sorted_by_id();
        assert_eq!(
            sorted.ids,
            vec![
                PointId::Number(10),
                PointId::Number(20),
                PointId::Number(30)
            ]
        );
        assert_eq!(sorted.rows, vec![0, 0, 1, 1, 2, 2]);
        // 10 had 20 (0.8) then 30 (0.7); 20 had 10 (0.6) then 30 (0.4); 30 had 10 then 20.
        assert_eq!(sorted.columns, vec![1, 2, 0, 2, 0, 1]);
        assert_eq!(sorted.scores, vec![0.8, 0.7, 0.6, 0.4, 0.9, 0.5]);
        assert_eq!(sorted.clone().sorted_by_id(), sorted);
    }

    #[test]
    fn distance_turns_a_score_that_grows_round() {
        let mut near = sample();
        assert_eq!(near.distance(0), -0.9);
        near.higher_is_nearer = false;
        assert_eq!(near.distance(0), 0.9);
        assert_eq!(Neighbours::default().sorted_by_id(), Neighbours::default());
    }

    #[test]
    fn map_problems_read_as_sentences() {
        assert_eq!(
            MapProblem::TooFew { found: 1 }.to_string(),
            "1 point to place; at least 10 are needed"
        );
        assert_eq!(
            MapProblem::TooFew { found: 3 }.to_string(),
            "3 points to place; at least 10 are needed"
        );
        assert_eq!(
            MapProblem::LimitTooLow { most: 50 }.to_string(),
            "the collection allows 50 a request, too few to place 10 points"
        );
    }

    #[test]
    fn ids_are_numbers_or_uuids() {
        assert_eq!(PointId::parse("42"), Some(PointId::Number(42)));
        assert_eq!(
            PointId::parse("18446744073709551615"),
            Some(PointId::Number(u64::MAX))
        );
        assert_eq!(PointId::parse("18446744073709551616"), None);
        let uuid = "5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6";
        for text in [
            uuid,
            "5C6F7A1E-2B3D-4C5E-8F90-A1B2C3D4E5F6",
            "5c6f7a1e2b3d4c5e8f90a1b2c3d4e5f6",
            " 5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6 ",
        ] {
            assert_eq!(
                PointId::parse(text),
                Some(PointId::Uuid(uuid.into())),
                "{text}"
            );
        }
        for text in [
            "",
            "-1",
            "1.5",
            "abc",
            "5c6f7a1e-2b3d4c5e-8f90-a1b2c3d4e5f6",
            "5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f",
            "5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5fg",
        ] {
            assert_eq!(PointId::parse(text), None, "{text:?}");
        }
        assert_eq!(PointId::Number(7).to_string(), "7");
        assert_eq!(PointId::Uuid(uuid.into()).to_string(), uuid);
    }

    #[test]
    fn values_are_checked_by_their_kind() {
        for (kind, fits, unfit) in [
            (ValueKind::Text, &["", "VN", "5"][..], &[][..]),
            (
                ValueKind::Integer,
                &["0", "-5", "9223372036854775807"],
                &["5.0", "1e3", "5OO", "", "9223372036854775808"],
            ),
            (
                ValueKind::Float,
                &["0", "-5", "907.3038322028689", "1e-7", "2.5E+10"],
                &["5OO", "", ".5", "5.", "01", "NaN", "inf", "1e", "+1"],
            ),
            (ValueKind::Bool, &["true", "false"], &["True", "1", ""]),
            (
                ValueKind::Datetime,
                &[
                    "2026-06-01",
                    "2026-06-01T00:00:00Z",
                    "2026-06-30 23:59",
                    "2026-06-01T10:30:00.125+07:00",
                    "2026-06-01t10:30:00-05:30",
                ],
                &[
                    "2026-6-1",
                    "2026-13-01",
                    "2026-06-01T25:00",
                    "2026-06-01T10:30:00+7",
                    "yesterday",
                    "",
                ],
            ),
        ] {
            for text in fits {
                assert_eq!(kind.check(text), Ok(()), "{kind:?} {text:?}");
            }
            for text in unfit {
                assert!(kind.check(text).is_err(), "{kind:?} {text:?}");
            }
        }
        assert_eq!(ValueKind::Float.check("5OO"), Err("Not a number."));
        assert_eq!(ValueKind::Integer.check("5.5"), Err("Not a whole number."));
    }

    #[test]
    fn only_number_and_datetime_indexes_sort() {
        for name in [
            "keyword", "integer", "float", "bool", "geo", "text", "datetime", "uuid", "new",
        ] {
            let kind = IndexKind::from_name(name);
            assert_eq!(kind.name(), name);
            assert_eq!(
                kind.sorts(),
                matches!(name, "integer" | "float" | "datetime"),
                "{name}"
            );
        }
    }
}

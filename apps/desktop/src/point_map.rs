//! The map of a collection's Visualize part and its graph: the keys Color by lists, the color of
//! each dot, what of the places the chart shows, and what the legend, Find, a selection and Focus
//! pick out. No GPUI: the chart in `crate::visualize` draws with it.

use std::collections::HashMap;

use qd_core::{Neighbours, PointId};
use qd_store::GraphLabel;
use serde_json::{Map, Value as Json};

/// The choices of Points.
pub const POINTS: [usize; 4] = [500, 1_000, 2_000, 5_000];

/// The choices of Points of a graph: more lines than this tangle.
pub const GRAPH_POINTS: [usize; 3] = [100, 300, 500];

/// The choices of Links each: the first entries of each row of the nearest.
pub const LINKS: [usize; 3] = [3, 5, 10];

/// The radius of the biggest dot of a graph, by Links in.
pub const GRAPH_DOT: f32 = 8.;

/// Values of a key with a color of their own; the others are Other.
pub const COLORED: usize = 8;

/// The radius of a dot, in pixels at any zoom.
pub const DOT: f32 = 3.;

/// A dot under the pointer is one this near, in pixels.
const NEAR: f32 = DOT + 3.;

/// Room left around the places when the map fits its area, in pixels.
const MARGIN: f32 = 12.;

pub const LEAST_ZOOM: f32 = 0.5;
pub const MOST_ZOOM: f32 = 40.;

/// The zooms of `−`, `+` and their keys, times the zoom that fits: from [`LEAST_ZOOM`] to
/// [`MOST_ZOOM`], closer steps where a step shows more.
pub const ZOOMS: [f32; 16] = [
    0.5, 0.67, 0.8, 1., 1.25, 1.5, 2., 3., 4., 6., 8., 12., 16., 24., 32., 40.,
];

/// A lasso takes a corner when the pointer has gone this far, in pixels.
pub const LASSO_STEP: f32 = 3.;

/// The choice of Points nearest to `points`: a workspace written by hand may hold any number.
pub fn points_choice(points: usize) -> usize {
    POINTS
        .into_iter()
        .min_by_key(|choice| choice.abs_diff(points))
        .unwrap_or(POINTS[1])
}

/// The choice of a graph's Points nearest to `points`.
pub fn graph_points_choice(points: usize) -> usize {
    GRAPH_POINTS
        .into_iter()
        .min_by_key(|choice| choice.abs_diff(points))
        .unwrap_or(GRAPH_POINTS[1])
}

/// The choice of Links each nearest to `links`.
pub fn links_choice(links: usize) -> usize {
    LINKS
        .into_iter()
        .min_by_key(|choice| choice.abs_diff(links))
        .unwrap_or(LINKS[1])
}

/// Each payload as an object; one that is no object is empty.
pub fn parse(payloads: &[String]) -> Vec<Map<String, Json>> {
    payloads
        .iter()
        .map(|payload| match serde_json::from_str(payload) {
            Ok(Json::Object(object)) => object,
            _ => Map::new(),
        })
        .collect()
}

/// The keys at the top of the payloads whose values are text, numbers or true and false, by name: a
/// key that holds an array or an object somewhere has no one color.
pub fn keys(payloads: &[Map<String, Json>]) -> Vec<String> {
    let mut found: HashMap<&str, bool> = HashMap::new();
    for payload in payloads {
        for (key, value) in payload {
            let plain = matches!(
                value,
                Json::String(_) | Json::Number(_) | Json::Bool(_) | Json::Null
            );
            let one = found.entry(key).or_insert(true);
            *one &= plain;
        }
    }
    let mut keys: Vec<String> = found
        .into_iter()
        .filter(|(_, plain)| *plain)
        .map(|(key, _)| key.to_owned())
        .collect();
    keys.sort();
    keys
}

/// The color of a dot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ink {
    /// No Color by.
    One,
    /// The value at this place of [`Legend::Values`].
    Value(u8),
    Other,
    /// The point has no such key, or `null`.
    Missing,
    /// From the least number of the key at 0 to the most at 1.
    Number(f32),
}

/// A group of the legend a click can single out: a value, Other, or the points without the key. The
/// gradient of a number has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Value(u8),
    Other,
    Missing,
}

impl Group {
    pub fn holds(self, ink: Ink) -> bool {
        match (self, ink) {
            (Self::Value(at), Ink::Value(of)) => at == of,
            (Self::Other, Ink::Other) | (Self::Missing, Ink::Missing) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Legend {
    One,
    /// The values with a color, most points first (points added to a graph keep the order),
    /// then those gathered in Other.
    Values {
        values: Vec<(String, usize)>,
        other: usize,
        missing: usize,
    },
    Numbers {
        least: f64,
        most: f64,
        missing: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Coloring {
    pub legend: Legend,
    /// One per point.
    pub inks: Vec<Ink>,
}

/// The dots colored by `key`: by number when every value is one, else by value.
pub fn coloring(payloads: &[Map<String, Json>], key: Option<&str>) -> Coloring {
    let Some(key) = key else {
        return Coloring {
            legend: Legend::One,
            inks: vec![Ink::One; payloads.len()],
        };
    };
    let values: Vec<Option<&Json>> = payloads
        .iter()
        .map(|payload| payload.get(key).filter(|value| !value.is_null()))
        .collect();
    let missing = values.iter().filter(|value| value.is_none()).count();
    let numbers: Option<Vec<Option<f64>>> = values
        .iter()
        .map(|value| match value {
            None => Some(None),
            Some(value) => value.as_f64().map(Some),
        })
        .collect();
    match numbers {
        Some(numbers) if missing < values.len() => by_number(&numbers, missing),
        _ => by_value(&values, missing),
    }
}

/// The coloring of `payloads` whose first points `before` colored, so that points added to a graph
/// repaint none shown: a value keeps its color and its place in the legend, a new one takes a color
/// still free or goes to Other; numbers keep the ends of the gradient, a new one past an end taking
/// its color.
pub fn coloring_kept(
    payloads: &[Map<String, Json>],
    key: Option<&str>,
    before: &Coloring,
) -> Coloring {
    let Some(key) = key else {
        return coloring(payloads, None);
    };
    let values: Vec<Option<&Json>> = payloads
        .iter()
        .map(|payload| payload.get(key).filter(|value| !value.is_null()))
        .collect();
    let missing = values.iter().filter(|value| value.is_none()).count();
    match &before.legend {
        Legend::Values { values: kept, .. } if !kept.is_empty() => {
            by_value_after(&values, missing, kept)
        }
        Legend::Numbers { least, most, .. } if values.iter().flatten().all(|v| v.is_number()) => {
            let (least, most) = (*least, *most);
            let span = most - least;
            let inks = values
                .iter()
                .map(|value| match value.and_then(|value| value.as_f64()) {
                    None => Ink::Missing,
                    Some(_) if span <= 0. => Ink::Number(0.),
                    Some(n) => Ink::Number(((n - least) / span).clamp(0., 1.) as f32),
                })
                .collect();
            Coloring {
                legend: Legend::Numbers {
                    least,
                    most,
                    missing,
                },
                inks,
            }
        }
        _ => coloring(payloads, Some(key)),
    }
}

fn by_number(numbers: &[Option<f64>], missing: usize) -> Coloring {
    let (least, most) = numbers
        .iter()
        .flatten()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(least, most), n| {
            (least.min(*n), most.max(*n))
        });
    let span = most - least;
    let inks = numbers
        .iter()
        .map(|number| match number {
            None => Ink::Missing,
            Some(_) if span <= 0. => Ink::Number(0.),
            Some(n) => Ink::Number(((n - least) / span) as f32),
        })
        .collect();
    Coloring {
        legend: Legend::Numbers {
            least,
            most,
            missing,
        },
        inks,
    }
}

fn by_value(values: &[Option<&Json>], missing: usize) -> Coloring {
    by_value_after(values, missing, &[])
}

/// The values of `kept` keep their colors, in their order; the others by count take the colors
/// left.
fn by_value_after(values: &[Option<&Json>], missing: usize, kept: &[(String, usize)]) -> Coloring {
    let texts: Vec<Option<String>> = values.iter().map(|value| value.map(text)).collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for text in texts.iter().flatten() {
        *counts.entry(text).or_default() += 1;
    }
    let mut ranked: Vec<(&str, usize)> = counts.iter().map(|(text, n)| (*text, *n)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let free = COLORED.saturating_sub(kept.len());
    let fresh: Vec<&str> = ranked
        .iter()
        .map(|(text, _)| *text)
        .filter(|text| !kept.iter().any(|(value, _)| value == text))
        .take(free)
        .collect();
    let colored: Vec<(String, usize)> = kept
        .iter()
        .map(|(value, _)| value.as_str())
        .chain(fresh)
        .map(|text| (text.to_owned(), counts.get(text).copied().unwrap_or(0)))
        .collect();
    let other = texts.iter().flatten().count() - colored.iter().map(|(_, n)| n).sum::<usize>();
    let inks = texts
        .iter()
        .map(|text| match text {
            None => Ink::Missing,
            Some(text) => colored
                .iter()
                .position(|(value, _)| value == text)
                .map_or(Ink::Other, |at| Ink::Value(at as u8)),
        })
        .collect();
    Coloring {
        legend: Legend::Values {
            values: colored,
            other,
            missing,
        },
        inks,
    }
}

/// A value as the legend shows it: text without its quotes.
fn text(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Pixels from the corner of the chart's area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct At {
    pub x: f32,
    pub y: f32,
}

/// What of the places the chart shows: the place at its middle, and the zoom, 1 when the
/// places fit its area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapView {
    pub zoom: f32,
    pub middle: [f32; 2],
}

impl MapView {
    /// Every place in sight, the longer side of their extent across the area.
    pub fn fit(places: &[[f32; 2]]) -> Self {
        let (mut from, mut to) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        for place in places {
            for axis in 0..2 {
                from[axis] = from[axis].min(place[axis]);
                to[axis] = to[axis].max(place[axis]);
            }
        }
        if from[0] > to[0] {
            return Self {
                zoom: 1.,
                middle: [0.5, 0.5],
            };
        }
        let longer = (to[0] - from[0]).max(to[1] - from[1]);
        Self {
            zoom: if longer > 0. { 1. / longer } else { 1. },
            middle: [(from[0] + to[0]) / 2., (from[1] + to[1]) / 2.],
        }
    }

    /// Pixels a unit of the places takes.
    fn scale(self, room: At) -> f32 {
        (room.x.min(room.y) - 2. * MARGIN).max(1.) * self.zoom
    }

    pub fn to_screen(self, place: [f32; 2], room: At) -> At {
        let scale = self.scale(room);
        At {
            x: room.x / 2. + (place[0] - self.middle[0]) * scale,
            y: room.y / 2. + (place[1] - self.middle[1]) * scale,
        }
    }

    pub fn to_place(self, at: At, room: At) -> [f32; 2] {
        let scale = self.scale(room);
        [
            self.middle[0] + (at.x - room.x / 2.) / scale,
            self.middle[1] + (at.y - room.y / 2.) / scale,
        ]
    }

    /// Another zoom, the place under `at` staying where it is, within `fit`'s zoom times
    /// [`LEAST_ZOOM`] to [`MOST_ZOOM`].
    pub fn zoomed(self, factor: f32, at: At, room: At, fit: MapView) -> Self {
        let zoom = (self.zoom * factor).clamp(fit.zoom * LEAST_ZOOM, fit.zoom * MOST_ZOOM);
        let under = self.to_place(at, room);
        let next = Self { zoom, ..self };
        let scale = next.scale(room);
        Self {
            zoom,
            middle: [
                under[0] - (at.x - room.x / 2.) / scale,
                under[1] - (at.y - room.y / 2.) / scale,
            ],
        }
    }

    /// Moved by `dx`, `dy` pixels, as a scroll or a drag moves the content.
    pub fn moved(self, dx: f32, dy: f32, room: At) -> Self {
        let scale = self.scale(room);
        Self {
            middle: [self.middle[0] - dx / scale, self.middle[1] - dy / scale],
            ..self
        }
    }

    /// The zoom as a share of the one that fits, in percent.
    pub fn percent(self, fit: MapView) -> u32 {
        (self.zoom / fit.zoom * 100.).round() as u32
    }

    /// The next of [`ZOOMS`] closer or farther, around the middle of the area; a zoom from the
    /// wheel between two goes to the next one.
    pub fn stepped(self, closer: bool, fit: MapView) -> Self {
        const NEAR: f32 = 0.005;
        let now = self.zoom / fit.zoom;
        let next = if closer {
            ZOOMS.iter().find(|zoom| **zoom > now + NEAR)
        } else {
            ZOOMS.iter().rev().find(|zoom| **zoom < now - NEAR)
        };
        match next {
            Some(next) => Self {
                zoom: fit.zoom * next,
                ..self
            },
            None => self,
        }
    }

    /// Moved just enough that `place` is in the area, with room for its ring; as it is when the
    /// place is in sight.
    pub fn showing(self, place: [f32; 2], room: At) -> Self {
        let at = self.to_screen(place, room);
        let keep = MARGIN.min(room.x / 2.).min(room.y / 2.);
        let dx = at.x.clamp(keep, room.x - keep) - at.x;
        let dy = at.y.clamp(keep, room.y - keep) - at.y;
        self.moved(dx, dy, room)
    }

    /// The dot nearest to `at`, if one is near enough; the one drawn last of two as near.
    pub fn dot_at(self, places: &[[f32; 2]], at: At, room: At) -> Option<usize> {
        self.sized_dot_at(places, at, room, |_| Some(DOT))
    }

    /// As [`MapView::dot_at`] with dots of their own `radius`; `None` for a dot not shown.
    pub fn sized_dot_at(
        self,
        places: &[[f32; 2]],
        at: At,
        room: At,
        radius: impl Fn(usize) -> Option<f32>,
    ) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (ix, place) in places.iter().enumerate() {
            let Some(radius) = radius(ix) else {
                continue;
            };
            let reach = NEAR.max(radius + 3.);
            let dot = self.to_screen(*place, room);
            let far = (dot.x - at.x).powi(2) + (dot.y - at.y).powi(2);
            if far <= reach * reach && best.is_none_or(|(_, nearest)| far <= nearest) {
                best = Some((ix, far));
            }
        }
        best.map(|(ix, _)| ix)
    }
}

/// The points of row `ix` of `neighbours`, nearest first, without the point itself. Its rows are
/// sorted, as [`Neighbours::sorted_by_id`] leaves them.
pub fn nearest(neighbours: &Neighbours, ix: usize) -> Vec<usize> {
    let row = ix as u32;
    let from = neighbours.rows.partition_point(|at| *at < row);
    let to = neighbours.rows.partition_point(|at| *at <= row);
    neighbours.columns[from..to]
        .iter()
        .map(|column| *column as usize)
        .filter(|column| *column != ix && *column < neighbours.ids.len())
        .collect()
}

/// The first `links` entries of row `ix`, as a graph takes them, with the score the server gave
/// each; the point itself is left out but takes its place.
pub fn nearest_scored(neighbours: &Neighbours, ix: usize, links: usize) -> Vec<(usize, f32)> {
    let row = ix as u32;
    let from = neighbours.rows.partition_point(|at| *at < row);
    let to = neighbours.rows.partition_point(|at| *at <= row);
    (from..to)
        .take(links)
        .filter_map(|entry| {
            let column = neighbours.columns[entry] as usize;
            (column != ix && column < neighbours.ids.len())
                .then(|| (column, neighbours.scores[entry]))
        })
        .collect()
}

/// The radius of a dot of a graph by Links in: from [`DOT`] for none to [`GRAPH_DOT`] for the most,
/// by the square root, so the area grows with it.
pub fn graph_radius(links_in: u32, most: u32) -> f32 {
    if most == 0 {
        return DOT;
    }
    let share = (links_in.min(most) as f32 / most as f32).sqrt();
    DOT + (GRAPH_DOT - DOT) * share
}

/// The dots at most `steps` lines from `from` along `lines` (Focus).
pub fn reach(n: usize, lines: &[(u32, u32)], from: usize, steps: usize) -> Vec<bool> {
    let mut next: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(a, b) in lines {
        let (a, b) = (a as usize, b as usize);
        if a < n && b < n {
            next[a].push(b);
            next[b].push(a);
        }
    }
    let mut reached = vec![false; n];
    if from >= n {
        return reached;
    }
    reached[from] = true;
    let mut edge = vec![from];
    for _ in 0..steps {
        let mut out = Vec::new();
        for at in edge {
            for &to in &next[at] {
                if !reached[to] {
                    reached[to] = true;
                    out.push(to);
                }
            }
        }
        edge = out;
    }
    reached
}

/// The parts of the dots `shown`, each linked inside by `lines` ("293 links · 7 parts").
pub fn parts(shown: &[bool], lines: &[(u32, u32)]) -> usize {
    fn root(up: &mut [usize], mut at: usize) -> usize {
        while up[at] != at {
            up[at] = up[up[at]];
            at = up[at];
        }
        at
    }
    let mut up: Vec<usize> = (0..shown.len()).collect();
    let mut parts = shown.iter().filter(|shown| **shown).count();
    for &(a, b) in lines {
        let (a, b) = (a as usize, b as usize);
        if a >= shown.len() || b >= shown.len() || !shown[a] || !shown[b] {
            continue;
        }
        let (a, b) = (root(&mut up, a), root(&mut up, b));
        if a != b {
            up[a] = b;
            parts -= 1;
        }
    }
    parts
}

/// The group of the legend a dot is in; none for one color or a number.
pub fn group_of(ink: Ink) -> Option<Group> {
    match ink {
        Ink::Value(at) => Some(Group::Value(at)),
        Ink::Other => Some(Group::Other),
        Ink::Missing => Some(Group::Missing),
        Ink::One | Ink::Number(_) => None,
    }
}

/// The dots of a graph with a label: the one most others name as near in each group (the first of
/// two as many), of those shown.
pub fn labelled(inks: &[Ink], links_in: &[u32], shown: &[bool]) -> Vec<usize> {
    let mut best: Vec<(Option<Group>, usize)> = Vec::new();
    for (ix, ink) in inks.iter().enumerate() {
        if !shown.get(ix).copied().unwrap_or(true) {
            continue;
        }
        let group = group_of(*ink);
        let links = |ix: usize| links_in.get(ix).copied().unwrap_or(0);
        match best.iter_mut().find(|(known, _)| *known == group) {
            Some((_, at)) if links(ix) > links(*at) => *at = ix,
            Some(_) => {}
            None => best.push((group, ix)),
        }
    }
    best.into_iter().map(|(_, ix)| ix).collect()
}

/// What the label of a dot says: its id, a value of its payload, or nothing.
pub fn label_text(label: &GraphLabel, id: &PointId, payload: &Map<String, Json>) -> Option<String> {
    match label {
        GraphLabel::Id => Some(id.to_string()),
        GraphLabel::None => None,
        GraphLabel::Key(key) => payload.get(key).filter(|value| !value.is_null()).map(text),
    }
}

/// Where a point of a graph stands among the groups: its own group, and those of the points it has
/// lines to that are not its own, most lines first. None without a group.
pub fn standing(ix: usize, linked: &[usize], inks: &[Ink]) -> Option<(Group, Vec<Group>)> {
    let own = group_of(*inks.get(ix)?)?;
    let mut others: Vec<(Group, usize)> = Vec::new();
    for at in linked {
        let Some(group) = inks.get(*at).copied().and_then(group_of) else {
            continue;
        };
        if group == own {
            continue;
        }
        match others.iter_mut().find(|(known, _)| *known == group) {
            Some((_, lines)) => *lines += 1,
            None => others.push((group, 1)),
        }
    }
    others.sort_by_key(|other| std::cmp::Reverse(other.1));
    Some((own, others.into_iter().map(|(group, _)| group).collect()))
}

/// What Find looks in, lower case: the id, then each text and number of the payload, at any depth,
/// a line each. Keys, `true`, `false` and `null` are not looked in.
pub fn haystack(id: &PointId, payload: &Map<String, Json>) -> String {
    fn values(value: &Json, out: &mut String) {
        match value {
            Json::String(text) => {
                out.push('\n');
                out.push_str(&text.to_lowercase());
            }
            Json::Number(number) => {
                out.push('\n');
                out.push_str(&number.to_string());
            }
            Json::Array(items) => items.iter().for_each(|item| values(item, out)),
            Json::Object(entries) => entries.values().for_each(|item| values(item, out)),
            Json::Bool(_) | Json::Null => {}
        }
    }
    let mut out = id.to_string().to_lowercase();
    payload.values().for_each(|value| values(value, &mut out));
    out
}

/// The points whose id or values hold `query`, in any case; none for an empty query. A query
/// holds no line break: one value is found within itself.
pub fn found(haystacks: &[String], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() || query.contains('\n') {
        return Vec::new();
    }
    haystacks
        .iter()
        .enumerate()
        .filter(|(_, haystack)| haystack.split('\n').any(|part| part.contains(&query)))
        .map(|(ix, _)| ix)
        .collect()
}

/// Whether `at` is inside the lasso `corners`, a closed path drawn freely: the even-odd rule,
/// so a path that crosses itself leaves out what it goes round twice.
pub fn inside(corners: &[At], at: At) -> bool {
    if corners.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut last = corners[corners.len() - 1];
    for &corner in corners {
        if (corner.y > at.y) != (last.y > at.y) {
            let cross = corner.x + (at.y - corner.y) * (last.x - corner.x) / (last.y - corner.y);
            if at.x < cross {
                inside = !inside;
            }
        }
        last = corner;
    }
    inside
}

/// The ids as Copy IDs writes them: a comma between two.
pub fn ids_text(ids: &[PointId]) -> String {
    let texts: Vec<String> = ids.iter().map(PointId::to_string).collect();
    texts.join(", ")
}

/// The filter Filter puts in the strip: only `ids`, within the filter the strip had, in the
/// server's words. A filter of `must` alone takes the condition at its end; another, or text that
/// is no JSON, goes in `must` with it, so nothing written is lost.
pub fn has_id_filter(filter: Option<&str>, ids: &[PointId]) -> String {
    let listed: Vec<Json> = ids
        .iter()
        .map(|id| match id {
            PointId::Number(number) => Json::from(*number),
            PointId::Uuid(uuid) => Json::from(uuid.as_str()),
        })
        .collect();
    let condition = serde_json::json!({ "has_id": listed });
    let filter = filter.map(str::trim).filter(|filter| !filter.is_empty());
    let Some(filter) = filter else {
        return serde_json::json!({ "must": [condition] }).to_string();
    };
    // The text keeps its own order and spaces: only the condition goes in.
    if let Ok(Json::Object(entries)) = serde_json::from_str::<Json>(filter)
        && entries.len() == 1
        && let Some(Json::Array(must)) = entries.get("must")
        && let Some(end) = filter.rfind(']')
    {
        let comma = if must.is_empty() { "" } else { "," };
        return format!("{}{comma}{condition}{}", &filter[..end], &filter[end..]);
    }
    format!("{{\"must\":[{filter},{condition}]}}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn payloads(values: &[Json]) -> Vec<Map<String, Json>> {
        values
            .iter()
            .map(|value| value.as_object().cloned().unwrap_or_default())
            .collect()
    }

    #[test]
    fn a_number_of_points_from_a_file_becomes_the_nearest_choice() {
        assert_eq!(points_choice(1_000), 1_000);
        assert_eq!(points_choice(0), 500);
        assert_eq!(points_choice(1_400), 1_000);
        assert_eq!(points_choice(1_600), 2_000);
        assert_eq!(points_choice(usize::MAX), 5_000);
    }

    #[test]
    fn a_payload_that_is_no_object_reads_as_empty() {
        let read = parse(&[
            r#"{"a": 1}"#.into(),
            "[1, 2]".into(),
            "not json".into(),
            "{}".into(),
        ]);
        assert_eq!(read.len(), 4);
        assert_eq!(read[0]["a"], json!(1));
        assert!(read[1..].iter().all(Map::is_empty));
    }

    #[test]
    fn color_by_lists_keys_of_plain_values_only() {
        let read = payloads(&[
            json!({"topic": "Áo", "price": 3.5, "tags": ["a"], "ok": true, "size": {"w": 1}}),
            json!({"topic": "Giày", "price": null, "mixed": 1}),
            json!({"mixed": [1], "none": null}),
        ]);
        assert_eq!(keys(&read), ["none", "ok", "price", "topic"]);
        assert!(keys(&[]).is_empty());
    }

    #[test]
    fn text_values_get_eight_colors_by_count_and_the_rest_are_other() {
        let mut values = Vec::new();
        for (value, count) in [
            ("a", 9),
            ("b", 8),
            ("c", 7),
            ("d", 6),
            ("e", 5),
            ("f", 4),
            ("g", 3),
            ("h", 2),
            ("i", 2),
            ("j", 1),
        ] {
            values.extend(std::iter::repeat_n(json!({ "k": value }), count));
        }
        values.push(json!({}));
        values.push(json!({ "k": null }));
        let read = payloads(&values);
        let coloring = coloring(&read, Some("k"));
        let Legend::Values {
            values: colored,
            other,
            missing,
        } = &coloring.legend
        else {
            panic!("{:?}", coloring.legend);
        };
        let names: Vec<&str> = colored.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            ["a", "b", "c", "d", "e", "f", "g", "h"],
            "a tie goes by text"
        );
        assert_eq!(colored[0].1, 9);
        assert_eq!((*other, *missing), (3, 2));
        assert_eq!(coloring.inks[0], Ink::Value(0));
        assert_eq!(coloring.inks[9], Ink::Value(1));
        let i = values.len() - 5;
        assert_eq!(coloring.inks[i], Ink::Other, "i ties h, h comes first");
        assert_eq!(coloring.inks[values.len() - 1], Ink::Missing);
        assert_eq!(coloring.inks.len(), values.len());
    }

    #[test]
    fn points_added_keep_the_colors_of_the_values_shown() {
        let before: Vec<Json> = ["a", "a", "a", "b", "b"]
            .iter()
            .map(|value| json!({ "k": value }))
            .collect();
        let shown = coloring(&payloads(&before), Some("k"));
        let mut after = before.clone();
        after.extend([
            json!({"k": "b"}),
            json!({"k": "b"}),
            json!({"k": "c"}),
            json!({}),
        ]);
        let kept = coloring_kept(&payloads(&after), Some("k"), &shown);
        assert_eq!(
            &kept.inks[..5],
            shown.inks.as_slice(),
            "nothing shown repaints"
        );
        assert_eq!(
            kept.legend,
            Legend::Values {
                values: vec![("a".into(), 3), ("b".into(), 4), ("c".into(), 1)],
                other: 0,
                missing: 1
            },
            "b has the most now and keeps its place; c takes a color left"
        );
        assert_eq!(kept.inks[7], Ink::Value(2));
        assert_eq!(kept.inks[8], Ink::Missing);
        assert_eq!(
            coloring(&payloads(&after), Some("k")).inks[0],
            Ink::Value(1),
            "a coloring afresh would swap a and b"
        );
    }

    #[test]
    fn with_every_color_taken_a_new_value_goes_to_other() {
        let mut before = Vec::new();
        for (value, count) in [("a", 9), ("b", 8), ("c", 7), ("d", 6)] {
            before.extend(std::iter::repeat_n(json!({ "k": value }), count));
        }
        for value in ["e", "f", "g", "h", "i"] {
            before.extend(std::iter::repeat_n(json!({ "k": value }), 2));
        }
        let shown = coloring(&payloads(&before), Some("k"));
        let Legend::Values { other, .. } = &shown.legend else {
            panic!("{:?}", shown.legend);
        };
        assert_eq!(*other, 2, "i");
        let mut after = before.clone();
        after.extend(std::iter::repeat_n(json!({"k": "z"}), 20));
        after.extend(std::iter::repeat_n(json!({"k": "i"}), 20));
        let kept = coloring_kept(&payloads(&after), Some("k"), &shown);
        assert_eq!(&kept.inks[..before.len()], shown.inks.as_slice());
        let Legend::Values { values, other, .. } = &kept.legend else {
            panic!("{:?}", kept.legend);
        };
        let names: Vec<&str> = values.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c", "d", "e", "f", "g", "h"]);
        assert_eq!(*other, 42, "z and i, however many");
        assert!(
            kept.inks[before.len()..]
                .iter()
                .all(|ink| *ink == Ink::Other)
        );
    }

    #[test]
    fn points_added_keep_the_ends_of_a_gradient() {
        let before = [json!({"n": 10}), json!({"n": 20}), json!({"n": 15})];
        let shown = coloring(&payloads(&before), Some("n"));
        let mut after = before.to_vec();
        after.extend([json!({"n": 0}), json!({"n": 30}), json!({"n": null})]);
        let kept = coloring_kept(&payloads(&after), Some("n"), &shown);
        assert_eq!(&kept.inks[..3], shown.inks.as_slice());
        assert_eq!(
            kept.legend,
            Legend::Numbers {
                least: 10.,
                most: 20.,
                missing: 1
            }
        );
        assert_eq!(
            &kept.inks[3..],
            [Ink::Number(0.), Ink::Number(1.), Ink::Missing]
        );

        after.push(json!({"n": "ten"}));
        let mixed = coloring_kept(&payloads(&after), Some("n"), &shown);
        assert!(
            matches!(mixed.legend, Legend::Values { .. }),
            "a text among the numbers colors by value, as afresh"
        );
        assert_eq!(
            coloring_kept(&payloads(&after), None, &shown).legend,
            Legend::One
        );
    }

    #[test]
    fn numbers_take_the_gradient_from_the_least_to_the_most() {
        let read = payloads(&[
            json!({"price": 10}),
            json!({"price": 1000}),
            json!({"price": 505}),
            json!({}),
            json!({"price": -0.0}),
        ]);
        let coloring = coloring(&read, Some("price"));
        assert_eq!(
            coloring.legend,
            Legend::Numbers {
                least: -0.0,
                most: 1000.,
                missing: 1
            }
        );
        assert_eq!(coloring.inks[1], Ink::Number(1.));
        assert_eq!(coloring.inks[3], Ink::Missing);
        assert_eq!(coloring.inks[4], Ink::Number(0.));
        let Ink::Number(middle) = coloring.inks[2] else {
            panic!();
        };
        assert!((middle - 0.505).abs() < 1e-6);
    }

    #[test]
    fn one_number_everywhere_and_numbers_mixed_with_text() {
        let same = payloads(&[json!({"n": 7}), json!({"n": 7})]);
        assert_eq!(coloring(&same, Some("n")).inks, [Ink::Number(0.); 2]);
        let mixed = payloads(&[json!({"n": 7}), json!({"n": "7"}), json!({"n": true})]);
        let coloring = coloring(&mixed, Some("n"));
        let Legend::Values { values, .. } = coloring.legend else {
            panic!();
        };
        assert_eq!(values, [("7".into(), 2), ("true".into(), 1)]);
    }

    #[test]
    fn no_key_and_a_key_no_point_has() {
        let read = payloads(&[json!({"a": 1}), json!({})]);
        let none = coloring(&read, None);
        assert_eq!(none.legend, Legend::One);
        assert_eq!(none.inks, [Ink::One, Ink::One]);
        let absent = coloring(&read, Some("b"));
        assert_eq!(
            absent.legend,
            Legend::Values {
                values: vec![],
                other: 0,
                missing: 2
            }
        );
        assert_eq!(absent.inks, [Ink::Missing, Ink::Missing]);
    }

    const ROOM: At = At { x: 424., y: 224. };

    fn near(a: At, b: At) -> bool {
        (a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3
    }

    #[test]
    fn fit_puts_the_middle_of_the_places_in_the_middle_of_the_area() {
        let places = [[0., 0.2], [1., 0.6], [0.5, 0.4]];
        let view = MapView::fit(&places);
        assert_eq!(view.middle, [0.5, 0.4]);
        assert_eq!(view.zoom, 1.);
        let middle = view.to_screen([0.5, 0.4], ROOM);
        assert!(near(middle, At { x: 212., y: 112. }));
        let right = view.to_screen([1., 0.4], ROOM);
        assert!(near(right, At { x: 312., y: 112. }), "{right:?}");
        let small = MapView::fit(&[[0.4, 0.4], [0.6, 0.5]]);
        assert!((small.zoom - 5.).abs() < 1e-4);
        assert_eq!(MapView::fit(&[]).zoom, 1.);
        assert_eq!(MapView::fit(&[[0.3, 0.3]]).zoom, 1.);
    }

    #[test]
    fn a_place_and_its_pixel_go_both_ways() {
        let view = MapView {
            zoom: 3.,
            middle: [0.2, 0.7],
        };
        for place in [[0., 0.], [1., 1.], [0.2, 0.7], [0.9, 0.1]] {
            let back = view.to_place(view.to_screen(place, ROOM), ROOM);
            assert!((back[0] - place[0]).abs() < 1e-5 && (back[1] - place[1]).abs() < 1e-5);
        }
    }

    #[test]
    fn zoom_keeps_the_place_under_the_pointer_and_stays_within_its_bounds() {
        let fit = MapView::fit(&[[0., 0.], [1., 1.]]);
        let at = At { x: 300., y: 50. };
        let under = fit.to_place(at, ROOM);
        let closer = fit.zoomed(2.5, at, ROOM, fit);
        assert_eq!(closer.zoom, 2.5);
        let back = closer.to_place(at, ROOM);
        assert!((back[0] - under[0]).abs() < 1e-5 && (back[1] - under[1]).abs() < 1e-5);
        let far = fit.zoomed(1e6, at, ROOM, fit);
        assert_eq!(far.zoom, MOST_ZOOM);
        let back = far.to_place(at, ROOM);
        assert!((back[0] - under[0]).abs() < 1e-4 && (back[1] - under[1]).abs() < 1e-4);
        assert_eq!(fit.zoomed(1e-6, at, ROOM, fit).zoom, LEAST_ZOOM);
        let small = MapView::fit(&[[0.4, 0.4], [0.6, 0.5]]);
        let most = small.zoomed(1e6, at, ROOM, small).zoom;
        assert!(
            (most - small.zoom * MOST_ZOOM).abs() < 1e-3,
            "bounds follow the fit"
        );
    }

    #[test]
    fn a_move_takes_the_content_along() {
        let view = MapView::fit(&[[0., 0.], [1., 1.]]);
        let before = view.to_screen([0.3, 0.3], ROOM);
        let after = view.moved(15., -8., ROOM).to_screen([0.3, 0.3], ROOM);
        assert!(near(
            after,
            At {
                x: before.x + 15.,
                y: before.y - 8.
            }
        ));
    }

    #[test]
    fn the_dot_under_the_pointer_is_the_nearest_one_near_enough() {
        let view = MapView::fit(&[[0., 0.], [1., 1.]]);
        let places = [[0.5, 0.5], [0.51, 0.5], [0.9, 0.9], [0.51, 0.5]];
        let on = view.to_screen([0.5, 0.5], ROOM);
        assert_eq!(view.dot_at(&places, on, ROOM), Some(0));
        let between = view.to_screen([0.508, 0.5], ROOM);
        assert_eq!(
            view.dot_at(&places, between, ROOM),
            Some(3),
            "of two at one place, the one drawn last"
        );
        let off = At {
            x: on.x,
            y: on.y + NEAR + 0.5,
        };
        assert_eq!(view.dot_at(&places, off, ROOM), None);
        let edge = At {
            x: on.x - NEAR + 0.1,
            y: on.y,
        };
        assert_eq!(view.dot_at(&places, edge, ROOM), Some(0));
        assert_eq!(view.dot_at(&[], on, ROOM), None);
    }

    #[test]
    fn the_zoom_steps_go_from_half_to_forty_times_the_fit() {
        let fit = MapView::fit(&[[0.4, 0.4], [0.6, 0.5]]);
        let mut view = fit;
        let mut percents = vec![view.percent(fit)];
        loop {
            let next = view.stepped(true, fit);
            if next == view {
                break;
            }
            assert_eq!(next.middle, view.middle, "around the middle");
            view = next;
            percents.push(view.percent(fit));
        }
        assert_eq!(
            percents,
            [
                100, 125, 150, 200, 300, 400, 600, 800, 1200, 1600, 2400, 3200, 4000
            ]
        );
        let mut view = fit;
        let mut farther = Vec::new();
        loop {
            let next = view.stepped(false, fit);
            if next == view {
                break;
            }
            view = next;
            farther.push(view.percent(fit));
        }
        assert_eq!(farther, [80, 67, 50], "and no farther than half");
        let wheel = MapView {
            zoom: fit.zoom * 1.1,
            ..fit
        };
        assert_eq!(wheel.stepped(true, fit).percent(fit), 125);
        assert_eq!(wheel.stepped(false, fit).percent(fit), 100);
        let past = MapView {
            zoom: fit.zoom * 41.,
            ..fit
        };
        assert_eq!(past.stepped(false, fit).percent(fit), 4000);
    }

    #[test]
    fn a_place_out_of_sight_is_brought_in_and_one_in_sight_stays() {
        let fit = MapView::fit(&[[0., 0.], [1., 1.]]);
        let close = MapView {
            zoom: 8.,
            middle: [0.2, 0.2],
        };
        let far = [0.9, 0.1];
        let shown = close.showing(far, ROOM);
        let at = shown.to_screen(far, ROOM);
        assert!(
            at.x >= MARGIN - 1e-3 && at.x <= ROOM.x - MARGIN + 1e-3,
            "{at:?}"
        );
        assert!(
            at.y >= MARGIN - 1e-3 && at.y <= ROOM.y - MARGIN + 1e-3,
            "{at:?}"
        );
        assert_eq!(shown.zoom, close.zoom);
        assert_eq!(fit.showing([0.5, 0.5], ROOM), fit);
    }

    fn rows(ids: usize, rows: &[(u32, &[u32])]) -> Neighbours {
        let mut found = Neighbours {
            ids: (1..=ids as u64).map(PointId::Number).collect(),
            rows: Vec::new(),
            columns: Vec::new(),
            scores: Vec::new(),
            higher_is_nearer: true,
        };
        for (row, columns) in rows {
            for column in *columns {
                found.rows.push(*row);
                found.columns.push(*column);
                found.scores.push(0.5);
            }
        }
        found
    }

    #[test]
    fn the_nearest_of_a_point_come_from_its_row_in_order() {
        let neighbours = rows(5, &[(0, &[2, 1]), (1, &[1, 0, 9, 3]), (3, &[4]), (4, &[3])]);
        assert_eq!(nearest(&neighbours, 0), [2, 1]);
        assert_eq!(
            nearest(&neighbours, 1),
            [0, 3],
            "not itself, not a point outside"
        );
        assert!(nearest(&neighbours, 2).is_empty(), "a row with none");
        assert_eq!(nearest(&neighbours, 4), [3], "the last row");
        assert!(nearest(&neighbours, 7).is_empty());
        assert!(nearest(&rows(3, &[]), 0).is_empty());
    }

    #[test]
    fn find_looks_in_the_id_and_every_text_and_number_in_any_case() {
        let read = payloads(&[
            json!({"name": "Áo 740", "topic": "Áo", "price": 538.83}),
            json!({"name": "Giày 7", "tags": ["Sale", {"deep": "Áo khoác"}], "ok": true}),
            json!({"name": "Sách", "n": 17, "note": null}),
        ]);
        let ids = [
            PointId::Number(740),
            PointId::Number(12),
            PointId::Uuid("5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6".into()),
        ];
        let haystacks: Vec<String> = ids
            .iter()
            .zip(&read)
            .map(|(id, payload)| haystack(id, payload))
            .collect();
        assert_eq!(found(&haystacks, "áo"), [0, 1], "in any case, at any depth");
        assert_eq!(found(&haystacks, "ÁO 7"), [0]);
        assert_eq!(found(&haystacks, "740"), [0], "the id and a name");
        assert_eq!(found(&haystacks, "538.8"), [0], "a number as it is written");
        assert_eq!(found(&haystacks, "17"), [2]);
        assert_eq!(found(&haystacks, "5C6F7A1E"), [2], "a UUID in any case");
        assert_eq!(found(&haystacks, " sale "), [1], "the ends trimmed");
        assert!(found(&haystacks, "name").is_empty(), "keys are not values");
        assert!(found(&haystacks, "true").is_empty());
        assert!(found(&haystacks, "null").is_empty());
        assert!(found(&haystacks, "").is_empty());
        assert!(found(&haystacks, "  ").is_empty());
        assert!(
            found(&haystacks, "740\náo").is_empty(),
            "one value is found within itself"
        );
        assert!(found(&haystacks, "xyz").is_empty());
        assert!(found(&[], "áo").is_empty());
    }

    fn at(x: f32, y: f32) -> At {
        At { x, y }
    }

    #[test]
    fn a_lasso_holds_what_it_goes_round() {
        let square = [at(0., 0.), at(10., 0.), at(10., 10.), at(0., 10.)];
        assert!(inside(&square, at(5., 5.)));
        assert!(!inside(&square, at(15., 5.)));
        assert!(!inside(&square, at(5., -1.)));
        // A U: the gap between its arms is outside.
        let u = [
            at(0., 0.),
            at(3., 0.),
            at(3., 7.),
            at(7., 7.),
            at(7., 0.),
            at(10., 0.),
            at(10., 10.),
            at(0., 10.),
        ];
        assert!(inside(&u, at(1., 1.)));
        assert!(inside(&u, at(9., 1.)));
        assert!(!inside(&u, at(5., 3.)));
        assert!(inside(&u, at(5., 9.)));
        // A figure eight: both loops are in.
        let eight = [at(0., 0.), at(10., 10.), at(10., 0.), at(0., 10.)];
        assert!(inside(&eight, at(1., 5.)));
        assert!(inside(&eight, at(9., 5.)));
        assert!(!inside(&eight, at(5., 1.)));
        assert!(!inside(&[at(0., 0.), at(10., 10.)], at(5., 5.)));
        assert!(!inside(&[], at(0., 0.)));
    }

    #[test]
    fn copy_ids_writes_them_with_commas() {
        let ids = [
            PointId::Number(740),
            PointId::Uuid("5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6".into()),
            PointId::Number(2),
        ];
        assert_eq!(
            ids_text(&ids),
            "740, 5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6, 2"
        );
        assert_eq!(ids_text(&ids[..1]), "740");
        assert_eq!(ids_text(&[]), "");
    }

    #[test]
    fn filter_keeps_the_points_selected_within_the_filter_there_was() {
        let ids = [
            PointId::Number(740),
            PointId::Uuid("5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6".into()),
        ];
        let only = r#"{"must":[{"has_id":[740,"5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6"]}]}"#;
        assert_eq!(has_id_filter(None, &ids), only);
        assert_eq!(has_id_filter(Some(" \n "), &ids), only);
        assert_eq!(
            has_id_filter(
                Some(r#"{ "must": [ {"key":"topic","match":{"value":"Áo"}} ] }"#),
                &ids[..1]
            ),
            r#"{ "must": [ {"key":"topic","match":{"value":"Áo"}} ,{"has_id":[740]}] }"#,
            "the condition at the end, the text as written"
        );
        assert_eq!(
            has_id_filter(Some(r#"{"must":[]}"#), &ids[..1]),
            r#"{"must":[{"has_id":[740]}]}"#
        );
        let any = r#"{"should":[{"key":"a","match":{"value":1}}]}"#;
        assert_eq!(
            has_id_filter(Some(any), &ids[..1]),
            format!(r#"{{"must":[{any},{{"has_id":[740]}}]}}"#),
            "another filter goes in with it"
        );
        let two = r#"{"must":[{"key":"a","match":{"value":1}}],"must_not":[{"has_id":[3]}]}"#;
        assert!(has_id_filter(Some(two), &ids[..1]).starts_with(&format!(r#"{{"must":[{two},"#)));
        assert_eq!(
            has_id_filter(Some("{\"must\": [oops"), &ids[..1]),
            r#"{"must":[{"must": [oops,{"has_id":[740]}]}"#,
            "text that is no JSON stays, for its error to show"
        );
    }

    #[test]
    fn a_group_of_the_legend_holds_its_own_dots() {
        assert!(Group::Value(2).holds(Ink::Value(2)));
        assert!(!Group::Value(2).holds(Ink::Value(1)));
        assert!(!Group::Value(0).holds(Ink::Other));
        assert!(Group::Other.holds(Ink::Other));
        assert!(Group::Missing.holds(Ink::Missing));
        assert!(!Group::Missing.holds(Ink::Other));
        assert!(!Group::Other.holds(Ink::One));
        assert!(!Group::Value(0).holds(Ink::Number(0.)));
    }

    #[test]
    fn a_number_from_a_file_becomes_the_nearest_choice_of_the_graph() {
        assert_eq!(graph_points_choice(300), 300);
        assert_eq!(graph_points_choice(0), 100);
        assert_eq!(graph_points_choice(5_000), 500);
        assert_eq!(
            graph_points_choice(199),
            100,
            "a tie of none: 199 is nearer 100"
        );
        assert_eq!(graph_points_choice(201), 300);
        assert_eq!(links_choice(5), 5);
        assert_eq!(links_choice(0), 3);
        assert_eq!(links_choice(15), 10);
        assert_eq!(links_choice(7), 5, "a tie takes the first");
        assert_eq!(links_choice(8), 10);
    }

    #[test]
    fn a_big_dot_is_hit_over_its_whole_size_and_a_hidden_one_not_at_all() {
        let view = MapView::fit(&[[0., 0.], [1., 1.]]);
        let places = [[0.5, 0.5], [0.9, 0.9]];
        let on = view.to_screen([0.5, 0.5], ROOM);
        let off = At {
            x: on.x + 10.,
            y: on.y,
        };
        assert_eq!(view.dot_at(&places, off, ROOM), None, "a map dot is small");
        let big = |_| Some(GRAPH_DOT);
        assert_eq!(view.sized_dot_at(&places, off, ROOM, big), Some(0));
        let far = At {
            x: on.x + GRAPH_DOT + 3.5,
            y: on.y,
        };
        assert_eq!(view.sized_dot_at(&places, far, ROOM, big), None);
        let hidden = |ix| (ix != 0).then_some(GRAPH_DOT);
        assert_eq!(view.sized_dot_at(&places, on, ROOM, hidden), None);
        let small = |_| Some(1.);
        assert_eq!(
            view.sized_dot_at(&places, on, ROOM, small),
            Some(0),
            "a small dot is still hit as near as a map dot"
        );
    }

    #[test]
    fn the_nearest_of_a_graph_are_the_first_entries_with_their_scores() {
        let mut neighbours = rows(5, &[(0, &[0, 2, 1, 3]), (1, &[4, 9]), (3, &[])]);
        neighbours.scores = vec![1., 0.9, 0.8, 0.7, 0.6, 0.5];
        assert_eq!(
            nearest_scored(&neighbours, 0, 3),
            [(2, 0.9), (1, 0.8)],
            "itself takes a place of the three"
        );
        assert_eq!(
            nearest_scored(&neighbours, 0, 10),
            [(2, 0.9), (1, 0.8), (3, 0.7)]
        );
        assert_eq!(
            nearest_scored(&neighbours, 1, 5),
            [(4, 0.6)],
            "not one outside"
        );
        assert!(nearest_scored(&neighbours, 3, 5).is_empty());
        assert!(nearest_scored(&neighbours, 0, 0).is_empty());
        assert!(nearest_scored(&neighbours, 8, 5).is_empty());
    }

    #[test]
    fn a_dot_grows_with_the_root_of_its_links_in() {
        assert_eq!(graph_radius(0, 25), DOT);
        assert_eq!(graph_radius(25, 25), GRAPH_DOT);
        let quarter = graph_radius(25 / 4, 24);
        assert!((quarter - (DOT + (GRAPH_DOT - DOT) * 0.5)).abs() < 0.01);
        assert_eq!(graph_radius(30, 25), GRAPH_DOT, "never past the biggest");
        assert_eq!(graph_radius(0, 0), DOT, "no line anywhere");
        assert!(graph_radius(1, 25) > DOT);
    }

    #[test]
    fn focus_reaches_as_many_lines_as_its_steps() {
        // 0 - 1 - 2 - 3 - 4, and 5 apart; 6 is out of the points.
        let lines = [(0, 1), (2, 1), (2, 3), (3, 4), (4, 6)];
        let lit = |steps| -> Vec<usize> {
            let reached = reach(6, &lines, 0, steps);
            (0..6).filter(|ix| reached[*ix]).collect()
        };
        assert_eq!(lit(0), [0]);
        assert_eq!(lit(1), [0, 1]);
        assert_eq!(lit(2), [0, 1, 2]);
        assert_eq!(lit(3), [0, 1, 2, 3]);
        assert_eq!(lit(9), [0, 1, 2, 3, 4], "5 has no line");
        let middle = reach(6, &lines, 2, 1);
        assert_eq!(middle, [false, true, true, true, false, false]);
        assert_eq!(
            reach(6, &lines, 9, 2),
            [false; 6],
            "a dot that is not there"
        );
        assert_eq!(reach(0, &lines, 0, 2), Vec::<bool>::new());
    }

    #[test]
    fn the_parts_of_a_graph_count_the_dots_shown_only() {
        let lines = [(0, 1), (1, 2), (3, 4), (2, 9)];
        assert_eq!(parts(&[true; 6], &lines), 3, "0-1-2, 3-4, 5 alone");
        assert_eq!(
            parts(&[true, false, true, true, true, true], &lines),
            4,
            "1 hidden cuts 0 from 2"
        );
        assert_eq!(parts(&[false; 6], &lines), 0);
        assert_eq!(
            parts(&[true; 3], &[(0, 1), (1, 0), (0, 1)]),
            2,
            "a line twice"
        );
        assert_eq!(parts(&[], &lines), 0);
    }

    #[test]
    fn a_group_labels_the_dot_most_others_name_as_near() {
        let inks = [
            Ink::Value(0),
            Ink::Value(0),
            Ink::Value(1),
            Ink::Other,
            Ink::Value(1),
            Ink::Missing,
        ];
        let links_in = [2, 5, 3, 1, 3, 0];
        assert_eq!(
            labelled(&inks, &links_in, &[true; 6]),
            [1, 2, 3, 5],
            "of two as many, the first"
        );
        let hidden = [true, false, true, true, true, false];
        assert_eq!(labelled(&inks, &links_in, &hidden), [0, 2, 3]);
        assert_eq!(
            labelled(&[Ink::One; 3], &[0, 4, 1], &[true; 3]),
            [1],
            "one color is one group"
        );
        let numbers = [Ink::Number(0.), Ink::Number(1.)];
        assert_eq!(labelled(&numbers, &[1, 2], &[true; 2]), [1]);
        assert_eq!(
            labelled(&inks, &[], &[]),
            [0, 2, 3, 5],
            "no counts: the first"
        );
        assert!(labelled(&[], &[], &[]).is_empty());
    }

    #[test]
    fn a_label_says_the_id_a_value_or_nothing() {
        let payload = json!({"name": "Áo 475", "price": 485.48, "none": null, "tags": ["a"]});
        let payload = payload.as_object().unwrap();
        let id = PointId::Number(475);
        assert_eq!(
            label_text(&GraphLabel::Id, &id, payload).as_deref(),
            Some("475")
        );
        assert_eq!(label_text(&GraphLabel::None, &id, payload), None);
        let key = |key: &str| label_text(&GraphLabel::Key(key.into()), &id, payload);
        assert_eq!(key("name").as_deref(), Some("Áo 475"));
        assert_eq!(key("price").as_deref(), Some("485.48"));
        assert_eq!(key("none"), None, "null says nothing");
        assert_eq!(key("missing"), None);
        assert!(key("tags").is_some());
    }

    #[test]
    fn a_point_stands_in_its_group_or_between_groups() {
        let inks = [
            Ink::Value(0),
            Ink::Value(0),
            Ink::Value(1),
            Ink::Value(2),
            Ink::Value(1),
            Ink::Other,
            Ink::One,
        ];
        assert_eq!(
            standing(0, &[1], &inks),
            Some((Group::Value(0), Vec::new())),
            "in the middle of its own"
        );
        assert_eq!(
            standing(0, &[1, 3, 2, 4], &inks),
            Some((Group::Value(0), vec![Group::Value(1), Group::Value(2)])),
            "most lines first"
        );
        assert_eq!(
            standing(0, &[3, 5, 5], &inks),
            Some((Group::Value(0), vec![Group::Other, Group::Value(2)]))
        );
        assert_eq!(
            standing(0, &[6, 9], &inks),
            Some((Group::Value(0), Vec::new())),
            "one color and a dot not there are no group"
        );
        assert_eq!(standing(6, &[0], &inks), None, "one color has no group");
        assert_eq!(standing(9, &[0], &inks), None);
        assert_eq!(group_of(Ink::Number(0.5)), None);
    }
}

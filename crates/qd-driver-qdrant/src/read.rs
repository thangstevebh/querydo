//! Points a page at a time: scrolled in id order, sorted by a key, or the points nearest to one
//! point.

use std::collections::{HashSet, VecDeque};

use qd_core::{
    CollectionInfo, Error, IndexKind, Point, PointFilter, PointId, PointQuery, Result, Row,
};
use qd_driver::{BoxFuture, Execution, Outcome};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::answer::{self, parse};
use crate::body::{self, OrderBy, Params};
use crate::columns::{Layout, RawPoint};
use crate::filter;
use crate::http::{Http, Request};
use crate::json::{self, Entries, string};

const FIRST_PAGE: usize = 200;
const PAGE: usize = 1_000;
/// Past this an answer makes the next page half as long.
const LARGE_ANSWER: usize = 8 * 1024 * 1024;
/// Points with one value of the sort key the server is asked to skip, at most.
pub const MOST_TIES: usize = 50_000;

/// The filter the user wrote, in the server's words; `None` for none.
pub(crate) fn filter_text(filter: Option<&PointFilter>) -> Result<Option<String>> {
    match filter {
        None => Ok(None),
        Some(PointFilter::Form(form)) if form.conditions.is_empty() => Ok(None),
        Some(PointFilter::Form(form)) => Ok(Some(filter::to_json(form))),
        Some(PointFilter::Json(text)) => {
            json::object(text).map_err(Error::FilterJson)?;
            Ok(Some(text.trim().to_owned()))
        }
    }
}

/// `filter` and one condition more.
pub(crate) fn and(filter: Option<&str>, condition: &str) -> String {
    match filter {
        Some(filter) => format!("{{\"must\":[{filter},{condition}]}}"),
        None => format!("{{\"must\":[{condition}]}}"),
    }
}

pub(crate) fn raw(text: &str) -> Result<Box<RawValue>> {
    RawValue::from_string(text.to_owned()).map_err(|err| Error::InvalidConfig(err.to_string()))
}

/// A value of the key's kind, any value: what the server sorts by. A datetime needs a bound;
/// `range: {}` finds none on 1.10.1.
pub(crate) fn has_sort_value(info: &CollectionInfo, key: &str) -> String {
    let datetime = info
        .index(key)
        .is_some_and(|index| index.kind == IndexKind::Datetime);
    let range = if datetime {
        "{\"gte\":\"0001-01-01T00:00:00Z\"}"
    } else {
        "{}"
    };
    format!("{{\"key\":{},\"range\":{range}}}", string(key))
}

/// One point without its vectors. `GET …/points/{id}` always sends them, so this scrolls to the id
/// alone and stays within the eight requests.
pub(crate) async fn payload_of(
    http: &mut Http,
    collection: &str,
    id: &PointId,
) -> Result<Option<Point>> {
    #[derive(Deserialize)]
    struct Found<'a> {
        #[serde(borrow)]
        points: Vec<&'a RawValue>,
    }
    let filter = raw(&and(None, &format!("{{\"has_id\":[{}]}}", id_json(id))))?;
    let request = body::Scroll {
        limit: 1,
        offset: None,
        filter: Some(&filter),
        with_payload: true,
        with_vector: false,
        order_by: None,
    };
    let keyed = http.keyed();
    let found = http.send(Request::Scroll(collection, &request)).await?;
    let found: Found<'_> = parse(answer::result(&found, keyed)?.get())?;
    found
        .points
        .first()
        .map(|raw| answer::point(raw))
        .transpose()
}

pub(crate) fn id_json(id: &PointId) -> String {
    match id {
        PointId::Number(number) => number.to_string(),
        PointId::Uuid(uuid) => string(uuid),
    }
}

#[derive(Deserialize)]
struct Page<'a> {
    #[serde(borrow)]
    points: Vec<Wire<'a>>,
    #[serde(borrow, default)]
    next_page_offset: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Wire<'a> {
    #[serde(borrow)]
    id: &'a RawValue,
    #[serde(borrow, default)]
    payload: Option<Entries<'a>>,
    #[serde(borrow, default)]
    vector: Option<&'a RawValue>,
    #[serde(borrow, default)]
    order_value: Option<&'a RawValue>,
    #[serde(borrow, default)]
    score: Option<&'a RawValue>,
}

impl<'a> Wire<'a> {
    fn point(self) -> RawPoint<'a> {
        RawPoint {
            id: self.id,
            score: self.score,
            payload: self.payload.unwrap_or_default(),
            vector: self.vector,
        }
    }
}

enum Next {
    /// From the id the server gave as `next_page_offset`; `None` from the start.
    Scroll(Option<String>),
    /// From `last`, the sort value of the last point read, skipping `ties`, the points read
    /// with that value. `seen` holds every id given: a key holding an array gives a point
    /// once per value.
    Sorted {
        last: Option<String>,
        ties: Vec<String>,
        seen: HashSet<String>,
    },
    Similar,
    Done,
}

pub(crate) struct Points<'a> {
    http: &'a mut Http,
    info: &'a CollectionInfo,
    query: &'a PointQuery,
    filter: Option<String>,
    layout: Option<Layout>,
    outcome: Outcome,
    rows: VecDeque<Row>,
    next: Next,
    page: usize,
    left: Option<u64>,
}

impl<'a> Points<'a> {
    /// Reads the first page, which decides the columns.
    pub async fn start(
        http: &'a mut Http,
        info: &'a CollectionInfo,
        query: &'a PointQuery,
    ) -> Result<Self> {
        let filter = filter_text(query.filter.as_ref())?;
        let next = if query.similar.is_some() {
            Next::Similar
        } else if let Some(order) = &query.order {
            if !info
                .index(&order.key)
                .is_some_and(|index| index.kind.sorts())
            {
                return Err(Error::Unsupported(format!(
                    "sorting by `{}`: Qdrant sorts by a key with an integer, float or datetime \
                     index only",
                    order.key
                )));
            }
            Next::Sorted {
                last: None,
                ties: Vec::new(),
                seen: HashSet::new(),
            }
        } else {
            Next::Scroll(None)
        };
        let mut points = Self {
            http,
            info,
            query,
            filter,
            layout: None,
            outcome: Outcome::Rows {
                columns: Vec::new(),
            },
            rows: VecDeque::new(),
            next,
            page: FIRST_PAGE,
            left: query.limit,
        };
        points.read_page().await?;
        points.page = PAGE;
        Ok(points)
    }

    fn size(&self) -> usize {
        let mut size = self.page;
        if let Some(most) = self.info.max_limit {
            size = size.min(most);
        }
        if let Some(left) = self.left {
            size = size.min(usize::try_from(left).unwrap_or(usize::MAX));
        }
        size.max(1)
    }

    async fn read_page(&mut self) -> Result<()> {
        if self.left == Some(0) {
            self.next = Next::Done;
        }
        let next = std::mem::replace(&mut self.next, Next::Done);
        let size = self.size();
        let filter = self.filter.as_deref().map(raw).transpose()?;
        let with_vector = self.query.with_vectors;
        let (info, query) = (self.info, self.query);
        let collection = info.name.as_str();
        let keyed = self.http.keyed();
        self.next = match next {
            Next::Done => Next::Done,
            Next::Scroll(offset) => {
                let offset = offset.as_deref().map(raw).transpose()?;
                let request = body::Scroll {
                    limit: size,
                    offset: offset.as_deref(),
                    filter: filter.as_deref(),
                    with_payload: true,
                    with_vector,
                    order_by: None,
                };
                let answer = self
                    .http
                    .send(Request::Scroll(collection, &request))
                    .await?;
                self.shrink(answer.body.len());
                let page: Page<'_> = parse(answer::result(&answer, keyed)?.get())?;
                let more = page
                    .next_page_offset
                    .filter(|raw| raw.get() != "null")
                    .map(|raw| raw.get().to_owned());
                let count = page.points.len();
                self.take(page.points.into_iter().map(Wire::point).collect());
                match more {
                    Some(offset) if count > 0 => Next::Scroll(Some(offset)),
                    _ => Next::Done,
                }
            }
            Next::Sorted {
                last,
                mut ties,
                mut seen,
            } => {
                let order = query.order.as_ref().expect("a sorted read has a key");
                if ties.len() > MOST_TIES {
                    return Err(Error::TooManyTies {
                        key: order.key.clone(),
                        most: MOST_TIES,
                    });
                }
                let skipping = (!ties.is_empty())
                    .then(|| {
                        let skip =
                            format!("{{\"must_not\":[{{\"has_id\":[{}]}}]}}", ties.join(","));
                        raw(&and(self.filter.as_deref(), &skip))
                    })
                    .transpose()?;
                let start_from = last.as_deref().map(raw).transpose()?;
                let request = body::Scroll {
                    limit: size,
                    offset: None,
                    filter: skipping.as_deref().or(filter.as_deref()),
                    with_payload: true,
                    with_vector,
                    order_by: Some(OrderBy {
                        key: &order.key,
                        direction: if order.descending { "desc" } else { "asc" },
                        start_from: start_from.as_deref(),
                    }),
                };
                let answer = self
                    .http
                    .send(Request::Scroll(collection, &request))
                    .await?;
                self.shrink(answer.body.len());
                let page: Page<'_> = parse(answer::result(&answer, keyed)?.get())?;
                let count = page.points.len();
                let Some(found) = page.points.last().and_then(|point| point.order_value) else {
                    self.take_first(page.points, &mut seen);
                    return self.done();
                };
                let found = found.get().to_owned();
                if last.as_deref() != Some(found.as_str()) {
                    ties.clear();
                }
                ties.extend(
                    page.points
                        .iter()
                        .filter(|point| point.order_value.map(RawValue::get) == Some(&found))
                        .map(|point| point.id.get().to_owned()),
                );
                self.take_first(page.points, &mut seen);
                if count < size || self.left == Some(0) {
                    Next::Done
                } else {
                    Next::Sorted {
                        last: Some(found),
                        ties,
                        seen,
                    }
                }
            }
            Next::Similar => {
                let similar = query.similar.as_ref().expect("a similar read has a point");
                let to = raw(&id_json(&similar.to))?;
                let request = body::Query {
                    query: &to,
                    using: similar.vector.as_deref(),
                    limit: similar.limit,
                    filter: filter.as_deref(),
                    params: Params {
                        exact: similar.exact,
                    },
                    with_payload: true,
                    with_vector,
                };
                let answer = self.http.send(Request::Query(collection, &request)).await?;
                let found = answer::result(&answer, keyed)
                    .map_err(|error| answer::not_similar(error, similar))?;
                let page: Page<'_> = parse(found.get())?;
                self.take(page.points.into_iter().map(Wire::point).collect());
                Next::Done
            }
        };
        Ok(())
    }

    fn done(&mut self) -> Result<()> {
        self.next = Next::Done;
        Ok(())
    }

    fn shrink(&mut self, bytes: usize) {
        if bytes > LARGE_ANSWER {
            self.page = (self.page / 2).max(1);
        }
    }

    fn take_first(&mut self, wires: Vec<Wire<'_>>, seen: &mut HashSet<String>) {
        let points = wires
            .into_iter()
            .filter(|wire| seen.insert(wire.id.get().to_owned()))
            .map(Wire::point)
            .collect();
        self.take(points);
    }

    fn take(&mut self, points: Vec<RawPoint<'_>>) {
        let layout = self.layout.get_or_insert_with(|| {
            Layout::new(
                self.info,
                &points,
                self.query.similar.is_some(),
                self.query.with_vectors,
            )
        });
        if let Outcome::Rows { columns } = &mut self.outcome
            && columns.is_empty()
        {
            columns.clone_from(&layout.columns);
        }
        let most = self.left.map_or(points.len(), |left| {
            points
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX))
        });
        for point in &points[..most] {
            self.rows.push_back(layout.row(point));
        }
        if let Some(left) = &mut self.left {
            *left -= most as u64;
        }
    }
}

impl Execution for Points<'_> {
    fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    fn next_batch(&mut self, max_rows: usize) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async move {
            while self.rows.is_empty() && !matches!(self.next, Next::Done) {
                self.read_page().await?;
            }
            let count = max_rows.min(self.rows.len());
            Ok(self.rows.drain(..count).collect())
        })
    }

    fn next_result(&mut self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            self.rows.clear();
            self.next = Next::Done;
            Ok(false)
        })
    }

    fn may_have_more_results(&self) -> bool {
        false
    }

    /// The server keeps nothing between pages, so there is nothing to close.
    fn close(&mut self) -> BoxFuture<'_, Result<()>> {
        self.rows.clear();
        self.next = Next::Done;
        Box::pin(async { Ok(()) })
    }
}

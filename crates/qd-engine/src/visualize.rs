//! The Visualize part of a collection tab: a sample with its nearest points, placed by UMAP for the
//! map or by force for the graph, on a blocking thread that reports progress and places so far, and
//! stops on cancel.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use qd_core::{CollectionInfo, Error, MapProblem, MapQuery, Neighbours, PointId, PointMap, Result};
use qd_driver::PointSession;
use qd_layout::{Flow, Neighbour, Step};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

pub use qd_layout::Edge;

/// Nearest points asked of each point, map and graph alike.
pub const NEIGHBOURS: usize = 15;
/// Points a page when payloads are read.
const PAYLOAD_PAGE: usize = 1_000;
/// The same points give the same places.
const SEED: u64 = 0x5EED_0F51_DECA_7500;

/// Where a run has got to.
#[derive(Debug, Clone, PartialEq)]
pub enum MapStage {
    Reading,
    /// `places` is the latest snapshot, every 10 rounds, in 0..=1 as the result will be; `None`
    /// before the first. `payloads`, one a place, once they are read, which is mostly long before
    /// the placing ends: the dots are colored while they move.
    Placing {
        percent: u8,
        places: Option<Arc<[[f32; 2]]>>,
        payloads: Option<Arc<[String]>>,
    },
    Done,
}

/// What the graph draws of each point's nearest points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphShape {
    /// Links each: the first entries of each row, 3, 5 or 10.
    pub links: usize,
    /// The largest spanning tree of each part instead of every line.
    pub tree: bool,
}

/// The lines of a graph, one per pair, and how many rows hold each point among their first
/// entries (*Links in*, for the size of its dot).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GraphLines {
    pub lines: Vec<Edge>,
    pub links_in: Vec<u32>,
}

/// A point the server found near another.
#[derive(Debug, Clone, PartialEq)]
pub struct SimilarPoint {
    pub id: PointId,
    /// As the server gave it: higher is nearer for Cosine, Dot and sparse vectors, lower for
    /// Euclid and Manhattan.
    pub score: f32,
    /// As the server wrote it; `{}` for a point without one.
    pub payload: String,
}

/// Points placed by force along their lines.
#[derive(Debug, Clone, PartialEq)]
pub struct PointGraph {
    pub map: PointMap,
    pub lines: GraphLines,
}

/// A placing under way: its stage as it changes, its result, and its cancel. Dropping it
/// stops the placing.
pub struct MapRun<T> {
    stage: watch::Receiver<MapStage>,
    result: oneshot::Receiver<Result<T>>,
    stop: StopOnDrop,
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl<T> MapRun<T> {
    pub fn stage(&self) -> MapStage {
        self.stage.borrow().clone()
    }

    /// Waits for the next stage; `false` once the run has ended.
    pub async fn changed(&mut self) -> bool {
        self.stage.changed().await.is_ok()
    }

    /// Stops the placing after the round under way, and the reading before its next request.
    pub fn cancel(&self) {
        self.stop.0.store(true, Ordering::Relaxed);
    }

    pub async fn finish(self) -> Result<T> {
        let MapRun { result, stop, .. } = self;
        let found = result.await.unwrap_or_else(|_| Err(crate::actor::closed()));
        drop(stop);
        found
    }
}

/// The two ends a run is made of: the run, and what the work reports through.
pub(crate) struct MapWork<T> {
    stage: watch::Sender<MapStage>,
    reply: oneshot::Sender<Result<T>>,
    pub stop: Arc<AtomicBool>,
}

impl<T> MapWork<T> {
    pub fn send(self, result: Result<T>) {
        self.stage.send_replace(MapStage::Done);
        let _ = self.reply.send(result);
    }
}

pub(crate) fn map_run<T>() -> (MapRun<T>, MapWork<T>) {
    let (stage, stages) = watch::channel(MapStage::Reading);
    let (reply, result) = oneshot::channel();
    let stop = Arc::new(AtomicBool::new(false));
    (
        MapRun {
            stage: stages,
            result,
            stop: StopOnDrop(Arc::clone(&stop)),
        },
        MapWork { stage, reply, stop },
    )
}

/// How the points are placed.
#[derive(Debug, Clone, Copy)]
enum Placer {
    Umap,
    Force(GraphShape),
}

pub(crate) enum MapReply {
    Map(MapWork<PointMap>),
    Graph(GraphShape, MapWork<PointGraph>),
}

impl MapReply {
    pub fn stop(&self) -> &Arc<AtomicBool> {
        match self {
            Self::Map(work) => &work.stop,
            Self::Graph(_, work) => &work.stop,
        }
    }
}

/// The run of one map or graph in the actor.
pub(crate) async fn run(
    session: &mut dyn PointSession,
    info: &CollectionInfo,
    query: &MapQuery,
    reply: MapReply,
) {
    match reply {
        MapReply::Map(work) => {
            let found = read_and_place(session, info, query, Placer::Umap, &work.stage, &work.stop)
                .await
                .map(|(map, _)| map);
            work.send(found);
        }
        MapReply::Graph(shape, work) => {
            let found = read_and_place(
                session,
                info,
                query,
                Placer::Force(shape),
                &work.stage,
                &work.stop,
            )
            .await
            .map(|(map, lines)| PointGraph {
                map,
                lines: lines.unwrap_or_default(),
            });
            work.send(found);
        }
    }
}

/// Points asked of the server: the query's, or as many as the collection's limit a request allows
/// with [`NEIGHBOURS`] each.
pub(crate) fn points_to_ask(info: &CollectionInfo, query: &MapQuery) -> Result<usize> {
    if info.vectors.is_empty() {
        return Err(Error::Map(MapProblem::NoVectors));
    }
    match info.max_limit {
        Some(most) if most / NEIGHBOURS < MapProblem::LEAST => {
            Err(Error::Map(MapProblem::LimitTooLow { most }))
        }
        _ if query.points < MapProblem::LEAST => Err(Error::InvalidConfig(format!(
            "at least {} points are placed",
            MapProblem::LEAST
        ))),
        Some(most) => Ok(query.points.min(most / NEIGHBOURS)),
        None => Ok(query.points),
    }
}

async fn read_and_place(
    session: &mut dyn PointSession,
    info: &CollectionInfo,
    query: &MapQuery,
    placer: Placer,
    stage: &watch::Sender<MapStage>,
    stop: &Arc<AtomicBool>,
) -> Result<(PointMap, Option<GraphLines>)> {
    let stopped = || {
        if stop.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    stopped()?;
    let asked = points_to_ask(info, query)?;
    let timed = Instant::now();
    let sample = MapQuery {
        points: asked,
        ..query.clone()
    };
    let neighbours = session.neighbours(info, &sample, NEIGHBOURS).await?;
    stopped()?;
    let matching = session
        .count(&query.collection, query.filter.as_ref())
        .await?;
    let mut read = timed.elapsed();
    stopped()?;
    if matching < MapProblem::LEAST as u64 {
        return Err(Error::Map(MapProblem::TooFew { found: matching }));
    }
    if neighbours.ids.len() < MapProblem::LEAST {
        return Err(Error::Map(MapProblem::TooFew {
            found: neighbours.ids.len() as u64,
        }));
    }
    let neighbours = Arc::new(neighbours.sorted_by_id());
    let lines = match placer {
        Placer::Umap => None,
        Placer::Force(shape) => Some(graph_lines(&neighbours, shape)),
    };
    let placing = place(
        Arc::clone(&neighbours),
        lines.as_ref().map(|lines| lines.lines.clone()),
        stage.clone(),
        Arc::clone(stop),
    );
    let timed = Instant::now();
    let page = info
        .max_limit
        .map_or(PAYLOAD_PAGE, |most| most.min(PAYLOAD_PAGE));
    let reading = match session
        .payloads(&query.collection, &neighbours.ids, page)
        .await
    {
        Ok(payloads) => {
            let read: Arc<[String]> = payloads.as_slice().into();
            stage.send_modify(|now| match now {
                MapStage::Placing { payloads, .. } => *payloads = Some(read),
                _ => {
                    *now = MapStage::Placing {
                        percent: 0,
                        places: None,
                        payloads: Some(read),
                    }
                }
            });
            session
                .missing_vector(query)
                .await
                .map(|without_vector| (payloads, without_vector))
        }
        Err(error) => Err(error),
    };
    read += timed.elapsed();
    if reading.is_err() {
        stop.store(true, Ordering::Relaxed);
    }
    let placed = placing.await;
    let (payloads, without_vector) = reading?;
    let (places, placed) = match placed {
        Ok(Some(placed)) => placed,
        Ok(None) => return Err(Error::Cancelled),
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(_) => return Err(Error::Cancelled),
    };
    let neighbours = Arc::try_unwrap(neighbours).unwrap_or_else(|shared| (*shared).clone());
    Ok((
        PointMap {
            neighbours,
            places,
            payloads,
            matching,
            without_vector,
            asked,
            read,
            placed,
        },
        lines,
    ))
}

type Placed = Option<(Vec<[f32; 2]>, Duration)>;

/// Places on a blocking thread: UMAP from the neighbours, or force along `lines`.
fn place(
    neighbours: Arc<Neighbours>,
    lines: Option<Vec<Edge>>,
    stage: watch::Sender<MapStage>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<Placed> {
    tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let n = neighbours.ids.len();
        let mut progress = reporter(&stage, &stop);
        let places = match lines {
            None => qd_layout::umap(n, &nearest(&neighbours), SEED, &mut progress),
            Some(lines) => qd_layout::force(n, &lines, &[], SEED, &mut progress),
        }?;
        Some((places, started.elapsed()))
    })
}

fn reporter<'a>(
    stage: &'a watch::Sender<MapStage>,
    stop: &'a AtomicBool,
) -> impl FnMut(Step<'_>) -> Flow + 'a {
    let mut latest: Option<Arc<[[f32; 2]]>> = None;
    move |step: Step<'_>| {
        if stop.load(Ordering::Relaxed) {
            return Flow::Stop;
        }
        if let Some(places) = step.places {
            latest = Some(Arc::from(places));
        }
        // The payloads read meanwhile stay in the stage.
        stage.send_modify(|now| {
            let payloads = match now {
                MapStage::Placing { payloads, .. } => payloads.take(),
                _ => None,
            };
            *now = MapStage::Placing {
                percent: step.percent(),
                places: latest.clone(),
                payloads,
            };
        });
        Flow::Go
    }
}

fn nearest(neighbours: &Neighbours) -> Vec<Neighbour> {
    (0..neighbours.rows.len())
        .map(|entry| Neighbour {
            from: neighbours.rows[entry],
            to: neighbours.columns[entry],
            distance: neighbours.distance(entry),
        })
        .collect()
}

/// The first `shape.links` entries of each row as lines, one per pair, each as near as the nearer
/// of its two ways; with `shape.tree`, only the largest spanning tree of each part. Rows must be
/// nearest first, as [`Neighbours`] keeps them.
pub fn graph_lines(neighbours: &Neighbours, shape: GraphShape) -> GraphLines {
    lines_among(neighbours, shape, None)
}

/// [`graph_lines`] with the points not `shown` left out: their lines go, the lines of the others
/// stay as they were (no later entry of a row takes a hidden one's place), and Tree keeps the
/// largest spanning tree of what is left. `links_in` still counts every row.
pub fn graph_lines_shown(neighbours: &Neighbours, shape: GraphShape, shown: &[bool]) -> GraphLines {
    lines_among(neighbours, shape, Some(shown))
}

fn lines_among(neighbours: &Neighbours, shape: GraphShape, shown: Option<&[bool]>) -> GraphLines {
    let n = neighbours.ids.len();
    let hidden =
        |at: u32| shown.is_some_and(|shown| !shown.get(at as usize).copied().unwrap_or(true));
    let mut links_in = vec![0u32; n];
    let mut pairs: Vec<(u32, u32, f32)> = Vec::new();
    let mut taken = 0;
    for entry in 0..neighbours.rows.len() {
        if entry > 0 && neighbours.rows[entry] != neighbours.rows[entry - 1] {
            taken = 0;
        }
        if taken == shape.links {
            continue;
        }
        taken += 1;
        let (from, to) = (neighbours.rows[entry], neighbours.columns[entry]);
        if from == to || from as usize >= n || to as usize >= n {
            continue;
        }
        links_in[to as usize] += 1;
        if hidden(from) || hidden(to) {
            continue;
        }
        pairs.push((from.min(to), from.max(to), -neighbours.distance(entry)));
    }
    pairs.sort_by(|x, y| (x.0, x.1).cmp(&(y.0, y.1)).then(y.2.total_cmp(&x.2)));
    pairs.dedup_by_key(|pair| (pair.0, pair.1));
    let lines: Vec<Edge> = pairs
        .into_iter()
        .map(|(a, b, closeness)| Edge { a, b, closeness })
        .collect();
    let lines = if shape.tree {
        qd_layout::spanning_forest(n, &lines)
    } else {
        lines
    };
    GraphLines { lines, links_in }
}

/// Places `n` points by force along `lines`, without the server: after Links each or Tree changes,
/// or with points added next to a placed graph, the old ones `pinned`. With pinned places the
/// result is in their units; without, in 0..=1.
pub fn place_graph(
    n: usize,
    lines: Vec<Edge>,
    pinned: Vec<Option<[f32; 2]>>,
) -> MapRun<Vec<[f32; 2]>> {
    let (run, work) = map_run();
    let stage = work.stage.clone();
    let stop = Arc::clone(&work.stop);
    let placing = tokio::task::spawn_blocking(move || {
        let mut progress = reporter(&stage, &stop);
        qd_layout::force(n, &lines, &pinned, SEED, &mut progress)
    });
    tokio::spawn(async move {
        let found = match placing.await {
            Ok(Some(places)) => Ok(places),
            Ok(None) => Err(Error::Cancelled),
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(_) => Err(Error::Cancelled),
        };
        work.send(found);
    });
    run
}

#[cfg(test)]
mod tests {
    use qd_core::{PointId, VectorInfo};

    use super::*;

    /// Four points; each row nearest first, scores that grow as points get nearer.
    fn rows() -> Neighbours {
        Neighbours {
            ids: (1..=4).map(PointId::Number).collect(),
            rows: vec![0, 0, 0, 1, 1, 1, 2, 2, 3, 3],
            columns: vec![1, 2, 3, 0, 2, 3, 3, 0, 2, 1],
            scores: vec![0.9, 0.5, 0.1, 0.8, 0.7, 0.2, 0.6, 0.4, 0.95, 0.3],
            higher_is_nearer: true,
        }
    }

    fn pairs(lines: &GraphLines) -> Vec<(u32, u32, f32)> {
        lines
            .lines
            .iter()
            .map(|e| (e.a, e.b, e.closeness))
            .collect()
    }

    #[test]
    fn lines_are_the_first_of_each_row_one_per_pair_as_near_as_the_nearer_way() {
        let one = graph_lines(
            &rows(),
            GraphShape {
                links: 1,
                tree: false,
            },
        );
        // 0→1 (0.9) and 1→0 (0.8) are one line; 2→3 (0.6) and 3→2 (0.95) another.
        assert_eq!(pairs(&one), [(0, 1, 0.9), (2, 3, 0.95)]);
        assert_eq!(one.links_in, [1, 1, 1, 1]);
        let two = graph_lines(
            &rows(),
            GraphShape {
                links: 2,
                tree: false,
            },
        );
        // 0→2 (0.5) and 2→0 (0.4) are one line; 1→3 comes from row 3 alone.
        assert_eq!(
            pairs(&two),
            [
                (0, 1, 0.9),
                (0, 2, 0.5),
                (1, 2, 0.7),
                (1, 3, 0.3),
                (2, 3, 0.95)
            ]
        );
        assert_eq!(two.links_in, [2, 2, 3, 1]);
        let all = graph_lines(
            &rows(),
            GraphShape {
                links: 10,
                tree: false,
            },
        );
        assert_eq!(all.lines.len(), 6, "every pair of four points");
        assert_eq!(all.links_in.iter().sum::<u32>(), 10);
    }

    #[test]
    fn a_tree_keeps_n_minus_parts_lines_nearest_first() {
        let tree = graph_lines(
            &rows(),
            GraphShape {
                links: 10,
                tree: true,
            },
        );
        assert_eq!(tree.lines.len(), 3);
        let mut kept: Vec<(u32, u32)> = tree.lines.iter().map(|e| (e.a, e.b)).collect();
        kept.sort_unstable();
        assert_eq!(kept, [(0, 1), (1, 2), (2, 3)]);
        assert_eq!(
            tree.links_in.iter().sum::<u32>(),
            10,
            "links in count every line"
        );
    }

    #[test]
    fn distances_make_lines_too_and_odd_entries_are_skipped() {
        let mut far = rows();
        far.higher_is_nearer = false;
        far.scores = vec![1.0, 2.0, 3.0, 1.5, 2.5, 3.5, 1.0, 2.0, 0.5, 4.0];
        let lines = graph_lines(
            &far,
            GraphShape {
                links: 1,
                tree: false,
            },
        );
        assert_eq!(pairs(&lines), [(0, 1, -1.0), (2, 3, -0.5)]);
        let odd = Neighbours {
            ids: (1..=3).map(PointId::Number).collect(),
            rows: vec![0, 0, 1, 2],
            columns: vec![0, 7, 2, 1],
            scores: vec![1.0, 0.9, 0.8, 0.7],
            higher_is_nearer: true,
        };
        let lines = graph_lines(
            &odd,
            GraphShape {
                links: 5,
                tree: false,
            },
        );
        assert_eq!(pairs(&lines), [(1, 2, 0.8)]);
        assert_eq!(lines.links_in, [0, 1, 1]);
        let none = graph_lines(
            &Neighbours::default(),
            GraphShape {
                links: 5,
                tree: true,
            },
        );
        assert_eq!(none, GraphLines::default());
    }

    /// A hidden point's lines go and no other entry takes their place; Tree spans what is left;
    /// `links_in` keeps every row.
    #[test]
    fn hidden_points_lose_their_lines_and_the_tree_spans_the_rest() {
        let two = GraphShape {
            links: 2,
            tree: false,
        };
        let shown = graph_lines_shown(&rows(), two, &[true, true, false, true]);
        assert_eq!(pairs(&shown), [(0, 1, 0.9), (1, 3, 0.3)]);
        assert_eq!(shown.links_in, graph_lines(&rows(), two).links_in);
        let tree = graph_lines_shown(
            &rows(),
            GraphShape {
                links: 10,
                tree: true,
            },
            &[true, false, true, true],
        );
        let mut kept = pairs(&tree);
        kept.sort_by_key(|pair| (pair.0, pair.1));
        assert_eq!(kept, [(0, 2, 0.5), (2, 3, 0.95)]);
        let every = graph_lines_shown(&rows(), two, &[true; 4]);
        assert_eq!(every, graph_lines(&rows(), two));
        let short = graph_lines_shown(&rows(), two, &[true]);
        assert_eq!(short, graph_lines(&rows(), two), "points past `shown` show");
        let none = graph_lines_shown(&rows(), two, &[false; 4]);
        assert!(none.lines.is_empty());
    }

    fn info(vectors: usize, max_limit: Option<usize>) -> CollectionInfo {
        CollectionInfo {
            name: "c".into(),
            points: Some(600),
            status: None,
            created: None,
            vectors: (0..vectors)
                .map(|_| VectorInfo {
                    name: None,
                    size: Some(4),
                    distance: Some("Cosine".into()),
                    multi: false,
                    sparse: false,
                })
                .collect(),
            indexes: vec![],
            max_limit,
            json: String::new(),
        }
    }

    fn query(points: usize) -> MapQuery {
        MapQuery {
            collection: "c".into(),
            vector: None,
            points,
            filter: None,
        }
    }

    #[test]
    fn the_collections_limit_lowers_the_points_before_anything_is_sent() {
        assert_eq!(points_to_ask(&info(1, None), &query(5_000)), Ok(5_000));
        assert_eq!(points_to_ask(&info(1, Some(1_500)), &query(5_000)), Ok(100));
        assert_eq!(
            points_to_ask(&info(1, Some(150_000)), &query(2_000)),
            Ok(2_000)
        );
        assert_eq!(points_to_ask(&info(1, Some(150)), &query(500)), Ok(10));
        assert_eq!(
            points_to_ask(&info(1, Some(149)), &query(500)),
            Err(Error::Map(MapProblem::LimitTooLow { most: 149 }))
        );
        assert_eq!(
            points_to_ask(&info(0, None), &query(500)),
            Err(Error::Map(MapProblem::NoVectors))
        );
        assert!(matches!(
            points_to_ask(&info(1, None), &query(9)),
            Err(Error::InvalidConfig(_))
        ));
    }

    #[tokio::test]
    async fn placing_a_graph_reports_progress_and_keeps_pinned_points() {
        let lines = graph_lines(
            &rows(),
            GraphShape {
                links: 2,
                tree: false,
            },
        )
        .lines;
        let mut run = place_graph(4, lines.clone(), vec![]);
        let mut percents = Vec::new();
        while run.changed().await {
            if let MapStage::Placing { percent, .. } = run.stage() {
                percents.push(percent);
            }
        }
        assert!(
            percents.windows(2).all(|pair| pair[0] <= pair[1]),
            "{percents:?}"
        );
        let places = run.finish().await.unwrap();
        assert_eq!(places.len(), 4);
        assert!(places.iter().flatten().all(|x| (0.0..=1.0).contains(x)));
        let mut lines = lines;
        lines.push(Edge {
            a: 4,
            b: 3,
            closeness: 0.9,
        });
        let pinned: Vec<Option<[f32; 2]>> = places
            .iter()
            .map(|p| Some([p[0] * 100.0, p[1] * 100.0]))
            .chain([None])
            .collect();
        let grown = place_graph(5, lines, pinned.clone())
            .finish()
            .await
            .unwrap();
        for (found, pinned) in grown.iter().zip(&pinned[..4]) {
            assert_eq!(Some(*found), *pinned);
        }
        assert!(grown[4].iter().all(|x| x.is_finite()));
    }

    #[tokio::test]
    async fn a_cancelled_placing_says_so() {
        let lines: Vec<Edge> = (0..400)
            .map(|i| Edge {
                a: i,
                b: (i + 1) % 400,
                closeness: 1.0,
            })
            .collect();
        let run = place_graph(400, lines, vec![]);
        run.cancel();
        assert_eq!(run.finish().await, Err(Error::Cancelled));
    }
}

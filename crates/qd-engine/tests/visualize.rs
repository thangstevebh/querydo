//! The Visualize part through the engine: maps and graphs of `qd_test_clusters` on the Qdrant 1.20
//! of `docker/compose.yml`, their stages, cancel and a strict collection. The times are in
//! `visualize_times.rs`, which runs alone.

#[path = "../../qd-driver-qdrant/tests/common/clusters.rs"]
#[allow(dead_code)]
mod clusters;
#[path = "common/qdrant.rs"]
mod setup;

use std::time::{Duration, Instant};

use qd_core::{Error, MapProblem, MapQuery, PointFilter, PointId, PointMap, Similar};
use qd_engine::{
    Edge, Engine, GraphShape, MapRun, MapStage, PointsHandle, Settings, graph_lines, place_graph,
};
use tokio::sync::OnceCell;

/// `qd_test_clusters` again, at most 300 a request: 20 points of 15 neighbours each.
const STRICT: &str = "qd_test_clusters_strict";
const STRICT_LIMIT: usize = 300;

async fn ensure_clusters(handle: &PointsHandle, name: &str, max_limit: Option<usize>) {
    if let Ok(info) = handle.collection(name).await
        && info.points == Some(clusters::POINTS)
        && info.max_limit == max_limit
        && let Ok(Some(one)) = handle.point(name, PointId::Number(1), false).await
        && one.payload.contains(clusters::SETUP)
    {
        return;
    }
    let path = format!("/collections/{name}");
    setup::admin("DELETE", &path, "").await;
    let strict = max_limit.map_or(String::new(), |most| {
        format!(r#","strict_mode_config":{{"enabled":true,"max_query_limit":{most}}}"#)
    });
    setup::ok(
        "PUT",
        &path,
        format!(r#"{{"vectors":{}{strict}}}"#, clusters::VECTORS),
    )
    .await;
    for (key, kind) in clusters::INDEXES {
        setup::ok(
            "PUT",
            &format!("{path}/index?wait=true"),
            format!(r#"{{"field_name":"{key}","field_schema":"{kind}"}}"#),
        )
        .await;
    }
    let ids: Vec<u64> = (1..=clusters::POINTS).collect();
    for batch in ids.chunks(300) {
        let points: Vec<String> = batch.iter().map(|id| clusters::point(*id)).collect();
        setup::ok(
            "PUT",
            &format!("{path}/points?wait=true"),
            format!(r#"{{"points":[{}]}}"#, points.join(",")),
        )
        .await;
    }
}

/// A handle on the collections the tests read, made once per run.
async fn ready() -> (Engine, PointsHandle) {
    static MADE: OnceCell<()> = OnceCell::const_new();
    let engine = Engine::with_default_drivers(Settings::default());
    let (config, secrets) = setup::settings();
    let handle = engine
        .open_points(&config, &secrets)
        .await
        .unwrap_or_else(|error| panic!("{error}; start Qdrant with docker compose"));
    MADE.get_or_init(|| async {
        ensure_clusters(&handle, clusters::NAME, None).await;
        ensure_clusters(&handle, STRICT, Some(STRICT_LIMIT)).await;
        setup::ensure(&handle).await;
    })
    .await;
    (engine, handle)
}

fn query(collection: &str, vector: Option<&str>, points: usize) -> MapQuery {
    MapQuery {
        collection: collection.into(),
        vector: vector.map(str::to_owned),
        points,
        filter: None,
    }
}

fn number(id: &PointId) -> u64 {
    match id {
        PointId::Number(number) => *number,
        other => panic!("{other:?}"),
    }
}

/// Every stage the run went through that the test saw, then its result.
async fn stages<T>(mut run: MapRun<T>) -> (Vec<MapStage>, qd_core::Result<T>) {
    let mut seen = vec![run.stage()];
    while run.changed().await {
        seen.push(run.stage());
    }
    (seen, run.finish().await)
}

/// The share of each point's `k` nearest on the plane that `same` says belong with it.
fn share(places: &[[f32; 2]], k: usize, same: impl Fn(usize, usize) -> bool) -> (f32, f32) {
    let mut all = 0;
    let mut least = 1.0_f32;
    for (i, p) in places.iter().enumerate() {
        let mut others: Vec<(f32, usize)> = places
            .iter()
            .enumerate()
            .filter(|&(j, _)| j != i)
            .map(|(j, q)| ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2), j))
            .collect();
        others.sort_by(|a, b| a.0.total_cmp(&b.0));
        let found = others[..k].iter().filter(|(_, j)| same(i, *j)).count();
        all += found;
        least = least.min(found as f32 / k as f32);
    }
    (all as f32 / (places.len() * k) as f32, least)
}

fn assert_unit(places: &[[f32; 2]]) {
    for p in places {
        assert!(
            p.iter().all(|x| x.is_finite() && (0.0..=1.0).contains(x)),
            "{p:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_map_keeps_the_groups_apart_and_says_what_it_read() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(clusters::NAME).await.unwrap();
    let (seen, found) = stages(handle.map(info, query(clusters::NAME, Some("dense"), 1_000))).await;
    let map = found.unwrap();
    assert_eq!(seen.first(), Some(&MapStage::Reading));
    assert_eq!(seen.last(), Some(&MapStage::Done));
    let percents: Vec<u8> = seen
        .iter()
        .filter_map(|stage| match stage {
            MapStage::Placing { percent, .. } => Some(*percent),
            _ => None,
        })
        .collect();
    assert!(!percents.is_empty());
    assert!(
        percents.windows(2).all(|pair| pair[0] <= pair[1]),
        "{percents:?}"
    );
    let snapshot = seen.iter().find_map(|stage| match stage {
        MapStage::Placing {
            places: Some(places),
            ..
        } => Some(places.clone()),
        _ => None,
    });
    if let Some(snapshot) = snapshot {
        assert_eq!(snapshot.len(), 600);
        assert_unit(&snapshot);
    }

    let ids: Vec<u64> = map.ids().iter().map(number).collect();
    assert_eq!(
        ids,
        (1..=600).collect::<Vec<u64>>(),
        "every point, in id order"
    );
    assert_eq!(map.places.len(), 600);
    assert_unit(&map.places);
    for (id, payload) in ids.iter().zip(&map.payloads) {
        assert!(payload.contains(&format!(r#""n":{id}"#)), "{id}: {payload}");
    }
    assert_eq!(
        (map.matching, map.without_vector, map.asked),
        (600, Some(0), 1_000)
    );
    assert!(map.read > Duration::ZERO && map.placed > Duration::ZERO);
    assert!(map.neighbours.higher_is_nearer);
    assert_eq!(map.neighbours.rows.len(), 600 * 15);

    let group = |i: usize| clusters::group(ids[i]);
    let (groups, least) = share(&map.places, 15, |i, j| group(i) == group(j));
    assert!(
        groups >= 0.95,
        "{groups} of the 15 nearest in the same group"
    );
    assert!(least >= 0.8, "the worst point has {least}");
    let kinds: Vec<usize> = (0..600).filter(|&i| group(i) == 4).collect();
    let kind_places: Vec<[f32; 2]> = kinds.iter().map(|&i| map.places[i]).collect();
    let sub = |i: usize| clusters::sub(ids[kinds[i]]);
    let (subs, _) = share(&kind_places, 10, |i, j| sub(i) == sub(j));
    assert!(subs >= 0.8, "{subs} of the 10 nearest of the same kind");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_points_give_the_same_places_bit_for_bit() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(clusters::NAME).await.unwrap();
    let mut seen: Vec<PointMap> = Vec::new();
    for _ in 0..2 {
        let run = handle.map(info.clone(), query(clusters::NAME, Some("dense"), 5_000));
        seen.push(run.finish().await.unwrap());
    }
    let bits = |map: &PointMap| -> Vec<[u32; 2]> {
        map.places
            .iter()
            .map(|p| [p[0].to_bits(), p[1].to_bits()])
            .collect()
    };
    assert_eq!(bits(&seen[0]), bits(&seen[1]));
}

#[tokio::test(flavor = "multi_thread")]
async fn points_without_the_vector_are_left_out_and_counted() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(clusters::NAME).await.unwrap();
    let map = handle
        .map(info, query(clusters::NAME, Some("manhattan"), 1_000))
        .finish()
        .await
        .unwrap();
    assert_eq!(map.ids().len(), 588);
    assert!(
        map.ids()
            .iter()
            .all(|id| clusters::has_manhattan(number(id)))
    );
    assert_eq!(
        (map.matching, map.without_vector),
        (600, Some(clusters::WITHOUT_MANHATTAN))
    );
    assert!(
        !map.neighbours.higher_is_nearer,
        "Manhattan scores are distances"
    );
    let ids: Vec<u64> = map.ids().iter().map(number).collect();
    let (groups, _) = share(&map.places, 15, |i, j| {
        clusters::group(ids[i]) == clusters::group(ids[j])
    });
    assert!(groups >= 0.95, "{groups}");
}

#[tokio::test(flavor = "multi_thread")]
async fn too_few_points_stop_before_placing() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(clusters::NAME).await.unwrap();
    let filtered = |vector: &str, filter: &str| MapQuery {
        filter: Some(PointFilter::Json(filter.into())),
        ..query(clusters::NAME, Some(vector), 1_000)
    };
    for (asked, found) in [
        (filtered("dense", r#"{"must":[{"has_id":[1,300,599]}]}"#), 3),
        (
            filtered(
                "dense",
                r#"{"must":[{"key":"group","match":{"value":99}}]}"#,
            ),
            0,
        ),
        // Twelve points pass; ten of them have no `manhattan`.
        (
            filtered(
                "manhattan",
                r#"{"must":[{"has_id":[1,2,50,100,150,200,250,300,350,400,450,500]}]}"#,
            ),
            2,
        ),
    ] {
        let (seen, result) = stages(handle.map(info.clone(), asked)).await;
        let error = result.err().unwrap();
        assert_eq!(error, Error::Map(MapProblem::TooFew { found }));
        assert!(
            !seen
                .iter()
                .any(|stage| matches!(stage, MapStage::Placing { .. })),
            "{seen:?}"
        );
    }
    assert_eq!(
        handle
            .map(info, filtered("dense", r#"{"must":[{"has_id":[1]}]}"#))
            .finish()
            .await
            .err()
            .unwrap()
            .to_string(),
        "1 point to place; at least 10 are needed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_strict_collection_gets_as_many_points_as_its_limit_allows() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(STRICT).await.unwrap();
    assert_eq!(info.max_limit, Some(STRICT_LIMIT));
    let map = handle
        .map(info, query(STRICT, Some("dense"), 1_000))
        .finish()
        .await
        .unwrap();
    assert_eq!((map.asked, map.ids().len()), (20, 20));
    assert_eq!(map.payloads.len(), 20);
    assert!(map.payloads.iter().all(|payload| payload.contains("group")));
    assert_unit(&map.places);
}

async fn wait_for_placing<T>(run: &mut MapRun<T>) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !matches!(run.stage(), MapStage::Placing { .. }) {
            assert!(run.changed().await, "ended before placing");
        }
    })
    .await
    .expect("placing did not start in time");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_stops_the_placing_and_the_handle_reads_on() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(setup::NAME).await.unwrap();
    let mut run = handle.map(info.clone(), query(setup::NAME, None, 5_000));
    wait_for_placing(&mut run).await;
    let at = Instant::now();
    handle.cancel().await.unwrap();
    assert_eq!(run.finish().await, Err(Error::Cancelled));
    let stopped = at.elapsed();
    assert!(stopped < Duration::from_millis(100), "{stopped:?}");

    let mut run = handle.map(info.clone(), query(setup::NAME, None, 5_000));
    wait_for_placing(&mut run).await;
    let at = Instant::now();
    run.cancel();
    assert_eq!(run.finish().await, Err(Error::Cancelled));
    // The request under way ends first, and the placing alone would take a second.
    let stopped = at.elapsed();
    assert!(stopped < Duration::from_millis(500), "{stopped:?}");

    let dropped = handle.map(info.clone(), query(setup::NAME, None, 5_000));
    drop(dropped);
    assert_eq!(
        handle.count(setup::NAME, None).await.unwrap(),
        setup::POINTS
    );
    let clusters = handle.collection(clusters::NAME).await.unwrap();
    let map = handle
        .map(clusters, query(clusters::NAME, Some("dense"), 500))
        .finish()
        .await
        .unwrap();
    assert_eq!(map.ids().len(), 500);
}

/// The payloads come in the placing stage once read, long before the places end, and stay there
/// round after round; the result has the same.
#[tokio::test(flavor = "multi_thread")]
async fn the_payloads_come_while_the_points_are_placed() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(setup::NAME).await.unwrap();
    // 2,000: three maps of 5,000 at once take more than the 1 GB of the test stack's Qdrant.
    let mut run = handle.map(info, query(setup::NAME, None, 2_000));
    let payloads_of = |stage: MapStage| match stage {
        MapStage::Placing { payloads, .. } => payloads,
        _ => None,
    };
    let read = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(read) = payloads_of(run.stage()) {
                return read;
            }
            assert!(run.changed().await, "ended without the payloads");
        }
    })
    .await
    .expect("the payloads did not come in time");
    let mut later = 0;
    while run.changed().await {
        match run.stage() {
            MapStage::Placing { payloads, .. } => {
                assert!(payloads.is_some_and(|kept| std::sync::Arc::ptr_eq(&kept, &read)));
                later += 1;
            }
            MapStage::Reading => panic!("back to reading"),
            MapStage::Done => {}
        }
    }
    assert!(later > 0, "the placing went on after the payloads came");
    let map = run.finish().await.unwrap();
    assert_eq!(read.len(), map.places.len());
    assert_eq!(&read[..], &map.payloads[..]);
}

/// Parts of the graph `lines` make of `n` points.
fn parts(n: usize, lines: &[Edge]) -> usize {
    let mut root: Vec<usize> = (0..n).collect();
    fn find(root: &mut [usize], mut i: usize) -> usize {
        while root[i] != i {
            root[i] = root[root[i]];
            i = root[i];
        }
        i
    }
    let mut count = n;
    for line in lines {
        let (a, b) = (
            find(&mut root, line.a as usize),
            find(&mut root, line.b as usize),
        );
        if a != b {
            root[a] = b;
            count -= 1;
        }
    }
    count
}

#[tokio::test(flavor = "multi_thread")]
async fn a_graph_links_each_point_to_its_nearest_and_a_tree_keeps_n_minus_parts() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(clusters::NAME).await.unwrap();
    let shape = GraphShape {
        links: 5,
        tree: false,
    };
    let (seen, found) =
        stages(handle.graph(info, query(clusters::NAME, Some("dense"), 300), shape)).await;
    let graph = found.unwrap();
    assert!(
        seen.iter()
            .any(|stage| matches!(stage, MapStage::Placing { .. }))
    );
    let n = graph.map.ids().len();
    assert_eq!(n, 300);
    assert_unit(&graph.map.places);
    assert_eq!(graph.lines, graph_lines(&graph.map.neighbours, shape));
    assert_eq!(graph.lines.links_in.iter().sum::<u32>(), 300 * 5);
    let lines = &graph.lines.lines;
    assert!(lines.iter().all(|line| line.a < line.b));
    let mut pairs: Vec<(u32, u32)> = lines.iter().map(|line| (line.a, line.b)).collect();
    pairs.dedup();
    assert_eq!(pairs.len(), lines.len(), "one line a pair");
    let ids: Vec<u64> = graph.map.ids().iter().map(number).collect();
    let within = lines
        .iter()
        .filter(|line| {
            clusters::group(ids[line.a as usize]) == clusters::group(ids[line.b as usize])
        })
        .count();
    assert!(
        within * 100 >= lines.len() * 95,
        "{within} of {}",
        lines.len()
    );
    let (groups, _) = share(&graph.map.places, 15, |i, j| {
        clusters::group(ids[i]) == clusters::group(ids[j])
    });
    assert!(groups >= 0.9, "{groups}");

    let tree = graph_lines(
        &graph.map.neighbours,
        GraphShape {
            links: 5,
            tree: true,
        },
    );
    let pieces = parts(n, lines);
    assert_eq!(tree.lines.len(), n - pieces);
    assert_eq!(parts(n, &tree.lines), pieces);
    assert_eq!(tree.links_in, graph.lines.links_in);
    let placed = place_graph(n, tree.lines, vec![]).finish().await.unwrap();
    assert_eq!(placed.len(), n);
    assert_unit(&placed);
}

fn similar(to: u64, vector: &str, limit: usize) -> Similar {
    Similar {
        to: PointId::Number(to),
        vector: Some(vector.into()),
        limit,
        exact: false,
    }
}

/// Add 10 similar of a graph: the nearest first, without the point itself, each with its payload as
/// the server wrote it; mostly of the point's own group.
#[tokio::test(flavor = "multi_thread")]
async fn similar_points_come_with_their_payloads() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(clusters::NAME).await.unwrap();
    let found = handle
        .similar(info.clone(), similar(7, "dense", 10), None)
        .await
        .unwrap();
    assert_eq!(found.len(), 10);
    let ids: Vec<u64> = found.iter().map(|point| number(&point.id)).collect();
    assert!(!ids.contains(&7), "{ids:?}");
    assert!(
        found.windows(2).all(|two| two[0].score >= two[1].score),
        "Cosine: best first"
    );
    let same = ids
        .iter()
        .filter(|id| clusters::group(**id) == clusters::group(7))
        .count();
    assert!(same >= 9, "{same} of 10 in the group of 7");
    for point in &found {
        let read = handle
            .point(clusters::NAME, point.id.clone(), false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(point.payload, read.payload);
    }

    let found = handle
        .similar(info.clone(), similar(7, "manhattan", 5), None)
        .await
        .unwrap();
    assert_eq!(found.len(), 5);
    assert!(
        found.windows(2).all(|two| two[0].score <= two[1].score),
        "Manhattan: a distance, nearest first"
    );
    assert!(
        found
            .iter()
            .all(|point| clusters::has_manhattan(number(&point.id)))
    );
}

/// The filter of the strip holds, the server may give fewer than asked, and a collection that
/// allows 300 a request answers too.
#[tokio::test(flavor = "multi_thread")]
async fn similar_points_keep_the_filter_and_may_be_fewer() {
    let (_engine, handle) = ready().await;
    let info = handle.collection(clusters::NAME).await.unwrap();
    let filter = PointFilter::Json(r#"{"must":[{"key":"group","match":{"value":3}}]}"#.into());
    let found = handle
        .similar(info.clone(), similar(7, "dense", 10), Some(filter))
        .await
        .unwrap();
    assert_eq!(found.len(), 10);
    assert!(
        found
            .iter()
            .all(|point| clusters::group(number(&point.id)) == 3)
    );

    let few = PointFilter::Json(r#"{"must":[{"has_id":[7,8,9,400]}]}"#.into());
    let found = handle
        .similar(info.clone(), similar(7, "dense", 10), Some(few))
        .await
        .unwrap();
    let mut ids: Vec<u64> = found.iter().map(|point| number(&point.id)).collect();
    ids.sort();
    assert_eq!(ids, [8, 9, 400]);

    let none = PointFilter::Json(r#"{"must":[{"has_id":[7]}]}"#.into());
    let found = handle
        .similar(info.clone(), similar(7, "dense", 10), Some(none))
        .await
        .unwrap();
    assert!(found.is_empty());

    let strict = handle.collection(STRICT).await.unwrap();
    let found = handle
        .similar(strict, similar(7, "dense", 10), None)
        .await
        .unwrap();
    assert_eq!(found.len(), 10);
    assert!(found.iter().all(|point| point.payload.contains("group")));
}

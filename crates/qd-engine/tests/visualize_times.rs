//! The times on the 10,000 points of `qd_test_engine`, whose vectors repeat: every line weighs the
//! same, the slowest case for UMAP. A file of its own, so no other test of the engine shares the
//! server or the processor with it.

#[path = "common/qdrant.rs"]
mod setup;

use std::time::{Duration, Instant};

use qd_core::MapQuery;
use qd_engine::{Engine, GraphShape, Settings};

fn query(points: usize) -> MapQuery {
    MapQuery {
        collection: setup::NAME.into(),
        vector: None,
        points,
        filter: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn maps_and_graphs_are_placed_within_the_times_of_section_2() {
    let engine = Engine::with_default_drivers(Settings::default());
    let (config, secrets) = setup::settings();
    let handle = engine
        .open_points(&config, &secrets)
        .await
        .unwrap_or_else(|error| panic!("{error}; start Qdrant with docker compose"));
    setup::ensure(&handle).await;
    let info = handle.collection(setup::NAME).await.unwrap();
    let mut times = Vec::new();
    for (points, cap) in [(1_000, 1), (5_000, 5)] {
        let at = Instant::now();
        let map = handle
            .map(info.clone(), query(points))
            .finish()
            .await
            .unwrap();
        let took = at.elapsed();
        assert_eq!(map.ids().len(), points);
        times.push(format!(
            "map {points}: {took:?} (read {:?}, placed {:?})",
            map.read, map.placed
        ));
        assert!(took < Duration::from_secs(cap), "{times:?}");
    }
    let at = Instant::now();
    let graph = handle
        .graph(
            info,
            query(500),
            GraphShape {
                links: 10,
                tree: false,
            },
        )
        .finish()
        .await
        .unwrap();
    let took = at.elapsed();
    times.push(format!(
        "graph 500: {took:?} (read {:?}, placed {:?})",
        graph.map.read, graph.map.placed
    ));
    eprintln!("{times:#?}");
    assert!(took < Duration::from_secs(1), "{times:?}");
}

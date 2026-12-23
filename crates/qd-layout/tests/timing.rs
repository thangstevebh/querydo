//! How long placing takes. Off by default and meant for a
//! release build, on a machine without other load:
//! `cargo test --release -p qd-layout --test timing -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use qd_layout::{Edge, Flow, Neighbour, force, umap};

/// Points on a ring of groups, each the `k` nearest of the others in its group and a few of
/// the next group: as many lines per point as the server gives, without its time.
fn rows(n: usize, k: usize) -> Vec<Neighbour> {
    let group = 50;
    let mut out = Vec::with_capacity(n * k);
    for i in 0..n {
        let start = i / group * group;
        for step in 1..=k {
            let j = if step % 5 == 0 {
                (start + group + step) % n
            } else {
                start + (i - start + step) % group.min(n - start)
            };
            out.push(Neighbour {
                from: i as u32,
                to: j as u32,
                distance: step as f32 * 0.01,
            });
        }
    }
    out
}

fn timed<T>(run: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = run();
    (out, start.elapsed())
}

#[test]
#[ignore = "timing: a release build on a quiet machine"]
fn umap_and_force_times() {
    for n in [1_000, 2_000, 5_000] {
        let near = rows(n, 15);
        let (places, took) = timed(|| umap(n, &near, 42, &mut |_| Flow::Go));
        assert_eq!(places.unwrap().len(), n);
        println!("umap {n} points, 15 each: {took:?}");
    }
    let near = rows(500, 10);
    let edges: Vec<Edge> = near
        .iter()
        .map(|n| Edge {
            a: n.from,
            b: n.to,
            closeness: -n.distance,
        })
        .collect();
    let (places, took) = timed(|| force(500, &edges, &[], 42, &mut |_| Flow::Go));
    assert_eq!(places.unwrap().len(), 500);
    println!("force 500 points, 10 lines each: {took:?}");
}

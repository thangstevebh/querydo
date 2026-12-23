//! Clusters known in advance come apart, the same seed gives the same places, a stop ends after one
//! round, and odd input gives finite places.

use qd_layout::{Edge, Flow, Neighbour, SNAPSHOT_EVERY, Step, force, spanning_forest, umap};

/// Points in `dims` dimensions around a few centres, and the group of each. Group 4 has two
/// kinds, around two centres close to each other.
struct Blobs {
    points: Vec<Vec<f32>>,
    group: Vec<usize>,
    kind: Vec<usize>,
}

struct Lcg(u64);

impl Lcg {
    fn unit(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }

    fn normal(&mut self) -> f32 {
        let (u, v) = (self.unit(), self.unit());
        (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
    }
}

fn blobs(per_group: usize, dims: usize, seed: u64) -> Blobs {
    let mut rng = Lcg(seed);
    let mut centres: Vec<Vec<f32>> = (0..5)
        .map(|_| (0..dims).map(|_| rng.normal() * 10.0).collect())
        .collect();
    let mut second = centres[4].clone();
    second[0] += 4.0;
    centres.push(second);
    let mut blobs = Blobs {
        points: Vec::new(),
        group: Vec::new(),
        kind: Vec::new(),
    };
    for g in 0..5 {
        for i in 0..per_group {
            let c = if g == 4 && i % 2 == 1 { 5 } else { g };
            blobs
                .points
                .push(centres[c].iter().map(|x| x + rng.normal()).collect());
            blobs.group.push(g);
            blobs.kind.push(c);
        }
    }
    blobs
}

fn distance(p: &[f32], q: &[f32]) -> f32 {
    p.iter()
        .zip(q)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>()
        .sqrt()
}

/// The `k` nearest of each point, as the server's matrix gives them.
fn nearest(points: &[Vec<f32>], k: usize) -> Vec<Neighbour> {
    let mut out = Vec::new();
    for (i, p) in points.iter().enumerate() {
        let mut row: Vec<(usize, f32)> = points
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(j, q)| (j, distance(p, q)))
            .collect();
        row.sort_by(|a, b| a.1.total_cmp(&b.1));
        for &(j, d) in row.iter().take(k) {
            out.push(Neighbour {
                from: i as u32,
                to: j as u32,
                distance: d,
            });
        }
    }
    out
}

/// Of the `k` nearest places of each place, the share in the same group.
fn purity(places: &[[f32; 2]], group: &[usize], k: usize) -> f32 {
    let planar: Vec<Vec<f32>> = places.iter().map(|p| p.to_vec()).collect();
    let near = nearest(&planar, k);
    let same = near
        .iter()
        .filter(|n| group[n.from as usize] == group[n.to as usize])
        .count();
    same as f32 / near.len() as f32
}

fn go(_: Step<'_>) -> Flow {
    Flow::Go
}

fn assert_finite_unit(places: &[[f32; 2]]) {
    for p in places {
        for x in p {
            assert!(x.is_finite() && (0.0..=1.0).contains(x), "{p:?}");
        }
    }
}

#[test]
fn umap_pulls_known_groups_apart() {
    let blobs = blobs(80, 12, 7);
    let places = umap(blobs.points.len(), &nearest(&blobs.points, 15), 42, &mut go).unwrap();
    assert_eq!(places.len(), 400);
    assert_finite_unit(&places);
    let share = purity(&places, &blobs.group, 15);
    assert!(share >= 0.95, "{share}");
    let kinds = purity(&places, &blobs.kind, 10);
    assert!(
        kinds >= 0.8,
        "the two kinds of group 4 stay apart too: {kinds}"
    );
}

#[test]
fn umap_with_the_same_seed_gives_the_same_places_bit_for_bit() {
    let blobs = blobs(30, 6, 3);
    let near = nearest(&blobs.points, 15);
    let bits = |places: Vec<[f32; 2]>| -> Vec<u32> {
        places.iter().flatten().map(|x| x.to_bits()).collect()
    };
    let a = bits(umap(150, &near, 9, &mut go).unwrap());
    let b = bits(umap(150, &near, 9, &mut go).unwrap());
    let c = bits(umap(150, &near, 10, &mut go).unwrap());
    assert_eq!(a, b);
    assert_ne!(a, c, "another seed, another picture");
}

#[test]
fn a_stop_ends_umap_and_force_after_the_round_it_is_said() {
    let blobs = blobs(20, 4, 1);
    let near = nearest(&blobs.points, 15);
    let mut rounds = 0;
    let stopped = umap(100, &near, 1, &mut |_| {
        rounds += 1;
        Flow::Stop
    });
    assert!(stopped.is_none());
    assert_eq!(rounds, 1);

    let edges = lines(&near, 5);
    let mut rounds = 0;
    let stopped = force(100, &edges, &[], 1, &mut |_| {
        rounds += 1;
        if rounds == 3 { Flow::Stop } else { Flow::Go }
    });
    assert!(stopped.is_none());
    assert_eq!(rounds, 3);
}

#[test]
fn progress_rises_and_snapshots_come_every_ten_rounds() {
    let blobs = blobs(20, 4, 2);
    let near = nearest(&blobs.points, 15);
    for placer in ["umap", "force"] {
        let mut seen = Vec::new();
        let mut snapshots = Vec::new();
        let mut progress = |step: Step<'_>| {
            seen.push((step.done, step.total, step.percent()));
            if let Some(places) = step.places {
                assert_eq!(places.len(), 100);
                assert!(places.iter().flatten().all(|x| x.is_finite()));
                snapshots.push(step.done);
            }
            Flow::Go
        };
        match placer {
            "umap" => umap(100, &near, 1, &mut progress),
            _ => force(100, &lines(&near, 5), &[], 1, &mut progress),
        }
        .unwrap();
        let total = seen[0].1;
        assert_eq!(seen.len(), total, "{placer}");
        assert!(seen.windows(2).all(|w| w[0].0 < w[1].0 && w[0].2 <= w[1].2));
        assert_eq!(seen.last().unwrap().2, 100);
        let expected: Vec<usize> = (1..total).filter(|d| d % SNAPSHOT_EVERY == 0).collect();
        assert_eq!(snapshots, expected, "{placer}");
    }
}

#[test]
fn umap_takes_odd_input_and_gives_finite_places() {
    let cases: Vec<(&str, usize, Vec<Neighbour>)> = vec![
        ("no points", 0, vec![]),
        ("one point", 1, vec![]),
        ("two points", 2, vec![nb(0, 1, 0.1), nb(1, 0, 0.1)]),
        (
            "points in one place",
            4,
            (0..4)
                .flat_map(|i| (0..4).filter(move |j| *j != i).map(move |j| nb(i, j, 0.0)))
                .collect(),
        ),
        (
            "every distance the same",
            5,
            (0..5)
                .flat_map(|i| (0..5).filter(move |j| *j != i).map(move |j| nb(i, j, 0.7)))
                .collect(),
        ),
        (
            "negative distances, as a Dot score turned round",
            3,
            vec![
                nb(0, 1, -12.0),
                nb(0, 2, -3.0),
                nb(1, 0, -12.0),
                nb(2, 0, -3.0),
            ],
        ),
        (
            "a point with no line",
            3,
            vec![nb(0, 1, 0.2), nb(1, 0, 0.2)],
        ),
    ];
    for (name, n, near) in cases {
        let places = umap(n, &near, 5, &mut go).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(places.len(), n, "{name}");
        assert_finite_unit(&places);
    }
}

#[test]
fn umap_keeps_groups_with_no_line_between_them_apart() {
    let blobs = blobs(40, 8, 11);
    let near: Vec<Neighbour> = nearest(&blobs.points, 15)
        .into_iter()
        .filter(|n| blobs.group[n.from as usize] == blobs.group[n.to as usize])
        .collect();
    let places = umap(200, &near, 4, &mut go).unwrap();
    assert!(purity(&places, &blobs.group, 10) >= 0.95);
}

#[test]
fn umap_takes_more_neighbours_asked_than_there_are_points() {
    let blobs = blobs(2, 3, 8);
    let near = nearest(&blobs.points, 50);
    assert_eq!(near.len(), 10 * 9);
    assert_finite_unit(&umap(10, &near, 2, &mut go).unwrap());
}

fn nb(from: u32, to: u32, distance: f32) -> Neighbour {
    Neighbour { from, to, distance }
}

/// The first `k` of each row as lines, one per pair, as the graph view draws them.
fn lines(near: &[Neighbour], k: usize) -> Vec<Edge> {
    let mut seen = std::collections::BTreeSet::new();
    let mut taken = std::collections::HashMap::<u32, usize>::new();
    let mut out = Vec::new();
    for n in near {
        let count = taken.entry(n.from).or_default();
        if *count == k {
            continue;
        }
        *count += 1;
        if seen.insert((n.from.min(n.to), n.from.max(n.to))) {
            out.push(Edge {
                a: n.from,
                b: n.to,
                closeness: -n.distance,
            });
        }
    }
    out
}

fn centre(places: &[[f32; 2]], members: impl Iterator<Item = usize>) -> [f32; 2] {
    let (mut sum, mut count) = ([0.0; 2], 0.0);
    for i in members {
        sum[0] += places[i][0];
        sum[1] += places[i][1];
        count += 1.0;
    }
    [sum[0] / count, sum[1] / count]
}

#[test]
fn force_keeps_each_group_together_and_its_parts_apart() {
    let blobs = blobs(40, 8, 21);
    let near = nearest(&blobs.points, 15);
    let mut edges = lines(&near, 5);
    edges.retain(|e| blobs.group[e.a as usize] == blobs.group[e.b as usize]);
    // One line joins groups 0 and 1; the other groups stay parts of their own.
    edges.push(Edge {
        a: 0,
        b: 40,
        closeness: 0.0,
    });
    let places = force(200, &edges, &[], 3, &mut go).unwrap();
    assert_finite_unit(&places);
    assert!(purity(&places, &blobs.group, 10) >= 0.95);

    let frame = |g: usize| {
        let members: Vec<usize> = (0..200).filter(|i| blobs.group[*i] == g).collect();
        let xs = members.iter().map(|&i| places[i][0]);
        let ys = members.iter().map(|&i| places[i][1]);
        (
            xs.clone().fold(f32::INFINITY, f32::min),
            xs.fold(f32::NEG_INFINITY, f32::max),
            ys.clone().fold(f32::INFINITY, f32::min),
            ys.fold(f32::NEG_INFINITY, f32::max),
        )
    };
    for (a, b) in [(1, 2), (2, 3), (3, 4), (2, 4)] {
        let (p, q) = (frame(a), frame(b));
        let apart = p.1 < q.0 || q.1 < p.0 || p.3 < q.2 || q.3 < p.2;
        assert!(
            apart,
            "groups {a} and {b} are separate parts and overlap: {p:?} {q:?}"
        );
    }
    let joined = {
        let (a, b) = (
            centre(&places, (0..200).filter(|i| blobs.group[*i] == 0)),
            centre(&places, (0..200).filter(|i| blobs.group[*i] == 1)),
        );
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
    };
    let spread = (0..200)
        .filter(|i| blobs.group[*i] == 0)
        .map(|i| {
            let c = centre(&places, (0..200).filter(|i| blobs.group[*i] == 0));
            ((places[i][0] - c[0]).powi(2) + (places[i][1] - c[1]).powi(2)).sqrt()
        })
        .fold(0.0, f32::max);
    assert!(
        joined < spread * 6.0,
        "the joined groups stand side by side: {joined} against {spread}"
    );
}

#[test]
fn force_with_the_same_seed_gives_the_same_places_bit_for_bit() {
    let blobs = blobs(20, 4, 5);
    let edges = lines(&nearest(&blobs.points, 15), 5);
    let a = force(100, &edges, &[], 7, &mut go).unwrap();
    let b = force(100, &edges, &[], 7, &mut go).unwrap();
    let bits = |p: &[[f32; 2]]| p.iter().flatten().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&a), bits(&b));
}

#[test]
fn pinned_points_stay_and_new_ones_land_by_the_point_they_join() {
    let blobs = blobs(20, 4, 6);
    let mut edges = lines(&nearest(&blobs.points, 15), 5);
    let placed = force(100, &edges, &[], 7, &mut go).unwrap();
    let mut pinned: Vec<Option<[f32; 2]>> = placed.iter().copied().map(Some).collect();
    for new in 100..110 {
        pinned.push(None);
        edges.push(Edge {
            a: 3,
            b: new,
            closeness: 0.9,
        });
    }
    let places = force(110, &edges, &pinned, 7, &mut go).unwrap();
    assert_eq!(&places[..100], &placed[..], "the old points did not move");
    let to = |i: usize, j: usize| {
        ((places[i][0] - places[j][0]).powi(2) + (places[i][1] - places[j][1]).powi(2)).sqrt()
    };
    let farthest_old = (0..100).map(|j| to(3, j)).fold(0.0, f32::max);
    for (new, place) in places.iter().enumerate().skip(100) {
        assert!(place.iter().all(|x| x.is_finite()));
        assert!(
            to(3, new) < farthest_old / 2.0,
            "point {new} is far from point 3"
        );
    }
}

#[test]
fn force_takes_odd_input() {
    let cases: Vec<(&str, usize, Vec<Edge>)> = vec![
        ("no points", 0, vec![]),
        ("one point", 1, vec![]),
        ("no lines", 5, vec![]),
        (
            "a line to itself and one to nowhere",
            2,
            vec![
                Edge {
                    a: 0,
                    b: 0,
                    closeness: 1.0,
                },
                Edge {
                    a: 0,
                    b: 9,
                    closeness: 1.0,
                },
            ],
        ),
        (
            "everyone in one part",
            30,
            (0..29)
                .map(|i| Edge {
                    a: i,
                    b: i + 1,
                    closeness: 1.0,
                })
                .collect(),
        ),
    ];
    for (name, n, edges) in cases {
        let places = force(n, &edges, &[], 1, &mut go).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(places.len(), n, "{name}");
        assert_finite_unit(&places);
    }
    let all_pinned = force(2, &[], &[Some([0.2, 0.3]), Some([0.9, 0.1])], 1, &mut go).unwrap();
    assert_eq!(all_pinned, vec![[0.2, 0.3], [0.9, 0.1]]);
}

#[test]
fn the_spanning_forest_keeps_n_minus_parts_lines_of_the_largest_total() {
    let mut rng = Lcg(99);
    for round in 0..200 {
        let n = 2 + (rng.unit() * 5.0) as usize;
        let m = (rng.unit() * 9.0) as usize;
        let edges: Vec<Edge> = (0..m)
            .map(|_| Edge {
                a: (rng.unit() * n as f32) as u32,
                b: (rng.unit() * n as f32) as u32,
                closeness: (rng.unit() * 4.0).round() / 4.0,
            })
            .filter(|e| e.a != e.b)
            .collect();
        let kept = spanning_forest(n, &edges);
        let parts = parts_of(n, &edges);
        assert_eq!(kept.len(), n - parts, "round {round}: {edges:?}");
        assert_eq!(parts_of(n, &kept), parts, "round {round}");
        let total = |es: &[Edge]| es.iter().map(|e| e.closeness).sum::<f32>();
        let best = (0u32..1 << edges.len())
            .map(|mask| {
                edges
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask >> i & 1 == 1)
                    .map(|(_, e)| *e)
                    .collect::<Vec<_>>()
            })
            .filter(|es| es.len() == n - parts && parts_of(n, es) == parts)
            .map(|es| total(&es))
            .fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(total(&kept), best, "round {round}: {edges:?}");
    }
}

fn parts_of(n: usize, edges: &[Edge]) -> usize {
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            i = parent[i];
        }
        i
    }
    for e in edges {
        let (a, b) = (
            root(&mut parent, e.a as usize),
            root(&mut parent, e.b as usize),
        );
        if a != b {
            parent[a] = b;
        }
    }
    (0..n).filter(|&i| root(&mut parent, i) == i).count()
}

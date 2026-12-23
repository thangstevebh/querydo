use crate::rng::Rng;
use crate::{Flow, Neighbour, Step, report, unit_square};

const EPOCHS: usize = 200;
const NEGATIVE_SAMPLES: f32 = 5.0;
/// The curve `1 / (1 + a·d²ᵇ)` for `min_dist` 0.1 and `spread` 1 with `b` held at 1, so no `powf`
/// runs in the inner loop.
const A: f32 = 1.8956;
const B: f32 = 1.0;

/// Places `n` points from the nearest points of each, by UMAP (McInnes, Healy, Melville 2018),
/// into 0..=1 on the longer axis. `None` when `progress` says stop, which it is asked after
/// every round.
pub fn umap(
    n: usize,
    neighbours: &[Neighbour],
    seed: u64,
    progress: &mut dyn FnMut(Step<'_>) -> Flow,
) -> Option<Vec<[f32; 2]>> {
    let mut edges = fuzzy_graph(n, neighbours);
    let mut rng = Rng::new(seed);
    let mut y: Vec<[f32; 2]> = (0..n)
        .map(|_| [rng.unit() * 20.0 - 10.0, rng.unit() * 20.0 - 10.0])
        .collect();
    let most = edges.iter().map(|e| e.2).fold(0.0, f32::max);
    edges.retain(|e| e.2 > 0.0 && e.2 >= most / EPOCHS as f32);
    let every: Vec<f32> = edges.iter().map(|e| most / e.2).collect();
    let every_negative: Vec<f32> = every.iter().map(|e| e / NEGATIVE_SAMPLES).collect();
    let mut next = every.clone();
    let mut next_negative = every_negative.clone();

    for epoch in 0..EPOCHS {
        let alpha = 1.0 - epoch as f32 / EPOCHS as f32;
        let now = epoch as f32;
        for (e, &(j, k, _)) in edges.iter().enumerate() {
            if next[e] > now {
                continue;
            }
            let (j, k) = (j as usize, k as usize);
            let d2 = distance2(y[j], y[k]);
            if d2 > 0.0 {
                let pull = -2.0 * A * B / (A * d2 + 1.0);
                for axis in 0..2 {
                    let step = clip(pull * (y[j][axis] - y[k][axis])) * alpha;
                    y[j][axis] += step;
                    y[k][axis] -= step;
                }
            }
            next[e] += every[e];
            let samples = ((now - next_negative[e]) / every_negative[e]).max(0.0) as usize;
            for _ in 0..samples {
                let k = rng.below(n);
                if k == j {
                    continue;
                }
                let d2 = distance2(y[j], y[k]);
                let push = if d2 > 0.0 {
                    2.0 * B / ((0.001 + d2) * (A * d2 + 1.0))
                } else {
                    0.0
                };
                for axis in 0..2 {
                    let step = if push > 0.0 {
                        clip(push * (y[j][axis] - y[k][axis]))
                    } else {
                        4.0
                    };
                    y[j][axis] += step * alpha;
                }
            }
            next_negative[e] += samples as f32 * every_negative[e];
        }
        if report(progress, epoch + 1, EPOCHS, || unit_square(&y)) == Flow::Stop {
            return None;
        }
    }
    Some(unit_square(&y))
}

fn distance2(p: [f32; 2], q: [f32; 2]) -> f32 {
    (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)
}

fn clip(x: f32) -> f32 {
    x.clamp(-4.0, 4.0)
}

/// A weight for each nearest point, measured from the row's own nearest, then `a + b − a·b` for the
/// two directions of a pair. Both directions come out, as UMAP moves each end in turn. Sorted, so
/// the same input gives the same order.
fn fuzzy_graph(n: usize, neighbours: &[Neighbour]) -> Vec<(u32, u32, f32)> {
    let mut rows: Vec<Vec<(u32, f32)>> = vec![Vec::new(); n];
    for nb in neighbours {
        let (from, to) = (nb.from as usize, nb.to as usize);
        if from != to && from < n && to < n && nb.distance.is_finite() {
            rows[from].push((nb.to, nb.distance));
        }
    }
    let mut directed: Vec<(u32, u32, f32)> = Vec::new();
    for (i, row) in rows.iter_mut().enumerate() {
        if row.is_empty() {
            continue;
        }
        row.sort_by_key(|p| p.0);
        row.dedup_by_key(|p| p.0);
        let rho = row.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        let sigma = sigma(row, rho);
        for &(j, d) in row.iter() {
            let over = d - rho;
            let w = if over <= 0.0 {
                1.0
            } else {
                (-over / sigma).exp()
            };
            directed.push((i as u32, j, w));
        }
    }
    directed.sort_by_key(|p| (p.0, p.1));
    let find = |i: u32, j: u32| {
        directed
            .binary_search_by(|e| (e.0, e.1).cmp(&(i, j)))
            .ok()
            .map(|at| directed[at].2)
    };
    let mut edges = Vec::with_capacity(directed.len() * 2);
    for &(i, j, w) in &directed {
        let back = find(j, i);
        let u = match back {
            Some(wt) => w + wt - w * wt,
            None => w,
        };
        edges.push((i, j, u));
        if back.is_none() {
            edges.push((j, i, u));
        }
    }
    edges.sort_by_key(|p| (p.0, p.1));
    edges
}

/// Halving until the weights of the row add up to log₂ k.
fn sigma(row: &[(u32, f32)], rho: f32) -> f32 {
    let target = (row.len() as f32).log2();
    let (mut low, mut high, mut mid) = (0.0_f32, f32::INFINITY, 1.0_f32);
    for _ in 0..64 {
        let sum: f32 = row
            .iter()
            .map(|&(_, d)| (-(d - rho).max(0.0) / mid).exp())
            .sum();
        if (sum - target).abs() < 1e-5 {
            break;
        }
        if sum > target {
            high = mid;
            mid = (low + high) / 2.0;
        } else {
            low = mid;
            mid = if high.is_finite() {
                (low + high) / 2.0
            } else {
                mid * 2.0
            };
        }
    }
    let mean = row.iter().map(|p| p.1 - rho).sum::<f32>() / row.len() as f32;
    mid.max(1e-3 * mean).max(f32::MIN_POSITIVE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nb(from: u32, to: u32, distance: f32) -> Neighbour {
        Neighbour { from, to, distance }
    }

    #[test]
    fn a_pair_named_both_ways_is_one_weight_in_each_direction() {
        let edges = fuzzy_graph(2, &[nb(0, 1, 0.5), nb(1, 0, 0.5)]);
        assert_eq!(edges, vec![(0, 1, 1.0), (1, 0, 1.0)]);
    }

    #[test]
    fn a_pair_named_one_way_still_moves_both_ends() {
        let edges = fuzzy_graph(3, &[nb(0, 1, 0.5), nb(0, 2, 0.9)]);
        let pairs: Vec<(u32, u32)> = edges.iter().map(|e| (e.0, e.1)).collect();
        assert_eq!(pairs, vec![(0, 1), (0, 2), (1, 0), (2, 0)]);
        assert!(edges[1].2 < edges[0].2, "the farther point weighs less");
    }

    #[test]
    fn adding_a_constant_to_a_row_changes_nothing() {
        let row = [nb(0, 1, 1.0), nb(0, 2, 2.0), nb(0, 3, 4.0)];
        let moved: Vec<Neighbour> = row
            .iter()
            .map(|n| nb(n.from, n.to, n.distance - 7.0))
            .collect();
        let (a, b) = (fuzzy_graph(4, &row), fuzzy_graph(4, &moved));
        for (p, q) in a.iter().zip(&b) {
            assert_eq!((p.0, p.1), (q.0, q.1));
            assert!((p.2 - q.2).abs() < 1e-5, "{p:?} {q:?}");
        }
    }

    #[test]
    fn self_entries_repeats_and_out_of_range_ids_are_dropped() {
        let edges = fuzzy_graph(
            2,
            &[
                nb(0, 0, 0.0),
                nb(0, 1, 0.3),
                nb(0, 1, 0.3),
                nb(0, 9, 0.1),
                nb(1, 0, f32::NAN),
            ],
        );
        assert_eq!(edges.len(), 2);
    }

    #[test]
    fn sigma_is_positive_when_every_distance_is_the_same() {
        let row = [(1, 2.0), (2, 2.0), (3, 2.0)];
        let s = sigma(&row, 2.0);
        assert!(s > 0.0 && s.is_finite());
    }
}

use crate::rng::Rng;
use crate::tree::Sets;
use crate::{Edge, Flow, Step, report, unit_square};

const ROUNDS: usize = 500;
/// The ideal length of a line, in the units placing works in.
const K: f32 = 16.0;
const PULL: f32 = 0.6;
const GRAVITY: f32 = 0.04;
const COOLING: f32 = 0.99;
/// Between two parts of the graph, once they are set out in rows.
const GAP: f32 = 4.0 * K;

/// Places the points of a graph by force (Fruchterman–Reingold): every two points of the same part
/// push apart, each line pulls its ends together. Each part is placed on its own, then the parts
/// are set out in rows, largest first, and the whole is scaled into 0..=1 on the longer axis.
///
/// When `pinned` holds places (same length as the points), those points stay where they are, the
/// others are placed around them in the same units as the pinned places, and the result is not
/// scaled: points added next to a placed graph keep the old ones still. `None` when `progress` says
/// stop, which it is asked after every round.
pub fn force(
    n: usize,
    edges: &[Edge],
    pinned: &[Option<[f32; 2]>],
    seed: u64,
    progress: &mut dyn FnMut(Step<'_>) -> Flow,
) -> Option<Vec<[f32; 2]>> {
    let lines: Vec<(usize, usize)> = edges
        .iter()
        .map(|e| (e.a as usize, e.b as usize))
        .filter(|&(a, b)| a != b && a < n && b < n)
        .collect();
    if pinned.len() == n && pinned.iter().any(Option::is_some) {
        return around_pinned(n, &lines, pinned, seed, progress);
    }
    let parts = parts(n, &lines);
    let mut rng = Rng::new(seed);
    let mut at = vec![[0.0_f32; 2]; n];
    let mut heat = Vec::with_capacity(parts.len());
    for part in &parts {
        let radius = (part.len() as f32).sqrt() * K * 0.8;
        for &i in part {
            let angle = rng.unit() * std::f32::consts::TAU;
            let r = rng.unit().sqrt() * radius;
            at[i] = [angle.cos() * r, angle.sin() * r];
        }
        heat.push(radius / 3.0);
    }
    let mut part_of = vec![0; n];
    for (p, part) in parts.iter().enumerate() {
        for &i in part {
            part_of[i] = p;
        }
    }
    let moving = vec![true; n];
    for round in 0..ROUNDS {
        let mut shift = vec![[0.0_f32; 2]; n];
        for part in &parts {
            push_apart(part, &at, &mut shift, &mut rng);
        }
        pull_lines(&lines, &at, &mut shift);
        for (i, s) in shift.iter_mut().enumerate() {
            s[0] -= at[i][0] * GRAVITY;
            s[1] -= at[i][1] * GRAVITY;
        }
        settle(&mut at, &shift, &moving, |i| heat[part_of[i]]);
        for h in &mut heat {
            *h = (*h * COOLING).max(0.3);
        }
        if report(progress, round + 1, ROUNDS, || {
            unit_square(&set_out(&parts, &at))
        }) == Flow::Stop
        {
            return None;
        }
    }
    Some(unit_square(&set_out(&parts, &at)))
}

fn around_pinned(
    n: usize,
    lines: &[(usize, usize)],
    pinned: &[Option<[f32; 2]>],
    seed: u64,
    progress: &mut dyn FnMut(Step<'_>) -> Flow,
) -> Option<Vec<[f32; 2]>> {
    let scale = K * (n as f32).sqrt() * 1.6;
    let mut rng = Rng::new(seed);
    let fixed: Vec<[f32; 2]> = pinned.iter().flatten().copied().collect();
    let centre = [
        fixed.iter().map(|p| p[0]).sum::<f32>() / fixed.len() as f32 * scale,
        fixed.iter().map(|p| p[1]).sum::<f32>() / fixed.len() as f32 * scale,
    ];
    let mut at = vec![centre; n];
    for (i, place) in pinned.iter().enumerate() {
        if let Some(p) = place {
            at[i] = [p[0] * scale, p[1] * scale];
        }
    }
    for i in 0..n {
        if pinned[i].is_some() {
            continue;
        }
        let near: Vec<[f32; 2]> = lines
            .iter()
            .filter_map(|&(a, b)| match (a == i, b == i) {
                (true, _) => pinned[b].map(|_| at[b]),
                (_, true) => pinned[a].map(|_| at[a]),
                _ => None,
            })
            .collect();
        let base = if near.is_empty() {
            centre
        } else {
            [
                near.iter().map(|p| p[0]).sum::<f32>() / near.len() as f32,
                near.iter().map(|p| p[1]).sum::<f32>() / near.len() as f32,
            ]
        };
        let angle = rng.unit() * std::f32::consts::TAU;
        at[i] = [base[0] + angle.cos() * K, base[1] + angle.sin() * K];
    }
    let moving: Vec<bool> = pinned.iter().map(Option::is_none).collect();
    let everyone: Vec<usize> = (0..n).collect();
    let mut heat = 2.0 * K;
    let unscaled = |at: &[[f32; 2]]| {
        at.iter()
            .map(|p| [p[0] / scale, p[1] / scale])
            .collect::<Vec<_>>()
    };
    for round in 0..ROUNDS {
        let mut shift = vec![[0.0_f32; 2]; n];
        push_apart(&everyone, &at, &mut shift, &mut rng);
        pull_lines(lines, &at, &mut shift);
        for (i, s) in shift.iter_mut().enumerate() {
            s[0] -= (at[i][0] - centre[0]) * GRAVITY;
            s[1] -= (at[i][1] - centre[1]) * GRAVITY;
        }
        settle(&mut at, &shift, &moving, |_| heat);
        heat = (heat * COOLING).max(0.3);
        if report(progress, round + 1, ROUNDS, || unscaled(&at)) == Flow::Stop {
            return None;
        }
    }
    let mut out = unscaled(&at);
    for (i, place) in pinned.iter().enumerate() {
        if let Some(p) = place {
            out[i] = *p;
        }
    }
    Some(out)
}

/// The points of each part of the graph, largest part first; a part's points in id order.
fn parts(n: usize, lines: &[(usize, usize)]) -> Vec<Vec<usize>> {
    let mut sets = Sets::new(n);
    for &(a, b) in lines {
        sets.join(a, b);
    }
    let mut by_root: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        let root = sets.root(i);
        by_root[root].push(i);
    }
    let mut parts: Vec<Vec<usize>> = by_root.into_iter().filter(|p| !p.is_empty()).collect();
    parts.sort_by(|p, q| q.len().cmp(&p.len()).then(p[0].cmp(&q[0])));
    parts
}

fn push_apart(part: &[usize], at: &[[f32; 2]], shift: &mut [[f32; 2]], rng: &mut Rng) {
    for (x, &i) in part.iter().enumerate() {
        for &j in &part[x + 1..] {
            let (mut dx, mut dy) = (at[i][0] - at[j][0], at[i][1] - at[j][1]);
            let mut d2 = dx * dx + dy * dy;
            if d2 < 1e-6 {
                let angle = rng.unit() * std::f32::consts::TAU;
                (dx, dy) = (angle.cos() * 0.01, angle.sin() * 0.01);
                d2 = 1e-4;
            }
            let push = K * K / d2;
            shift[i][0] += dx * push;
            shift[i][1] += dy * push;
            shift[j][0] -= dx * push;
            shift[j][1] -= dy * push;
        }
    }
}

fn pull_lines(lines: &[(usize, usize)], at: &[[f32; 2]], shift: &mut [[f32; 2]]) {
    for &(a, b) in lines {
        let (dx, dy) = (at[a][0] - at[b][0], at[a][1] - at[b][1]);
        let d = (dx * dx + dy * dy).sqrt();
        let pull = d / K * PULL;
        shift[a][0] -= dx * pull;
        shift[a][1] -= dy * pull;
        shift[b][0] += dx * pull;
        shift[b][1] += dy * pull;
    }
}

/// Moves each point along its shift, by at most the heat.
fn settle(at: &mut [[f32; 2]], shift: &[[f32; 2]], moving: &[bool], heat: impl Fn(usize) -> f32) {
    for i in 0..at.len() {
        if !moving[i] {
            continue;
        }
        let s = shift[i];
        let length = (s[0] * s[0] + s[1] * s[1]).sqrt();
        if length.is_nan() || length <= 0.0 {
            continue;
        }
        let step = length.min(heat(i)) / length;
        at[i][0] += s[0] * step;
        at[i][1] += s[1] * step;
    }
}

/// The parts side by side in rows, each row centred, with a gap between parts.
fn set_out(parts: &[Vec<usize>], at: &[[f32; 2]]) -> Vec<[f32; 2]> {
    struct Frame {
        low: [f32; 2],
        size: [f32; 2],
    }
    if parts.is_empty() {
        return Vec::new();
    }
    let frames: Vec<Frame> = parts
        .iter()
        .map(|part| {
            let (mut low, mut high) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
            for &i in part {
                for axis in 0..2 {
                    low[axis] = low[axis].min(at[i][axis]);
                    high[axis] = high[axis].max(at[i][axis]);
                }
            }
            Frame {
                low,
                size: [high[0] - low[0], high[1] - low[1]],
            }
        })
        .collect();
    let area: f32 = frames
        .iter()
        .map(|f| (f.size[0] + GAP) * (f.size[1] + GAP))
        .sum();
    let widest = frames.iter().map(|f| f.size[0]).fold(0.0, f32::max);
    let width = widest.max((area * 1.5).sqrt());
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut x = 0.0;
    for (p, frame) in frames.iter().enumerate() {
        if x > 0.0 && x + frame.size[0] > width {
            rows.push(Vec::new());
            x = 0.0;
        }
        rows.last_mut().expect("a row").push(p);
        x += frame.size[0] + GAP;
    }
    let mut out = vec![[0.0; 2]; at.len()];
    let mut y = 0.0;
    for row in rows {
        let used: f32 =
            row.iter().map(|&p| frames[p].size[0]).sum::<f32>() + GAP * (row.len() - 1) as f32;
        let tall = row.iter().map(|&p| frames[p].size[1]).fold(0.0, f32::max);
        let mut x = (width - used) / 2.0;
        for p in row {
            let frame = &frames[p];
            let offset = [
                x - frame.low[0],
                y + (tall - frame.size[1]) / 2.0 - frame.low[1],
            ];
            for &i in &parts[p] {
                out[i] = [at[i][0] + offset[0], at[i][1] + offset[1]];
            }
            x += frame.size[0] + GAP;
        }
        y += tall + GAP;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_come_largest_first_with_their_points_in_order() {
        let parts = parts(6, &[(4, 5), (0, 2), (2, 1)]);
        assert_eq!(parts, vec![vec![0, 1, 2], vec![4, 5], vec![3]]);
    }

    #[test]
    fn parts_set_out_do_not_overlap() {
        let parts = vec![vec![0, 1], vec![2, 3], vec![4]];
        let at = [
            [0.0, 0.0],
            [10.0, 10.0],
            [0.0, 0.0],
            [10.0, 10.0],
            [5.0, 5.0],
        ];
        let out = set_out(&parts, &at);
        let frame = |part: &[usize]| {
            let xs: Vec<f32> = part.iter().map(|&i| out[i][0]).collect();
            let ys: Vec<f32> = part.iter().map(|&i| out[i][1]).collect();
            (
                xs.iter().copied().fold(f32::INFINITY, f32::min),
                xs.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                ys.iter().copied().fold(f32::INFINITY, f32::min),
                ys.iter().copied().fold(f32::NEG_INFINITY, f32::max),
            )
        };
        let (a, b) = (frame(&parts[0]), frame(&parts[1]));
        let apart = a.1 < b.0 || b.1 < a.0 || a.3 < b.2 || b.3 < a.2;
        assert!(apart, "{a:?} {b:?}");
    }
}

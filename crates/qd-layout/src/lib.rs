//! Places points on a plane from who is near whom: [`umap`] for the map, [`force`] and
//! [`spanning_forest`] for the graph. Knows nothing of databases; the same input and seed give the
//! same places, bit for bit.

mod force;
mod rng;
mod tree;
mod umap;

pub use force::force;
pub use tree::spanning_forest;
pub use umap::umap;

/// One row entry of a nearest-points list: `to` is among the points nearest to `from`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Neighbour {
    pub from: u32,
    pub to: u32,
    /// Smaller is nearer. Only differences within a row count, so it may be negative.
    pub distance: f32,
}

/// A line of the graph, without a direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edge {
    pub a: u32,
    pub b: u32,
    /// Larger is nearer; [`spanning_forest`] keeps the nearest lines first.
    pub closeness: f32,
}

/// Where a placing has got to, after each round.
#[derive(Debug, Clone, Copy)]
pub struct Step<'a> {
    pub done: usize,
    pub total: usize,
    /// Every [`SNAPSHOT_EVERY`] rounds, the places so far, scaled as the result will be.
    pub places: Option<&'a [[f32; 2]]>,
}

impl Step<'_> {
    pub fn percent(&self) -> u8 {
        (self.done * 100 / self.total.max(1)) as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Go,
    Stop,
}

/// Rounds between two snapshots in [`Step::places`].
pub const SNAPSHOT_EVERY: usize = 10;

pub(crate) fn report(
    progress: &mut dyn FnMut(Step<'_>) -> Flow,
    done: usize,
    total: usize,
    places: impl FnOnce() -> Vec<[f32; 2]>,
) -> Flow {
    let snapshot = (done.is_multiple_of(SNAPSHOT_EVERY) && done < total).then(places);
    progress(Step {
        done,
        total,
        places: snapshot.as_deref(),
    })
}

/// Into 0..=1 on the longer axis and centred on the other, keeping the shape.
pub(crate) fn unit_square(places: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let (mut low, mut high) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
    for p in places {
        for axis in 0..2 {
            low[axis] = low[axis].min(p[axis]);
            high[axis] = high[axis].max(p[axis]);
        }
    }
    let span = [high[0] - low[0], high[1] - low[1]];
    let side = span[0].max(span[1]);
    if !side.is_finite() || side <= 0.0 {
        return vec![[0.5, 0.5]; places.len()];
    }
    let pad = [(side - span[0]) / 2.0, (side - span[1]) / 2.0];
    places
        .iter()
        .map(|p| {
            [
                (p[0] - low[0] + pad[0]) / side,
                (p[1] - low[1] + pad[1]) / side,
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_square_keeps_the_shape_and_centres_the_short_axis() {
        let places = unit_square(&[[0.0, 0.0], [4.0, 0.0], [4.0, 2.0]]);
        assert_eq!(places, vec![[0.0, 0.25], [1.0, 0.25], [1.0, 0.75]]);
    }

    #[test]
    fn points_all_in_one_place_go_to_the_middle() {
        assert_eq!(
            unit_square(&[[3.0, 3.0], [3.0, 3.0]]),
            vec![[0.5, 0.5], [0.5, 0.5]]
        );
        assert_eq!(unit_square(&[]), Vec::<[f32; 2]>::new());
    }

    #[test]
    fn a_snapshot_comes_every_ten_rounds_and_not_with_the_last() {
        let mut seen = Vec::new();
        for done in 1..=30 {
            report(
                &mut |step| {
                    if step.places.is_some() {
                        seen.push(step.done);
                    }
                    Flow::Go
                },
                done,
                30,
                || vec![[0.0, 0.0]],
            );
        }
        assert_eq!(seen, vec![10, 20]);
    }
}

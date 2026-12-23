use crate::Edge;

/// The nearest lines that join every part of the graph without a loop: a maximum spanning tree of
/// each part, by Kruskal. A graph of `n` points in `c` parts keeps `n − c` lines; ties go to the
/// line given first.
pub fn spanning_forest(n: usize, edges: &[Edge]) -> Vec<Edge> {
    let mut order: Vec<usize> = (0..edges.len())
        .filter(|&e| {
            let (a, b) = (edges[e].a as usize, edges[e].b as usize);
            a != b && a < n && b < n && !edges[e].closeness.is_nan()
        })
        .collect();
    order.sort_by(|&p, &q| edges[q].closeness.total_cmp(&edges[p].closeness));
    let mut sets = Sets::new(n);
    let mut kept = Vec::with_capacity(n.saturating_sub(1));
    for e in order {
        if sets.join(edges[e].a as usize, edges[e].b as usize) {
            kept.push(edges[e]);
        }
    }
    kept
}

/// Union-find, for the parts of a graph.
pub(crate) struct Sets {
    parent: Vec<usize>,
}

impl Sets {
    pub(crate) fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    pub(crate) fn root(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            self.parent[i] = self.parent[self.parent[i]];
            i = self.parent[i];
        }
        i
    }

    /// Whether `a` and `b` were apart.
    pub(crate) fn join(&mut self, a: usize, b: usize) -> bool {
        let (ra, rb) = (self.root(a), self.root(b));
        if ra == rb {
            return false;
        }
        self.parent[ra.max(rb)] = ra.min(rb);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(a: u32, b: u32, closeness: f32) -> Edge {
        Edge { a, b, closeness }
    }

    #[test]
    fn a_triangle_drops_its_farthest_line() {
        let kept = spanning_forest(3, &[e(0, 1, 0.9), e(1, 2, 0.8), e(0, 2, 0.1)]);
        assert_eq!(kept, vec![e(0, 1, 0.9), e(1, 2, 0.8)]);
    }

    #[test]
    fn loops_lines_to_themselves_and_unknown_points_are_skipped() {
        let kept = spanning_forest(
            3,
            &[e(0, 0, 1.0), e(0, 7, 1.0), e(0, 1, f32::NAN), e(1, 2, 0.5)],
        );
        assert_eq!(kept, vec![e(1, 2, 0.5)]);
    }

    #[test]
    fn no_points_and_no_lines_give_nothing() {
        assert!(spanning_forest(0, &[]).is_empty());
        assert!(spanning_forest(4, &[]).is_empty());
    }
}

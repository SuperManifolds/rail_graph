//! Spreading for the geographic layout: moves nodes that are closer than
//! their minimum gap apart while each pair of neighbours keeps its bearing.
//!
//! Each round ties every section and every pair of nearby nodes to its
//! current bearing, at its current length or the pair's gap when that is
//! longer, and relaxes the positions towards those ties. Dense areas so
//! grow as a whole instead of pushing single nodes across other lines. A
//! final push along the line between each pair that is still too close
//! guarantees the gaps when the rounds run out.

use std::collections::{HashMap, HashSet};

use super::{distance, Layout, Point, EPSILON};
use crate::models::{Node, RailwayGraph};

/// Minimum gap of passing loops and junctions, as a share of the spacing.
const MINOR_NODE_GAP_SHARE: f64 = 0.5;
/// Nodes closer than this share of the spacing are tied to their bearing.
const TIE_RADIUS_SHARE: f64 = 1.5;
/// Most tie-and-relax rounds.
const MAX_SPREAD_ROUNDS: usize = 50;
/// Most relaxation passes per round.
const MAX_RELAX_PASSES: usize = 200;
/// A round's relaxation stops once no node moves more than this share of
/// the spacing in a pass.
const RELAX_TOLERANCE_SHARE: f64 = 1e-3;
/// Most passes of the final push.
const MAX_PUSH_PASSES: usize = 500;
/// A pair closer than its gap by less than this share of it counts as apart.
const GAP_TOLERANCE_SHARE: f64 = 1e-3;
/// Angle (the golden angle, radians) between the directions in which
/// successive coincident nodes separate.
const COINCIDENT_ANGLE_STEP: f64 = 2.399_963_229_728_653;
/// The 3 by 3 block of spatial-hash cells around a point's cell.
const NEIGHBOUR_CELLS: [(f64, f64); 9] = [
    (-1.0, -1.0),
    (0.0, -1.0),
    (1.0, -1.0),
    (-1.0, 0.0),
    (0.0, 0.0),
    (1.0, 0.0),
    (-1.0, 1.0),
    (0.0, 1.0),
    (1.0, 1.0),
];

/// For each node index, the positions relative to its tied nodes it would
/// like to have, with their weights.
type Ties = Vec<Vec<(usize, Point, f64)>>;

/// Placed nodes and their minimum gaps.
struct Gaps {
    /// Placed node indices, in index order.
    nodes: Vec<usize>,
    /// Gap by node index.
    gap: Vec<f64>,
}

impl Gaps {
    fn of(graph: &RailwayGraph, layout: &Layout, spacing: f64) -> Self {
        let mut gap = vec![0.0; layout.positions.len()];
        let mut nodes = Vec::new();
        for node in graph.graph.node_indices() {
            if layout.positions[node.index()].is_some() {
                gap[node.index()] = node_gap(&graph.graph[node], spacing);
                nodes.push(node.index());
            }
        }
        Self { nodes, gap }
    }

    /// The gap two nodes need: the smaller of theirs.
    fn between(&self, a: usize, b: usize) -> f64 {
        self.gap[a].min(self.gap[b])
    }
}

/// Spread the layout until no unpinned node is closer to another than
/// their gap: the spacing between stations, half of it for passing loops
/// and junctions. Pinned nodes stay.
pub(super) fn spread(graph: &RailwayGraph, layout: &mut Layout, spacing: f64) {
    let gaps = Gaps::of(graph, layout, spacing);
    let sections = section_pairs(graph);
    for _ in 0..MAX_SPREAD_ROUNDS {
        if !has_close_pair(layout, &gaps, spacing) {
            return;
        }
        let ties = tie_bearings(layout, &gaps, &sections, spacing * TIE_RADIUS_SHARE);
        relax(layout, &ties, spacing * RELAX_TOLERANCE_SHARE);
    }
    for _ in 0..MAX_PUSH_PASSES {
        if !push_apart(layout, &gaps, spacing) {
            return;
        }
    }
}

/// The closest a node may come to another: the spacing for stations, a
/// share of it for passing loops and junctions.
fn node_gap(node: &Node, spacing: f64) -> f64 {
    match node {
        Node::Station(station) if !station.passing_loop => spacing,
        _ => spacing * MINOR_NODE_GAP_SHARE,
    }
}

/// The node index pairs, lower index first, that a section joins.
fn section_pairs(graph: &RailwayGraph) -> Vec<(usize, usize)> {
    graph
        .graph
        .edge_indices()
        .filter_map(|edge| graph.graph.edge_endpoints(edge))
        .filter(|(a, b)| a != b)
        .map(|(a, b)| (a.index().min(b.index()), a.index().max(b.index())))
        .collect()
}

/// The spatial-hash cell of a point, shifted by whole cells: the bits of
/// its floored cell coordinates, with negative zero folded into zero.
fn cell((x, y): Point, size: f64, (dx, dy): (f64, f64)) -> (u64, u64) {
    let column = (x / size).floor() + dx + 0.0;
    let row = (y / size).floor() + dy + 0.0;
    (column.to_bits(), row.to_bits())
}

/// Every pair of placed nodes closer than `radius`, lower index first, in
/// index order. A spatial hash with `radius` cells keeps it near linear.
fn pairs_within(layout: &Layout, gaps: &Gaps, radius: f64) -> Vec<(usize, usize)> {
    let mut buckets: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
    for &node in &gaps.nodes {
        if let Some(point) = layout.positions[node] {
            buckets
                .entry(cell(point, radius, (0.0, 0.0)))
                .or_default()
                .push(node);
        }
    }
    let mut pairs = Vec::new();
    for &node in &gaps.nodes {
        let Some(point) = layout.positions[node] else {
            continue;
        };
        for shift in NEIGHBOUR_CELLS {
            let bucket = buckets.get(&cell(point, radius, shift));
            for &other in bucket.into_iter().flatten() {
                let near = layout.positions[other].is_some_and(|q| distance(point, q) < radius);
                if other > node && near {
                    pairs.push((node, other));
                }
            }
        }
    }
    pairs.sort_unstable();
    pairs
}

/// Whether the pair is closer than its gap and not both pinned. Returns
/// the shortfall.
fn shortfall(layout: &Layout, gaps: &Gaps, a: usize, b: usize) -> Option<f64> {
    if layout.pinned[a] && layout.pinned[b] {
        return None;
    }
    let length = distance(layout.positions[a]?, layout.positions[b]?);
    let gap = gaps.between(a, b);
    (length < gap * (1.0 - GAP_TOLERANCE_SHARE)).then_some(gap - length)
}

/// Whether any pair is closer than its gap.
fn has_close_pair(layout: &Layout, gaps: &Gaps, spacing: f64) -> bool {
    pairs_within(layout, gaps, spacing)
        .into_iter()
        .any(|(a, b)| shortfall(layout, gaps, a, b).is_some())
}

/// The unit vector from `a` to `b`, or a direction chosen by `seed` when
/// they coincide.
fn direction(a: Point, b: Point, seed: usize) -> Point {
    let length = distance(a, b);
    if length > EPSILON {
        return ((b.0 - a.0) / length, (b.1 - a.1) / length);
    }
    let turns = u32::try_from(seed).map_or(0.0, f64::from);
    let angle = turns * COINCIDENT_ANGLE_STEP;
    (angle.cos(), angle.sin())
}

/// Tie every section and every pair closer than `radius` to its current
/// bearing, at its current length or the pair's gap when that is longer.
/// Shorter ties weigh more, so the gaps win over long sections.
fn tie_bearings(layout: &Layout, gaps: &Gaps, sections: &[(usize, usize)], radius: f64) -> Ties {
    let mut pairs: HashSet<(usize, usize)> =
        pairs_within(layout, gaps, radius).into_iter().collect();
    pairs.extend(sections.iter().copied());
    let mut pairs: Vec<(usize, usize)> = pairs.into_iter().collect();
    pairs.sort_unstable();
    let mut ties: Ties = vec![Vec::new(); layout.positions.len()];
    for (a, b) in pairs {
        let (Some(from), Some(to)) = (layout.positions[a], layout.positions[b]) else {
            continue;
        };
        if layout.pinned[a] && layout.pinned[b] {
            continue;
        }
        let length = distance(from, to).max(gaps.between(a, b));
        if length <= EPSILON {
            continue;
        }
        let (ux, uy) = direction(from, to, b);
        let offset = (ux * length, uy * length);
        let weight = 1.0 / (length * length);
        ties[b].push((a, offset, weight));
        ties[a].push((b, (-offset.0, -offset.1), weight));
    }
    ties
}

/// Move unpinned nodes towards their ties, in Gauss-Seidel passes, until
/// no node moves more than `tolerance` or the passes run out.
fn relax(layout: &mut Layout, ties: &Ties, tolerance: f64) {
    for _ in 0..MAX_RELAX_PASSES {
        if relax_pass(layout, ties) <= tolerance {
            return;
        }
    }
}

/// One relaxation pass in index order. Returns the largest move.
fn relax_pass(layout: &mut Layout, ties: &Ties) -> f64 {
    let mut largest: f64 = 0.0;
    for (node, node_ties) in ties.iter().enumerate() {
        if layout.pinned[node] {
            continue;
        }
        let (Some(current), Some(target)) =
            (layout.positions[node], tied_position(layout, node_ties))
        else {
            continue;
        };
        largest = largest.max(distance(current, target));
        layout.positions[node] = Some(target);
    }
    largest
}

/// The weighted mean of where a node's ties put it.
fn tied_position(layout: &Layout, ties: &[(usize, Point, f64)]) -> Option<Point> {
    let (mut sum, mut total) = ((0.0, 0.0), 0.0);
    for &(other, (dx, dy), weight) in ties {
        let Some((x, y)) = layout.positions[other] else {
            continue;
        };
        sum = (sum.0 + weight * (x + dx), sum.1 + weight * (y + dy));
        total += weight;
    }
    (total > 0.0).then(|| (sum.0 / total, sum.1 / total))
}

/// One push pass: every pair closer than its gap moves apart along the
/// line between them, each unpinned node by half the shortfall (the whole
/// of it when the other is pinned). Returns whether any pair was too close.
fn push_apart(layout: &mut Layout, gaps: &Gaps, spacing: f64) -> bool {
    let mut shifts = vec![(0.0, 0.0); layout.positions.len()];
    let mut too_close = false;
    for (a, b) in pairs_within(layout, gaps, spacing) {
        let Some(short) = shortfall(layout, gaps, a, b) else {
            continue;
        };
        let (Some(from), Some(to)) = (layout.positions[a], layout.positions[b]) else {
            continue;
        };
        too_close = true;
        let (ux, uy) = direction(from, to, b);
        let (own, theirs) = match (layout.pinned[a], layout.pinned[b]) {
            (true, _) => (0.0, short),
            (_, true) => (short, 0.0),
            _ => (short / 2.0, short / 2.0),
        };
        shifts[a] = (shifts[a].0 - ux * own, shifts[a].1 - uy * own);
        shifts[b] = (shifts[b].0 + ux * theirs, shifts[b].1 + uy * theirs);
    }
    for (position, (dx, dy)) in layout.positions.iter_mut().zip(shifts) {
        if let Some(point) = position {
            *point = (point.0 + dx, point.1 + dy);
        }
    }
    too_close
}

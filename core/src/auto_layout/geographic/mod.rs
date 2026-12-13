//! Geographic layout: places nodes from the stations' longitude and latitude.
//!
//! Stations with coordinates go to their Web Mercator projection, scaled so
//! the median section between two of them is one node spacing. Loops and
//! junctions without coordinates sit along their section by distance. The
//! spreading in [`spread`] then moves nodes that are too close apart while
//! keeping the bearing between neighbours.

mod spread;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::f64::consts::FRAC_PI_4;

use petgraph::stable_graph::NodeIndex;
use petgraph::visit::NodeIndexable;

use super::constants::GRID_SIZE;
use crate::models::{Node, ProjectSettings, RailwayGraph};

/// Fewest stations with coordinates the layout needs.
const MIN_COORDINATE_STATIONS: usize = 2;
/// Gap between the canvas origin and the layout, in grid squares.
const MARGIN_GRID_SQUARES: f64 = 2.0;
/// Latitude, in degrees, past which Web Mercator is clamped.
const MAX_MERCATOR_LATITUDE: f64 = 85.051_128_78;
/// Lengths below this count as zero.
const EPSILON: f64 = 1e-9;

/// What [`apply_geographic_layout`] did.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeographicOutcome {
    /// Nodes were placed from coordinates.
    Placed,
    /// Fewer than two stations have coordinates; nothing moved.
    TooFewCoordinates,
}

type Point = (f64, f64);

/// Uniform scale and offset from projected coordinates to canvas units.
#[derive(Debug, Clone, Copy)]
struct Transform {
    scale: f64,
    offset: Point,
}

impl Transform {
    fn apply(self, (x, y): Point) -> Point {
        (
            x * self.scale + self.offset.0,
            y * self.scale + self.offset.1,
        )
    }
}

/// Positions and pins by node index.
struct Layout {
    positions: Vec<Option<Point>>,
    pinned: Vec<bool>,
}

/// Lay the graph out from station coordinates, leaving `pinned` nodes
/// where they are. Does nothing when fewer than two stations have
/// coordinates.
pub fn apply_geographic_layout(
    graph: &mut RailwayGraph,
    settings: &ProjectSettings,
    pinned: &HashSet<NodeIndex>,
) -> GeographicOutcome {
    let projected = projected_stations(graph);
    if projected.len() < MIN_COORDINATE_STATIONS {
        return GeographicOutcome::TooFewCoordinates;
    }
    let spacing = node_spacing(settings);
    let margin = MARGIN_GRID_SQUARES * GRID_SIZE;
    let mut layout = pinned_layout(graph, pinned);
    let transform = fit_projection(graph, &projected, &layout, spacing, margin);
    for &(node, point) in &projected {
        let slot = &mut layout.positions[node.index()];
        if slot.is_none() {
            *slot = Some(transform.apply(point));
        }
    }
    place_without_coordinates(graph, &mut layout.positions);
    place_remaining(graph, &mut layout.positions, margin);
    spread::spread(graph, &mut layout, spacing);
    if !layout.pinned.contains(&true) {
        translate_to_margin(&mut layout.positions, margin);
    }
    write_positions(graph, &layout);
    GeographicOutcome::Placed
}

/// The project's node spacing in canvas units.
fn node_spacing(settings: &ProjectSettings) -> f64 {
    let spacing = settings.default_node_distance_grid_squares * GRID_SIZE;
    if spacing > EPSILON {
        spacing
    } else {
        GRID_SIZE
    }
}

/// Web Mercator, north up: x grows east and y grows south.
fn mercator((lon, lat): (f64, f64)) -> Point {
    let lat = lat
        .clamp(-MAX_MERCATOR_LATITUDE, MAX_MERCATOR_LATITUDE)
        .to_radians();
    (lon.to_radians(), -(FRAC_PI_4 + lat / 2.0).tan().ln())
}

/// Stations with finite coordinates and their projection, in index order.
fn projected_stations(graph: &RailwayGraph) -> Vec<(NodeIndex, Point)> {
    graph
        .graph
        .node_indices()
        .filter_map(|node| {
            let (lon, lat) = graph.graph[node].as_station()?.lonlat?;
            (lon.is_finite() && lat.is_finite()).then(|| (node, mercator((lon, lat))))
        })
        .collect()
}

/// A layout holding only the pinned nodes that have a position.
fn pinned_layout(graph: &RailwayGraph, pinned: &HashSet<NodeIndex>) -> Layout {
    let bound = graph.graph.node_bound();
    let mut layout = Layout {
        positions: vec![None; bound],
        pinned: vec![false; bound],
    };
    for &node in pinned {
        if let Some(position) = graph.graph.node_weight(node).and_then(Node::position) {
            layout.positions[node.index()] = Some(position);
            layout.pinned[node.index()] = true;
        }
    }
    layout
}

fn distance(a: Point, b: Point) -> f64 {
    (b.0 - a.0).hypot(b.1 - a.1)
}

/// The middle value (the upper one for an even count), or `None` when empty.
fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

/// Canvas units per projected unit: the median projected section between
/// two stations with coordinates becomes one `spacing`. Without such
/// sections, the median distance from each station to its nearest one is.
fn median_scale(graph: &RailwayGraph, projected: &[(NodeIndex, Point)], spacing: f64) -> f64 {
    let by_node: HashMap<NodeIndex, Point> = projected.iter().copied().collect();
    let section_lengths: Vec<f64> = graph
        .graph
        .edge_indices()
        .filter_map(|edge| {
            let (a, b) = graph.graph.edge_endpoints(edge)?;
            Some(distance(*by_node.get(&a)?, *by_node.get(&b)?))
        })
        .filter(|&length| length > EPSILON)
        .collect();
    let typical = median(section_lengths).or_else(|| median(nearest_distances(projected)));
    typical.map_or(1.0, |length| spacing / length)
}

/// For each station, the distance to the nearest other station that is
/// not at the same point.
fn nearest_distances(projected: &[(NodeIndex, Point)]) -> Vec<f64> {
    projected
        .iter()
        .filter_map(|&(node, point)| {
            projected
                .iter()
                .filter(|&&(other, _)| other != node)
                .map(|&(_, other)| distance(point, other))
                .filter(|&length| length > EPSILON)
                .min_by(f64::total_cmp)
        })
        .collect()
}

/// Map projected coordinates onto the canvas. With two or more pinned
/// stations that have coordinates, the least-squares scale and offset that
/// fits them; with one, the median scale anchored on it; with none, the
/// median scale from the margin.
fn fit_projection(
    graph: &RailwayGraph,
    projected: &[(NodeIndex, Point)],
    layout: &Layout,
    spacing: f64,
    margin: f64,
) -> Transform {
    let pairs: Vec<(Point, Point)> = projected
        .iter()
        .filter_map(|&(node, point)| Some((point, layout.positions[node.index()]?)))
        .collect();
    if let Some(fitted) = least_squares(&pairs) {
        return fitted;
    }
    let scale = median_scale(graph, projected, spacing);
    if let Some(((px, py), (qx, qy))) = centroids(&pairs) {
        return Transform {
            scale,
            offset: (qx - scale * px, qy - scale * py),
        };
    }
    let min_x = projected
        .iter()
        .map(|(_, (x, _))| *x)
        .fold(f64::INFINITY, f64::min);
    let min_y = projected
        .iter()
        .map(|(_, (_, y))| *y)
        .fold(f64::INFINITY, f64::min);
    Transform {
        scale,
        offset: (margin - scale * min_x, margin - scale * min_y),
    }
}

/// The mean of `points`, or `None` when there are none.
fn mean(points: impl IntoIterator<Item = Point>) -> Option<Point> {
    let (mut sum, mut count) = ((0.0, 0.0), 0.0);
    for (x, y) in points {
        sum = (sum.0 + x, sum.1 + y);
        count += 1.0;
    }
    (count > 0.0).then(|| (sum.0 / count, sum.1 / count))
}

/// The centroids of both sides of `pairs`, or `None` when empty.
fn centroids(pairs: &[(Point, Point)]) -> Option<(Point, Point)> {
    let projected = mean(pairs.iter().map(|&(p, _)| p))?;
    let canvas = mean(pairs.iter().map(|&(_, q)| q))?;
    Some((projected, canvas))
}

/// The scale and offset that best map each projected point onto its
/// canvas position, when the points are spread out and the fit keeps the
/// map's orientation (positive scale).
fn least_squares(pairs: &[(Point, Point)]) -> Option<Transform> {
    if pairs.len() < MIN_COORDINATE_STATIONS {
        return None;
    }
    let ((px, py), (qx, qy)) = centroids(pairs)?;
    let (mut cross, mut spread) = (0.0, 0.0);
    for &((x, y), (u, v)) in pairs {
        let (dx, dy) = (x - px, y - py);
        cross += dx * (u - qx) + dy * (v - qy);
        spread += dx * dx + dy * dy;
    }
    if spread <= EPSILON {
        return None;
    }
    let scale = cross / spread;
    (scale > EPSILON).then_some(Transform {
        scale,
        offset: (qx - scale * px, qy - scale * py),
    })
}

/// Each node's neighbours, without duplicates or itself, in index order.
fn neighbours(graph: &RailwayGraph, node: NodeIndex) -> Vec<NodeIndex> {
    let mut found: Vec<NodeIndex> = graph
        .graph
        .neighbors_undirected(node)
        .filter(|&other| other != node)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Place nodes without a position: chains between two placed nodes along
/// the line between them, then the rest at the mean of their placed
/// neighbours, until nothing more can be placed.
fn place_without_coordinates(graph: &RailwayGraph, positions: &mut [Option<Point>]) {
    while place_chains(graph, positions) || place_at_neighbour_mean(graph, positions) {}
}

/// Place every chain of unplaced nodes of degree two that runs between two
/// different placed nodes. Returns whether any node was placed.
fn place_chains(graph: &RailwayGraph, positions: &mut [Option<Point>]) -> bool {
    let mut placed_any = false;
    for start in graph.graph.node_indices() {
        if positions[start.index()].is_none() {
            continue;
        }
        for first in neighbours(graph, start) {
            if positions[first.index()].is_some() {
                continue;
            }
            if let Some((chain, end)) = walk_chain(graph, positions, start, first) {
                place_chain(graph, positions, start, &chain, end);
                placed_any = true;
            }
        }
    }
    placed_any
}

/// Follow unplaced degree-two nodes from `start` through `first` to the
/// next placed node. Returns the chain and that node, or `None` when the
/// chain branches, ends or comes back to `start`.
fn walk_chain(
    graph: &RailwayGraph,
    positions: &[Option<Point>],
    start: NodeIndex,
    first: NodeIndex,
) -> Option<(Vec<NodeIndex>, NodeIndex)> {
    let mut chain = Vec::new();
    let (mut previous, mut current) = (start, first);
    while positions[current.index()].is_none() {
        let next = match *neighbours(graph, current).as_slice() {
            [a, b] if a == previous => b,
            [a, b] if b == previous => a,
            _ => return None,
        };
        chain.push(current);
        (previous, current) = (current, next);
    }
    (current != start).then_some((chain, current))
}

/// Put `chain` on the straight line from `start` to `end`, by cumulative
/// section distance when every section has one and equally spaced
/// otherwise.
fn place_chain(
    graph: &RailwayGraph,
    positions: &mut [Option<Point>],
    start: NodeIndex,
    chain: &[NodeIndex],
    end: NodeIndex,
) {
    let (Some(from), Some(to)) = (positions[start.index()], positions[end.index()]) else {
        return;
    };
    let fractions = chain_fractions(graph, start, chain, end);
    for (&node, fraction) in chain.iter().zip(fractions) {
        positions[node.index()] = Some((
            from.0 + (to.0 - from.0) * fraction,
            from.1 + (to.1 - from.1) * fraction,
        ));
    }
}

/// How far along the chain each node sits, from 0 at `start` to 1 at `end`.
fn chain_fractions(
    graph: &RailwayGraph,
    start: NodeIndex,
    chain: &[NodeIndex],
    end: NodeIndex,
) -> Vec<f64> {
    let stops: Vec<NodeIndex> = std::iter::once(start)
        .chain(chain.iter().copied())
        .chain(std::iter::once(end))
        .collect();
    let lengths: Option<Vec<f64>> = stops
        .windows(2)
        .map(|pair| {
            let (edge, _) = graph.graph.find_edge_undirected(pair[0], pair[1])?;
            graph.graph[edge]
                .distance
                .filter(|km| km.is_finite() && *km > 0.0)
        })
        .collect();
    let lengths = lengths.unwrap_or_else(|| vec![1.0; stops.len() - 1]);
    let total: f64 = lengths.iter().sum();
    lengths
        .iter()
        .scan(0.0, |covered, length| {
            *covered += length;
            Some(*covered / total)
        })
        .take(chain.len())
        .collect()
}

/// Place each unplaced node that has placed neighbours at their mean.
/// Returns whether any node was placed.
fn place_at_neighbour_mean(graph: &RailwayGraph, positions: &mut [Option<Point>]) -> bool {
    let before = positions.to_vec();
    let mut placed_any = false;
    for node in graph.graph.node_indices() {
        if before[node.index()].is_some() {
            continue;
        }
        let placed = neighbours(graph, node)
            .into_iter()
            .filter_map(|other| before[other.index()]);
        if let Some(centre) = mean(placed) {
            positions[node.index()] = Some(centre);
            placed_any = true;
        }
    }
    placed_any
}

/// Nodes nothing placed keep their position, or go to the margin.
fn place_remaining(graph: &RailwayGraph, positions: &mut [Option<Point>], margin: f64) {
    for node in graph.graph.node_indices() {
        let slot = &mut positions[node.index()];
        if slot.is_none() {
            *slot = Some(graph.graph[node].position().unwrap_or((margin, margin)));
        }
    }
}

/// Shift every position so the layout's top-left corner is at the margin.
fn translate_to_margin(positions: &mut [Option<Point>], margin: f64) {
    let placed = positions.iter().flatten();
    let min_x = placed.clone().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let min_y = placed.map(|p| p.1).fold(f64::INFINITY, f64::min);
    if !min_x.is_finite() || !min_y.is_finite() {
        return;
    }
    for point in positions.iter_mut().flatten() {
        *point = (point.0 - min_x + margin, point.1 - min_y + margin);
    }
}

/// Store the new position of every unpinned node.
fn write_positions(graph: &mut RailwayGraph, layout: &Layout) {
    let nodes: Vec<NodeIndex> = graph.graph.node_indices().collect();
    for node in nodes {
        if layout.pinned[node.index()] {
            continue;
        }
        if let Some(position) = layout.positions[node.index()] {
            graph.graph[node].set_position(Some(position));
        }
    }
}

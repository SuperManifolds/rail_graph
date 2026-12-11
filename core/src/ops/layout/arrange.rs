//! Geometry of the multi-select layout ops: align, spacing and rotation.
//! Positions stay on the layout grid.

use std::collections::HashSet;

use petgraph::stable_graph::NodeIndex;

use crate::auto_layout::{snap_to_grid, GRID_SIZE};
use crate::models::{RailwayGraph, Stations};

/// Angles, in degrees, that count as already aligned.
const ALIGNED_ANGLES_DEG: [f64; 8] = [0.0, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0];
/// How far, in degrees, a line may be from an aligned angle and still count.
const ALIGNED_ANGLE_TOLERANCE_DEG: f64 = 5.0;
/// Tolerance, in degrees, for treating an aligned angle as horizontal or vertical.
const AXIS_ANGLE_TOLERANCE_DEG: f64 = 0.1;
/// A direction component above this counts as horizontal or vertical when
/// spacing.
const AXIS_DIRECTION_THRESHOLD: f64 = 0.9;
/// Below this distance two stations count as one point.
const MIN_LINE_LENGTH: f64 = 0.001;
/// Length of the guide line along which respaced stations are snapped.
const SPACING_GUIDE_LENGTH: f64 = 1000.0;
/// Largest distance, in canvas units, from the line through the first two
/// stations at which the others still count as collinear.
const COLLINEARITY_THRESHOLD: f64 = 0.1;
/// Rotation step of the 45 degree snapping, in radians.
const ROTATION_SNAP_RAD: f64 = std::f64::consts::FRAC_PI_4;

fn is_passing_loop(graph: &RailwayGraph, node: NodeIndex) -> bool {
    graph
        .graph
        .node_weight(node)
        .and_then(|n| n.as_station())
        .is_some_and(|s| s.passing_loop)
}

/// The selected stations ordered along the path they form: from an end (a
/// station with one selected neighbour, else the one with the fewest), then
/// following unvisited selected neighbours, then any stations left over.
fn order_along_path(graph: &RailwayGraph, stations: &[NodeIndex]) -> Vec<NodeIndex> {
    let station_set: HashSet<NodeIndex> = stations.iter().copied().collect();
    let selected_neighbours = |s: NodeIndex| {
        graph
            .graph
            .neighbors_undirected(s)
            .filter(|n| station_set.contains(n))
            .count()
    };
    let start = stations
        .iter()
        .find(|&&s| selected_neighbours(s) == 1)
        .or_else(|| stations.iter().min_by_key(|&&s| selected_neighbours(s)))
        .copied();
    let Some(start) = start else {
        return Vec::new();
    };

    let mut ordered = vec![start];
    let mut seen: HashSet<NodeIndex> = HashSet::from([start]);
    let mut current = start;
    while let Some(next) = graph
        .graph
        .neighbors_undirected(current)
        .find(|n| station_set.contains(n) && !seen.contains(n))
    {
        ordered.push(next);
        seen.insert(next);
        current = next;
    }
    ordered.extend(stations.iter().filter(|s| !seen.contains(s)));
    ordered
}

/// `len` as a float for averaging; selections are far below `u32::MAX`.
fn count(len: usize) -> f64 {
    f64::from(u32::try_from(len).unwrap_or(u32::MAX))
}

fn axis_by_variance(positions: &[(f64, f64)]) -> f64 {
    let count = count(positions.len());
    let mean_x = positions.iter().map(|(x, _)| x).sum::<f64>() / count;
    let mean_y = positions.iter().map(|(_, y)| y).sum::<f64>() / count;
    let variance_x = positions
        .iter()
        .map(|(x, _)| (x - mean_x).powi(2))
        .sum::<f64>()
        / count;
    let variance_y = positions
        .iter()
        .map(|(_, y)| (y - mean_y).powi(2))
        .sum::<f64>()
        / count;
    if variance_x < variance_y {
        90.0
    } else {
        0.0
    }
}

/// Put the stations on one straight line, evenly spaced by
/// `grid_squares` grid squares (times the square root of 2 on a diagonal).
/// The line keeps its angle when it is within a few degrees of a multiple of
/// 45 degrees, else it becomes horizontal or vertical, whichever is closer.
/// Passing loops keep their place (their position follows their neighbours).
pub(super) fn align(graph: &mut RailwayGraph, stations: &[NodeIndex], grid_squares: f64) {
    let mut ordered = order_along_path(graph, stations);
    let mut positions: Vec<(f64, f64)> = ordered
        .iter()
        .filter_map(|&idx| graph.get_station_position(idx))
        .collect();
    if positions.len() < 2 {
        return;
    }

    let first_pos = positions[0];
    let last_pos = positions[positions.len() - 1];
    let current_angle = (last_pos.1 - first_pos.1).atan2(last_pos.0 - first_pos.0);
    let normalized_angle = ((current_angle.to_degrees() % 360.0) + 360.0) % 360.0;
    let use_angle = ALIGNED_ANGLES_DEG
        .iter()
        .find(|&&target| {
            (normalized_angle - target).abs() < ALIGNED_ANGLE_TOLERANCE_DEG
                || (normalized_angle - target - 360.0).abs() < ALIGNED_ANGLE_TOLERANCE_DEG
        })
        .copied()
        .unwrap_or_else(|| axis_by_variance(&positions));

    let line_angle_rad = use_angle.to_radians();
    let dir_x = line_angle_rad.cos();
    let dir_y = line_angle_rad.sin();
    let first_projection = first_pos.0 * dir_x + first_pos.1 * dir_y;
    let last_projection = last_pos.0 * dir_x + last_pos.1 * dir_y;
    if first_projection > last_projection {
        ordered.reverse();
        positions.reverse();
    }

    let snapped_first = snap_to_grid(positions[0].0, positions[0].1);
    let spacing = if (use_angle % 90.0).abs() < AXIS_ANGLE_TOLERANCE_DEG {
        GRID_SIZE * grid_squares
    } else {
        GRID_SIZE * grid_squares * std::f64::consts::SQRT_2
    };

    let mut placed = 0;
    for &station in &ordered {
        if is_passing_loop(graph, station) {
            continue;
        }
        let distance_along_line = f64::from(placed) * spacing;
        graph.set_station_position(
            station,
            (
                snapped_first.0 + distance_along_line * dir_x,
                snapped_first.1 + distance_along_line * dir_y,
            ),
        );
        placed += 1;
    }
}

/// Snap a point to the nearest grid point on the line through `start` and
/// `end` (both on the grid).
fn snap_to_grid_along_line(point: (f64, f64), start: (f64, f64), end: (f64, f64)) -> (f64, f64) {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let line_length = (dx * dx + dy * dy).sqrt();
    if line_length < MIN_LINE_LENGTH {
        return snap_to_grid(point.0, point.1);
    }
    let dir_x = dx / line_length;
    let dir_y = dy / line_length;
    // Grid points on a line through grid points repeat every
    // GRID_SIZE / max(|dir_x|, |dir_y|) along it.
    let grid_spacing = GRID_SIZE / dir_x.abs().max(dir_y.abs());
    let t = (point.0 - start.0) * dir_x + (point.1 - start.1) * dir_y;
    let snapped_t = (t / grid_spacing).round() * grid_spacing;
    (start.0 + snapped_t * dir_x, start.1 + snapped_t * dir_y)
}

/// Move the stations along their current line by `delta_grid_squares` grid
/// squares per step away from the anchor (the first station when `anchor`
/// is not among them). Passing loops are skipped.
pub(super) fn adjust_spacing(
    graph: &mut RailwayGraph,
    stations: &[NodeIndex],
    anchor: Option<NodeIndex>,
    delta_grid_squares: f64,
) {
    let ordered = order_along_path(graph, stations);
    let positions: Vec<(NodeIndex, f64, f64)> = ordered
        .iter()
        .filter_map(|&idx| graph.get_station_position(idx).map(|(x, y)| (idx, x, y)))
        .collect();
    if positions.len() < 2 {
        return;
    }
    let anchor_idx = anchor
        .filter(|a| stations.contains(a))
        .unwrap_or(ordered[0]);

    let (_, first_x, first_y) = positions[0];
    let (_, last_x, last_y) = positions[positions.len() - 1];
    let dx = last_x - first_x;
    let dy = last_y - first_y;
    let total_dist = (dx * dx + dy * dy).sqrt();
    if total_dist < MIN_LINE_LENGTH {
        return;
    }
    let dir_x = dx / total_dist;
    let dir_y = dy / total_dist;
    let spacing_increment =
        if dir_x.abs() > AXIS_DIRECTION_THRESHOLD || dir_y.abs() > AXIS_DIRECTION_THRESHOLD {
            GRID_SIZE * delta_grid_squares
        } else {
            GRID_SIZE * delta_grid_squares * std::f64::consts::SQRT_2
        };
    let anchor_pos = positions
        .iter()
        .find(|(idx, _, _)| *idx == anchor_idx)
        .map_or((first_x, first_y), |(_, x, y)| (*x, *y));
    let guide_end = (
        anchor_pos.0 + dir_x * SPACING_GUIDE_LENGTH,
        anchor_pos.1 + dir_y * SPACING_GUIDE_LENGTH,
    );

    let mut anchor_rank: i32 = 0;
    for &(idx, _, _) in &positions {
        if idx == anchor_idx {
            break;
        }
        if !is_passing_loop(graph, idx) {
            anchor_rank += 1;
        }
    }

    let mut rank: i32 = 0;
    for &(idx, x, y) in &positions {
        if is_passing_loop(graph, idx) {
            continue;
        }
        if idx != anchor_idx {
            let offset = spacing_increment * f64::from(rank - anchor_rank);
            let snapped = snap_to_grid_along_line(
                (x + offset * dir_x, y + offset * dir_y),
                anchor_pos,
                guide_end,
            );
            graph.set_station_position(idx, snapped);
        }
        rank += 1;
    }
}

/// Whether every position lies on the line through the first two.
fn are_collinear(positions: &[(NodeIndex, f64, f64)]) -> bool {
    if positions.len() == 2 {
        return true;
    }
    let (_, x1, y1) = positions[0];
    let (_, x2, y2) = positions[1];
    let dx = x2 - x1;
    let dy = y2 - y1;
    let line_length_sq = dx * dx + dy * dy;
    positions[2..].iter().all(|(_, x, y)| {
        if line_length_sq < MIN_LINE_LENGTH {
            return true;
        }
        let distance = (dy * (x - x1) - dx * (y - y1)).abs() / line_length_sq.sqrt();
        distance < COLLINEARITY_THRESHOLD
    })
}

fn rotate_point(point: (f64, f64), center: (f64, f64), angle_rad: f64) -> (f64, f64) {
    let (sin, cos) = angle_rad.sin_cos();
    let dx = point.0 - center.0;
    let dy = point.1 - center.1;
    (
        center.0 + dx * cos - dy * sin,
        center.1 + dx * sin + dy * cos,
    )
}

/// The two positions farthest apart, by index into `positions`, and the
/// squared distance between them.
fn farthest_pair(positions: &[(NodeIndex, f64, f64)]) -> (usize, usize, f64) {
    let mut best = (0, 1, 0.0);
    for i in 0..positions.len() {
        for j in (i + 1)..positions.len() {
            let dx = positions[i].1 - positions[j].1;
            let dy = positions[i].2 - positions[j].2;
            let dist_sq = dx * dx + dy * dy;
            if dist_sq > best.2 {
                best = (i, j, dist_sq);
            }
        }
    }
    best
}

/// Rotate a straight row of stations: its end points turn about `center`,
/// the row snaps to the nearest 45 degree angle and every station snaps to
/// the grid along it.
fn rotate_row(
    graph: &mut RailwayGraph,
    positions: &[(NodeIndex, f64, f64)],
    center: (f64, f64),
    angle_rad: f64,
) {
    let (first, second, max_dist_sq) = farthest_pair(positions);
    let (_, x1, y1) = positions[first];
    let (_, x2, y2) = positions[second];
    let end1 = rotate_point((x1, y1), center, angle_rad);
    let end2 = rotate_point((x2, y2), center, angle_rad);
    let snapped_end1 = snap_to_grid(end1.0, end1.1);
    let dx = end2.0 - end1.0;
    let dy = end2.1 - end1.1;
    let line_length = (dx * dx + dy * dy).sqrt();
    let snapped_angle = (dy.atan2(dx) / ROTATION_SNAP_RAD).round() * ROTATION_SNAP_RAD;
    let snapped_end2 = snap_to_grid(
        snapped_end1.0 + line_length * snapped_angle.cos(),
        snapped_end1.1 + line_length * snapped_angle.sin(),
    );
    for &(idx, x, y) in positions {
        let t = (((x - x1) * (x2 - x1) + (y - y1) * (y2 - y1)) / max_dist_sq).clamp(0.0, 1.0);
        let approx = (
            snapped_end1.0 + t * (snapped_end2.0 - snapped_end1.0),
            snapped_end1.1 + t * (snapped_end2.1 - snapped_end1.1),
        );
        graph.set_station_position(
            idx,
            snap_to_grid_along_line(approx, snapped_end1, snapped_end2),
        );
    }
}

/// Rotate the stations by `angle_degrees` (positive is clockwise on the
/// canvas) about the anchor, or about their centroid when `anchor` is not
/// among them, keeping a straight row straight and every station on the grid.
pub(super) fn rotate(
    graph: &mut RailwayGraph,
    stations: &[NodeIndex],
    angle_degrees: f64,
    anchor: Option<NodeIndex>,
) {
    let positions: Vec<(NodeIndex, f64, f64)> = stations
        .iter()
        .filter_map(|&idx| graph.get_station_position(idx).map(|(x, y)| (idx, x, y)))
        .collect();
    if positions.len() < 2 {
        return;
    }
    let center = anchor
        .filter(|a| stations.contains(a))
        .and_then(|a| graph.get_station_position(a))
        .unwrap_or_else(|| {
            let count = count(positions.len());
            (
                positions.iter().map(|(_, x, _)| x).sum::<f64>() / count,
                positions.iter().map(|(_, _, y)| y).sum::<f64>() / count,
            )
        });
    let angle_rad = angle_degrees.to_radians();
    if are_collinear(&positions) {
        rotate_row(graph, &positions, center, angle_rad);
        return;
    }
    for (idx, x, y) in positions {
        let (rx, ry) = rotate_point((x, y), center, angle_rad);
        graph.set_station_position(idx, snap_to_grid(rx, ry));
    }
}

use serde::{Deserialize, Serialize};
use petgraph::stable_graph::{NodeIndex, EdgeIndex};
use petgraph::visit::NodeIndexable;
use uuid::Uuid;
use std::collections::HashSet;
use super::RailwayGraph;
use super::railway_graph::stations::Stations;
use super::railway_graph::routes::Routes;
use crate::train_journey::TrainJourney;
use crate::conflict::Conflict;

/// Name of the generated view that follows the longest path in the graph.
pub const MAIN_LINE_VIEW_NAME: &str = "Main Line";

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct GraphView {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub viewport_state: ViewportState,
    /// Start and end stations for station range views
    pub station_range: Option<(NodeIndex, NodeIndex)>,
    /// Optional specific edge path to follow (for line views)
    #[serde(default)]
    pub edge_path: Option<Vec<usize>>,
    /// If this view was created from a line, store the line ID for regeneration
    #[serde(default)]
    pub source_line_id: Option<Uuid>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct ViewportState {
    #[serde(default = "default_zoom")]
    pub zoom_level: f64,
    #[serde(default)]
    pub zoom_level_x: Option<f64>,
    #[serde(default)]
    pub pan_offset_x: f64,
    #[serde(default)]
    pub pan_offset_y: f64,
    #[serde(default = "default_station_label_width")]
    pub station_label_width: f64,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f64,
    #[serde(default)]
    pub show_lines: bool,
    #[serde(default = "default_hide_unscheduled")]
    pub hide_unscheduled_in_line_mode: bool,
    #[serde(default = "default_line_gap_width")]
    pub line_gap_width: f64,
}

fn default_zoom() -> f64 {
    1.0
}

fn default_station_label_width() -> f64 {
    120.0
}

fn default_sidebar_width() -> f64 {
    320.0
}

fn default_hide_unscheduled() -> bool {
    true
}

fn default_line_gap_width() -> f64 {
    5.0
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            zoom_level: 1.0,
            zoom_level_x: None,
            pan_offset_x: 0.0,
            pan_offset_y: 0.0,
            station_label_width: 120.0,
            sidebar_width: 320.0,
            show_lines: false,
            hide_unscheduled_in_line_mode: true,
            line_gap_width: 5.0,
        }
    }
}

/// One breadth-first search over the graph, ignoring track direction, that
/// reuses its buffers between searches.
struct Sweep {
    /// Hops from the search's start, by node index; `None` when unreached.
    hops: Vec<Option<usize>>,
    /// The node each reached node was first reached from.
    parent: Vec<Option<NodeIndex>>,
    /// Nodes the last search reached, in the order it reached them.
    reached: Vec<NodeIndex>,
}

impl Sweep {
    fn new(graph: &RailwayGraph) -> Self {
        let bound = graph.graph.node_bound();
        Self {
            hops: vec![None; bound],
            parent: vec![None; bound],
            reached: Vec::new(),
        }
    }

    /// Search from `start` and return the farthest node from it, the lowest
    /// index among equally far ones.
    fn farthest_from(&mut self, graph: &RailwayGraph, start: NodeIndex) -> NodeIndex {
        for node in self.reached.drain(..) {
            self.hops[node.index()] = None;
            self.parent[node.index()] = None;
        }
        self.hops[start.index()] = Some(0);
        self.reached.push(start);
        let mut next = 0;
        while let Some(&node) = self.reached.get(next) {
            next += 1;
            let hops = self.hops[node.index()].unwrap_or(0) + 1;
            for neighbor in graph.graph.neighbors_undirected(node) {
                if self.hops[neighbor.index()].is_none() {
                    self.hops[neighbor.index()] = Some(hops);
                    self.parent[neighbor.index()] = Some(node);
                    self.reached.push(neighbor);
                }
            }
        }
        let far = |node: &NodeIndex| (self.hops[node.index()], std::cmp::Reverse(node.index()));
        self.reached
            .iter()
            .copied()
            .max_by_key(far)
            .unwrap_or(start)
    }

    /// Hops from the last search's start to `node`.
    fn hops_to(&self, node: NodeIndex) -> usize {
        self.hops[node.index()].unwrap_or(0)
    }
}

/// The two ends of the main line and the number of nodes on it: the
/// longest shortest path of the graph by hops, found with a double sweep
/// in each connected part (search from any node to the farthest node, then
/// from that one to the node farthest from it). On a network without loops
/// this is the longest path. The ends are in index order. `None` when no
/// two nodes are connected.
#[must_use]
pub fn main_line_ends(graph: &RailwayGraph) -> Option<(NodeIndex, NodeIndex, usize)> {
    let mut sweep = Sweep::new(graph);
    let mut seen = vec![false; graph.graph.node_bound()];
    let mut best: Option<(NodeIndex, NodeIndex, usize)> = None;
    for start in graph.graph.node_indices() {
        if seen[start.index()] {
            continue;
        }
        let first_end = sweep.farthest_from(graph, start);
        for node in &sweep.reached {
            seen[node.index()] = true;
        }
        let second_end = sweep.farthest_from(graph, first_end);
        let hops = sweep.hops_to(second_end);
        if hops > 0 && best.is_none_or(|(_, _, nodes)| hops + 1 > nodes) {
            let (from, to) = if first_end < second_end {
                (first_end, second_end)
            } else {
                (second_end, first_end)
            };
            best = Some((from, to, hops + 1));
        }
    }
    best
}

impl GraphView {
    /// Create a default view showing the main line (see [`main_line_ends`]).
    /// Returns a view even if the graph is empty (`station_range` will be None until data is imported)
    #[must_use]
    pub fn default_main_line(graph: &RailwayGraph) -> Self {
        let station_range = main_line_ends(graph).map(|(from, to, _)| (from, to));

        Self {
            id: Uuid::new_v4(),
            name: MAIN_LINE_VIEW_NAME.to_string(),
            viewport_state: ViewportState::default(),
            station_range,
            edge_path: None,
            source_line_id: None,
        }
    }

    /// Create a view from a station range
    ///
    /// # Errors
    /// Returns an error if no path exists between stations
    pub fn from_station_range(
        name: String,
        from: NodeIndex,
        to: NodeIndex,
        graph: &RailwayGraph,
    ) -> Result<Self, String> {
        // Verify path exists
        graph.find_path_between_nodes(from, to)
            .ok_or_else(|| "No path exists between the selected stations".to_string())?;

        Ok(Self {
            id: Uuid::new_v4(),
            name,
            viewport_state: ViewportState::default(),
            station_range: Some((from, to)),
            edge_path: None,
            source_line_id: None,
        })
    }

    /// Create a view from a specific edge path (e.g., following a line's route)
    ///
    /// # Errors
    /// Returns an error if the edge path is empty or invalid
    pub fn from_edge_path(
        name: String,
        edge_path: Vec<usize>,
        graph: &RailwayGraph,
    ) -> Result<Self, String> {
        if edge_path.is_empty() {
            return Err("Edge path cannot be empty".to_string());
        }

        // Verify all edges exist and construct the node path
        let mut current: Option<NodeIndex> = None;
        let mut from: Option<NodeIndex> = None;
        let mut to: Option<NodeIndex> = None;

        for &edge_idx in &edge_path {
            let edge_index = EdgeIndex::new(edge_idx);
            let Some(endpoints) = graph.graph.edge_endpoints(edge_index) else {
                return Err(format!("Edge {edge_idx} does not exist"));
            };

            if let Some(curr) = current {
                // Determine which endpoint is next
                current = if endpoints.0 == curr {
                    Some(endpoints.1)
                } else if endpoints.1 == curr {
                    Some(endpoints.0)
                } else {
                    return Err("Edge path is not continuous".to_string());
                };
            } else {
                // First edge - start from first endpoint
                from = Some(endpoints.0);
                current = Some(endpoints.1);
            }

            to = current;
        }

        let (from, to) = from.zip(to).ok_or_else(|| "Could not determine start/end nodes".to_string())?;

        Ok(Self {
            id: Uuid::new_v4(),
            name,
            viewport_state: ViewportState::default(),
            station_range: Some((from, to)),
            edge_path: Some(edge_path),
            source_line_id: None,
        })
    }

    /// Create a view from multiple waypoints
    ///
    /// # Errors
    /// Returns an error if fewer than 2 waypoints or no path exists through all waypoints
    pub fn from_waypoints(
        name: String,
        waypoints: &[NodeIndex],
        graph: &RailwayGraph,
    ) -> Result<Self, String> {
        if waypoints.len() < 2 {
            return Err("At least 2 waypoints are required".to_string());
        }

        // Find path through all waypoints
        let edge_indices = graph.find_multi_point_path(waypoints)
            .ok_or_else(|| "No valid path exists through the selected waypoints".to_string())?;

        // Convert EdgeIndex to usize for storage
        let edge_path: Vec<usize> = edge_indices.iter().map(|e| e.index()).collect();

        let from = waypoints[0];
        let to = waypoints[waypoints.len() - 1];

        Ok(Self {
            id: Uuid::new_v4(),
            name,
            viewport_state: ViewportState::default(),
            station_range: Some((from, to)),
            edge_path: Some(edge_path),
            source_line_id: None,
        })
    }

    /// Update this view's edge path and station range from a line's current route
    /// Keeps the view's ID, name, and viewport state
    /// Returns true if the view was updated, false if the line has no valid route
    pub fn update_from_line(&mut self, line: &super::Line, graph: &RailwayGraph) -> bool {
        use super::RouteDirection;

        let edge_path: Vec<usize> = line.forward_route.iter().map(|seg| seg.edge_index).collect();
        if edge_path.is_empty() {
            return false;
        }

        let (from, to) = graph.get_route_endpoints(&line.forward_route, RouteDirection::Forward);
        if let (Some(from), Some(to)) = (from, to) {
            self.edge_path = Some(edge_path);
            self.station_range = Some((from, to));
            true
        } else {
            false
        }
    }

    /// Calculate the path for this view based on current graph state
    /// Returns None if the view shows everything (no station range), or if path cannot be calculated
    #[must_use]
    pub fn calculate_path(&self, graph: &RailwayGraph) -> Option<Vec<NodeIndex>> {
        let (from, to) = self.station_range?;

        // Use stored edge path if available, otherwise find any path
        let edge_indices = if let Some(ref stored_path) = self.edge_path {
            // Convert stored usize indices to EdgeIndex
            stored_path.iter().map(|&idx| EdgeIndex::new(idx)).collect()
        } else {
            // Use existing pathfinding that respects track directions
            graph.find_path_between_nodes(from, to)?
        };

        // Convert edge path to node path
        let mut path = vec![from];
        let mut current = from;

        for edge_idx in &edge_indices {
            let edge = graph.graph.edge_endpoints(*edge_idx)?;
            let next = if edge.0 == current {
                edge.1
            } else if edge.1 == current {
                edge.0
            } else {
                return None; // Path reconstruction failed
            };
            path.push(next);
            current = next;
        }

        Some(path)
    }

    /// Rename this view
    pub fn set_name(&mut self, new_name: String) {
        self.name = new_name;
    }

    /// Get the set of stations visible in this view
    #[must_use]
    pub fn visible_stations(&self, graph: &RailwayGraph) -> HashSet<NodeIndex> {
        if let Some(path) = self.calculate_path(graph) {
            path.iter().copied().collect()
        } else {
            // No station range means show all stations
            graph.graph.node_indices().collect()
        }
    }

    /// Get the ordered list of nodes (stations and junctions) for rendering this view
    /// Returns Vec<(`NodeIndex`, `Node`)>
    #[must_use]
    pub fn get_nodes_for_display(&self, graph: &RailwayGraph) -> Vec<(NodeIndex, crate::models::Node)> {
        if let Some(path) = self.calculate_path(graph) {
            path.iter()
                .filter_map(|&node_idx| {
                    graph.graph.node_weight(node_idx).map(|node| (node_idx, node.clone()))
                })
                .collect()
        } else {
            // No station range means show all nodes
            graph.get_all_nodes_ordered()
        }
    }

    /// Build a mapping from full-graph node indices to view display indices
    /// This is used for rendering conflicts/crossings which store indices from the full graph
    /// The display index accounts for ALL nodes (stations and junctions) in the view
    #[must_use]
    pub fn build_station_index_map(&self, graph: &RailwayGraph) -> std::collections::HashMap<usize, usize> {
        // Build a map from conflict detection indices (enumeration of node_indices())
        // to display indices (view order)
        // This matches how conflicts are created in worker_bridge.rs

        // First, create NodeIndex -> enumeration index (what conflicts use)
        let node_to_enum_idx: std::collections::HashMap<_, _> = graph.graph.node_indices()
            .enumerate()
            .map(|(enum_idx, node_idx)| (node_idx, enum_idx))
            .collect();

        if let Some(path) = self.calculate_path(graph) {
            // Map enumeration indices to display positions in the view
            path.iter()
                .enumerate()
                .filter_map(|(display_idx, &node_idx)| {
                    node_to_enum_idx.get(&node_idx).map(|&enum_idx| (enum_idx, display_idx))
                })
                .collect()
        } else {
            // No station range - get all nodes in BFS order
            let all_nodes = graph.get_all_nodes_ordered();
            all_nodes.iter()
                .enumerate()
                .filter_map(|(display_idx, (node_idx, _))| {
                    node_to_enum_idx.get(node_idx).map(|&enum_idx| (enum_idx, display_idx))
                })
                .collect()
        }
    }

    /// Filter journeys to only show the section visible in this view
    /// Journeys simply start/end at the view boundaries (which may be junctions)
    #[must_use]
    pub fn filter_journeys(&self, journeys: &[TrainJourney], graph: &RailwayGraph) -> Vec<TrainJourney> {
        // Build edge set if view has an edge path
        let edge_set: Option<std::collections::HashSet<usize>> = self.edge_path.as_ref()
            .map(|path| path.iter().copied().collect());

        let visible_stations = self.visible_stations(graph);

        journeys.iter()
            .filter_map(|journey| {
                // If view has an edge path, check if journey uses any of those edges
                if let Some(ref edges) = edge_set {
                    let uses_view_edges = journey.segments.iter()
                        .any(|seg| edges.contains(&seg.edge_index));

                    if !uses_view_edges {
                        return None; // Journey doesn't use any edges in this view
                    }
                }

                // Filter to only visible nodes, keeping track of which original indices are kept
                let visible_station_indices: std::collections::HashSet<usize> = journey.station_times.iter()
                    .enumerate()
                    .filter(|(_, (node_idx, _, _))| visible_stations.contains(node_idx))
                    .map(|(idx, _)| idx)
                    .collect();

                let filtered_times: Vec<_> = journey.station_times.iter()
                    .enumerate()
                    .filter(|(idx, _)| visible_station_indices.contains(idx))
                    .map(|(_, station)| *station)
                    .collect();

                if filtered_times.is_empty() {
                    None
                } else {
                    // Filter segments: keep segment i only if both station i and station i+1 are visible
                    // (segment i connects station i to station i+1)
                    let filtered_segments: Vec<_> = journey.segments.iter()
                        .enumerate()
                        .filter(|(i, _)| {
                            visible_station_indices.contains(i) &&
                            visible_station_indices.contains(&(i + 1))
                        })
                        .map(|(_, seg)| seg.clone())
                        .collect();

                    let mut filtered_journey = journey.clone();
                    filtered_journey.station_times = filtered_times;
                    filtered_journey.segments = filtered_segments;
                    // Preserve original route start/end nodes so we know true endpoints
                    filtered_journey.route_start_node = journey.route_start_node;
                    filtered_journey.route_end_node = journey.route_end_node;
                    Some(filtered_journey)
                }
            })
            .collect()
    }

    /// Filter conflicts to only those within this path
    #[must_use]
    pub fn filter_conflicts(&self, conflicts: &[Conflict], graph: &RailwayGraph, visible_journeys: &[crate::train_journey::TrainJourney]) -> Vec<Conflict> {
        // Build set of visible journey train numbers for O(1) lookup
        let visible_journey_ids: std::collections::HashSet<&str> = visible_journeys
            .iter()
            .map(|j| j.train_number.as_str())
            .collect();

        // Build edge path set for O(1) lookup if we have an edge path
        let edge_set: Option<std::collections::HashSet<usize>> = self.edge_path.as_ref()
            .map(|path| path.iter().copied().collect());

        let visible_nodes = self.visible_stations(graph);

        // Build enumeration_idx → NodeIndex mapping
        // Conflicts store station indices as enumeration indices from node_indices().enumerate()
        let enum_to_node: std::collections::HashMap<usize, petgraph::stable_graph::NodeIndex> =
            graph.graph.node_indices()
                .enumerate()
                .collect();

        conflicts.iter()
            .filter(|conflict| {
                // Check if at least one journey involved in the conflict is visible in this view
                // Only hide conflicts where NEITHER journey is visible
                if !visible_journey_ids.contains(conflict.journey1_id.as_str()) &&
                   !visible_journey_ids.contains(conflict.journey2_id.as_str()) {
                    return false;
                }

                // For track/block conflicts with edge_index, use edge-based matching
                if let Some(edge_idx) = conflict.edge_index {
                    if let Some(ref edges) = edge_set {
                        return edges.contains(&edge_idx);
                    }
                }

                // Fallback to station-based matching for platform conflicts or when no edge path
                // Convert enumeration indices to NodeIndex values
                let node1 = enum_to_node.get(&conflict.station1_idx);
                let node2 = enum_to_node.get(&conflict.station2_idx);

                match (node1, node2) {
                    (Some(n1), Some(n2)) => visible_nodes.contains(n1) && visible_nodes.contains(n2),
                    _ => false,
                }
            })
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Track, TrackDirection};
    use crate::models::railway_graph::tracks::Tracks;

    #[test]
    fn test_view_structure() {
        let view = GraphView {
            id: Uuid::new_v4(),
            name: "Test".to_string(),
            viewport_state: ViewportState::default(),
            station_range: Some((NodeIndex::new(0), NodeIndex::new(2))),
            edge_path: None,
            source_line_id: None,
        };

        assert_eq!(view.name, "Test");
        assert!(view.station_range.is_some());
    }

    #[test]
    fn test_default_main_line_empty_graph() {
        let graph = RailwayGraph::new();
        let view = GraphView::default_main_line(&graph);

        assert_eq!(view.name, "Main Line");
        assert_eq!(view.station_range, None);
    }

    #[test]
    fn test_default_main_line_with_stations() {
        let mut graph = RailwayGraph::new();
        let s1 = graph.add_or_get_station("A".to_string());
        let s2 = graph.add_or_get_station("B".to_string());
        graph.add_track(s1, s2, vec![Track { direction: TrackDirection::Bidirectional }], None);

        let view = GraphView::default_main_line(&graph);

        assert_eq!(view.name, "Main Line");
        assert!(view.station_range.is_some());
        let (from, to) = view.station_range.expect("station range should exist");
        assert!(from == s1 || from == s2);
        assert!(to == s1 || to == s2);
        assert_ne!(from, to);
    }

    #[test]
    fn the_main_line_of_a_branching_network_is_its_longest_path() {
        let mut graph = RailwayGraph::new();
        let single = || {
            vec![Track {
                direction: TrackDirection::Bidirectional,
            }]
        };
        // Dale - Arna - Bergen with a longer branch Arna - Voss - Myrdal - Finse
        // and a separate Flåm - Vatnahalsen pair.
        let dale = graph.add_or_get_station("Dale".to_string());
        let arna = graph.add_or_get_station("Arna".to_string());
        let bergen = graph.add_or_get_station("Bergen".to_string());
        let voss = graph.add_or_get_station("Voss".to_string());
        let myrdal = graph.add_or_get_station("Myrdal".to_string());
        let finse = graph.add_or_get_station("Finse".to_string());
        let flam = graph.add_or_get_station("Flåm".to_string());
        let vatnahalsen = graph.add_or_get_station("Vatnahalsen".to_string());
        graph.add_track(arna, dale, single(), None);
        graph.add_track(bergen, arna, single(), None);
        graph.add_track(arna, voss, single(), None);
        graph.add_track(voss, myrdal, single(), None);
        graph.add_track(myrdal, finse, single(), None);
        graph.add_track(flam, vatnahalsen, single(), None);

        // Bergen - Finse and Dale - Finse are both five stations; the lower
        // index end comes first, as the longest-path search gave it.
        let (from, to, nodes) = main_line_ends(&graph).expect("a main line");
        assert_eq!((from, to, nodes), (dale, finse, 5));
        assert_eq!(
            GraphView::default_main_line(&graph).station_range,
            Some((dale, finse))
        );
        assert!(main_line_ends(&RailwayGraph::new()).is_none());
    }

    #[test]
    fn test_calculate_path_with_graph() {
        let mut graph = RailwayGraph::new();
        let s1 = graph.add_or_get_station("A".to_string());
        let s2 = graph.add_or_get_station("B".to_string());
        let s3 = graph.add_or_get_station("C".to_string());
        graph.add_track(s1, s2, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(s2, s3, vec![Track { direction: TrackDirection::Bidirectional }], None);

        let view = GraphView {
            id: Uuid::new_v4(),
            name: "Test".to_string(),
            viewport_state: ViewportState::default(),
            station_range: Some((s1, s3)),
            edge_path: None,
            source_line_id: None,
        };

        let path = view.calculate_path(&graph);
        assert!(path.is_some());
        let path = path.expect("path should be calculable");
        assert_eq!(path.len(), 3);
        assert_eq!(path[0], s1);
        assert_eq!(path[1], s2);
        assert_eq!(path[2], s3);
    }

    #[test]
    fn test_calculate_path_no_station_range() {
        let graph = RailwayGraph::new();
        let view = GraphView {
            id: Uuid::new_v4(),
            name: "Test".to_string(),
            viewport_state: ViewportState::default(),
            station_range: None,
            edge_path: None,
            source_line_id: None,
        };

        let path = view.calculate_path(&graph);
        assert_eq!(path, None);
    }
}

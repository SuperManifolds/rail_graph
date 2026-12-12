//! Conflict detection over the canonical project.
//!
//! Callers clone the inputs under the project lock and compute here after the
//! lock is released.

use std::collections::HashSet;

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use railgraph_core::conflict::{
    detect_line_conflicts, detect_line_conflicts_into, Conflict, SerializableConflictContext,
    StationCrossing,
};
use railgraph_core::models::{Line, Project, ProjectSettings, RailwayGraph};
use railgraph_core::train_journey::TrainJourney;

/// The project fields conflict detection reads.
pub struct ConflictInput {
    pub graph: RailwayGraph,
    pub lines: Vec<Line>,
    pub settings: ProjectSettings,
}

impl ConflictInput {
    #[must_use]
    pub fn from_project(project: &Project) -> Self {
        Self {
            graph: project.graph.clone(),
            lines: project.lines.clone(),
            settings: project.settings.clone(),
        }
    }
}

/// Detected conflicts, with the map from the detector's station positions back
/// to graph nodes.
pub struct ConflictReport {
    pub conflicts: Vec<Conflict>,
    pub crossings: Vec<StationCrossing>,
    /// `station_nodes[i]` is the node the detector calls station `i`.
    pub station_nodes: Vec<NodeIndex>,
}

/// Lines to check: `line_ids`, narrowed to lines that touch `view_edges` when
/// given.
fn select_lines(
    input: &ConflictInput,
    line_ids: &HashSet<uuid::Uuid>,
    view_edges: Option<&[usize]>,
) -> Vec<Line> {
    let selected = input
        .lines
        .iter()
        .filter(|line| line_ids.contains(&line.id));
    let Some(view_edges) = view_edges else {
        return selected.cloned().collect();
    };
    let view_edge_set: HashSet<usize> = view_edges.iter().copied().collect();
    let view_station_set: HashSet<NodeIndex> = view_edges
        .iter()
        .filter_map(|&edge| input.graph.graph.edge_endpoints(EdgeIndex::new(edge)))
        .flat_map(|(a, b)| [a, b])
        .collect();
    selected
        .filter(|line| line_touches_view(line, &input.graph, &view_edge_set, &view_station_set))
        .cloned()
        .collect()
}

fn line_touches_view(
    line: &Line,
    graph: &RailwayGraph,
    view_edge_set: &HashSet<usize>,
    view_station_set: &HashSet<NodeIndex>,
) -> bool {
    line.forward_route
        .iter()
        .chain(line.return_route.iter())
        .any(|seg| {
            if view_edge_set.contains(&seg.edge_index) {
                return true;
            }
            graph
                .graph
                .edge_endpoints(EdgeIndex::new(seg.edge_index))
                .is_some_and(|(a, b)| {
                    view_station_set.contains(&a) || view_station_set.contains(&b)
                })
        })
}

/// Generate journeys for `lines` on `day` (all days when `None`).
#[must_use]
pub fn journeys(
    graph: &RailwayGraph,
    lines: &[Line],
    day: Option<chrono::Weekday>,
) -> Vec<TrainJourney> {
    TrainJourney::generate_journeys(lines, graph, day)
        .into_values()
        .collect()
}

/// Order of journeys handed to the detector. Detection stops at its cap, so
/// only a fixed order gives the same truncated list on every call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JourneyOrder {
    /// As generated: fastest, but a truncated list may differ between calls.
    AsGenerated,
    /// Sorted by departure time, train number and id.
    Stable,
}

/// The nodes in the order the detector numbers stations: `station_nodes[i]`
/// is the node the detector calls station `i`.
#[must_use]
pub fn station_nodes(graph: &RailwayGraph) -> Vec<NodeIndex> {
    graph.graph.node_indices().collect()
}

/// The journeys of the lines in `line_ids` (narrowed to `view_edges`) on
/// `day`, in `order`, and the detector context for them with the project's
/// conflict settings and the lines' train lengths.
fn prepare(
    input: &ConflictInput,
    line_ids: &HashSet<uuid::Uuid>,
    day: Option<chrono::Weekday>,
    view_edges: Option<&[usize]>,
    order: JourneyOrder,
) -> (Vec<TrainJourney>, SerializableConflictContext) {
    let lines = select_lines(input, line_ids, view_edges);
    let mut journeys = journeys(&input.graph, &lines, day);
    if order == JourneyOrder::Stable {
        journeys.sort_by(|a, b| {
            (a.departure_time, &a.train_number, a.id).cmp(&(b.departure_time, &b.train_number, b.id))
        });
    }
    let station_indices = station_nodes(&input.graph)
        .into_iter()
        .enumerate()
        .map(|(position, node)| (node, position))
        .collect();
    let context = SerializableConflictContext::from_graph(
        &input.graph,
        station_indices,
        input.settings.station_margin,
        input.settings.minimum_separation,
        input.settings.ignore_same_direction_platform_conflicts,
    )
    .with_spacing(input.settings.minimum_headway, input.settings.junction_clearance)
    .with_handedness(input.settings.track_handedness)
    .with_lines(&lines);
    (journeys, context)
}

/// Detect conflicts between the lines in `line_ids`, using the project's
/// conflict settings and the lines' train lengths. Detection stops after
/// `cap` conflicts.
#[must_use]
pub fn detect(
    input: &ConflictInput,
    line_ids: &HashSet<uuid::Uuid>,
    day: Option<chrono::Weekday>,
    view_edges: Option<&[usize]>,
    order: JourneyOrder,
    cap: usize,
) -> ConflictReport {
    let (journeys, context) = prepare(input, line_ids, day, view_edges, order);
    let (conflicts, crossings) =
        detect_line_conflicts(&journeys, &context.with_max_conflicts(cap));
    ConflictReport {
        conflicts,
        crossings,
        station_nodes: station_nodes(&input.graph),
    }
}

/// Like [`detect`], with no cap: every conflict goes to `sink` as it is
/// found and none is kept. Stations are numbered as [`station_nodes`] does.
pub fn detect_into(
    input: &ConflictInput,
    line_ids: &HashSet<uuid::Uuid>,
    day: Option<chrono::Weekday>,
    view_edges: Option<&[usize]>,
    order: JourneyOrder,
    sink: impl FnMut(Conflict),
) {
    let (journeys, context) = prepare(input, line_ids, day, view_edges, order);
    detect_line_conflicts_into(&journeys, &context, sink);
}

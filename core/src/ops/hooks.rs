//! Derived-state hooks that run inside a commit, after its ops, so their
//! changes share the commit's rev and undo entry.

use super::folder::init_sort_indices;
use super::layout::{auto_layout, LayoutScope};
use super::FieldSet;
use crate::models::{GraphView, Line, LineSortMode, Project, RailwayGraph, Routes, Stations};

/// The hooks by the names `docs/agent-api/actions.md` uses (`hook:<name>`).
pub const HOOKS: &[&str] = &["topology_relayout", "view_regeneration", "sort_index_init"];

/// Name of the generated view that follows the longest path in the graph.
const MAIN_LINE_VIEW_NAME: &str = "Main Line";

/// Node and edge counts of a graph. The graph hooks run when they change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Topology {
    nodes: usize,
    edges: usize,
}

impl Topology {
    fn of(graph: &RailwayGraph) -> Self {
        Self {
            nodes: graph.graph.node_count(),
            edges: graph.graph.edge_count(),
        }
    }
}

/// What the hooks compare a commit's result with: the project before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookBaseline {
    topology: Topology,
    line_sort_mode: LineSortMode,
    relayout: bool,
}

impl HookBaseline {
    #[must_use]
    pub fn of(project: &Project) -> Self {
        Self {
            topology: Topology::of(&project.graph),
            line_sort_mode: project.settings.line_sort_mode,
            relayout: true,
        }
    }

    /// For a commit whose ops laid the graph out: the topology hook keeps
    /// their positions.
    #[must_use]
    pub fn keeping_layout(self) -> Self {
        Self {
            relayout: false,
            ..self
        }
    }
}

/// Run the hooks after a commit changed the project from `before`.
///
/// When the node or edge count changed:
/// - with automatic layout on, and unless the ops laid the graph out, the
///   graph is laid out again when a node has no position
/// - views follow the new graph: the "Main Line" view takes the longest path,
///   line views their line's route, and station-range views the path
///   between their stations
///
/// When the line sort mode became manual, every line and folder without a
/// sort index gets its place in the tree.
///
/// Returns the fields the hooks changed.
pub fn run_commit_hooks(project: &mut Project, before: HookBaseline) -> FieldSet {
    let mut changed = FieldSet::empty();
    let manual = LineSortMode::Manual;
    if before.line_sort_mode != manual && project.settings.line_sort_mode == manual {
        changed |= init_sort_indices(project);
    }
    if Topology::of(&project.graph) == before.topology {
        return changed;
    }
    if before.relayout && relayout_unpositioned(project) {
        changed |= FieldSet::GRAPH;
    }
    if regenerate_views(&mut project.views, &project.lines, &project.graph) {
        changed |= FieldSet::VIEWS;
    }
    changed
}

/// Lay out the graph when automatic layout is on and some node has no
/// position. Returns whether it ran.
fn relayout_unpositioned(project: &mut Project) -> bool {
    if !project.settings.auto_layout_enabled || project.graph.graph.node_count() == 0 {
        return false;
    }
    let graph = &project.graph;
    let has_unpositioned = graph
        .graph
        .node_indices()
        .any(|node| graph.get_station_position(node).is_none());
    if !has_unpositioned {
        return false;
    }
    auto_layout(project, LayoutScope::All);
    true
}

/// Bring views up to date with the graph. Returns whether any view changed.
fn regenerate_views(views: &mut [GraphView], lines: &[Line], graph: &RailwayGraph) -> bool {
    let before = views.to_vec();
    if let Some(main_line) = views
        .iter_mut()
        .find(|view| view.name == MAIN_LINE_VIEW_NAME)
    {
        let regenerated = GraphView::default_main_line(graph);
        main_line.station_range = regenerated.station_range;
        main_line.edge_path = regenerated.edge_path;
    }
    for view in views.iter_mut() {
        update_view(view, lines, graph);
    }
    views != before.as_slice()
}

/// Line views follow their line; station-range views other than the main
/// line take the current path between their stations.
fn update_view(view: &mut GraphView, lines: &[Line], graph: &RailwayGraph) {
    if let Some(source_line_id) = view.source_line_id {
        if let Some(line) = lines.iter().find(|line| line.id == source_line_id) {
            view.update_from_line(line, graph);
        }
        return;
    }
    if view.name == MAIN_LINE_VIEW_NAME {
        return;
    }
    let Some((from, to)) = view.station_range else {
        return;
    };
    let Some(edge_path) = graph.find_path_between_nodes(from, to) else {
        return;
    };
    if !edge_path.is_empty() {
        view.edge_path = Some(edge_path.iter().map(|edge| edge.index()).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Track, TrackDirection, Tracks};
    use crate::ops::line::tests::fixture;

    fn single() -> Vec<Track> {
        vec![Track {
            direction: TrackDirection::Bidirectional,
        }]
    }

    #[test]
    fn nothing_runs_when_the_topology_is_unchanged() {
        let mut project = fixture();
        let before = HookBaseline::of(&project);
        assert_eq!(run_commit_hooks(&mut project, before), FieldSet::empty());
        assert!(project
            .graph
            .graph
            .node_weights()
            .all(|node| node.position().is_none()));
    }

    #[test]
    fn topology_relayout_places_unpositioned_nodes() {
        let mut project = fixture();
        let before = HookBaseline::of(&project);
        let bergen = project.graph.get_station_index("Bergen").expect("bergen");
        let dale = project.graph.add_or_get_station("Dale".to_string());
        project.graph.add_track(bergen, dale, single(), None);
        let changed = run_commit_hooks(&mut project, before);
        assert!(changed.contains(FieldSet::GRAPH));
        assert!(project
            .graph
            .graph
            .node_indices()
            .all(|node| project.graph.get_station_position(node).is_some()));
    }

    #[test]
    fn topology_relayout_respects_the_setting_and_positioned_graphs() {
        let mut project = fixture();
        project.settings.auto_layout_enabled = false;
        let before = HookBaseline::of(&project);
        project.graph.add_or_get_station("Dale".to_string());
        assert!(!run_commit_hooks(&mut project, before).contains(FieldSet::GRAPH));

        let mut project = fixture();
        for node in project.graph.graph.node_indices().collect::<Vec<_>>() {
            project.graph.set_station_position(node, (30.0, 30.0));
        }
        let before = HookBaseline::of(&project);
        let dale = project.graph.add_or_get_station("Dale".to_string());
        project.graph.set_station_position(dale, (60.0, 30.0));
        assert!(!run_commit_hooks(&mut project, before).contains(FieldSet::GRAPH));
        assert_eq!(project.graph.graph[dale].position(), Some((60.0, 30.0)));
    }

    #[test]
    fn view_regeneration_follows_the_graph() {
        let mut project = fixture();
        let bergen = project.graph.get_station_index("Bergen").expect("bergen");
        let voss = project.graph.get_station_index("Voss").expect("voss");
        let main_line = GraphView::default_main_line(&project.graph);
        let mut range = GraphView::from_station_range(
            "Bergen - Voss".to_string(),
            bergen,
            voss,
            &project.graph,
        )
        .expect("range view");
        range.edge_path = Some(Vec::new());
        let mut line_view = GraphView::default_main_line(&project.graph);
        line_view.name = "R10".to_string();
        line_view.source_line_id = Some(project.lines[0].id);
        project.views = vec![main_line, range, line_view];

        // A direct Bergen - Voss edge gives the range view a shorter path.
        let before = HookBaseline::of(&project);
        let shortcut = project.graph.add_track(bergen, voss, single(), Some(1.0));
        let changed = run_commit_hooks(&mut project, before);
        assert!(changed.contains(FieldSet::VIEWS));
        assert_eq!(project.views[1].edge_path, Some(vec![shortcut.index()]));
        assert!(project.views[0].station_range.is_some());
        let route: Vec<usize> = project.lines[0]
            .forward_route
            .iter()
            .map(|segment| segment.edge_index)
            .collect();
        assert_eq!(project.views[2].edge_path, Some(route));
        assert_eq!(project.views[2].station_range, Some((bergen, voss)));
    }

    #[test]
    fn switching_to_manual_order_numbers_unsorted_lines() {
        let mut project = fixture();
        project.lines.push(Line::create_from_ids(&["R11".to_string()], 1).remove(0));
        let before = HookBaseline::of(&project);
        assert_eq!(run_commit_hooks(&mut project, before), FieldSet::empty());
        project.settings.line_sort_mode = LineSortMode::Manual;
        assert_eq!(run_commit_hooks(&mut project, before), FieldSet::LINES);
        let indices: Vec<Option<f64>> = project.lines.iter().map(|line| line.sort_index).collect();
        assert_eq!(indices, vec![Some(0.0), Some(1.0)]);
        // Already manual before the commit: nothing to number.
        project.lines[1].sort_index = None;
        let manual = HookBaseline::of(&project);
        assert_eq!(run_commit_hooks(&mut project, manual), FieldSet::empty());
    }

    #[test]
    fn ops_that_laid_out_the_graph_keep_their_positions() {
        let mut project = fixture();
        let before = HookBaseline::of(&project).keeping_layout();
        project.graph.add_or_get_station("Dale".to_string());
        let changed = run_commit_hooks(&mut project, before);
        assert!(!changed.contains(FieldSet::GRAPH));
        assert!(project
            .graph
            .graph
            .node_weights()
            .all(|node| node.position().is_none()));
    }
}

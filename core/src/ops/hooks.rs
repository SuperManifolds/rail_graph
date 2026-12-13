//! Derived-state hooks that run inside a commit, after its ops, so their
//! changes share the commit's rev and undo entry.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::folder::init_sort_indices;
use super::layout::{geographic_layout, schematic_layout, LayoutScope};
use super::FieldSet;
use crate::models::{
    main_line_ends, GraphView, Line, LineSortMode, Node, Project, RailwayGraph, Routes, Stations,
    MAIN_LINE_VIEW_NAME,
};

/// The hooks by the names `docs/agent-api/actions.md` uses (`hook:<name>`).
pub const HOOKS: &[&str] = &["topology_relayout", "view_regeneration", "sort_index_init"];

/// A fingerprint of which nodes and edges a graph has: each node's index,
/// kind and name, and each edge's index and endpoints. Deleting a station
/// and adding another in its slot changes it, as does replacing a track
/// with one between other nodes. The graph hooks run when it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Topology(u64);

impl Topology {
    fn of(graph: &RailwayGraph) -> Self {
        let mut hasher = DefaultHasher::new();
        for node in graph.graph.node_indices() {
            node.index().hash(&mut hasher);
            match &graph.graph[node] {
                Node::Station(station) => (0_u8, &station.name).hash(&mut hasher),
                Node::Junction(junction) => (1_u8, &junction.name).hash(&mut hasher),
            }
        }
        for edge in graph.graph.edge_indices() {
            edge.index().hash(&mut hasher);
            graph
                .graph
                .edge_endpoints(edge)
                .map(|(source, target)| (source.index(), target.index()))
                .hash(&mut hasher);
        }
        Self(hasher.finish())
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
/// When the graph's nodes or edges changed (see [`Topology`]):
/// - with automatic layout on, and unless the ops laid the graph out, the
///   graph is laid out again when a node has no position
/// - views follow the new graph: the "Main Line" view keeps its stations
///   while a path between them is still as long as the main line
///   [`main_line_ends`] picks and takes that pick otherwise, line views
///   follow their line's route, and station-range views the path between
///   their stations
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
/// position: when stations have coordinates, place only the nodes without
/// a position, from coordinates; otherwise lay out the whole graph
/// schematically. Returns whether it ran.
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
    if !geographic_layout(project, LayoutScope::Unpositioned) {
        schematic_layout(project, LayoutScope::All);
    }
    true
}

/// Bring views up to date with the graph. Returns whether any view changed.
fn regenerate_views(views: &mut [GraphView], lines: &[Line], graph: &RailwayGraph) -> bool {
    let before = views.to_vec();
    if let Some(main_line) = views
        .iter_mut()
        .find(|view| view.name == MAIN_LINE_VIEW_NAME)
    {
        refresh_main_line(main_line, graph);
    }
    for view in views.iter_mut() {
        update_view(view, lines, graph);
    }
    views != before.as_slice()
}

/// Keep the main line view's stations while the path between them is at
/// least as long as the main line the graph has now; take that main line
/// otherwise.
fn refresh_main_line(view: &mut GraphView, graph: &RailwayGraph) {
    let pick = main_line_ends(graph);
    let stored_nodes = view.calculate_path(graph).map(|path| path.len());
    let keep = stored_nodes
        .zip(pick)
        .is_some_and(|(stored, (_, _, nodes))| stored >= nodes);
    if keep {
        return;
    }
    view.station_range = pick.map(|(from, to, _)| (from, to));
    view.edge_path = None;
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
    use std::time::{Duration, Instant};

    use super::*;
    use crate::models::{Track, TrackDirection, Tracks};
    use crate::ops::line::tests::fixture;
    use crate::ops::{
        apply, new_project, ApplyCtx, FileSource, IdGenerations, ImportOp, InfraOp,
        NimbyImportOptions, Op, OpError,
    };

    /// The owner's NSB network as NIMBY Rails exports it.
    const NSB_EXPORT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../timetable.json");
    /// The most the hooks may take after one commit, in a debug build.
    const HOOK_BUDGET: Duration = Duration::from_secs(1);
    /// Stations on the ladder test network; a loop joins each neighbouring pair.
    const LADDER_STATIONS: usize = 31;

    fn single() -> Vec<Track> {
        vec![Track {
            direction: TrackDirection::Bidirectional,
        }]
    }

    /// Files read from disk.
    struct DiskFiles;

    impl FileSource for DiskFiles {
        fn read(&self, path: &str) -> Result<Vec<u8>, OpError> {
            std::fs::read(path).map_err(|e| OpError::NotFound(format!("{path}: {e}")))
        }
    }

    /// Apply `ops` the way a backend commit does, then run the hooks.
    fn commit(project: &mut Project, ops: &[Op]) -> FieldSet {
        let generations = IdGenerations::default();
        let ctx = ApplyCtx {
            generations: &generations,
            files: Some(&DiskFiles),
        };
        let before = HookBaseline::of(project);
        let mut laid_out = false;
        for op in ops {
            laid_out |= apply(project, op, &ctx).expect("op applies").laid_out;
        }
        let before = if laid_out {
            before.keeping_layout()
        } else {
            before
        };
        run_commit_hooks(project, before)
    }

    /// Run the hooks on a thread and wait for them at most `HOOK_BUDGET`, so
    /// a slow pick fails the test instead of hanging it.
    fn timed_hooks(project: &mut Project, before: HookBaseline) -> (FieldSet, Duration) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut work = std::mem::replace(project, Project::empty());
        std::thread::spawn(move || {
            let started = Instant::now();
            let changed = run_commit_hooks(&mut work, before);
            let _ = sender.send((work, changed, started.elapsed()));
        });
        let (work, changed, elapsed) = receiver
            .recv_timeout(HOOK_BUDGET)
            .unwrap_or_else(|_| panic!("hooks did not finish within {HOOK_BUDGET:?}"));
        *project = work;
        (changed, elapsed)
    }

    /// Stations S0 to S30 in a row, each neighbouring pair joined by a direct
    /// track and by a passing loop node: 2^30 simple paths end to end.
    fn add_ladder(graph: &mut RailwayGraph) -> Vec<petgraph::stable_graph::NodeIndex> {
        let stations: Vec<_> = (0..LADDER_STATIONS)
            .map(|i| graph.add_or_get_station(format!("S{i}")))
            .collect();
        for (i, pair) in stations.windows(2).enumerate() {
            let passing_loop = graph.add_or_get_station(format!("Loop {i}"));
            graph.add_track(pair[0], pair[1], single(), None);
            graph.add_track(pair[0], passing_loop, single(), None);
            graph.add_track(passing_loop, pair[1], single(), None);
        }
        stations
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
    fn topology_relayout_places_new_nodes_from_coordinates_and_keeps_the_rest() {
        let mut project = fixture();
        let set_lonlat = |project: &mut Project, name: &str, lonlat: (f64, f64)| {
            let node = project.graph.get_station_index(name).expect("station");
            if let Node::Station(station) = &mut project.graph.graph[node] {
                station.lonlat = Some(lonlat);
            }
            node
        };
        let bergen = set_lonlat(&mut project, "Bergen", (5.3351, 60.3895));
        let arna = set_lonlat(&mut project, "Arna", (5.4645, 60.4199));
        let voss = set_lonlat(&mut project, "Voss", (6.4157, 60.6289));
        let myrdal = set_lonlat(&mut project, "Myrdal", (7.1225, 60.7353));
        assert!(geographic_layout(&mut project, LayoutScope::All));
        let placed = |project: &Project| {
            [bergen, arna, voss, myrdal].map(|node| project.graph.graph[node].position())
        };
        let before_positions = placed(&project);

        let before = HookBaseline::of(&project);
        project.graph.add_or_get_station("Dale".to_string());
        let dale = set_lonlat(&mut project, "Dale", (5.7934, 60.5866));
        project.graph.add_track(arna, dale, single(), None);
        let changed = run_commit_hooks(&mut project, before);
        assert!(changed.contains(FieldSet::GRAPH));
        assert_eq!(placed(&project), before_positions);
        let x = |node: petgraph::stable_graph::NodeIndex| project.graph.graph[node].position().expect("placed").0;
        assert!(x(arna) < x(dale) && x(dale) < x(voss), "Dale lies between Arna and Voss");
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

    #[test]
    fn the_main_line_of_a_ladder_of_loops_is_picked_in_well_under_a_second() {
        let mut project = new_project("Ladder");
        let before = HookBaseline::of(&project);
        let stations = add_ladder(&mut project.graph);
        let (changed, elapsed) = timed_hooks(&mut project, before);
        assert!(elapsed < HOOK_BUDGET, "hooks took {elapsed:?}");
        assert!(changed.contains(FieldSet::VIEWS));
        let ends = (stations[0], stations[LADDER_STATIONS - 1]);
        assert_eq!(project.views[0].name, MAIN_LINE_VIEW_NAME);
        assert_eq!(project.views[0].station_range, Some(ends));
    }

    #[test]
    fn the_main_line_of_the_nsb_import_is_picked_in_well_under_a_second() {
        let mut project = new_project("NSB");
        let generations = IdGenerations::default();
        let ctx = ApplyCtx {
            generations: &generations,
            files: Some(&DiskFiles),
        };
        let before = HookBaseline::of(&project);
        let op = Op::Import(ImportOp::ImportNimby {
            path: NSB_EXPORT.to_string(),
            options: NimbyImportOptions::default(),
            sidecar_path: None,
        });
        let outcome = apply(&mut project, &op, &ctx).expect("NSB imports");
        let before = if outcome.laid_out {
            before.keeping_layout()
        } else {
            before
        };
        let (changed, elapsed) = timed_hooks(&mut project, before);
        eprintln!("NSB commit hooks: {elapsed:?}");
        assert!(elapsed < HOOK_BUDGET, "hooks took {elapsed:?}");
        assert!(changed.contains(FieldSet::VIEWS));
        let main_line = &project.views[0];
        assert!(main_line.station_range.is_some());
        assert!(main_line
            .calculate_path(&project.graph)
            .is_some_and(|p| p.len() > 2));
    }

    #[test]
    fn the_main_line_grows_with_the_graph_and_otherwise_keeps_its_stations() {
        let mut project = new_project("Vossebanen");
        let before = HookBaseline::of(&project);
        let bergen = project.graph.add_or_get_station("Bergen".to_string());
        let arna = project.graph.add_or_get_station("Arna".to_string());
        project.graph.add_track(bergen, arna, single(), None);
        run_commit_hooks(&mut project, before);
        assert_eq!(project.views[0].station_range, Some((bergen, arna)));

        // A longer line takes over the view.
        let before = HookBaseline::of(&project);
        let voss = project.graph.add_or_get_station("Voss".to_string());
        project.graph.add_track(arna, voss, single(), None);
        run_commit_hooks(&mut project, before);
        assert_eq!(project.views[0].station_range, Some((bergen, voss)));

        // A branch as long as the line leaves the view where it is.
        let before = HookBaseline::of(&project);
        let dale = project.graph.add_or_get_station("Dale".to_string());
        project.graph.add_track(arna, dale, single(), None);
        run_commit_hooks(&mut project, before);
        assert_eq!(project.views[0].station_range, Some((bergen, voss)));
    }

    #[test]
    fn the_main_line_keeps_a_stored_pair_as_long_as_the_pick_until_a_longer_one_appears() {
        let mut project = new_project("Vossebanen");
        let bergen = project.graph.add_or_get_station("Bergen".to_string());
        let arna = project.graph.add_or_get_station("Arna".to_string());
        let voss = project.graph.add_or_get_station("Voss".to_string());
        let dale = project.graph.add_or_get_station("Dale".to_string());
        for (a, b) in [(bergen, arna), (arna, voss), (arna, dale)] {
            project.graph.add_track(a, b, single(), None);
        }
        let (pick_from, pick_to, nodes) = main_line_ends(&project.graph).expect("main line");
        assert_eq!(nodes, 3);
        // Every pair of ends is three stations apart; store one the sweep
        // does not pick.
        let stored = [(bergen, voss), (bergen, dale), (voss, dale)]
            .into_iter()
            .find(|&pair| pair != (pick_from, pick_to))
            .expect("another pair");
        project.views[0].station_range = Some(stored);
        project.views[0].edge_path = None;

        // A station off the network changes the topology, not the length.
        let before = HookBaseline::of(&project);
        project.graph.add_or_get_station("Ulriken".to_string());
        run_commit_hooks(&mut project, before);
        assert_eq!(project.views[0].station_range, Some(stored));

        // A strictly longer line takes over.
        let before = HookBaseline::of(&project);
        let myrdal = project.graph.add_or_get_station("Myrdal".to_string());
        project.graph.add_track(voss, myrdal, single(), None);
        run_commit_hooks(&mut project, before);
        let (from, to, nodes) = main_line_ends(&project.graph).expect("main line");
        assert_eq!(nodes, 4);
        assert_eq!(project.views[0].station_range, Some((from, to)));
    }

    #[test]
    fn a_batch_that_swaps_a_station_still_runs_the_hooks() {
        let mut project = new_project("Vestlandet");
        let bergen = project.graph.add_or_get_station("Bergen".to_string());
        project.graph.add_or_get_station("Arna".to_string());
        project.graph.set_station_position(bergen, (100.0, 500.0));
        let arna = project.graph.get_station_index("Arna").expect("arna");
        project.graph.set_station_position(arna, (200.0, 500.0));
        let generations = IdGenerations::default();
        let ops = [
            Op::Infra(InfraOp::DeleteStation {
                node: generations.node_id(arna),
            }),
            Op::Infra(InfraOp::AddStation {
                name: "Voss".to_string(),
                passing_loop: false,
                platforms: Vec::new(),
                position: None,
                connect_to: None,
                split_edge: None,
            }),
        ];
        let counts = |p: &Project| (p.graph.graph.node_count(), p.graph.graph.edge_count());
        let before_counts = counts(&project);
        let changed = commit(&mut project, &ops);
        assert_eq!(
            counts(&project),
            before_counts,
            "the batch keeps the counts"
        );
        let voss = project.graph.get_station_index("Voss").expect("voss");
        assert_eq!(voss, arna, "Voss takes Arna's slot");
        assert!(changed.contains(FieldSet::GRAPH));
        assert!(project.graph.get_station_position(voss).is_some());
    }

    #[test]
    fn a_batch_that_swaps_a_track_still_regenerates_views() {
        let mut project = fixture();
        let bergen = project.graph.get_station_index("Bergen").expect("bergen");
        let voss = project.graph.get_station_index("Voss").expect("voss");
        let arna = project.graph.get_station_index("Arna").expect("arna");
        let range = GraphView::from_station_range(
            "Bergen - Voss".to_string(),
            bergen,
            voss,
            &project.graph,
        )
        .expect("range view");
        project.views.push(range);
        let generations = IdGenerations::default();
        let arna_voss = project
            .graph
            .graph
            .find_edge(arna, voss)
            .expect("Arna - Voss");
        let ops = [
            Op::Infra(InfraOp::DeleteTrack {
                edge: generations.edge_id(arna_voss),
            }),
            Op::Infra(InfraOp::AddTrack {
                a: generations.node_id(bergen),
                b: generations.node_id(voss),
                tracks: 1,
                distance: None,
            }),
        ];
        let changed = commit(&mut project, &ops);
        let shortcut = project
            .graph
            .graph
            .find_edge(bergen, voss)
            .expect("shortcut");
        assert_eq!(shortcut, arna_voss, "the new track takes the old slot");
        assert!(changed.contains(FieldSet::VIEWS));
        let view = project.views.last().expect("range view");
        assert_eq!(view.edge_path, Some(vec![shortcut.index()]));
    }
}

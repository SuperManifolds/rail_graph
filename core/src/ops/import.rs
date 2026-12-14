//! Import ops (inventory M2, M9, M17). They read their file through the
//! [`FileSource`](super::FileSource) of the commit, which checks the path.

use serde::{Deserialize, Serialize};

use super::{ApplyCtx, FieldSet, ObjectId, OpError, OpOutcome, RemovedSlots};
use crate::auto_layout::GRID_SIZE;
use crate::import::csv::{
    parse_csv_with_existing_infrastructure, parse_csv_with_mapping, CsvImportConfig,
};
use crate::import::jtraingraph::{import_jtraingraph, parse_jtraingraph};
use crate::import::nimby::{import_nimby_lines, parse_nimby_json, NimbyImportConfig};
use crate::import::nimby_sidecar::{self, parse_sidecar, Sidecar, SidecarReport};
use crate::models::{Line, Project, RailwayGraph};

fn default_true() -> bool {
    true
}

/// What a NIMBY Rails import does. Track handedness and station spacing come
/// from the project settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NimbyImportOptions {
    /// NIMBY line ids to import (the `id` of the export's `Line` records).
    /// Omit for every line; lines with fewer than two stops and `D-`
    /// deadhead lines are always skipped.
    #[serde(default)]
    pub lines: Option<Vec<String>>,
    /// Build stations, tracks and passing loops from the lines, then lay
    /// them out from the stations' coordinates. Default true.
    #[serde(default = "default_true")]
    pub infrastructure: bool,
    /// Create the lines with their routes and schedules. Default true.
    #[serde(default = "default_true")]
    pub schedules: bool,
    /// With `schedules`, update existing lines that have the same code
    /// instead of adding new ones. An updated line takes its routes and
    /// runs from the export: departures from an earlier import are replaced,
    /// and manual departures added by hand stay. Each stop takes the
    /// export's wait, except a wait changed since the earlier import, which
    /// stays. A line without an import baseline keeps its waits by station,
    /// per direction. A new line that no schedule runs is not added.
    #[serde(default)]
    pub update_existing: bool,
}

impl NimbyImportOptions {
    /// The options the import window's config stands for: one pass, either
    /// infrastructure or schedules.
    #[must_use]
    pub fn from_config(config: &NimbyImportConfig) -> Self {
        Self {
            lines: config.selected_line_ids.clone(),
            infrastructure: config.create_infrastructure,
            schedules: !config.create_infrastructure,
            update_existing: config.update_existing,
        }
    }

    fn config(&self, project: &Project, create_infrastructure: bool) -> NimbyImportConfig {
        NimbyImportConfig {
            create_infrastructure,
            selected_line_ids: self.lines.clone(),
            handedness: project.settings.track_handedness,
            station_spacing: project.settings.default_node_distance_grid_squares * GRID_SIZE,
            update_existing: self.update_existing,
        }
    }
}

/// Paths must sit under an owner-listed file root when an agent sends them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ImportOp {
    /// Import a NIMBY Rails timetable export (`.json`).
    ImportNimby {
        path: String,
        #[serde(default)]
        options: NimbyImportOptions,
        /// An infrastructure sidecar (schema v1, see
        /// `docs/agent-api/sidecar-schema-v1.md`) read alongside the export.
        /// Its sections apply after the infrastructure pass, so the lines
        /// route over the real tracks, loops and junctions; its platforms
        /// and lines apply after the lines pass.
        #[serde(default)]
        sidecar_path: Option<String>,
    },
    /// Import a CSV timetable with the column mapping from `analyze_csv`.
    ImportCsv {
        path: String,
        #[cfg_attr(feature = "schema", schemars(with = "serde_json::Value"))]
        config: CsvImportConfig,
    },
    /// Import a `JTrainGraph` timetable (`.fpl`).
    ImportJTrainGraph { path: String },
    /// Apply an infrastructure sidecar (schema v1) to the open project:
    /// track counts, loops, junctions and block signals per section, platform
    /// lengths per station and train data per line, matched by NIMBY ids.
    /// Lines on split edges run over both halves.
    ApplySidecar { path: String },
}

impl ImportOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "ImportNimby",
        "ImportCsv",
        "ImportJTrainGraph",
        "ApplySidecar",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::ImportNimby { .. } => "ImportNimby",
            Self::ImportCsv { .. } => "ImportCsv",
            Self::ImportJTrainGraph { .. } => "ImportJTrainGraph",
            Self::ApplySidecar { .. } => "ApplySidecar",
        }
    }
}

impl Default for NimbyImportOptions {
    fn default() -> Self {
        Self {
            lines: None,
            infrastructure: true,
            schedules: true,
            update_existing: false,
        }
    }
}

fn read_text(ctx: &ApplyCtx, path: &str) -> Result<String, OpError> {
    let files = ctx
        .files
        .ok_or_else(|| OpError::InvalidArgument("file access is not available here".to_string()))?;
    let bytes = files.read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn lines_added(project: &mut Project, lines: Vec<Line>, mut changed: FieldSet) -> OpOutcome {
    let created: Vec<ObjectId> = lines.iter().map(|line| ObjectId::Line(line.id)).collect();
    if !lines.is_empty() {
        changed |= FieldSet::LINES;
    }
    project.lines.extend(lines);
    OpOutcome {
        touched: created.clone(),
        created,
        ..OpOutcome::changed(changed)
    }
}

/// The lines in `after` that differ from their copy in `before`.
fn lines_changed(before: &[Line], after: &[Line]) -> Vec<ObjectId> {
    after
        .iter()
        .zip(before)
        .filter(|(now, was)| now != was)
        .map(|(now, _)| ObjectId::Line(now.id))
        .collect()
}

fn read_sidecar(ctx: &ApplyCtx, path: Option<&String>) -> Result<Option<Sidecar>, OpError> {
    path.map(|path| parse_sidecar(&read_text(ctx, path)?).map_err(OpError::InvalidArgument))
        .transpose()
}

/// The sidecar's through routes, platforms and lines, after the lines
/// exist.
fn apply_sidecar_stations_and_lines(
    project: &mut Project,
    sidecar: &Sidecar,
    report: &mut SidecarReport,
) {
    nimby_sidecar::apply_through_routes(project, sidecar, report);
    nimby_sidecar::apply_stations(&mut project.graph, sidecar, report);
    nimby_sidecar::apply_lines(&mut project.lines, &project.graph, sidecar, report);
}

fn import_nimby(
    project: &mut Project,
    text: &str,
    sidecar: Option<&Sidecar>,
    options: &NimbyImportOptions,
) -> Result<OpOutcome, OpError> {
    if !options.infrastructure && !options.schedules {
        return Err(OpError::InvalidArgument(
            "choose infrastructure, schedules or both".to_string(),
        ));
    }
    let data = parse_nimby_json(text).map_err(OpError::InvalidArgument)?;
    let mut changed = FieldSet::empty();
    let mut report = SidecarReport::default();
    if options.infrastructure {
        let config = options.config(project, true);
        let existing = project.lines.len();
        import_nimby_lines(&data, &config, &mut project.graph, existing, None)
            .map_err(OpError::InvalidArgument)?;
        project.settings.check_platform_length = false;
        changed |= FieldSet::GRAPH | FieldSet::SETTINGS;
    }
    if let Some(sidecar) = sidecar {
        nimby_sidecar::check_clock(sidecar, data.clock_epoch_s, &mut report);
        nimby_sidecar::apply_sections(project, sidecar, &mut report);
        changed |= FieldSet::GRAPH | FieldSet::LINES;
    }
    let laid_out = options.infrastructure;
    let mut outcome = if options.schedules {
        let config = options.config(project, false);
        let existing = project.lines.len();
        let before = config.update_existing.then(|| project.lines.clone());
        let updated = config.update_existing.then_some(&mut project.lines);
        let lines = import_nimby_lines(&data, &config, &mut project.graph, existing, updated)
            .map_err(OpError::InvalidArgument)?;
        changed |= FieldSet::GRAPH;
        let updated_ids = before.map_or_else(Vec::new, |before| lines_changed(&before, &project.lines));
        if !updated_ids.is_empty() {
            changed |= FieldSet::LINES;
        }
        let mut outcome = lines_added(project, lines, changed);
        outcome.touched.extend(updated_ids);
        outcome
    } else {
        OpOutcome::changed(changed)
    };
    if let Some(sidecar) = sidecar {
        apply_sidecar_stations_and_lines(project, sidecar, &mut report);
        log::info!("NIMBY sidecar applied: {}", report.summary());
    }
    outcome.laid_out = laid_out;
    outcome.warnings = report.warnings;
    outcome.removed = report.removed;
    Ok(outcome)
}

/// Apply a sidecar to a project that already has the imported graph and
/// lines. New nodes sit between their neighbours, so the commit keeps the
/// layout.
fn apply_sidecar(project: &mut Project, sidecar: &Sidecar) -> OpOutcome {
    let mut report = SidecarReport::default();
    nimby_sidecar::apply_sections(project, sidecar, &mut report);
    apply_sidecar_stations_and_lines(project, sidecar, &mut report);
    log::info!("NIMBY sidecar applied: {}", report.summary());
    OpOutcome {
        laid_out: true,
        warnings: report.warnings,
        removed: report.removed,
        ..OpOutcome::changed(FieldSet::GRAPH | FieldSet::LINES)
    }
}

/// What each graph slot held before an import, so the slots it removed or
/// refilled with something else can be reported for their generations.
struct GraphSlots {
    nodes: Vec<(usize, String)>,
    edges: Vec<(usize, (usize, usize))>,
}

impl GraphSlots {
    fn capture(graph: &RailwayGraph) -> Self {
        Self {
            nodes: graph
                .graph
                .node_indices()
                .map(|node| (node.index(), graph.graph[node].display_name()))
                .collect(),
            edges: graph
                .graph
                .edge_indices()
                .filter_map(|edge| {
                    let (a, b) = graph.graph.edge_endpoints(edge)?;
                    Some((edge.index(), (a.index(), b.index())))
                })
                .collect(),
        }
    }

    /// Slots that are gone or hold a different node or edge now, and the
    /// slots in `known` (removed by the import itself) that held something
    /// before it.
    fn removed(&self, graph: &RailwayGraph, known: &RemovedSlots) -> RemovedSlots {
        let after = Self::capture(graph);
        RemovedSlots {
            nodes: changed_slots(&self.nodes, &after.nodes, &known.nodes),
            edges: changed_slots(&self.edges, &after.edges, &known.edges),
        }
    }
}

fn changed_slots<T: PartialEq>(
    before: &[(usize, T)],
    after: &[(usize, T)],
    known: &[usize],
) -> Vec<usize> {
    let now: std::collections::HashMap<usize, &T> =
        after.iter().map(|(slot, held)| (*slot, held)).collect();
    let known: std::collections::HashSet<usize> = known.iter().copied().collect();
    before
        .iter()
        .filter(|(slot, held)| now.get(slot) != Some(&held) || known.contains(slot))
        .map(|(slot, _)| *slot)
        .collect()
}

fn import_csv(
    project: &mut Project,
    text: &str,
    config: &CsvImportConfig,
) -> Result<OpOutcome, OpError> {
    let existing = project.lines.len();
    let handedness = project.settings.track_handedness;
    let lines = if config.disable_infrastructure {
        parse_csv_with_existing_infrastructure(
            text,
            config,
            &mut project.graph,
            existing,
            handedness,
        )
        .map_err(OpError::InvalidArgument)?
    } else {
        parse_csv_with_mapping(text, config, &mut project.graph, existing, handedness)
    };
    Ok(lines_added(project, lines, FieldSet::GRAPH))
}

fn import_fpl(project: &mut Project, text: &str) -> Result<OpOutcome, OpError> {
    let timetable = parse_jtraingraph(text)
        .map_err(|e| OpError::InvalidArgument(format!("not a JTrainGraph file: {e}")))?;
    let existing_names: Vec<String> = project.lines.iter().map(|line| line.name.clone()).collect();
    let lines = import_jtraingraph(
        &timetable,
        &mut project.graph,
        project.lines.len(),
        &existing_names,
        project.settings.track_handedness,
    )
    .map_err(OpError::InvalidArgument)?;
    Ok(lines_added(project, lines, FieldSet::GRAPH))
}

pub(super) fn apply(
    project: &mut Project,
    op: &ImportOp,
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    match op {
        ImportOp::ImportNimby {
            path,
            options,
            sidecar_path,
        } => {
            let sidecar = read_sidecar(ctx, sidecar_path.as_ref())?;
            let text = read_text(ctx, path)?;
            let slots = GraphSlots::capture(&project.graph);
            let mut outcome = import_nimby(project, &text, sidecar.as_ref(), options)?;
            outcome.removed = slots.removed(&project.graph, &outcome.removed);
            Ok(outcome)
        }
        ImportOp::ImportCsv { path, config } => import_csv(project, &read_text(ctx, path)?, config),
        ImportOp::ImportJTrainGraph { path } => import_fpl(project, &read_text(ctx, path)?),
        ImportOp::ApplySidecar { path } => {
            let sidecar =
                parse_sidecar(&read_text(ctx, path)?).map_err(OpError::InvalidArgument)?;
            let slots = GraphSlots::capture(&project.graph);
            let mut outcome = apply_sidecar(project, &sidecar);
            outcome.removed = slots.removed(&project.graph, &outcome.removed);
            Ok(outcome)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use petgraph::stable_graph::{EdgeIndex, NodeIndex};

    use super::*;
    use crate::import::csv::analyze_csv;
    use crate::models::{
        ExternalRunRef, Node, RailwayGraph, RouteSegment, Stations, TrackDirection,
    };
    use crate::ops::{FileSource, IdGenerations};

    const NIMBY_FIXTURE: &str = r#"[
        {"class": "ExportMeta", "company_name": "Vestbanen", "export_version": 1},
        {"class": "Station", "id": "0x1", "name": "Bergen", "lonlat": [5.33, 60.39]},
        {"class": "Station", "id": "0x2", "name": "Arna", "lonlat": [5.47, 60.42]},
        {"class": "Station", "id": "0x3", "name": "Voss", "lonlat": [6.42, 60.63]},
        {"class": "Line", "id": "0x10", "name": "R40 Bergen - Voss", "code": "R40", "color": "0xff0000ff",
         "stops": [
            {"idx": 0, "leg_distance": 0.0, "station_id": "0x1", "arrival": 0, "departure": 60},
            {"idx": 1, "leg_distance": 8000.0, "station_id": "0x2", "arrival": 600, "departure": 660},
            {"idx": 2, "leg_distance": 60000.0, "station_id": "0x3", "arrival": 3600, "departure": 3660}
         ]}
    ]"#;

    const CSV_FIXTURE: &str = "Station,R10,R11\nBergen,0:00:00,0:00:00\nArna,0:10:00,0:12:00\nVoss,0:55:00,0:58:00\n";

    /// Files held in memory, by path.
    struct MemoryFiles(HashMap<String, String>);

    impl FileSource for MemoryFiles {
        fn read(&self, path: &str) -> Result<Vec<u8>, OpError> {
            self.0
                .get(path)
                .map(|text| text.as_bytes().to_vec())
                .ok_or_else(|| OpError::NotFound(path.to_string()))
        }
    }

    fn run(
        project: &mut Project,
        op: &ImportOp,
        files: &MemoryFiles,
    ) -> Result<OpOutcome, OpError> {
        let generations = IdGenerations::default();
        apply(
            project,
            op,
            &ApplyCtx {
                generations: &generations,
                files: Some(files),
            },
        )
    }

    fn files(path: &str, text: &str) -> MemoryFiles {
        MemoryFiles(HashMap::from([(path.to_string(), text.to_string())]))
    }

    #[test]
    fn nimby_imports_infrastructure_then_lines_in_one_op() {
        let mut project = Project::empty();
        let files = files("vestbanen.json", NIMBY_FIXTURE);
        let op = ImportOp::ImportNimby {
            path: "vestbanen.json".to_string(),
            options: NimbyImportOptions::default(),
            sidecar_path: None,
        };
        let outcome = run(&mut project, &op, &files).expect("import");
        assert_eq!(project.graph.graph.node_count(), 3);
        assert_eq!(project.lines.len(), 1);
        assert_eq!(outcome.created, vec![ObjectId::Line(project.lines[0].id)]);
        assert!(outcome.changed.contains(FieldSet::GRAPH | FieldSet::LINES));
        assert!(outcome.laid_out, "the outcome marks the graph as laid out");
        assert!(project
            .graph
            .graph
            .node_indices()
            .all(|node| project.graph.get_station_position(node).is_some()));
    }

    #[test]
    fn a_nimby_infrastructure_import_turns_platform_length_checks_off() {
        let files = files("vestbanen.json", NIMBY_FIXTURE);
        let import = |project: &mut Project, options: NimbyImportOptions| {
            let op = ImportOp::ImportNimby {
                path: "vestbanen.json".to_string(),
                options,
                sidecar_path: None,
            };
            run(project, &op, &files).expect("import").changed
        };
        let mut project = Project::empty();
        let infrastructure_only = NimbyImportOptions {
            schedules: false,
            ..NimbyImportOptions::default()
        };
        let changed = import(&mut project, infrastructure_only);
        assert!(!project.settings.check_platform_length);
        assert!(changed.contains(FieldSet::SETTINGS), "the undo entry restores it");
        project.settings.check_platform_length = true;
        let schedules_only = NimbyImportOptions {
            infrastructure: false,
            ..NimbyImportOptions::default()
        };
        let changed = import(&mut project, schedules_only);
        assert!(project.settings.check_platform_length, "a schedules import leaves it alone");
        assert!(!changed.contains(FieldSet::SETTINGS));
    }

    #[test]
    fn the_import_window_runs_one_pass() {
        let infrastructure_only = NimbyImportConfig {
            selected_line_ids: None,
            ..NimbyImportConfig::default()
        };
        let options = NimbyImportOptions::from_config(&infrastructure_only);
        assert!(options.infrastructure && !options.schedules);
        let mut project = Project::empty();
        let files = files("vestbanen.json", NIMBY_FIXTURE);
        let op = ImportOp::ImportNimby {
            path: "vestbanen.json".to_string(),
            options,
            sidecar_path: None,
        };
        run(&mut project, &op, &files).expect("import");
        assert_eq!(project.graph.graph.node_count(), 3);
        assert!(project.lines.is_empty());

        let neither = NimbyImportOptions {
            infrastructure: false,
            schedules: false,
            ..NimbyImportOptions::default()
        };
        let op = ImportOp::ImportNimby {
            path: "vestbanen.json".to_string(),
            options: neither,
            sidecar_path: None,
        };
        assert!(matches!(
            run(&mut project, &op, &files),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn csv_imports_with_the_analyzed_mapping() {
        let mut project = Project::empty();
        let files = files("r10.csv", CSV_FIXTURE);
        let config = analyze_csv(CSV_FIXTURE, Some("r10".to_string())).expect("analyze");
        let op = ImportOp::ImportCsv {
            path: "r10.csv".to_string(),
            config,
        };
        let outcome = run(&mut project, &op, &files).expect("import");
        assert_eq!(project.lines.len(), outcome.created.len());
        assert!(!project.lines.is_empty());
        assert!(project.graph.get_station_index("Arna").is_some());
    }

    #[test]
    fn unreadable_files_and_bad_content_fail() {
        let mut project = Project::empty();
        let files = files("broken.fpl", "not xml");
        let missing = ImportOp::ImportJTrainGraph {
            path: "missing.fpl".to_string(),
        };
        assert!(matches!(
            run(&mut project, &missing, &files),
            Err(OpError::NotFound(_))
        ));
        let broken = ImportOp::ImportJTrainGraph {
            path: "broken.fpl".to_string(),
        };
        assert!(matches!(
            run(&mut project, &broken, &files),
            Err(OpError::InvalidArgument(_))
        ));
        let generations = IdGenerations::default();
        let without_files = apply(
            &mut project,
            &broken,
            &ApplyCtx {
                generations: &generations,
                files: None,
            },
        );
        assert!(matches!(without_files, Err(OpError::InvalidArgument(_))));
    }

    const BERGENSBANEN_EXPORT: &str =
        include_str!("../../tests/fixtures/nimby_bergensbanen_export.json");
    const BERGENSBANEN_SIDECAR: &str =
        include_str!("../../tests/fixtures/nimby_bergensbanen_sidecar.json");

    fn bergensbanen_files(sidecar: &str) -> MemoryFiles {
        MemoryFiles(HashMap::from([
            ("export.json".to_string(), BERGENSBANEN_EXPORT.to_string()),
            ("sidecar.json".to_string(), sidecar.to_string()),
        ]))
    }

    fn import_with_sidecar(files: &MemoryFiles) -> (Project, OpOutcome) {
        let mut project = Project::empty();
        let op = ImportOp::ImportNimby {
            path: "export.json".to_string(),
            options: NimbyImportOptions::default(),
            sidecar_path: Some("sidecar.json".to_string()),
        };
        let outcome = run(&mut project, &op, files).expect("import with sidecar");
        (project, outcome)
    }

    fn station(project: &Project, id: &str) -> NodeIndex {
        project
            .graph
            .graph
            .node_indices()
            .find(|&node| {
                project.graph.graph[node]
                    .as_station()
                    .is_some_and(|station| station.external_id.as_deref() == Some(id))
            })
            .unwrap_or_else(|| panic!("station {id}"))
    }

    fn named(project: &Project, name: &str) -> Option<NodeIndex> {
        project
            .graph
            .graph
            .node_indices()
            .find(|&node| project.graph.graph[node].display_name() == name)
    }

    fn line<'a>(project: &'a Project, external_id: &str) -> &'a Line {
        project
            .lines
            .iter()
            .find(|line| line.external_id.as_deref() == Some(external_id))
            .unwrap_or_else(|| panic!("line {external_id}"))
    }

    /// The nodes a route passes, walking from `start`; `None` when two
    /// consecutive segments do not meet.
    fn route_nodes(
        route: &[RouteSegment],
        graph: &RailwayGraph,
        start: NodeIndex,
    ) -> Option<Vec<NodeIndex>> {
        let mut nodes = vec![start];
        for segment in route {
            let (source, target) = graph
                .graph
                .edge_endpoints(EdgeIndex::new(segment.edge_index))?;
            let at = *nodes.last()?;
            let next = if source == at {
                target
            } else if target == at {
                source
            } else {
                return None;
            };
            nodes.push(next);
        }
        Some(nodes)
    }

    /// Tracks of the edge between `from` and `to`, as seen going from `from`.
    fn tracks_from(graph: &RailwayGraph, from: NodeIndex, to: NodeIndex) -> Vec<TrackDirection> {
        let (edge, along) = match graph.graph.find_edge(from, to) {
            Some(edge) => (edge, true),
            None => (graph.graph.find_edge(to, from).expect("edge"), false),
        };
        graph.graph[edge]
            .tracks
            .iter()
            .map(|track| match (track.direction, along) {
                (TrackDirection::Forward, false) => TrackDirection::Backward,
                (TrackDirection::Backward, false) => TrackDirection::Forward,
                (direction, _) => direction,
            })
            .collect()
    }

    fn assert_routes_valid(
        project: &mut Project,
        start: NodeIndex,
        end: NodeIndex,
        external_id: &str,
    ) {
        let graph = project.graph.clone();
        let line = project
            .lines
            .iter_mut()
            .find(|line| line.external_id.as_deref() == Some(external_id))
            .expect("line");
        let forward =
            route_nodes(&line.forward_route, &graph, start).expect("forward route connected");
        let back = route_nodes(&line.return_route, &graph, end).expect("return route connected");
        assert_eq!(forward.last(), Some(&end));
        assert_eq!(back.last(), Some(&start));
        assert_eq!(
            line.validate_and_fix_track_indices(&graph),
            0,
            "track choices fit the tracks"
        );
    }

    #[test]
    fn nimby_import_keeps_nimby_ids_and_run_refs() {
        let (project, _) = import_with_sidecar(&bergensbanen_files(BERGENSBANEN_SIDECAR));
        let r40 = line(&project, "0x10");
        assert_eq!(r40.external_template.len(), 11);
        assert_eq!(r40.external_template[5], (5400, 6000));
        assert_eq!(
            r40.forward_route.first().and_then(|s| s.external_stop_idx),
            Some(1)
        );
        assert_eq!(
            r40.forward_route.last().and_then(|s| s.external_stop_idx),
            Some(5)
        );
        assert_eq!(
            r40.return_route.last().and_then(|s| s.external_stop_idx),
            Some(10)
        );
        let run_ref = |shift: &str, run_index, (enter, exit)| ExternalRunRef {
            schedule_id: "0x6000000010001".to_string(),
            shift_id: shift.to_string(),
            run_index,
            enter_stop_idx: Some(enter),
            exit_stop_idx: Some(exit),
        };
        assert_eq!(
            r40.external_departures,
            vec![
                (21_660, run_ref("0x1dc1e0d", 0, (0, 10))),
                (25_260, run_ref("0x1dc1e0e", 0, (0, 10))),
                (37_260, run_ref("0x1dc1e0e", 1, (0, 1))),
            ]
        );
        let partial = r40
            .manual_departures
            .iter()
            .find(|departure| departure.train_number.as_deref() == Some("R40 02"))
            .expect("the Bergen - Arna short run is a manual departure");
        assert_eq!(partial.external_ref, Some(run_ref("0x1dc1e0e", 1, (0, 1))));
        assert_eq!(line(&project, "0x11").external_departures.len(), 2);
    }

    #[test]
    fn a_schedule_update_replaces_imported_departures_and_keeps_hand_made_ones() {
        let (mut project, _) = import_with_sidecar(&bergensbanen_files(BERGENSBANEN_SIDECAR));
        let r40_id = line(&project, "0x10").id;
        let r40_index = project.lines.iter().position(|l| l.id == r40_id).expect("R40");
        let hand_made = crate::models::ManualDeparture {
            id: uuid::Uuid::new_v4(),
            train_number: Some("R40 extra".to_string()),
            external_ref: None,
            ..project.lines[r40_index].manual_departures[0].clone()
        };
        project.lines[r40_index].manual_departures.push(hand_made.clone());

        // The game drops R40 02's short Bergen - Arna run.
        let mut export: serde_json::Value =
            serde_json::from_str(BERGENSBANEN_EXPORT).expect("fixture");
        let runs = export
            .as_array_mut()
            .and_then(|records| {
                records.iter_mut().find_map(|record| {
                    record["shifts"]
                        .as_array_mut()?
                        .iter_mut()
                        .find(|shift| shift["id"] == "0x1dc1e0e")
                })
            })
            .and_then(|shift| shift["runs"].as_array_mut())
            .expect("R40 02's runs");
        assert_eq!(runs.len(), 2);
        runs.truncate(1);
        let files = MemoryFiles(HashMap::from([(
            "update.json".to_string(),
            export.to_string(),
        )]));
        let op = ImportOp::ImportNimby {
            path: "update.json".to_string(),
            options: NimbyImportOptions {
                infrastructure: false,
                update_existing: true,
                ..NimbyImportOptions::default()
            },
            sidecar_path: None,
        };
        let outcome = run(&mut project, &op, &files).expect("update");

        let r40 = &project.lines[r40_index];
        let numbers: Vec<_> = r40
            .manual_departures
            .iter()
            .map(|d| d.train_number.as_deref())
            .collect();
        assert_eq!(numbers, vec![Some("R40 extra")]);
        assert_eq!(r40.manual_departures[0], hand_made);
        assert_eq!(r40.external_departures.len(), 2);
        assert!(r40.external_baseline.is_some());
        assert!(outcome.touched.contains(&ObjectId::Line(r40_id)));
        assert!(outcome.created.is_empty());
    }

    /// The wait R40's `route` makes at NIMBY stop `stop`.
    fn wait_at(route: &[crate::models::RouteSegment], stop: usize) -> i64 {
        route
            .iter()
            .find(|segment| segment.external_stop_idx == Some(stop))
            .map(|segment| segment.wait_time.num_seconds())
            .expect("a segment at the stop")
    }

    #[test]
    fn a_line_update_keeps_waits_edited_since_the_import_and_takes_the_rest() {
        let (mut project, _) = import_with_sidecar(&bergensbanen_files(BERGENSBANEN_SIDECAR));
        let r40_id = line(&project, "0x10").id;
        let r40_index = project.lines.iter().position(|l| l.id == r40_id).expect("R40");
        // The owner makes R40 wait two minutes at Dale on the way out.
        project.lines[r40_index]
            .forward_route
            .iter_mut()
            .find(|segment| segment.external_stop_idx == Some(3))
            .expect("Dale")
            .wait_time = chrono::Duration::seconds(120);

        // The game retimes the Voss stop on the way out to two minutes.
        let mut export: serde_json::Value =
            serde_json::from_str(BERGENSBANEN_EXPORT).expect("fixture");
        let voss = export
            .as_array_mut()
            .and_then(|records| records.iter_mut().find(|record| record["id"] == "0x10"))
            .and_then(|r40| r40["stops"].get_mut(4))
            .expect("R40's Voss stop");
        voss["departure"] = serde_json::json!(3720);
        let files = MemoryFiles(HashMap::from([(
            "update.json".to_string(),
            export.to_string(),
        )]));
        let op = ImportOp::ImportNimby {
            path: "update.json".to_string(),
            options: NimbyImportOptions {
                infrastructure: false,
                update_existing: true,
                ..NimbyImportOptions::default()
            },
            sidecar_path: None,
        };
        run(&mut project, &op, &files).expect("update");

        let r40 = &project.lines[r40_index];
        assert_eq!(wait_at(&r40.forward_route, 3), 120, "the owner's Dale wait stays");
        assert_eq!(wait_at(&r40.forward_route, 4), 120, "the game's new Voss wait wins");
        assert_eq!(wait_at(&r40.forward_route, 1), 60);
        assert_eq!(wait_at(&r40.return_route, 7), 60, "Dale on the way back keeps its own wait");
    }

    /// When the L5 fixture's trains leave Skeiane, in seconds of the day.
    const A_LEAVES: i64 = 3600;
    const A_LEAVES_AGAIN: i64 = 7200;
    const B_LEAVES: i64 = 5400;
    const C_LEAVES: i64 = 9000;
    const D_LEAVES: i64 = 12_600;
    /// E leaves between A's two runs.
    const E_LEAVES: i64 = 6600;
    /// When D leaves Stavanger after its return.
    const D_LEAVES_STAVANGER: i64 = 16_200;

    /// How the L5 fixture turns at Stavanger.
    #[derive(Clone, Copy, PartialEq)]
    enum StavangerTurn {
        /// One stop of a minute.
        Stop,
        /// A stop, then a second stop there that it leaves 4 minutes later.
        TwoStops,
        /// A stop, 8 minutes in the depot, then a second stop.
        ViaDepot,
    }

    /// L5 Skeiane - Stavanger and back, 20 minutes each way, turning at
    /// Stavanger as `turn` says, from `start_s` seconds into the week,
    /// Monday 00:00 being 0: shift A leaves Skeiane an hour later and again
    /// after its return, B 30 minutes after A and then runs to the depot, C
    /// 30 minutes after B. D leaves Skeiane later, and after its return
    /// runs from Stavanger. E runs once, between A's two runs. A run that
    /// would leave past the end of the week leaves that much into it.
    fn skeiane_export(turn: StavangerTurn, start_s: i64) -> String {
        let station = |id: &str, name: &str| {
            format!(r#"{{"class": "Station", "id": "{id}", "name": "{name}", "lonlat": [5.7, 58.9]}}"#)
        };
        let stop = |idx: usize, station: &str, distance: f64, arrival: i64, departure: i64| {
            format!(r#"{{"idx": {idx}, "leg_distance": {distance}, "station_id": "{station}", "arrival": {arrival}, "departure": {departure}}}"#)
        };
        let template: Vec<(&str, f64, i64, i64)> = match turn {
            StavangerTurn::Stop => {
                vec![("0x1", 0.0, 0, 30), ("0x2", 15000.0, 1230, 1290), ("0x1", 15000.0, 2490, 2520)]
            }
            StavangerTurn::TwoStops => vec![
                ("0x1", 0.0, 0, 30),
                ("0x2", 15000.0, 1230, 1290),
                ("0x2", 0.0, 1290, 1530),
                ("0x1", 15000.0, 2730, 2760),
            ],
            StavangerTurn::ViaDepot => vec![
                ("0x1", 0.0, 0, 30),
                ("0x2", 15000.0, 1230, 1260),
                ("0x3", 500.0, 1320, 1800),
                ("0x2", 500.0, 1860, 1890),
                ("0x1", 15000.0, 3090, 3120),
            ],
        };
        let stops: Vec<String> = template
            .iter()
            .enumerate()
            .map(|(idx, &(station, distance, arrival, departure))| stop(idx, station, distance, arrival, departure))
            .collect();
        let last = stops.len() - 1;
        let template: Vec<(i64, i64)> = template.iter().map(|&(_, _, arrival, departure)| (arrival, departure)).collect();
        let back = template[last].1;
        // A run that leaves stop `enter` at `leaves`.
        let run = |line: &str, leaves: i64, (enter, exit): (usize, usize), times: &[(i64, i64)]| {
            let leaves = (leaves + start_s).rem_euclid(crate::import::nimby::SECONDS_PER_WEEK);
            let offset = leaves - times[enter].1;
            let times: Vec<String> = times[enter..=exit]
                .iter()
                .flat_map(|&(a, d)| [a + offset, d + offset])
                .map(|t| t.to_string())
                .collect();
            format!(
                r#"{{"class": "Run", "line_id": "{line}", "enter_stop_idx": {enter}, "exit_stop_idx": {exit}, "arrival_departure": [{}]}}"#,
                times.join(", ")
            )
        };
        let l5 = |leaves: i64| run("0x50", leaves, (0, last), &template);
        let from_stavanger = run("0x50", D_LEAVES_STAVANGER, (last - 1, last), &template);
        let depot = run("0x51", B_LEAVES - 30 + back, (0, 1), &[(0, 30), (300, 600)]);
        let shift = |id: &str, runs: &[String]| {
            format!(r#"{{"class": "Shift", "id": "{id}", "name": "{id}", "runs": [{}]}}"#, runs.join(", "))
        };
        format!(
            r#"[
            {{"class": "ExportMeta", "company_name": "Rogaland", "export_version": 1}},
            {}, {}, {},
            {{"class": "Line", "id": "0x50", "name": "L5 Skeiane - Stavanger", "code": "L5", "color": "0xff0000ff", "stops": [{}]}},
            {{"class": "Line", "id": "0x51", "name": "D-9.1", "code": "D-9.1", "color": "0xff000000", "stops": [{}, {}]}},
            {{"class": "Schedule", "id": "0x60", "name": "L5", "tz_delta_s": 0, "shifts": [{}, {}, {}, {}, {}]}}
        ]"#,
            station("0x1", "Skeiane"),
            station("0x2", "Stavanger"),
            station("0x3", "[DEP] Stavanger"),
            stops.join(", "),
            stop(0, "0x1", 0.0, 0, 30),
            stop(1, "0x3", 2000.0, 300, 600),
            shift("0xA", &[l5(A_LEAVES), l5(A_LEAVES_AGAIN)]),
            shift("0xB", &[l5(B_LEAVES), depot]),
            shift("0xC", &[l5(C_LEAVES)]),
            shift("0xD", &[l5(D_LEAVES), from_stavanger]),
            shift("0xE", &[l5(E_LEAVES)]),
        )
    }

    /// The journeys of L5 on `weekday`, or the whole week, from `export`,
    /// after `edit`, as (direction, last arrival, last departure) in seconds
    /// from the generated day's (or Monday's) midnight.
    fn l5_terminus_stands(
        export: String,
        weekday: Option<chrono::Weekday>,
        edit: impl Fn(&mut Project),
    ) -> Vec<(bool, i64, i64)> {
        let files = MemoryFiles(HashMap::from([("l5.json".to_string(), export)]));
        let mut project = Project::empty();
        let op = ImportOp::ImportNimby {
            path: "l5.json".to_string(),
            options: NimbyImportOptions::default(),
            sidecar_path: None,
        };
        run(&mut project, &op, &files).expect("import");
        edit(&mut project);
        let midnight = crate::constants::BASE_DATE.and_hms_opt(0, 0, 0).expect("midnight");
        let mut stands: Vec<(bool, i64, i64)> = crate::train_journey::TrainJourney::generate_journeys(
            &project.lines,
            &project.graph,
            weekday,
        )
        .into_values()
        .filter_map(|journey| {
            let &(_, arrival, departure) = journey.station_times.last()?;
            Some((journey.is_forward, (arrival - midnight).num_seconds(), (departure - midnight).num_seconds()))
        })
        .collect();
        stands.sort_unstable();
        stands
    }

    /// The stand of the L5 journey that ends at `arrival` seconds.
    fn stand_ending(stands: &[(bool, i64, i64)], arrival: i64) -> Option<i64> {
        stands.iter().find(|stand| stand.1 == arrival).map(|stand| stand.2)
    }

    /// When a train that leaves Skeiane at `leaves` arrives `at` seconds
    /// into its run, the run starting 30 s before it leaves.
    fn arrives(leaves: i64, at: i64) -> i64 {
        leaves - 30 + at
    }

    #[test]
    fn a_train_stands_at_a_terminus_until_its_next_run_on_the_line_leaves() {
        let stands = l5_terminus_stands(skeiane_export(StavangerTurn::Stop, 0), Some(chrono::Weekday::Mon), |_| {});
        assert_eq!(stand_ending(&stands, arrives(A_LEAVES, 2490)), Some(arrives(A_LEAVES_AGAIN, 0)));
    }

    #[test]
    fn a_train_that_goes_elsewhere_keeps_its_booked_stand() {
        // B runs to the depot next, and C leaves Skeiane 10 minutes later.
        let stands = l5_terminus_stands(skeiane_export(StavangerTurn::Stop, 0), Some(chrono::Weekday::Mon), |_| {});
        assert_eq!(stand_ending(&stands, arrives(B_LEAVES, 2490)), Some(arrives(B_LEAVES, 2520)));
    }

    #[test]
    fn a_train_whose_next_run_starts_elsewhere_keeps_its_booked_stand() {
        let stands = l5_terminus_stands(skeiane_export(StavangerTurn::Stop, 0), Some(chrono::Weekday::Mon), |_| {});
        assert_eq!(stand_ending(&stands, arrives(D_LEAVES, 2490)), Some(arrives(D_LEAVES, 2520)));
    }

    #[test]
    fn a_train_keeps_its_booked_stand_on_the_day_its_runs_are_matched_to() {
        let stands = l5_terminus_stands(skeiane_export(StavangerTurn::Stop, crate::import::nimby::SECONDS_PER_DAY), Some(chrono::Weekday::Tue), |_| {});
        assert_eq!(stand_ending(&stands, arrives(B_LEAVES, 2490)), Some(arrives(B_LEAVES, 2520)));
    }

    /// Where the fixture starts so that A's first run leaves Skeiane on
    /// Sunday at 23:20, is back there on Monday at 00:01 and runs again at
    /// 00:20. E leaves at 00:10.
    const SUNDAY_NIGHT_S: i64 = 6 * crate::import::nimby::SECONDS_PER_DAY + 80_400;
    /// Generations of the week, each ordering its journeys anew.
    const WEEK_GENERATIONS: usize = 20;

    #[test]
    fn a_train_back_after_midnight_on_sunday_stands_until_its_next_run_on_monday() {
        // A week holds A's Sunday night run twice, on the Sunday before it
        // and on its last Sunday.
        let week = crate::import::nimby::SECONDS_PER_WEEK;
        let back = arrives(A_LEAVES + SUNDAY_NIGHT_S - week, 2490);
        let leaves_again = arrives(A_LEAVES_AGAIN + SUNDAY_NIGHT_S - week, 0);
        for _ in 0..WEEK_GENERATIONS {
            let stands = l5_terminus_stands(skeiane_export(StavangerTurn::Stop, SUNDAY_NIGHT_S), None, |_| {});
            assert_eq!(stand_ending(&stands, back), Some(leaves_again), "{stands:?}");
        }
    }

    #[test]
    fn a_line_without_nimby_runs_stands_until_its_next_departure() {
        let stands = l5_terminus_stands(skeiane_export(StavangerTurn::Stop, 0), Some(chrono::Weekday::Mon), |project| {
            for line in &mut project.lines {
                line.external_departures.clear();
            }
        });
        assert_eq!(stand_ending(&stands, arrives(B_LEAVES, 2490)), Some(arrives(C_LEAVES, 0)));
    }

    #[test]
    fn a_train_that_turns_over_two_stops_stands_until_its_return_leaves() {
        // The forward route ends without a wait, so the train's stand at the
        // first stop comes from its return half.
        let stands = l5_terminus_stands(skeiane_export(StavangerTurn::TwoStops, 0), Some(chrono::Weekday::Mon), |project| {
            for line in &mut project.lines {
                if let Some(segment) = line.forward_route.last_mut() {
                    segment.wait_time = chrono::Duration::zero();
                }
            }
        });
        assert_eq!(stand_ending(&stands, arrives(A_LEAVES, 1230)), Some(arrives(A_LEAVES, 1290)));
    }

    #[test]
    fn a_train_that_stands_in_a_depot_between_halves_keeps_its_booked_stand() {
        let stands = l5_terminus_stands(skeiane_export(StavangerTurn::ViaDepot, 0), Some(chrono::Weekday::Mon), |_| {});
        assert_eq!(stand_ending(&stands, arrives(A_LEAVES, 1230)), Some(arrives(A_LEAVES, 1260)));
    }

    #[test]
    fn an_update_adds_no_new_line_the_game_runs_nowhere() {
        // L-63.4 is a copy of R40's stops that no shift runs.
        let mut export: serde_json::Value =
            serde_json::from_str(BERGENSBANEN_EXPORT).expect("fixture");
        let records = export.as_array_mut().expect("records");
        let mut unrun = records
            .iter()
            .find(|record| record["id"] == "0x10")
            .expect("R40")
            .clone();
        unrun["id"] = serde_json::json!("0x63");
        unrun["code"] = serde_json::json!("L-63.4");
        unrun["name"] = serde_json::json!("L-63.4");
        records.push(unrun);
        let files = MemoryFiles(HashMap::from([
            ("export.json".to_string(), BERGENSBANEN_EXPORT.to_string()),
            ("unrun.json".to_string(), export.to_string()),
        ]));
        let import = |path: &str, update_existing: bool| ImportOp::ImportNimby {
            path: path.to_string(),
            options: NimbyImportOptions {
                infrastructure: !update_existing,
                update_existing,
                ..NimbyImportOptions::default()
            },
            sidecar_path: None,
        };
        let codes = |project: &Project| -> Vec<String> {
            let mut codes: Vec<String> = project.lines.iter().map(|line| line.code.clone()).collect();
            codes.sort();
            codes
        };

        let mut fresh = Project::empty();
        run(&mut fresh, &import("unrun.json", false), &files).expect("fresh import");
        assert!(codes(&fresh).contains(&"L-63.4".to_string()));

        let mut updated = Project::empty();
        run(&mut updated, &import("export.json", false), &files).expect("first import");
        let before = codes(&updated);
        run(&mut updated, &import("unrun.json", true), &files).expect("update");
        assert_eq!(codes(&updated), before);
    }

    #[test]
    fn nimby_import_applies_the_sidecar_infrastructure() {
        let (mut project, outcome) = import_with_sidecar(&bergensbanen_files(BERGENSBANEN_SIDECAR));
        let graph = &project.graph;
        let (bergen, arna, dale, voss, myrdal, flam) = (
            station(&project, "0x1"),
            station(&project, "0x2"),
            station(&project, "0x3"),
            station(&project, "0x4"),
            station(&project, "0x5"),
            station(&project, "0x6"),
        );

        // Double track Bergen - Arna with its two block signals.
        assert_eq!(
            tracks_from(graph, bergen, arna),
            vec![TrackDirection::Forward, TrackDirection::Backward]
        );
        let bergen_arna = graph
            .graph
            .find_edge(bergen, arna)
            .or_else(|| graph.graph.find_edge(arna, bergen));
        let blocks = &graph.graph[bergen_arna.expect("edge")].blocks;
        assert_eq!(blocks.len(), 2);
        assert!(blocks.iter().all(|block| (block.at_km - 4.0).abs() < 0.11));

        // The synthesized loop is replaced, a second loop is inserted, a
        // stopping loop is left to the stations.
        let takvam = named(&project, "Takvam kryssingsspor").expect("replaced loop");
        let takvam = graph.graph[takvam].as_station().expect("station");
        assert!(takvam.passing_loop);
        assert_eq!(
            takvam
                .platforms
                .iter()
                .map(|p| p.length_m)
                .collect::<Vec<_>>(),
            vec![Some(610.0), Some(610.0)]
        );
        let stanghelle = named(&project, "Stanghelle kryssingsspor").expect("inserted loop");
        assert_eq!(
            graph.graph[stanghelle]
                .as_station()
                .map(|s| s.platforms[0].length_m),
            Some(Some(480.0))
        );
        assert!(named(&project, "Passing Loop").is_none());
        assert!(named(&project, "Haukeland").is_none());

        // Track change at km 18 and a flying junction at km 27 towards Flåm.
        let junctions: Vec<NodeIndex> = graph
            .graph
            .node_indices()
            .filter(|&node| graph.graph[node].is_junction())
            .collect();
        assert_eq!(junctions.len(), 2);
        let flying = junctions
            .iter()
            .copied()
            .find(|&node| graph.graph.find_edge(node, flam).is_some())
            .expect("branch edge to Flåm");
        assert!(graph.graph[flying]
            .as_junction()
            .is_some_and(|j| j.grade_separated));
        let change = junctions
            .iter()
            .copied()
            .find(|&node| node != flying)
            .expect("track change");
        assert_eq!(
            tracks_from(graph, voss, change),
            vec![TrackDirection::Bidirectional]
        );
        assert_eq!(
            tracks_from(graph, change, flying),
            vec![TrackDirection::Forward, TrackDirection::Backward]
        );
        assert_eq!(
            tracks_from(graph, flying, myrdal),
            vec![TrackDirection::Forward, TrackDirection::Backward]
        );

        // Platforms by normalized name, and train data by line id.
        let arna_platforms = &graph.graph[arna].as_station().expect("station").platforms;
        assert_eq!(arna_platforms[0].length_m, Some(250.0));
        assert_eq!(arna_platforms[1].length_m, Some(240.0));
        assert_eq!(arna_platforms[1].arrive_from, vec!["0x3".to_string()]);
        let voss_platform = graph.graph[voss]
            .as_station()
            .and_then(|s| s.platforms.iter().find(|p| p.name == "3"))
            .expect("Voss 3");
        assert_eq!(voss_platform.length_m, Some(300.0));
        let r40 = line(&project, "0x10");
        assert_eq!(r40.train_length_m, Some(214.6));
        assert_eq!(r40.min_turnaround_s, Some(300));
        assert_eq!(r40.fleet_in_save, Some(4));

        // R40 runs over both halves of the track change and the new loop.
        let forward = route_nodes(&r40.forward_route, graph, bergen).expect("connected");
        for node in [arna, stanghelle, dale, voss, change, flying, myrdal] {
            assert!(
                forward.contains(&node),
                "R40 passes {}",
                graph.graph[node].display_name()
            );
        }
        assert_routes_valid(&mut project, bergen, myrdal, "0x10");

        let warnings = outcome.warnings.join("\n");
        assert_eq!(outcome.warnings.len(), 5, "{warnings}");
        for expected in [
            "0x1 -> 0x3 maps to no chain",
            "0x88",
            "0x77",
            "0x2 9",
            "0x99",
        ] {
            assert!(
                warnings.contains(expected),
                "missing warning {expected}: {warnings}"
            );
        }
    }

    #[test]
    fn sidecar_versions_other_than_one_are_refused() {
        for (from, to) in [
            ("\"version\": 1", "\"version\": 2"),
            (
                "\"schema\": \"nimby-railgraph-sidecar\"",
                "\"schema\": \"nimby-sidecar\"",
            ),
        ] {
            let sidecar = BERGENSBANEN_SIDECAR.replace(from, to);
            let mut project = Project::empty();
            let op = ImportOp::ImportNimby {
                path: "export.json".to_string(),
                options: NimbyImportOptions::default(),
                sidecar_path: Some("sidecar.json".to_string()),
            };
            let result = run(&mut project, &op, &bergensbanen_files(&sidecar));
            assert!(
                matches!(result, Err(OpError::InvalidArgument(_))),
                "{to}: {result:?}"
            );
            assert_eq!(project.graph.graph.node_count(), 0, "nothing applied");
            let apply = ImportOp::ApplySidecar {
                path: "sidecar.json".to_string(),
            };
            let result = run(&mut project, &apply, &bergensbanen_files(&sidecar));
            assert!(matches!(result, Err(OpError::InvalidArgument(_))));
        }
    }

    #[test]
    fn a_sidecar_from_another_export_warns() {
        let sidecar = BERGENSBANEN_SIDECAR.replace("1703297479", "1703300000");
        let (_, outcome) = import_with_sidecar(&bergensbanen_files(&sidecar));
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("clock 1703300000") && w.contains("clock 1703297479")),
            "{:?}",
            outcome.warnings
        );
    }

    #[test]
    fn apply_sidecar_reports_the_edges_it_split() {
        let files = bergensbanen_files(BERGENSBANEN_SIDECAR);
        let mut project = Project::empty();
        let import = ImportOp::ImportNimby {
            path: "export.json".to_string(),
            options: NimbyImportOptions::default(),
            sidecar_path: None,
        };
        run(&mut project, &import, &files).expect("import");
        let before: Vec<(usize, (usize, usize))> = project
            .graph
            .graph
            .edge_indices()
            .filter_map(|e| {
                let (a, b) = project.graph.graph.edge_endpoints(e)?;
                Some((e.index(), (a.index(), b.index())))
            })
            .collect();
        let apply = ImportOp::ApplySidecar {
            path: "sidecar.json".to_string(),
        };
        let outcome = run(&mut project, &apply, &files).expect("apply sidecar");
        let gone: Vec<usize> = before
            .iter()
            .filter(|(slot, ends)| {
                let edge = EdgeIndex::new(*slot);
                project.graph.graph.edge_endpoints(edge).map(|(a, b)| (a.index(), b.index()))
                    != Some(*ends)
            })
            .map(|(slot, _)| *slot)
            .collect();
        assert!(!gone.is_empty(), "the sidecar inserts loops by splitting edges");
        for slot in &gone {
            assert!(outcome.removed.edges.contains(slot), "edge slot {slot} not reported");
        }
    }

    /// VT6 Trollhättan - Uddevalla and VT7 Öxnered - Uddevalla, each over a
    /// waypoint the importer makes a loop of, and VT8 Öxnered - Vänersborg.
    const UDDEVALLA_EXPORT: &str = r#"[
        {"class": "Station", "id": "0x30", "name": "Trollhättan", "lonlat": [12.29, 58.28]},
        {"class": "Station", "id": "0x31", "name": "Öxnered", "lonlat": [12.27, 58.37]},
        {"class": "Station", "id": "0x32", "name": "Uddevalla", "lonlat": [11.94, 58.35]},
        {"class": "Station", "id": "0x33", "name": "Vänersborg", "lonlat": [12.32, 58.38]},
        {"class": "Line", "id": "0x500", "name": "VT6", "code": "VT6", "color": "0xff112233", "stops": [
            {"idx": 0, "leg_distance": 0, "station_id": "0x30", "arrival": 0, "departure": 60},
            {"idx": 1, "leg_distance": 21100, "station_id": "0x0", "arrival": 1320, "departure": 1320},
            {"idx": 2, "leg_distance": 9000, "station_id": "0x32", "arrival": 1860, "departure": 1980},
            {"idx": 3, "leg_distance": 9000, "station_id": "0x0", "arrival": 2520, "departure": 2520},
            {"idx": 4, "leg_distance": 21100, "station_id": "0x30", "arrival": 3780, "departure": 3840}
        ]},
        {"class": "Line", "id": "0x501", "name": "VT7", "code": "VT7", "color": "0xff332211", "stops": [
            {"idx": 0, "leg_distance": 0, "station_id": "0x31", "arrival": 0, "departure": 60},
            {"idx": 1, "leg_distance": 13900, "station_id": "0x0", "arrival": 900, "departure": 900},
            {"idx": 2, "leg_distance": 8700, "station_id": "0x32", "arrival": 1380, "departure": 1500},
            {"idx": 3, "leg_distance": 8700, "station_id": "0x0", "arrival": 1980, "departure": 1980},
            {"idx": 4, "leg_distance": 13900, "station_id": "0x31", "arrival": 2820, "departure": 2880}
        ]},
        {"class": "Line", "id": "0x502", "name": "VT8", "code": "VT8", "color": "0xff223311", "stops": [
            {"idx": 0, "leg_distance": 0, "station_id": "0x31", "arrival": 0, "departure": 60},
            {"idx": 1, "leg_distance": 3600, "station_id": "0x33", "arrival": 300, "departure": 360},
            {"idx": 2, "leg_distance": 3600, "station_id": "0x31", "arrival": 600, "departure": 660}
        ]}
    ]"#;

    /// A junction to Öxnered 21.2 km from Uddevalla, then a new loop on
    /// Öxnered - Vänersborg.
    const UDDEVALLA_SIDECAR: &str = r#"{
        "schema": "nimby-railgraph-sidecar",
        "version": 1,
        "sections": [
            {"from": "0x30", "to": "0x32", "length_km": 30.1,
             "junctions": [{"km": 8.9, "to_station": "0x31"}]},
            {"from": "0x31", "to": "0x33", "length_km": 3.6,
             "loops": [{"km": 1.8, "stops": false}]}
        ]
    }"#;

    #[test]
    fn apply_sidecar_reports_the_branch_path_it_removed() {
        let files = MemoryFiles(HashMap::from([
            ("export.json".to_string(), UDDEVALLA_EXPORT.to_string()),
            ("sidecar.json".to_string(), UDDEVALLA_SIDECAR.to_string()),
        ]));
        let mut project = Project::empty();
        let import = ImportOp::ImportNimby {
            path: "export.json".to_string(),
            options: NimbyImportOptions::default(),
            sidecar_path: None,
        };
        run(&mut project, &import, &files).expect("import");
        let (oxnered, uddevalla) = (station(&project, "0x31"), station(&project, "0x32"));
        let graph = &project.graph.graph;
        let vt7_loop = graph
            .neighbors_undirected(oxnered)
            .find(|&n| graph[n].as_station().is_some_and(|s| s.passing_loop))
            .expect("the importer's VT7 loop");
        let vt7_edges: Vec<usize> = [oxnered, uddevalla]
            .iter()
            .map(|&end| {
                let edge = graph
                    .find_edge(end, vt7_loop)
                    .or_else(|| graph.find_edge(vt7_loop, end));
                edge.expect("VT7 edge").index()
            })
            .collect();

        let apply = ImportOp::ApplySidecar {
            path: "sidecar.json".to_string(),
        };
        let outcome = run(&mut project, &apply, &files).expect("apply sidecar");
        let graph = &project.graph;
        assert_eq!(
            graph.graph.node_weight(vt7_loop).map(Node::display_name),
            Some("Passing Loop".to_string()),
            "the new Öxnered - Vänersborg loop refills the removed loop's slot"
        );
        assert!(outcome.removed.nodes.contains(&vt7_loop.index()));
        for slot in &vt7_edges {
            assert!(outcome.removed.edges.contains(slot), "edge slot {slot}");
        }
        let junction = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].is_junction())
            .expect("junction");
        let vt7 = route_nodes(&line(&project, "0x501").forward_route, graph, oxnered);
        assert_eq!(vt7.as_ref().map(|nodes| nodes[1]), Some(junction));
        assert_eq!(vt7.as_ref().and_then(|nodes| nodes.last().copied()), Some(uddevalla));
    }

    #[test]
    fn apply_sidecar_keeps_imported_routes_valid() {
        let files = bergensbanen_files(BERGENSBANEN_SIDECAR);
        let mut project = Project::empty();
        let import = ImportOp::ImportNimby {
            path: "export.json".to_string(),
            options: NimbyImportOptions::default(),
            sidecar_path: None,
        };
        run(&mut project, &import, &files).expect("import");
        let lines_before = project.lines.len();
        let apply = ImportOp::ApplySidecar {
            path: "sidecar.json".to_string(),
        };
        let outcome = run(&mut project, &apply, &files).expect("apply sidecar");
        assert!(outcome.changed.contains(FieldSet::GRAPH | FieldSet::LINES));
        assert!(outcome.laid_out, "new nodes sit between their neighbours");
        assert_eq!(project.lines.len(), lines_before);
        assert!(named(&project, "Takvam kryssingsspor").is_some());
        let stanghelle = named(&project, "Stanghelle kryssingsspor").expect("inserted loop");
        let bergen = station(&project, "0x1");
        let r40 = line(&project, "0x10");
        let forward = route_nodes(&r40.forward_route, &project.graph, bergen).expect("connected");
        assert!(forward.contains(&stanghelle));
        assert_eq!(r40.train_length_m, Some(214.6));
        let (myrdal, flam) = (station(&project, "0x5"), station(&project, "0x6"));
        assert_routes_valid(&mut project, bergen, myrdal, "0x10");
        assert_routes_valid(&mut project, myrdal, flam, "0x11");
    }
}

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Instant;

use super::nimby::{
    export, fingerprints, fingerprints_after_line_change, NimbyExport, NimbyLineExport, ShiftBreak,
};
use crate::import::nimby::{parse_nimby_json, NimbyImportData};
use crate::models::{Line, Node, Project, RailwayGraph, ScheduleMode, Stations};
use crate::ops::{
    self, ApplyCtx, FileSource, IdGenerations, ImportOp, LineOp, NimbyImportOptions, ObjectId, Op,
    OpError, RouteDirection, ScheduleOp,
};

/// The owner's NSB network as NIMBY Rails exports it.
const NSB_EXPORT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../timetable.json");
const BERGENSBANEN_EXPORT: &str =
    include_str!("../../tests/fixtures/nimby_bergensbanen_export.json");
const BERGENSBANEN_SIDECAR: &str =
    include_str!("../../tests/fixtures/nimby_bergensbanen_sidecar.json");
const SECONDS_PER_WEEK: i64 = 7 * 86_400;
const SHIFT_S: i64 = 240;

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

fn apply(project: &mut Project, op: &Op, files: Option<&MemoryFiles>) {
    let generations = IdGenerations::default();
    let ctx = ApplyCtx {
        generations: &generations,
        files: files.map(|files| files as &dyn FileSource),
    };
    ops::apply(project, op, &ctx).expect("op applies");
}

fn imported(text: &str) -> Project {
    let files = MemoryFiles(HashMap::from([(
        "export.json".to_string(),
        text.to_string(),
    )]));
    let mut project = Project::empty();
    let op = Op::Import(ImportOp::ImportNimby {
        path: "export.json".to_string(),
        options: NimbyImportOptions::default(),
        sidecar_path: None,
    });
    apply(&mut project, &op, Some(&files));
    project
}

fn nsb_text() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| {
        std::fs::read_to_string(NSB_EXPORT).expect("timetable.json in the repo root")
    })
}

/// The NSB import, made once for every test that reads it.
fn nsb() -> &'static Project {
    static PROJECT: OnceLock<Project> = OnceLock::new();
    PROJECT.get_or_init(|| {
        let started = Instant::now();
        let project = imported(nsb_text());
        eprintln!("NSB import: {:.1} s", started.elapsed().as_secs_f64());
        project
    })
}

fn line_by_nimby_id<'a>(project: &'a Project, id: &str) -> &'a Line {
    project
        .lines
        .iter()
        .find(|line| line.external_id.as_deref() == Some(id))
        .unwrap_or_else(|| panic!("line {id}"))
}

fn line_op(op: LineOp) -> Op {
    Op::Line(op)
}

/// Every run of `data` by NIMBY line id: (schedule id, shift id, run index,
/// local week departure).
fn runs_by_line(data: &NimbyImportData) -> HashMap<&str, Vec<(String, String, usize, i64)>> {
    let mut runs: HashMap<&str, Vec<_>> = HashMap::new();
    for schedule in &data.schedules {
        for shift in &schedule.shifts {
            for (index, run) in shift.runs.iter().enumerate() {
                let departure = run.arrival_departure.get(1).copied().unwrap_or(0);
                runs.entry(run.line_id.as_str()).or_default().push((
                    schedule.id.clone(),
                    shift.id.clone(),
                    index,
                    (departure + schedule.tz_delta_s).rem_euclid(SECONDS_PER_WEEK),
                ));
            }
        }
    }
    runs
}

/// `exported`'s runs as (schedule id, shift id, run index, departure).
fn flat_runs(exported: &NimbyLineExport) -> Vec<(String, String, usize, Option<i64>)> {
    let mut runs: Vec<_> = exported
        .runs
        .iter()
        .flat_map(|(schedule, shifts)| {
            shifts.iter().flat_map(move |(shift, runs)| {
                runs.iter().map(move |&(index, departure)| {
                    (schedule.clone(), shift.clone(), index, departure)
                })
            })
        })
        .collect();
    runs.sort();
    runs
}

#[test]
fn unmodified_nsb_lines_export_the_nimby_templates_and_runs() {
    let project = nsb();
    let started = Instant::now();
    let export = export(project, None, None);
    let elapsed = started.elapsed();
    assert!(
        export.broken_shifts.is_empty(),
        "the import keeps every shift"
    );
    let bytes = serde_json::to_vec(&export).expect("serializes").len();
    eprintln!(
        "NSB export: {} lines, {} not exportable, {bytes} bytes of JSON, {:.0} ms",
        export.lines.len(),
        export.not_exportable.len(),
        elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        export.not_exportable.is_empty(),
        "every imported line exports: {:?}",
        export.not_exportable
    );
    assert_eq!(export.lines.len(), project.lines.len());

    let data = parse_nimby_json(nsb_text()).expect("parses");
    let runs = runs_by_line(&data);
    for (id, exported) in &export.lines {
        assert!(!exported.changed, "{id} ({}) is unmodified", exported.name);
        let nimby = data
            .lines
            .iter()
            .find(|line| line.id == *id)
            .expect("NIMBY line");
        let template: Vec<(i64, i64)> = nimby
            .stops
            .iter()
            .map(|stop| (stop.arrival, stop.departure))
            .collect();
        assert_eq!(exported.template, template, "{id} template");
        let mut expected: Vec<_> = runs
            .get(id.as_str())
            .map(|runs| {
                runs.iter()
                    .map(|(schedule, shift, index, departure)| {
                        (schedule.clone(), shift.clone(), *index, Some(*departure))
                    })
                    .collect()
            })
            .unwrap_or_default();
        expected.sort();
        assert_eq!(flat_runs(exported), expected, "{id} runs");
    }
}

/// A line in auto mode with runs in both directions.
fn auto_line(project: &Project) -> &Line {
    project
        .lines
        .iter()
        .filter(|line| line.schedule_mode == ScheduleMode::Auto && !line.return_route.is_empty())
        .max_by_key(|line| line.external_departures.len())
        .expect("an auto line with a return route")
}

fn shift(project: &mut Project, line: uuid::Uuid, direction: Option<RouteDirection>, delta_s: i64) {
    let op = line_op(LineOp::ShiftLine {
        line: ObjectId::Line(line),
        direction,
        delta_s,
    });
    apply(project, &op, None);
}

fn changed_lines(export: &NimbyExport) -> Vec<&str> {
    export
        .lines
        .iter()
        .filter(|(_, line)| line.changed)
        .map(|(id, _)| id.as_str())
        .collect()
}

#[test]
fn shifting_one_nsb_line_flags_only_that_line_with_shifted_departures() {
    let mut project = nsb().clone();
    let target = auto_line(&project).clone();
    let id = target.external_id.clone().expect("NIMBY id");
    let before = export(&project, None, None);

    shift(&mut project, target.id, None, SHIFT_S);
    let after = export(&project, None, None);

    assert_eq!(changed_lines(&after), vec![id.as_str()]);
    let line = &after.lines[&id];
    assert!(line.departures_changed && !line.template_changed);
    assert_eq!(line.template, before.lines[&id].template);
    let shifted: Vec<_> = flat_runs(&before.lines[&id])
        .into_iter()
        .map(|(schedule, shift, index, departure)| {
            let moved = departure.map(|d| (d + SHIFT_S).rem_euclid(SECONDS_PER_WEEK));
            (schedule, shift, index, moved)
        })
        .collect();
    assert_eq!(flat_runs(line), shifted);
}

#[test]
fn since_an_earlier_state_only_lines_changed_after_it_count() {
    let mut project = nsb().clone();
    let first = auto_line(&project).clone();
    shift(&mut project, first.id, None, SHIFT_S);
    let earlier = fingerprints(&project);

    let second = project
        .lines
        .iter()
        .find(|line| line.id != first.id && line.schedule_mode == ScheduleMode::Auto)
        .expect("a second auto line")
        .clone();
    shift(
        &mut project,
        second.id,
        Some(RouteDirection::Forward),
        -SHIFT_S,
    );

    let against_import = export(&project, None, None);
    let mut both = vec![
        first.external_id.as_deref().expect("id"),
        second.external_id.as_deref().expect("id"),
    ];
    both.sort_unstable();
    assert_eq!(changed_lines(&against_import), both);

    let since = export(&project, None, Some(&earlier));
    assert_eq!(
        changed_lines(&since),
        vec![second.external_id.as_deref().expect("id")]
    );
    let now = fingerprints(&project);
    assert!(changed_lines(&export(&project, None, Some(&now))).is_empty());
}

#[test]
fn fingerprints_after_a_line_change_match_a_full_recount() {
    let mut project = bergensbanen();
    let old_lines = project.lines.clone();
    let previous = fingerprints(&project);
    let r40_id = r40(&project).id;
    shift(&mut project, r40_id, None, SHIFT_S);
    let after = fingerprints_after_line_change(&project, &old_lines, &previous);
    assert_eq!(after, fingerprints(&project));
    assert_ne!(after.get(&r40_id), previous.get(&r40_id), "the shifted line is recounted");
}

fn bergensbanen() -> Project {
    imported(BERGENSBANEN_EXPORT)
}

fn r40(project: &Project) -> &Line {
    line_by_nimby_id(project, "0x10")
}

fn export_of(project: &Project, nimby_id: &str) -> NimbyLineExport {
    let id = line_by_nimby_id(project, nimby_id).id;
    let lines = HashSet::from([id]);
    export(project, Some(&lines), None)
        .lines
        .remove(nimby_id)
        .expect("exported")
}

#[test]
fn a_longer_leg_moves_the_later_stops_and_spreads_over_waypoints() {
    let mut project = bergensbanen();
    let base = r40(&project).external_template.clone();
    let line = r40(&project).id;
    let segment = r40(&project)
        .forward_route
        .iter()
        .position(|segment| segment.external_stop_idx == Some(3))
        .expect("the segment reaching Dale");
    let duration = r40(&project).forward_route[segment]
        .duration
        .expect("imported duration")
        .num_seconds();
    apply(
        &mut project,
        &line_op(LineOp::SetSegmentDuration {
            line: ObjectId::Line(line),
            direction: RouteDirection::Forward,
            segment,
            duration_s: Some(duration + 120),
        }),
        None,
    );
    let exported = export_of(&project, "0x10");
    assert!(exported.template_changed && !exported.departures_changed);
    let template = &exported.template;
    assert_eq!(template[..2], base[..2], "stops before the leg stay");
    assert!(
        template[2].0 > base[2].0 && template[2].0 < base[2].0 + 120,
        "the waypoint inside the leg moves part of the way: {:?}",
        template[2]
    );
    for stop in 3..=5 {
        assert_eq!(template[stop].0, base[stop].0 + 120, "forward stop {stop}");
    }
    assert_eq!(
        template[5].1, base[5].1,
        "the return half leaves Myrdal as before, so the turn is shorter"
    );
    assert_eq!(template[6..], base[6..], "the return half is unchanged");
}

#[test]
fn shifting_only_the_return_moves_the_return_half_of_the_template() {
    let mut project = bergensbanen();
    let base = r40(&project).external_template.clone();
    let line = r40(&project).id;
    shift(&mut project, line, Some(RouteDirection::Return), 300);
    let exported = export_of(&project, "0x10");
    assert!(exported.template_changed);
    assert!(
        !exported.departures_changed,
        "full-loop runs leave with the forward schedule"
    );
    assert_eq!(exported.template[..5], base[..5]);
    assert_eq!(exported.template[5], (base[5].0, base[5].1 + 300));
    for (stop, &(arrival, departure)) in base.iter().enumerate().skip(6) {
        assert_eq!(exported.template[stop], (arrival + 300, departure + 300));
    }
}

#[test]
fn a_run_that_now_ends_after_the_next_run_of_its_shift_starts_breaks_the_shift() {
    let mut project = bergensbanen();
    assert!(export(&project, None, None).broken_shifts.is_empty());
    let line = r40(&project).id;
    // Shift 0x1dc1e0e runs R40 Bergen - Myrdal - Bergen, arriving 36540,
    // then Bergen - Arna from 37200: 660 s to turn. 300 s more on the return
    // half leaves 360 s; 700 s more overruns by 40 s.
    shift(&mut project, line, Some(RouteDirection::Return), 300);
    assert!(export(&project, None, None).broken_shifts.is_empty());
    shift(&mut project, line, Some(RouteDirection::Return), 400);
    let exported = export(&project, None, None);
    assert_eq!(
        exported.broken_shifts,
        vec![ShiftBreak {
            schedule_id: "0x6000000010001".to_string(),
            shift_id: "0x1dc1e0e".to_string(),
            run_index: 0,
            line: "0x10".to_string(),
            next_run_index: 1,
            next_line: "0x10".to_string(),
            gap_s: -40,
            imported_gap_s: 660,
        }]
    );
    let flam_only: HashSet<uuid::Uuid> = HashSet::from([line_by_nimby_id(&project, "0x11").id]);
    assert!(
        export(&project, Some(&flam_only), None)
            .broken_shifts
            .is_empty(),
        "breaks are reported with the lines they involve"
    );
}

#[test]
fn a_longer_first_dwell_starts_the_run_earlier() {
    let mut project = bergensbanen();
    let base = r40(&project).external_template.clone();
    let line = r40(&project).id;
    apply(
        &mut project,
        &line_op(LineOp::SetWaitTime {
            line: ObjectId::Line(line),
            direction: RouteDirection::Forward,
            stop: 0,
            wait_s: 90,
        }),
        None,
    );
    let exported = export_of(&project, "0x10");
    assert!(exported.template_changed && !exported.departures_changed);
    assert_eq!(exported.template[0], (0, 90));
    assert_eq!(exported.template[1], (base[1].0 + 30, base[1].1 + 30));
}

#[test]
fn a_removed_manual_departure_leaves_its_run_without_a_departure() {
    let mut project = bergensbanen();
    let line = r40(&project);
    let (line_id, manual) = (
        line.id,
        line.manual_departures
            .iter()
            .find(|departure| departure.external_ref.is_some())
            .expect("the partial run's manual departure")
            .clone(),
    );
    let run = manual.external_ref.clone().expect("run ref");
    apply(
        &mut project,
        &Op::Schedule(ScheduleOp::RemoveManualDeparture {
            line: ObjectId::Line(line_id),
            departure: manual.id.to_string(),
        }),
        None,
    );
    let exported = export_of(&project, "0x10");
    assert!(exported.departures_changed);
    let runs = &exported.runs[&run.schedule_id][&run.shift_id];
    assert!(runs.contains(&(run.run_index, None)));
    assert_eq!(
        runs.iter()
            .filter(|(_, departure)| departure.is_some())
            .count(),
        runs.len() - 1
    );
}

#[test]
fn lines_without_a_nimby_line_or_with_a_taken_one_are_listed_by_name() {
    let mut project = bergensbanen();
    let original = r40(&project).id;
    apply(
        &mut project,
        &line_op(LineOp::DuplicateLine {
            line: ObjectId::Line(original),
        }),
        None,
    );
    let mut own = Line::create_from_ids(&["Airport express".to_string()], 0).remove(0);
    own.name = "Airport express".to_string();
    project.lines.push(own);
    let exported = export(&project, None, None);
    assert_eq!(exported.lines.len(), 2, "R40 and FLM");
    let skipped: Vec<(&str, &str)> = exported
        .not_exportable
        .iter()
        .map(|line| (line.name.as_str(), line.reason.as_str()))
        .collect();
    assert_eq!(skipped.len(), 2);
    assert!(
        skipped[0].1.contains(&ObjectId::Line(original).to_string()),
        "{skipped:?}"
    );
    assert_eq!(skipped[1].0, "Airport express");
    assert!(skipped[1].1.starts_with("created in Rail Graph"));
}

#[test]
fn a_sidecar_applied_after_the_import_changes_no_export() {
    let mut project = bergensbanen();
    let segments = r40(&project).forward_route.len();
    let files = MemoryFiles(HashMap::from([(
        "sidecar.json".to_string(),
        BERGENSBANEN_SIDECAR.to_string(),
    )]));
    apply(
        &mut project,
        &Op::Import(ImportOp::ApplySidecar {
            path: "sidecar.json".to_string(),
        }),
        Some(&files),
    );
    assert!(
        r40(&project).forward_route.len() > segments,
        "the sidecar splits sections R40 runs over"
    );
    assert!(changed_lines(&export(&project, None, None)).is_empty());
}

/// What an import built: node count, each edge's endpoints and each node's
/// position, in index order.
type GraphShape = (usize, Vec<(usize, usize)>, Vec<Option<(f64, f64)>>);

fn shape(project: &Project) -> GraphShape {
    let graph = &project.graph.graph;
    let edges = graph
        .edge_indices()
        .filter_map(|edge| graph.edge_endpoints(edge))
        .map(|(source, target)| (source.index(), target.index()))
        .collect();
    let positions = graph
        .node_indices()
        .map(|node| project.graph.get_station_position(node))
        .collect();
    (graph.node_count(), edges, positions)
}

#[test]
fn the_nsb_import_builds_the_same_graph_every_run() {
    let first = shape(nsb());
    for _ in 0..2 {
        let again = shape(&imported(nsb_text()));
        assert_eq!(again.0, first.0, "node count");
        assert_eq!(again.1, first.1, "edge endpoints");
        assert_eq!(again.2, first.2, "positions");
    }
}

/// The graph's nodes and edges equal, index by index.
fn assert_same_graph(a: &RailwayGraph, b: &RailwayGraph) {
    let nodes = |graph: &RailwayGraph| graph.graph.node_indices().collect::<Vec<_>>();
    assert_eq!(nodes(a), nodes(b));
    for node in a.graph.node_indices() {
        match (&a.graph[node], &b.graph[node]) {
            (Node::Station(x), Node::Station(y)) => assert_eq!(x, y),
            (Node::Junction(x), Node::Junction(y)) => assert_eq!(x, y),
            (x, y) => panic!("node {node:?} changed kind: {x:?} -> {y:?}"),
        }
    }
    let edges = |graph: &RailwayGraph| {
        graph
            .graph
            .edge_indices()
            .map(|edge| (graph.graph.edge_endpoints(edge), graph.graph[edge].clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(edges(a), edges(b));
}

#[test]
fn a_project_with_nimby_and_sidecar_data_saves_and_loads_unchanged() {
    let files = MemoryFiles(HashMap::from([
        ("export.json".to_string(), BERGENSBANEN_EXPORT.to_string()),
        ("sidecar.json".to_string(), BERGENSBANEN_SIDECAR.to_string()),
    ]));
    let mut project = Project::empty();
    let op = Op::Import(ImportOp::ImportNimby {
        path: "export.json".to_string(),
        options: NimbyImportOptions::default(),
        sidecar_path: Some("sidecar.json".to_string()),
    });
    apply(&mut project, &op, Some(&files));
    let graph = &project.graph.graph;
    assert!(
        graph
            .edge_weights()
            .any(|segment| !segment.blocks.is_empty()),
        "blocks"
    );
    assert!(
        graph
            .node_weights()
            .filter_map(Node::as_station)
            .flat_map(|station| &station.platforms)
            .any(|platform| platform.length_m.is_some()),
        "platform lengths"
    );
    assert!(project.lines.iter().all(|line| line.external_id.is_some()));
    assert!(project
        .lines
        .iter()
        .any(|line| line.train_length_m.is_some()));

    let bytes = project.serialize_to_bytes().expect("save");
    let loaded = Project::from_bytes(&bytes).expect("load");
    assert_eq!(loaded.lines, project.lines);
    assert_same_graph(&loaded.graph, &project.graph);
    assert!(changed_lines(&export(&loaded, None, None)).is_empty());
}

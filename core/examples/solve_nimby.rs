//! Import a NIMBY Rails export, solve the periodic timetable of the Oslo
//! lines with the PESP solver, and count base-pattern conflicts before and
//! after applying the proposal.
//!
//! Without a sidecar every imported section is single track. `--double`
//! makes every section the Oslo lines use double track first, as a stand-in
//! for the real network.
//!
//! `cargo run -p railgraph-core --release --features solver --example solve_nimby -- timetable.json [time_limit_s] [--double]`

use std::collections::BTreeMap;
use std::time::Instant;

use railgraph_core::conflict::Conflict;
use petgraph::stable_graph::EdgeIndex;
use railgraph_core::import::create_tracks_with_count;
use railgraph_core::models::{Line, Project, ScheduleMode};
use railgraph_core::ops::{apply, ApplyCtx, FileSource, IdGenerations, ImportOp, NimbyImportOptions, Op, OpError};
use railgraph_core::solver::{pattern_conflicts, solve, SolveRequest};

/// NIMBY line codes of the Oslo subset (as in `examples/debug_nimby_import.rs`).
const OSLO_CODES: [&str; 12] = ["RE10", "R12", "R13", "R14", "R21", "R22", "RE30", "RE20", "R31", "L1", "L2", "R15"];
const DEFAULT_TIME_LIMIT_S: f64 = 60.0;
const DOUBLE_FLAG: &str = "--double";
const DOUBLE_TRACK: usize = 2;

/// Reads any local file: the example runs as the owner.
struct LocalFiles;

impl FileSource for LocalFiles {
    fn read(&self, path: &str) -> Result<Vec<u8>, OpError> {
        std::fs::read(path).map_err(|e| OpError::NotFound(format!("{path}: {e}")))
    }
}

fn import(path: String) -> Result<Project, String> {
    let mut project = Project::empty();
    let generations = IdGenerations::default();
    let ctx = ApplyCtx {
        generations: &generations,
        files: Some(&LocalFiles),
    };
    let op = Op::Import(ImportOp::ImportNimby {
        path,
        options: NimbyImportOptions::default(),
        sidecar_path: None,
    });
    apply(&mut project, &op, &ctx).map_err(|e| e.to_string())?;
    Ok(project)
}

/// Lines with an Oslo code whose route passes a station named Oslo.
fn passes_oslo(project: &Project, line: &Line) -> bool {
    OSLO_CODES.contains(&line.code.as_str())
        && line.get_station_path(&project.graph).iter().any(|&node| {
            project.graph.graph[node].display_name().to_lowercase().contains("oslo")
        })
}

/// Make every section the lines use double track, and put each route on
/// the track for its direction.
fn double_track(project: &mut Project, ids: &[uuid::Uuid]) {
    let handedness = project.settings.track_handedness;
    let lines: Vec<&Line> = project.lines.iter().filter(|l| ids.contains(&l.id)).collect();
    let edges: std::collections::BTreeSet<usize> = lines
        .iter()
        .flat_map(|l| l.forward_route.iter().chain(&l.return_route))
        .map(|segment| segment.edge_index)
        .collect();
    for edge in edges {
        if let Some(section) = project.graph.graph.edge_weight_mut(EdgeIndex::new(edge)) {
            section.tracks = create_tracks_with_count(DOUBLE_TRACK, handedness);
        }
    }
    let graph = project.graph.clone();
    for line in project.lines.iter_mut().filter(|l| ids.contains(&l.id)) {
        line.validate_and_fix_track_indices(&graph);
    }
}

fn counts(conflicts: &[Conflict]) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for conflict in conflicts {
        *counts.entry(conflict.type_name()).or_insert(0) += 1;
    }
    counts
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("usage: solve_nimby <timetable.json> [time_limit_s]")?;
    let rest: Vec<String> = args.collect();
    let double = rest.iter().any(|a| a == DOUBLE_FLAG);
    let time_limit_s = rest
        .iter()
        .find(|a| *a != DOUBLE_FLAG)
        .map(|t| t.parse::<f64>().map_err(|e| e.to_string()))
        .transpose()?
        .unwrap_or(DEFAULT_TIME_LIMIT_S);
    let started = Instant::now();
    let mut project = import(path)?;
    println!("imported {} lines in {:.2} s", project.lines.len(), started.elapsed().as_secs_f64());

    let oslo: Vec<&Line> = project.lines.iter().filter(|line| passes_oslo(&project, line)).collect();
    for line in &oslo {
        println!(
            "  {} {:?} every {} s, forward {} / return {} segments",
            line.code,
            line.schedule_mode,
            line.frequency.num_seconds(),
            line.forward_route.len(),
            line.return_route.len()
        );
    }
    let ids: Vec<uuid::Uuid> = oslo
        .iter()
        .filter(|line| line.schedule_mode == ScheduleMode::Auto)
        .map(|line| line.id)
        .collect();
    if double {
        double_track(&mut project, &ids);
        println!("sections of these lines made double track");
    }
    println!("solving {} Oslo lines", ids.len());

    let before = pattern_conflicts(&project, &ids);
    println!("base-pattern conflicts before: {} {:?}", before.len(), counts(&before));

    let request = SolveRequest {
        line_ids: ids.clone(),
        time_limit_s: Some(time_limit_s),
        ..SolveRequest::default()
    };
    let solving = Instant::now();
    let proposal = solve(&project, &request).map_err(|e| e.to_string())?;
    let wall_s = solving.elapsed().as_secs_f64();
    println!(
        "status {:?}, objective {:.1}, {} ops, {} unresolved, period {} s, solve {:.2} s (wall {wall_s:.2} s, limit {time_limit_s} s)",
        proposal.status,
        proposal.objective,
        proposal.ops.len(),
        proposal.unresolved.len(),
        proposal.period_s,
        proposal.solve_time_s
    );
    println!(
        "rule slack: current {:.0} s, proposed {:.0} s; model: {:?}",
        proposal.current_slack_s, proposal.slack_s, proposal.stats
    );
    let mut by_rule: BTreeMap<String, usize> = BTreeMap::new();
    for broken in &proposal.unresolved {
        *by_rule.entry(format!("{:?}", broken.rule)).or_insert(0) += 1;
    }
    println!("unresolved by rule: {by_rule:?}");
    for need in &proposal.fleet {
        let code = project.lines.iter().find(|l| l.id == need.line).map_or("?", |l| l.code.as_str());
        println!(
            "  fleet {code}: {} trains (cycle {} s, layovers {:?}, closed {}, in save {:?})",
            need.fleet, need.cycle_s, need.layovers_s, need.closed, need.fleet_in_save
        );
    }

    let mut solved = project.clone();
    let generations = IdGenerations::default();
    let ctx = ApplyCtx {
        generations: &generations,
        files: None,
    };
    for op in &proposal.ops {
        apply(&mut solved, op, &ctx).map_err(|e| e.to_string())?;
    }
    let after = pattern_conflicts(&solved, &ids);
    println!("base-pattern conflicts after: {} {:?}", after.len(), counts(&after));
    Ok(())
}

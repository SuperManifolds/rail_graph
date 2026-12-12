//! Run `ImportOp::ImportNimby` with default options on a NIMBY Rails export,
//! optionally with an infrastructure sidecar, and print what it built, the
//! way the backend's sequencer applies it (op, then commit hooks).
//!
//! `cargo run -p railgraph-core --release --features solver --example import_nimby -- timetable.json [sidecar.json]`

use std::time::Instant;

use petgraph::stable_graph::NodeIndex;
use railgraph_core::import::nimby_sidecar::{find_chain, parse_sidecar, Sidecar};
use railgraph_core::models::{Project, RailwayGraph, Stations};
use railgraph_core::ops::{
    apply, new_project, run_commit_hooks, ApplyCtx, FileSource, HookBaseline, IdGenerations,
    ImportOp, NimbyImportOptions, Op, OpError,
};

/// Reads any local file: the example runs as the owner.
struct LocalFiles;

impl FileSource for LocalFiles {
    fn read(&self, path: &str) -> Result<Vec<u8>, OpError> {
        std::fs::read(path).map_err(|e| OpError::NotFound(format!("{path}: {e}")))
    }
}

fn station(graph: &RailwayGraph, id: &str) -> Option<NodeIndex> {
    graph.graph.node_indices().find(|&node| {
        graph.graph[node]
            .as_station()
            .is_some_and(|station| station.external_id.as_deref() == Some(id))
    })
}

/// Each sidecar section's chain as built: nodes, and per edge its tracks,
/// distance and block count.
fn print_sections(project: &Project, sidecar: &Sidecar) {
    let graph = &project.graph;
    for section in &sidecar.sections {
        let (Some(from), Some(to)) = (station(graph, &section.from), station(graph, &section.to))
        else {
            println!(
                "section {} -> {}: station missing",
                section.from, section.to
            );
            continue;
        };
        let Some(chain) = find_chain(graph, from, to) else {
            println!("section {} -> {}: no chain", section.from, section.to);
            continue;
        };
        println!(
            "section {} -> {} ({} edges):",
            section.from,
            section.to,
            chain.len()
        );
        let mut at = from;
        for (edge, along) in chain {
            let (source, target) = graph.graph.edge_endpoints(edge).unwrap_or((at, at));
            let next = if along { target } else { source };
            let segment = &graph.graph[edge];
            let tracks: Vec<String> = segment
                .tracks
                .iter()
                .map(|t| format!("{:?}", t.direction))
                .collect();
            let node = &graph.graph[next];
            let platforms = node
                .as_station()
                .filter(|s| s.passing_loop)
                .map(|s| {
                    format!(
                        " loop platforms {:?}",
                        s.platforms.iter().map(|p| p.length_m).collect::<Vec<_>>()
                    )
                })
                .unwrap_or_default();
            println!(
                "  {} -> {} edge {} {} {:.3} km tracks [{}] blocks {}{platforms}",
                graph.graph[at].display_name(),
                node.display_name(),
                edge.index(),
                if along { "along" } else { "against" },
                segment.distance.unwrap_or(0.0),
                tracks.join(", "),
                segment.blocks.len(),
            );
            at = next;
        }
    }
}

fn print_stations_and_lines(project: &Project, sidecar: &Sidecar) {
    let graph = &project.graph;
    for sidecar_station in &sidecar.stations {
        let Some(node) = station(graph, &sidecar_station.id) else {
            continue;
        };
        let platforms: Vec<String> = graph.graph[node]
            .as_station()
            .map(|s| {
                s.platforms
                    .iter()
                    .map(|p| format!("{}={:?}{:?}", p.name, p.length_m, p.arrive_from))
                    .collect()
            })
            .unwrap_or_default();
        println!(
            "station {} {}: {}",
            sidecar_station.id,
            graph.graph[node].display_name(),
            platforms.join(" ")
        );
    }
    for line in project.lines.iter().filter(|l| {
        sidecar
            .lines
            .iter()
            .any(|s| l.external_id.as_ref() == Some(&s.id))
    }) {
        println!(
            "line {} {}: train_length_m={:?} min_turnaround_s={:?} fleet_in_save={:?}",
            line.external_id.as_deref().unwrap_or_default(),
            line.code,
            line.train_length_m,
            line.min_turnaround_s,
            line.fleet_in_save
        );
    }
}

/// Lines whose routes need track fixes, and departure counts.
fn print_line_summary(project: &Project) {
    let with_id = project
        .lines
        .iter()
        .filter(|l| l.external_id.is_some())
        .count();
    let departures: usize = project
        .lines
        .iter()
        .map(|l| l.external_departures.len())
        .sum();
    let manual_with_ref = project
        .lines
        .iter()
        .flat_map(|l| &l.manual_departures)
        .filter(|d| d.external_ref.is_some())
        .count();
    let needing_fixes = project
        .lines
        .iter()
        .filter(|line| {
            let mut copy = (*line).clone();
            copy.validate_and_fix_track_indices(&project.graph) > 0
        })
        .count();
    println!(
        "lines with NIMBY ids={with_id} run refs={departures} manual departures with refs={manual_with_ref} lines needing track fixes={needing_fixes}"
    );
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: import_nimby <timetable.json> [sidecar.json]")?;
    let sidecar_path = args.next();
    let sidecar = sidecar_path
        .as_deref()
        .map(|p| {
            std::fs::read_to_string(p)
                .map_err(|e| e.to_string())
                .and_then(|t| parse_sidecar(&t))
        })
        .transpose()?;
    let mut project = new_project("NIMBY import");
    let generations = IdGenerations::default();
    let ctx = ApplyCtx {
        generations: &generations,
        files: Some(&LocalFiles),
    };
    let op = Op::Import(ImportOp::ImportNimby {
        path,
        options: NimbyImportOptions::default(),
        sidecar_path,
    });
    let started = Instant::now();
    let baseline = HookBaseline::of(&project);
    let outcome = apply(&mut project, &op, &ctx).map_err(|e| e.to_string())?;
    let graph = &project.graph;
    let unpositioned = graph
        .graph
        .node_indices()
        .filter(|&node| graph.get_station_position(node).is_none())
        .count();
    let baseline = if outcome.laid_out {
        baseline.keeping_layout()
    } else {
        baseline
    };
    let hooks = run_commit_hooks(&mut project, baseline);
    println!(
        "nodes={} edges={} lines={} created={} changed={:?} unpositioned_before_hooks={unpositioned} hooks={:?} in {:?}",
        project.graph.graph.node_count(),
        project.graph.graph.edge_count(),
        project.lines.len(),
        outcome.created.len(),
        outcome.changed,
        hooks,
        started.elapsed()
    );
    for warning in &outcome.warnings {
        println!("warning: {warning}");
    }
    print_line_summary(&project);
    if let Some(sidecar) = &sidecar {
        print_sections(&project, sidecar);
        print_stations_and_lines(&project, sidecar);
    }
    Ok(())
}

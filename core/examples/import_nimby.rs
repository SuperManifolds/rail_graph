//! Run `ImportOp::ImportNimby` with default options on a NIMBY Rails export
//! and print what it built, the way the backend's sequencer applies it (op,
//! then commit hooks).
//!
//! `cargo run -p railgraph-core --release --features solver --example import_nimby -- timetable.json`

use std::time::Instant;

use railgraph_core::models::{Project, Stations};
use railgraph_core::ops::{
    apply, run_commit_hooks, ApplyCtx, FileSource, HookBaseline, IdGenerations, ImportOp, NimbyImportOptions, Op,
    OpError,
};

/// Reads any local file: the example runs as the owner.
struct LocalFiles;

impl FileSource for LocalFiles {
    fn read(&self, path: &str) -> Result<Vec<u8>, OpError> {
        std::fs::read(path).map_err(|e| OpError::NotFound(format!("{path}: {e}")))
    }
}

fn main() -> Result<(), String> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: import_nimby <timetable.json>")?;
    let mut project = Project::empty();
    let generations = IdGenerations::default();
    let ctx = ApplyCtx {
        generations: &generations,
        files: Some(&LocalFiles),
    };
    let op = Op::Import(ImportOp::ImportNimby {
        path,
        options: NimbyImportOptions::default(),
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
    Ok(())
}

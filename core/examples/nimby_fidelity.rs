//! Import a NIMBY Rails export (optionally with its infrastructure sidecar)
//! the way the backend does, then compare every run's stop times with the
//! journey the project generates for it, over the whole week. Prints one row
//! per line and the first mismatch of each direction, or every mismatch of
//! the lines named after `--line`.
//!
//! `cargo run -p railgraph-core --release --example nimby_fidelity -- export.json [sidecar.json] [--line CODE ...]`

use std::time::Instant;

use railgraph_core::import::nimby::parse_nimby_json;
use railgraph_core::import::nimby_fidelity::{check_lines, DirectionCheck, LineCheck};
use railgraph_core::ops::{
    apply, new_project, ApplyCtx, FileSource, IdGenerations, ImportOp, NimbyImportOptions, Op,
    OpError,
};

/// Reads any local file: the example runs as the owner.
struct LocalFiles;

impl FileSource for LocalFiles {
    fn read(&self, path: &str) -> Result<Vec<u8>, OpError> {
        std::fs::read(path).map_err(|e| OpError::NotFound(format!("{path}: {e}")))
    }
}

fn ratio(check: &DirectionCheck) -> String {
    format!("{}/{}", check.exact, check.checked)
}

fn print_row(line: &LineCheck) {
    println!(
        "| {} | {} | {} | {} | {} |",
        line.code,
        ratio(&line.outbound),
        ratio(&line.return_),
        ratio(&line.partial),
        line.extra_journeys.len()
    );
}

/// The first mismatch of each direction, or every one and the extra
/// journeys with `all`.
fn print_mismatches(line: &LineCheck, all: bool) {
    if all {
        for (stop, departure) in &line.extra_journeys {
            println!(
                "{} extra: from stop {stop} at week second {departure}",
                line.code
            );
        }
    }
    let directions = [
        ("outbound", &line.outbound),
        ("return", &line.return_),
        ("partial", &line.partial),
    ];
    for (name, check) in directions {
        let shown = if all { check.mismatches.len() } else { 1 };
        for (run, mismatch) in check.mismatches.iter().take(shown) {
            println!(
                "{} {name}: {} {} run {}: {mismatch:?}",
                line.code, run.schedule, run.shift, run.run_index
            );
        }
    }
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (files, detailed) = args
        .iter()
        .position(|arg| arg == "--line")
        .map_or((&args[..], &[][..]), |at| (&args[..at], &args[at + 1..]));
    let path = files
        .first()
        .cloned()
        .ok_or("usage: nimby_fidelity <export.json> [sidecar.json] [--line CODE ...]")?;
    let sidecar_path = files.get(1).cloned();
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let data = parse_nimby_json(&text)?;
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
    apply(&mut project, &op, &ctx).map_err(|e| e.to_string())?;
    let imported = started.elapsed();
    let started = Instant::now();
    let mut lines = check_lines(&project, &data);
    lines.sort_by(|a, b| a.code.cmp(&b.code));
    println!("| line | outbound exact | return exact | partial exact | extra journeys |");
    println!("|---|---|---|---|---|");
    lines.iter().for_each(print_row);
    for line in &lines {
        print_mismatches(line, detailed.contains(&line.code));
    }
    let exact = |pick: fn(&LineCheck) -> &DirectionCheck| {
        let with_runs = lines.iter().filter(|l| pick(l).checked > 0);
        let total = with_runs.clone().count();
        let exact = with_runs.filter(|l| pick(l).is_exact()).count();
        format!("{exact}/{total}")
    };
    println!(
        "lines={} exact outbound={} return={} partial={} without extra journeys={}/{} import {imported:?} check {:?}",
        lines.len(),
        exact(|l| &l.outbound),
        exact(|l| &l.return_),
        exact(|l| &l.partial),
        lines.iter().filter(|l| l.extra_journeys.is_empty()).count(),
        lines.len(),
        started.elapsed()
    );
    Ok(())
}

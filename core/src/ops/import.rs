//! Import ops (inventory M2, M9, M17). They read their file through the
//! [`FileSource`](super::FileSource) of the commit, which checks the path.

use serde::{Deserialize, Serialize};

use super::{ApplyCtx, FieldSet, ObjectId, OpError, OpOutcome, LAYOUT_CANVAS_HEIGHT};
use crate::auto_layout::{self, LayoutPinning, GRID_SIZE};
use crate::import::csv::{
    parse_csv_with_existing_infrastructure, parse_csv_with_mapping, CsvImportConfig,
};
use crate::import::jtraingraph::{import_jtraingraph, parse_jtraingraph};
use crate::import::nimby::{
    build_geographic_hints, import_nimby_lines, parse_nimby_json, NimbyImportConfig,
    NimbyImportData,
};
use crate::models::{Line, Project};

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
    /// instead of adding new ones.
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
    },
    /// Import a CSV timetable with the column mapping from `analyze_csv`.
    ImportCsv {
        path: String,
        #[cfg_attr(feature = "schema", schemars(with = "serde_json::Value"))]
        config: CsvImportConfig,
    },
    /// Import a `JTrainGraph` timetable (`.fpl`).
    ImportJTrainGraph { path: String },
}

impl ImportOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "ImportNimby",
        "ImportCsv",
        "ImportJTrainGraph",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::ImportNimby { .. } => "ImportNimby",
            Self::ImportCsv { .. } => "ImportCsv",
            Self::ImportJTrainGraph { .. } => "ImportJTrainGraph",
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

/// Lay the imported stations out from their NIMBY coordinates, keeping
/// stations that already have a position.
fn layout_from_coordinates(project: &mut Project, data: &NimbyImportData) {
    let hints = build_geographic_hints(&project.graph, data);
    if hints.is_empty() {
        return;
    }
    auto_layout::apply_layout(
        &mut project.graph,
        LAYOUT_CANVAS_HEIGHT,
        &project.settings,
        Some(&hints),
        LayoutPinning::PreservePositioned,
    );
}

fn import_nimby(
    project: &mut Project,
    text: &str,
    options: &NimbyImportOptions,
) -> Result<OpOutcome, OpError> {
    if !options.infrastructure && !options.schedules {
        return Err(OpError::InvalidArgument(
            "choose infrastructure, schedules or both".to_string(),
        ));
    }
    let data = parse_nimby_json(text).map_err(OpError::InvalidArgument)?;
    let mut changed = FieldSet::empty();
    if options.infrastructure {
        let config = options.config(project, true);
        let existing = project.lines.len();
        import_nimby_lines(&data, &config, &mut project.graph, existing, None)
            .map_err(OpError::InvalidArgument)?;
        layout_from_coordinates(project, &data);
        changed |= FieldSet::GRAPH;
    }
    let laid_out = options.infrastructure;
    if !options.schedules {
        return Ok(OpOutcome {
            laid_out,
            ..OpOutcome::changed(changed)
        });
    }
    let config = options.config(project, false);
    let existing = project.lines.len();
    let updated = config.update_existing.then_some(&mut project.lines);
    let lines = import_nimby_lines(&data, &config, &mut project.graph, existing, updated)
        .map_err(OpError::InvalidArgument)?;
    changed |= FieldSet::GRAPH;
    if config.update_existing {
        changed |= FieldSet::LINES;
    }
    Ok(OpOutcome {
        laid_out,
        ..lines_added(project, lines, changed)
    })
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
        ImportOp::ImportNimby { path, options } => {
            import_nimby(project, &read_text(ctx, path)?, options)
        }
        ImportOp::ImportCsv { path, config } => import_csv(project, &read_text(ctx, path)?, config),
        ImportOp::ImportJTrainGraph { path } => import_fpl(project, &read_text(ctx, path)?),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::import::csv::analyze_csv;
    use crate::models::Stations;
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
        };
        let outcome = run(&mut project, &op, &files).expect("import");
        assert_eq!(project.graph.graph.node_count(), 3);
        assert_eq!(project.lines.len(), 1);
        assert_eq!(outcome.created, vec![ObjectId::Line(project.lines[0].id)]);
        assert!(outcome.changed.contains(FieldSet::GRAPH | FieldSet::LINES));
        assert!(outcome.laid_out, "the commit hooks keep the coordinate layout");
        assert!(project
            .graph
            .graph
            .node_indices()
            .all(|node| project.graph.get_station_position(node).is_some()));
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
}

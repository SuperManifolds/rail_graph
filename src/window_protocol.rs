//! Typed init/result structs for native window communication.
//! Each window type has a pair of structs: one for initialization data
//! sent from the main window, and one for results sent back.

use crate::import::csv::CsvImportConfig;
use crate::import::nimby::{NimbyImportConfig, NimbyImportData};
use crate::models::{Platform, ProjectSettings, RailwayGraph, Track, TrackHandedness};
use railgraph_core::ops::ObjectId;
use serde::{Deserialize, Serialize};

// --- Edit Track ---
//
// The station, track and junction editors mirror the backend's project and
// send their edits as field-level ops; `node` and `edge` are the ids of the
// edited object when the editor opened, so a save after the object was
// deleted is rejected as stale.

#[derive(Serialize, Deserialize)]
pub struct EditTrackInit {
    pub edge_idx: usize,
    pub tracks: Vec<Track>,
    pub distance: Option<f64>,
    pub from_station_name: String,
    pub to_station_name: String,
    pub affected_lines: Vec<String>,
    pub track_handedness: TrackHandedness,
    pub edge: ObjectId,
}

// --- Edit Junction ---

#[derive(Serialize, Deserialize)]
pub struct EditJunctionInit {
    pub junction_idx: usize,
    pub junction_name: String,
    pub node: ObjectId,
}

// --- Edit Station ---

#[derive(Serialize, Deserialize)]
pub struct EditStationInit {
    pub station_idx: usize,
    pub station_name: String,
    pub is_passing_loop: bool,
    pub platforms: Vec<Platform>,
    pub node: ObjectId,
}

/// The station editor asks the main window to confirm a delete, which shows
/// the affected lines and the bypass first.
#[derive(Serialize, Deserialize)]
pub enum EditStationResult {
    Delete { station_idx: usize, node: ObjectId },
}

// --- Line Editor ---

/// The line editor loads the line, graph and settings from the backend and
/// changes the line through ops, so it needs only the line's id.
#[derive(Serialize, Deserialize)]
pub struct LineEditorInit {
    pub initial_tab: Option<String>,
    pub line_id: uuid::Uuid,
}

// --- Settings ---

#[derive(Serialize, Deserialize)]
pub struct SettingsInit {
    pub settings: ProjectSettings,
}

#[derive(Serialize, Deserialize)]
pub struct SettingsResult {
    pub settings: ProjectSettings,
}

// --- CSV Column Mapper ---

#[derive(Serialize, Deserialize)]
pub struct ImporterCsvInit {
    pub config: CsvImportConfig,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub enum ImporterCsvResult {
    Import(CsvImportConfig),
    Cancel,
}

/// Update pushed from the parent window to the open CSV mapper,
/// currently used to surface import errors raised during execution.
#[derive(Serialize, Deserialize)]
pub struct ImporterCsvUpdate {
    pub error: Option<String>,
}

// --- NIMBY Line Selector ---

#[derive(Serialize, Deserialize)]
pub struct ImporterNimbyInit {
    pub data: NimbyImportData,
    pub handedness: TrackHandedness,
    pub station_spacing: f64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub enum ImporterNimbyResult {
    Import(NimbyImportConfig),
    Cancel,
}

/// Update pushed from the parent window to the open NIMBY selector,
/// currently used to surface import errors raised during execution.
#[derive(Serialize, Deserialize)]
pub struct ImporterNimbyUpdate {
    pub error: Option<String>,
}

// --- Add Station ---

#[derive(Serialize, Deserialize)]
pub struct AddStationInit {
    pub graph: RailwayGraph,
    pub suggested_name: String,
    pub last_added_station: Option<usize>,
    pub track_handedness: TrackHandedness,
    pub default_node_distance_grid_squares: f64,
}

#[derive(Serialize, Deserialize)]
pub enum AddStationResult {
    Add {
        name: String,
        is_passing_loop: bool,
        connect_to: Option<usize>,
        platforms: Vec<Platform>,
    },
    AddBatch {
        entries: Vec<crate::components::add_station_quick::QuickEntryStation>,
        connect_to: Option<usize>,
        platforms: Vec<Platform>,
        tracks: Vec<Track>,
    },
}

// --- Add Station Update (from map click) ---

#[derive(Serialize, Deserialize)]
pub struct AddStationUpdate {
    pub clicked_edge_idx: Option<usize>,
    pub from_station_name: Option<String>,
    pub to_station_name: Option<String>,
}

// --- Create View ---

#[derive(Serialize, Deserialize)]
pub struct CreateViewInit {
    pub graph: RailwayGraph,
}

#[derive(Serialize, Deserialize)]
pub enum CreateViewResult {
    Create { name: String, waypoints: Vec<usize> },
}

// --- Create View Update (from map click) ---

#[derive(Serialize, Deserialize)]
pub struct CreateViewUpdate {
    pub waypoints: Vec<usize>,
}

// --- Project Manager ---

#[derive(Serialize, Deserialize)]
pub struct ProjectManagerInit {
    pub current_project_id: String,
}

#[derive(Serialize, Deserialize)]
pub enum ProjectManagerResult {
    LoadProject(Vec<u8>),
    CreateProject(Vec<u8>),
    /// The backend saved the project under a new name and switched to it.
    SavedAs,
}

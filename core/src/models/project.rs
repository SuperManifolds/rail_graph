use serde::{Deserialize, Serialize};
use super::{Line, LineFolder, RailwayGraph, GraphView, ViewportState};
use chrono::Duration;
use uuid::Uuid;

/// Version written to project files. Version 2 files hold fields that
/// version 1 builds cannot read.
pub const CURRENT_PROJECT_VERSION: u32 = 2;
/// The oldest project file version this build reads.
const OLDEST_PROJECT_VERSION: u32 = 1;
/// Default least time between same-direction trains on one track.
pub const DEFAULT_MINIMUM_HEADWAY_S: i64 = 120;
/// Default least time between conflicting movements through a junction.
pub const DEFAULT_JUNCTION_CLEARANCE_S: i64 = 60;
/// Default shortest wait at a NIMBY path signal that is reported.
pub const DEFAULT_MINIMUM_PATH_WAIT_S: i64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMetadata {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum TrackHandedness {
    #[default]
    RightHand,
    LeftHand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum LineSortMode {
    #[default]
    AddedOrder,
    Alphabetical,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSettings {
    #[serde(default)]
    pub track_handedness: TrackHandedness,
    #[serde(default)]
    pub line_sort_mode: LineSortMode,
    #[serde(default = "default_node_distance")]
    pub default_node_distance_grid_squares: f64,
    #[serde(with = "crate::models::line::duration_serde", default = "default_minimum_separation")]
    pub minimum_separation: Duration,
    #[serde(with = "crate::models::line::duration_serde", default = "default_station_margin")]
    pub station_margin: Duration,
    #[serde(default)]
    pub ignore_same_direction_platform_conflicts: bool,
    /// Whether nodes without a position are laid out automatically when the
    /// topology changes, and dragged stations snap to the grid while moving.
    #[serde(default = "default_auto_layout_enabled")]
    pub auto_layout_enabled: bool,
    /// Least time between same-direction trains entering or leaving one
    /// track of a section without blocks.
    #[serde(with = "crate::models::line::duration_serde", default = "default_minimum_headway")]
    pub minimum_headway: Duration,
    /// Least time between conflicting movements through a flat junction.
    #[serde(with = "crate::models::line::duration_serde", default = "default_junction_clearance")]
    pub junction_clearance: Duration,
    /// Whether conflict detection reports stops at platforms shorter than
    /// the train; meets are checked against train lengths either way. NIMBY
    /// imports turn it off.
    #[serde(default = "default_check_platform_length")]
    pub check_platform_length: bool,
    /// Shortest wait at a NIMBY path signal that conflict detection reports.
    #[serde(with = "crate::models::line::duration_serde", default = "default_minimum_path_wait")]
    pub minimum_path_wait: Duration,
}

fn default_auto_layout_enabled() -> bool {
    true
}

fn default_check_platform_length() -> bool {
    true
}

fn default_node_distance() -> f64 {
    2.0
}

fn default_minimum_separation() -> Duration {
    Duration::seconds(30)
}

fn default_station_margin() -> Duration {
    Duration::seconds(30)
}

fn default_minimum_headway() -> Duration {
    Duration::seconds(DEFAULT_MINIMUM_HEADWAY_S)
}

fn default_junction_clearance() -> Duration {
    Duration::seconds(DEFAULT_JUNCTION_CLEARANCE_S)
}

fn default_minimum_path_wait() -> Duration {
    Duration::seconds(DEFAULT_MINIMUM_PATH_WAIT_S)
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self {
            track_handedness: TrackHandedness::default(),
            line_sort_mode: LineSortMode::default(),
            default_node_distance_grid_squares: default_node_distance(),
            minimum_separation: default_minimum_separation(),
            station_margin: default_station_margin(),
            ignore_same_direction_platform_conflicts: false,
            auto_layout_enabled: default_auto_layout_enabled(),
            minimum_headway: default_minimum_headway(),
            junction_clearance: default_junction_clearance(),
            check_platform_length: default_check_platform_length(),
            minimum_path_wait: default_minimum_path_wait(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SpacingMode {
    #[default]
    Equal,
    DistanceBased,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Legend {
    pub show_conflicts: bool,
    pub show_line_blocks: bool,
    #[serde(default)]
    pub spacing_mode: SpacingMode,
}

impl Default for Legend {
    fn default() -> Self {
        Self {
            show_conflicts: true,
            show_line_blocks: false,
            spacing_mode: SpacingMode::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowLayout {
    pub window_id: Uuid,
    pub tab_ids: Vec<String>,
    pub active_tab_id: Option<String>,
    #[serde(default)]
    pub bounds: Option<WindowBounds>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    #[serde(flatten)]
    pub metadata: ProjectMetadata,
    pub lines: Vec<Line>,
    pub graph: RailwayGraph,
    #[serde(default)]
    pub legend: Legend,
    #[serde(default)]
    pub settings: ProjectSettings,
    #[serde(default)]
    pub views: Vec<GraphView>,
    #[serde(default)]
    pub active_tab_id: Option<String>,
    #[serde(default)]
    pub infrastructure_viewport: ViewportState,
    #[serde(default)]
    pub folders: Vec<LineFolder>,
    #[serde(default)]
    pub window_layouts: Vec<WindowLayout>,
}

impl Project {
    #[must_use]
    pub fn empty() -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            metadata: ProjectMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                name: "Untitled Project".to_string(),
                created_at: now.clone(),
                updated_at: now,
            },
            lines: Vec::new(),
            graph: RailwayGraph::new(),
            legend: Legend::default(),
            settings: ProjectSettings::default(),
            views: Vec::new(),
            active_tab_id: None,
            infrastructure_viewport: ViewportState::default(),
            folders: Vec::new(),
            window_layouts: Vec::new(),
        }
    }

    #[must_use]
    pub fn new(lines: Vec<Line>, graph: RailwayGraph, legend: Legend) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            metadata: ProjectMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                name: "Untitled Project".to_string(),
                created_at: now.clone(),
                updated_at: now,
            },
            lines,
            graph,
            legend,
            settings: ProjectSettings::default(),
            views: Vec::new(),
            active_tab_id: None,
            infrastructure_viewport: ViewportState::default(),
            folders: Vec::new(),
            window_layouts: Vec::new(),
        }
    }

    #[must_use]
    pub fn new_with_name(name: String) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            metadata: ProjectMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                created_at: now.clone(),
                updated_at: now,
            },
            lines: Vec::new(),
            graph: RailwayGraph::new(),
            legend: Legend::default(),
            settings: ProjectSettings::default(),
            views: Vec::new(),
            active_tab_id: None,
            infrastructure_viewport: ViewportState::default(),
            folders: Vec::new(),
            window_layouts: Vec::new(),
        }
    }

    pub fn touch_updated_at(&mut self) {
        self.metadata.updated_at = chrono::Utc::now().to_rfc3339();
    }

    #[must_use]
    pub fn duplicate_with_name(&self, new_name: String) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            metadata: ProjectMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                name: new_name,
                created_at: now.clone(),
                updated_at: now,
            },
            lines: self.lines.clone(),
            graph: self.graph.clone(),
            legend: self.legend.clone(),
            settings: self.settings.clone(),
            views: self.views.clone(),
            active_tab_id: self.active_tab_id.clone(),
            infrastructure_viewport: self.infrastructure_viewport.clone(),
            folders: self.folders.clone(),
            window_layouts: Vec::new(),
        }
    }
}

impl Project {
    /// Serialize project to bytes with version header
    ///
    /// # Errors
    ///
    /// Returns an error if serialization fails
    pub fn serialize_to_bytes(&self) -> Result<Vec<u8>, String> {
        let project_bytes =
            rmp_serde::to_vec(self).map_err(|e| format!("Failed to serialize project: {e}"))?;

        // Create versioned format: [4 bytes u32 version][MessagePack data]
        let mut bytes = Vec::with_capacity(4 + project_bytes.len());
        bytes.extend_from_slice(&CURRENT_PROJECT_VERSION.to_le_bytes());
        bytes.extend_from_slice(&project_bytes);

        Ok(bytes)
    }

    /// Deserialize project from bytes with version header
    fn deserialize_from_bytes(bytes: &[u8]) -> Result<Self, String> {
        // Check if this is versioned data (has at least 4 bytes for version)
        if bytes.len() >= 4 {
            // Read version from first 4 bytes
            let version_bytes: [u8; 4] = bytes[0..4]
                .try_into()
                .map_err(|_| "Invalid version bytes".to_string())?;
            let version = u32::from_le_bytes(version_bytes);

            // Extract project data (skip first 4 bytes)
            let project_bytes = &bytes[4..];

            // Handle different versions
            match version {
                OLDEST_PROJECT_VERSION..=CURRENT_PROJECT_VERSION => {
                    // Versions 1 and 2 share one layout; fields missing from
                    // version 1 files take their defaults.
                    let mut project: Self = rmp_serde::from_slice(project_bytes)
                        .map_err(|e| format!("Failed to parse project: {e}"))?;

                    // Validate and fix any invalid track indices in all lines
                    project.fix_invalid_track_indices();

                    // Populate missing line codes from line names
                    project.populate_missing_line_codes();

                    Ok(project)
                }
                newer if newer > CURRENT_PROJECT_VERSION => Err(format!(
                    "Unsupported project version: {newer}. The file was saved by a newer \
                     Rail Graph; this build reads project versions up to \
                     {CURRENT_PROJECT_VERSION}"
                )),
                _ => Err(format!("Unsupported project version: {version}")),
            }
        } else {
            // Legacy format without version header - treat as error
            Err("Legacy project format not supported. Please re-import your data.".to_string())
        }
    }

    /// Fix invalid track indices in all lines of the project
    /// Only corrects tracks that are out of bounds or have incompatible directions
    pub(crate) fn fix_invalid_track_indices(&mut self) {
        for line in &mut self.lines {
            let fixed_count = line.validate_and_fix_track_indices(&self.graph);
            if fixed_count > 0 {
                log::info!(
                    "Fixed {} invalid track indices in line '{}'",
                    fixed_count, line.name
                );
            }
        }
    }

    /// Populate missing line codes from first word of line name
    /// For lines where code is empty, sets code to the first word of the name
    pub(crate) fn populate_missing_line_codes(&mut self) {
        for line in &mut self.lines {
            if line.code.is_empty() {
                if let Some(first_word) = line.name.split_whitespace().next() {
                    line.code = first_word.to_string();
                    log::info!(
                        "Set code '{}' for line '{}'",
                        line.code, line.name
                    );
                }
            }
        }
    }

    /// Deserialize a project from raw bytes (public for external use)
    ///
    /// # Errors
    ///
    /// Returns an error if deserialization fails
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        Self::deserialize_from_bytes(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_saved_before_auto_layout_enabled_load_with_it_on() {
        #[derive(Serialize)]
        struct OlderSettings {
            track_handedness: TrackHandedness,
            line_sort_mode: LineSortMode,
            default_node_distance_grid_squares: f64,
            #[serde(with = "crate::models::line::duration_serde")]
            minimum_separation: Duration,
            #[serde(with = "crate::models::line::duration_serde")]
            station_margin: Duration,
            ignore_same_direction_platform_conflicts: bool,
        }
        let older = OlderSettings {
            track_handedness: TrackHandedness::default(),
            line_sort_mode: LineSortMode::default(),
            default_node_distance_grid_squares: 4.0,
            minimum_separation: Duration::seconds(45),
            station_margin: Duration::seconds(20),
            ignore_same_direction_platform_conflicts: true,
        };
        let bytes = rmp_serde::to_vec(&older).expect("encode");
        let settings: ProjectSettings = rmp_serde::from_slice(&bytes).expect("decode");
        assert!(settings.auto_layout_enabled);
        assert!(settings.check_platform_length);
        assert!(settings.ignore_same_direction_platform_conflicts);
        assert!(ProjectSettings::default().auto_layout_enabled);
        assert!(ProjectSettings::default().check_platform_length);
    }

    /// A project saved before NIMBY ids, sidecar data and block boundaries
    /// existed.
    const GLASGOW_PROJECT: &[u8] = include_bytes!("../../../glasgow.rgproject");

    #[test]
    fn projects_saved_before_the_nimby_fields_load_with_defaults() {
        let project = Project::from_bytes(GLASGOW_PROJECT).expect("glasgow.rgproject loads");
        assert!(!project.lines.is_empty());
        assert!(project.graph.graph.edge_count() > 0);
        for line in &project.lines {
            assert_eq!(line.external_id, None);
            assert!(line.external_departures.is_empty() && line.external_template.is_empty());
            assert_eq!(line.train_length_m, None);
            assert_eq!(line.min_turnaround_s, None);
            assert_eq!(line.fleet_in_save, None);
            assert!(line.forward_route.iter().all(|s| s.external_stop_idx.is_none()));
            assert!(line.manual_departures.iter().all(|d| d.external_ref.is_none()));
        }
        for node in project.graph.graph.node_weights() {
            match node {
                crate::models::Node::Station(station) => assert!(station
                    .platforms
                    .iter()
                    .all(|p| p.length_m.is_none() && p.arrive_from.is_empty())),
                crate::models::Node::Junction(junction) => assert!(!junction.grade_separated),
            }
        }
        assert!(project.graph.graph.edge_weights().all(|e| e.blocks.is_empty()));
        assert_eq!(project.settings.minimum_headway, Duration::seconds(DEFAULT_MINIMUM_HEADWAY_S));
        assert_eq!(project.settings.junction_clearance, Duration::seconds(DEFAULT_JUNCTION_CLEARANCE_S));
        let bytes = project.serialize_to_bytes().expect("save");
        let again = Project::from_bytes(&bytes).expect("reload");
        assert_eq!(again.lines, project.lines);
        assert_eq!(again.settings.minimum_headway, project.settings.minimum_headway);
    }

    #[test]
    fn saves_write_version_two_and_read_versions_one_and_two_only() {
        let bytes = Project::new_with_name("Vossebanen".to_string())
            .serialize_to_bytes()
            .expect("save");
        assert_eq!(bytes[0..4], 2_u32.to_le_bytes());
        let mut version_one = bytes.clone();
        version_one[0..4].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(
            Project::from_bytes(&version_one).expect("version 1 loads").metadata.name,
            "Vossebanen"
        );
        let mut newer = bytes;
        newer[0..4].copy_from_slice(&3_u32.to_le_bytes());
        let error = Project::from_bytes(&newer).expect_err("a newer version is refused");
        assert!(error.contains("version: 3"), "{error}");
        assert!(error.contains("up to 2"), "{error}");
    }

    #[test]
    fn edges_without_a_distance_keep_their_blocks_through_a_save() {
        use crate::models::{BlockBoundary, BlockDirection, TrackSegment};

        let segment = TrackSegment {
            default_platform_target: Some(1),
            blocks: vec![BlockBoundary {
                at_km: 3.1,
                track: 0,
                direction: BlockDirection::Forward,
                signal_id: Some("2994.3".to_string()),
            }],
            ..TrackSegment::new_double_track()
        };
        let bytes = rmp_serde::to_vec(&segment).expect("encode");
        let back: TrackSegment = rmp_serde::from_slice(&bytes).expect("decode");
        assert_eq!(back, segment);
    }

    #[test]
    fn test_project_empty() {
        let project = Project::empty();
        assert_eq!(project.metadata.name, "Untitled Project");
        assert!(project.lines.is_empty());
        assert!(project.views.is_empty());
        assert!(project.active_tab_id.is_none());
    }

    #[test]
    fn test_project_new_with_name() {
        let name = "Test Project".to_string();
        let project = Project::new_with_name(name.clone());
        assert_eq!(project.metadata.name, name);
        assert!(project.lines.is_empty());
        assert!(project.views.is_empty());
    }

    #[test]
    fn test_project_duplicate_with_name() {
        let original = Project::new_with_name("Original".to_string());
        let original_id = original.metadata.id.clone();

        let duplicate = original.duplicate_with_name("Copy".to_string());

        assert_eq!(duplicate.metadata.name, "Copy");
        assert_ne!(duplicate.metadata.id, original_id);
        assert_eq!(duplicate.lines.len(), original.lines.len());
    }

    #[test]
    fn test_touch_updated_at() {
        let mut project = Project::empty();
        let original_updated = project.metadata.updated_at.clone();

        // Sleep a tiny bit to ensure time changes
        std::thread::sleep(std::time::Duration::from_millis(10));

        project.touch_updated_at();
        assert_ne!(project.metadata.updated_at, original_updated);
    }

    #[test]
    fn test_metadata_serialization() {
        let metadata = ProjectMetadata {
            id: "test-id".to_string(),
            name: "Test Project".to_string(),
            created_at: "2024-01-01T00:00:00Z".to_string(),
            updated_at: "2024-01-02T00:00:00Z".to_string(),
        };

        // Test serialization round-trip
        let serialized = rmp_serde::to_vec(&metadata).expect("Failed to serialize metadata");
        let deserialized: ProjectMetadata = rmp_serde::from_slice(&serialized).expect("Failed to deserialize metadata");

        assert_eq!(deserialized.id, metadata.id);
        assert_eq!(deserialized.name, metadata.name);
        assert_eq!(deserialized.created_at, metadata.created_at);
        assert_eq!(deserialized.updated_at, metadata.updated_at);
    }

    #[test]
    fn test_project_flattened_metadata() {
        let project = Project::new_with_name("Test".to_string());

        // Serialize the full project
        let serialized = rmp_serde::to_vec(&project).expect("Failed to serialize project");

        // Deserialize into just metadata (this tests the flatten optimization)
        let metadata: ProjectMetadata = rmp_serde::from_slice(&serialized).expect("Failed to deserialize metadata from project");

        assert_eq!(metadata.id, project.metadata.id);
        assert_eq!(metadata.name, project.metadata.name);
        assert_eq!(metadata.created_at, project.metadata.created_at);
        assert_eq!(metadata.updated_at, project.metadata.updated_at);
    }

    #[test]
    fn test_project_serialization_round_trip() {
        let original = Project::new_with_name("Round Trip Test".to_string());

        // Serialize
        let serialized = rmp_serde::to_vec(&original).expect("Failed to serialize project");

        // Deserialize
        let deserialized: Project = rmp_serde::from_slice(&serialized).expect("Failed to deserialize project");

        assert_eq!(deserialized.metadata.id, original.metadata.id);
        assert_eq!(deserialized.metadata.name, original.metadata.name);
        assert_eq!(deserialized.metadata.created_at, original.metadata.created_at);
        assert_eq!(deserialized.metadata.updated_at, original.metadata.updated_at);
        assert_eq!(deserialized.lines.len(), original.lines.len());
        assert_eq!(deserialized.views.len(), original.views.len());
    }
}

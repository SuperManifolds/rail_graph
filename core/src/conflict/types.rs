//! Core types for conflict detection.

use crate::models::{
    BlockDirection, Junctions, Line, Node, ProjectSettings, RailwayGraph, Stations, TrackDirection,
    TrackHandedness, TrackSegment, DEFAULT_JUNCTION_CLEARANCE_S, DEFAULT_MINIMUM_HEADWAY_S,
    DEFAULT_MINIMUM_PATH_WAIT_S,
};
use crate::train_journey::TrainJourney;
use chrono::NaiveDateTime;
use petgraph::stable_graph::NodeIndex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Detection stops after this many conflicts unless the caller sets another
/// cap; a list this long is truncated.
pub const DEFAULT_MAX_CONFLICTS: usize = 9999;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ConflictType {
    HeadOn,            // Trains meeting on same track, opposite directions
    Overtaking,        // Train catching up on same track, same direction
    BlockViolation,    // Two trains in same single-track block simultaneously
    PlatformViolation, // Two trains using same platform at same time
    InvalidMeet,       // Trains meeting on single track where they cannot pass
    PlatformTooShort,  // Train longer than the platform it stops at
    Headway,           // Same-direction trains on one track closer than the minimum headway
    Junction,          // Conflicting movements through a flat junction within the clearance
    PathBlocked,       // Train waiting at a path signal for the track and platforms up to the next one
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Conflict {
    pub time: NaiveDateTime,
    pub position: f64, // Position between stations (0.0 to 1.0)
    pub station1_idx: usize,
    pub station2_idx: usize,
    pub journey1_id: String,
    pub journey2_id: String,
    pub conflict_type: ConflictType,
    // For block violations: store the time ranges of the two segments
    pub segment1_times: Option<(NaiveDateTime, NaiveDateTime)>,
    pub segment2_times: Option<(NaiveDateTime, NaiveDateTime)>,
    // For platform violations: store the platform index
    pub platform_idx: Option<usize>,
    // Edge index for block/track conflicts (None for platform conflicts)
    pub edge_index: Option<usize>,
    // Whether at least one train has inherited timing (uncertain exact time)
    pub timing_uncertain: bool,
    // For platform violations: actual arrival/departure times without buffer (for visualization)
    pub actual1_times: Option<(NaiveDateTime, NaiveDateTime)>,
    pub actual2_times: Option<(NaiveDateTime, NaiveDateTime)>,
    /// Line of each train.
    pub line1_id: uuid::Uuid,
    pub line2_id: uuid::Uuid,
    /// Whether each train runs its line's forward route.
    pub forward1: bool,
    pub forward2: bool,
    /// Seconds the two trains' occupations overlap; 0 for a conflict of one train.
    pub overlap_s: i64,
}

impl Conflict {
    /// A conflict of `conflict_type` between two trains at `time`, at
    /// station position 0 with nothing else set. Callers fill in the place.
    pub(super) fn between(
        conflict_type: ConflictType,
        time: NaiveDateTime,
        journey1: &TrainJourney,
        journey2: &TrainJourney,
    ) -> Self {
        Self {
            time,
            position: 0.0,
            station1_idx: 0,
            station2_idx: 0,
            journey1_id: journey1.train_number.clone(),
            journey2_id: journey2.train_number.clone(),
            conflict_type,
            segment1_times: None,
            segment2_times: None,
            platform_idx: None,
            edge_index: None,
            timing_uncertain: false,
            actual1_times: None,
            actual2_times: None,
            line1_id: journey1.line_id,
            line2_id: journey2.line_id,
            forward1: journey1.is_forward,
            forward2: journey2.is_forward,
            overlap_s: 0,
        }
    }

    /// Format a human-readable message describing the conflict (without timestamp)
    /// For conflicts with a platform, caller should use `format_platform_message` instead for better performance
    #[must_use]
    pub fn format_message(&self, station1_name: &str, station2_name: &str) -> String {
        let base_message = match self.conflict_type {
            ConflictType::PlatformViolation => {
                format!(
                    "{} conflicts with {} at {} Platform ?",
                    self.journey1_id, self.journey2_id, station1_name
                )
            }
            ConflictType::HeadOn => {
                format!(
                    "{} conflicts with {} between {} and {}",
                    self.journey1_id, self.journey2_id, station1_name, station2_name
                )
            }
            ConflictType::Overtaking => {
                format!(
                    "{} overtakes {} between {} and {}",
                    self.journey2_id, self.journey1_id, station1_name, station2_name
                )
            }
            ConflictType::BlockViolation => {
                format!(
                    "{} block violation with {} between {} and {}",
                    self.journey1_id, self.journey2_id, station1_name, station2_name
                )
            }
            ConflictType::InvalidMeet => {
                format!(
                    "{} cannot meet {} at {}",
                    self.journey1_id, self.journey2_id, station1_name
                )
            }
            ConflictType::PlatformTooShort => {
                format!("{} is longer than the platform at {}", self.journey1_id, station1_name)
            }
            ConflictType::Headway => {
                format!(
                    "{} and {} are closer than the minimum headway between {} and {}",
                    self.journey1_id, self.journey2_id, station1_name, station2_name
                )
            }
            ConflictType::Junction => {
                format!(
                    "{} crosses the path of {} at junction {}",
                    self.journey1_id, self.journey2_id, station1_name
                )
            }
            ConflictType::PathBlocked => {
                format!(
                    "{} waits {} s at a path signal between {} and {} for {}",
                    self.journey1_id, self.overlap_s, station1_name, station2_name, self.journey2_id
                )
            }
        };

        with_uncertainty(base_message, self.timing_uncertain)
    }

    /// Format the message of a conflict with a platform, with the platform
    /// name provided (avoids graph lookup)
    #[must_use]
    pub fn format_platform_message(&self, station1_name: &str, platform_name: &str) -> String {
        let base_message = match self.conflict_type {
            ConflictType::PlatformTooShort => format!(
                "{} is longer than {} Platform {}",
                self.journey1_id, station1_name, platform_name
            ),
            ConflictType::InvalidMeet => format!(
                "{} cannot meet {} at {} Platform {}",
                self.journey1_id, self.journey2_id, station1_name, platform_name
            ),
            ConflictType::PathBlocked => format!(
                "{} waits {} s at a path signal near {} for {}, which holds Platform {}",
                self.journey1_id, self.overlap_s, station1_name, self.journey2_id, platform_name
            ),
            _ => format!(
                "{} conflicts with {} at {} Platform {}",
                self.journey1_id, self.journey2_id, station1_name, platform_name
            ),
        };

        with_uncertainty(base_message, self.timing_uncertain)
    }

    /// Get a short name for the conflict type
    #[must_use]
    pub fn type_name(&self) -> &'static str {
        match self.conflict_type {
            ConflictType::HeadOn => "Head-on Conflict",
            ConflictType::Overtaking => "Overtaking",
            ConflictType::BlockViolation => "Block Violation",
            ConflictType::PlatformViolation => "Platform Violation",
            ConflictType::InvalidMeet => "Invalid Meet",
            ConflictType::PlatformTooShort => "Platform Too Short",
            ConflictType::Headway => "Headway",
            ConflictType::Junction => "Junction Conflict",
            ConflictType::PathBlocked => "Path Blocked",
        }
    }
}

fn with_uncertainty(base_message: String, timing_uncertain: bool) -> String {
    if timing_uncertain {
        format!("⚠️ {base_message} (timing uncertain - at least one train has no explicit time, but conflict must be assumed)")
    } else {
        base_message
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationCrossing {
    pub time: NaiveDateTime,
    pub station_idx: usize,
    pub journey1_id: String,
    pub journey2_id: String,
}

/// What a station offers trains that meet or stop there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationInfo {
    pub passing_loop: bool,
    /// Usable length of each platform in metres, when known.
    pub platform_lengths_m: Vec<Option<f64>>,
}

impl StationInfo {
    /// Whether two trains can pass each other here: a passing loop, or a
    /// station with at least two platforms.
    #[must_use]
    pub fn can_host_meet(&self) -> bool {
        self.passing_loop || self.platform_lengths_m.len() >= 2
    }

    /// The length of a platform, when it exists and its length is known.
    #[must_use]
    pub fn platform_length_m(&self, platform: usize) -> Option<f64> {
        self.platform_lengths_m.get(platform).copied().flatten()
    }
}

/// Block boundaries of one track of an edge, for one travel direction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockCuts {
    pub track: usize,
    /// Travel from the edge's source to its target.
    pub forward: bool,
    /// Where each block ends, as a fraction of the edge's length from the
    /// end the train enters at, ascending and strictly between 0 and 1.
    pub fractions: Vec<f64>,
}

/// The sub-blocks of an edge with block boundaries and a known length.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EdgeBlocks {
    /// Display index of the edge's source node.
    pub source: usize,
    pub cuts: Vec<BlockCuts>,
}

impl EdgeBlocks {
    fn from_segment(segment: &TrackSegment, source: usize) -> Option<Self> {
        let length_km = segment.distance.filter(|d| d.is_finite() && *d > 0.0)?;
        let cuts: Vec<BlockCuts> = (0..segment.tracks.len())
            .flat_map(|track| [true, false].map(|forward| (track, forward)))
            .filter_map(|(track, forward)| {
                let mut fractions: Vec<f64> = segment
                    .blocks
                    .iter()
                    .filter(|b| b.track == track && governs(b.direction, forward))
                    .map(|b| b.at_km / length_km)
                    .map(|f| if forward { f } else { 1.0 - f })
                    .filter(|f| *f > 0.0 && *f < 1.0)
                    .collect();
                fractions.sort_by(f64::total_cmp);
                fractions.dedup();
                (!fractions.is_empty()).then_some(BlockCuts { track, forward, fractions })
            })
            .collect();
        (!cuts.is_empty()).then_some(Self { source, cuts })
    }

    /// The block ends a train meets on `track` entering at display index
    /// `entered_at`, or `None` when that track has no blocks that way.
    #[must_use]
    pub fn fractions(&self, track: usize, entered_at: usize) -> Option<&[f64]> {
        let forward = entered_at == self.source;
        self.cuts
            .iter()
            .find(|c| c.track == track && c.forward == forward)
            .map(|c| c.fractions.as_slice())
    }
}

/// Whether a block signal facing `direction` governs travel along the edge
/// (`forward`) or against it.
fn governs(direction: BlockDirection, forward: bool) -> bool {
    match direction {
        BlockDirection::Both => true,
        BlockDirection::Forward => forward,
        BlockDirection::Backward => !forward,
    }
}

/// A point on a line's route: on the edge a train enters from `from_node`,
/// a fraction of the way along it in the direction of travel.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PathAnchor {
    /// Node index (as usize) the train enters the edge from.
    pub from_node: usize,
    pub edge: usize,
    /// From 0 at `from_node` to 1 at the edge's other end.
    pub fraction: f64,
}

/// A NIMBY track segment placed on one direction of a line's route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPathSegment {
    /// The segment's NIMBY id, numbered across the context's lines.
    pub id: usize,
    /// On the forward route, else on the return route.
    pub forward: bool,
    pub enter: PathAnchor,
    pub exit: PathAnchor,
    /// Track near a stop of the line with alternative platforms: the line's
    /// trains hold it but never wait for it.
    #[serde(default)]
    pub alt: bool,
}

/// A NIMBY path block placed on one direction of a line's route: a train
/// passing the signal at `enter` needs every one of `segments`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPathBlock {
    /// NIMBY id of the signal at `enter`.
    pub signal: String,
    /// On the forward route, else on the return route.
    pub forward: bool,
    pub enter: PathAnchor,
    /// The route's edges from `enter` to the end of its last placed
    /// segment, both included.
    pub edges: Vec<usize>,
    /// Positions in the line's [`ResolvedPaths::segments`] of the block's
    /// segments: a train passing the signal holds them all and waits for
    /// those that are not `alt`.
    pub segments: Vec<usize>,
}

/// A line's NIMBY track segments and path blocks placed on its routes.
/// Segments and blocks that are not on the routes are left out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPaths {
    /// In the order of the line's `path_segments`.
    pub segments: Vec<ResolvedPathSegment>,
    pub blocks: Vec<ResolvedPathBlock>,
    /// The track a train stands on at each stop that lists it.
    #[serde(default)]
    pub stands: Vec<ResolvedStand>,
}

/// The track segments a train stands on at one stop of one direction of a
/// line's route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedStand {
    /// On the forward route, else on the return route.
    pub forward: bool,
    /// The stop: the end of the route segment arriving there (fraction 1),
    /// or the start of the route's first segment (fraction 0).
    pub at: PathAnchor,
    /// Positions in the line's [`ResolvedPaths::segments`].
    pub segments: Vec<usize>,
}

/// An edge at a junction and its direction from the junction, as a unit
/// vector `(x, y)` in canvas coordinates.
pub type JunctionBranch = (usize, (f64, f64));

/// Serializable context for conflict detection (no references, no complex graph types)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableConflictContext {
    /// Maps station `NodeIndex` (as usize) to display index
    pub station_indices: HashMap<usize, usize>,
    /// Maps edge index -> (`is_single_track_bidirectional`, `track_count`)
    pub edge_info: HashMap<usize, (bool, usize)>,
    /// Maps (`edge_index`, `track_index`) -> `is_bidirectional`
    pub track_directions: HashMap<(usize, usize), bool>,
    /// Set of junction node indices (as usize)
    pub junctions: std::collections::HashSet<usize>,
    pub station_margin_secs: i64,
    pub minimum_separation_secs: i64,
    pub ignore_same_direction_platform_conflicts: bool,
    /// Least time between same-direction trains entering or leaving one
    /// track of an edge without blocks.
    #[serde(default)]
    pub minimum_headway_secs: i64,
    /// Least time between conflicting movements through a flat junction.
    #[serde(default)]
    pub junction_clearance_secs: i64,
    /// Detection stops after this many conflicts.
    #[serde(default)]
    pub max_conflicts: usize,
    /// Junction node indices (as usize) whose routes cross no opposing
    /// track at grade.
    #[serde(default)]
    pub grade_separated_junctions: HashSet<usize>,
    /// Station data by display index.
    #[serde(default)]
    pub stations: HashMap<usize, StationInfo>,
    /// Block boundaries by edge index, for edges with blocks and a length.
    #[serde(default)]
    pub edge_blocks: HashMap<usize, EdgeBlocks>,
    /// Train length in metres by line, for lines with a known length.
    #[serde(default)]
    pub train_lengths_m: HashMap<uuid::Uuid, f64>,
    /// Display indices of junctions next to an edge with two or more
    /// tracks: trains can pass there when one of them arrives over or
    /// departs onto such an edge.
    #[serde(default)]
    pub passing_junctions: HashSet<usize>,
    /// For each junction by display index, the direction of each of its
    /// edges as a unit vector from the junction, in canvas coordinates (y
    /// grows downward, north is up): the direction the track leaves the
    /// junction in when every edge there has a bearing, else towards the
    /// node at the edge's other end, listing only junctions and neighbours
    /// with positions.
    #[serde(default)]
    pub junction_branches: HashMap<usize, Vec<JunctionBranch>>,
    /// The side trains keep to on double track.
    #[serde(default)]
    pub handedness: TrackHandedness,
    /// Whether stops at platforms shorter than the train are reported.
    /// Meets are checked against train lengths either way.
    #[serde(default = "default_check_platform_length")]
    pub check_platform_length: bool,
    /// NIMBY path blocks and track segments by line, placed on the lines'
    /// routes.
    #[serde(default)]
    pub path_blocks: HashMap<uuid::Uuid, ResolvedPaths>,
    /// Length in km of each edge with a known length.
    #[serde(default)]
    pub edge_lengths_km: HashMap<usize, f64>,
    /// Shortest wait at a path signal that is reported.
    #[serde(default = "default_minimum_path_wait_secs")]
    pub minimum_path_wait_secs: i64,
}

fn default_minimum_path_wait_secs() -> i64 {
    DEFAULT_MINIMUM_PATH_WAIT_S
}

fn default_check_platform_length() -> bool {
    true
}

impl SerializableConflictContext {
    /// Build serializable context from a `RailwayGraph`, with the default
    /// headway, junction clearance and conflict cap, and no train lengths.
    #[must_use]
    pub fn from_graph(
        graph: &RailwayGraph,
        station_indices: HashMap<NodeIndex, usize>,
        station_margin: chrono::Duration,
        minimum_separation: chrono::Duration,
        ignore_same_direction_platform_conflicts: bool,
    ) -> Self {
        use petgraph::visit::{EdgeRef, IntoEdgeReferences};

        // Extract edge information and track directions
        let mut edge_info = HashMap::new();
        let mut track_directions = HashMap::new();
        let mut edge_blocks = HashMap::new();
        let mut edge_lengths_km = HashMap::new();
        for edge in graph.graph.edge_references() {
            let edge_idx = edge.id().index();
            let track_segment = edge.weight();
            if let Some(length_km) = track_segment.distance.filter(|d| d.is_finite() && *d > 0.0) {
                edge_lengths_km.insert(edge_idx, length_km);
            }
            let is_single_bidirectional = track_segment.tracks.len() == 1
                && matches!(track_segment.tracks[0].direction, TrackDirection::Bidirectional);
            edge_info.insert(edge_idx, (is_single_bidirectional, track_segment.tracks.len()));

            // Store direction for each track
            for (track_idx, track) in track_segment.tracks.iter().enumerate() {
                let is_bidirectional = matches!(track.direction, TrackDirection::Bidirectional);
                track_directions.insert((edge_idx, track_idx), is_bidirectional);
            }

            if track_segment.blocks.is_empty() {
                continue;
            }
            let blocks = station_indices
                .get(&edge.source())
                .and_then(|&source| EdgeBlocks::from_segment(track_segment, source));
            if let Some(blocks) = blocks {
                edge_blocks.insert(edge_idx, blocks);
            }
        }

        // Extract junction information
        let junctions = graph.graph.node_indices()
            .filter(|&idx| graph.is_junction(idx))
            .map(petgraph::prelude::NodeIndex::index)
            .collect();
        let grade_separated_junctions = graph.graph.node_indices()
            .filter(|&idx| graph.get_junction(idx).is_some_and(|j| j.grade_separated))
            .map(petgraph::prelude::NodeIndex::index)
            .collect();

        let stations = station_infos(graph, &station_indices);
        let passing_junctions = passing_junctions(graph, &station_indices);
        let junction_branches = junction_branches(graph, &station_indices);

        // Convert station_indices to use usize keys
        let station_indices = station_indices.into_iter()
            .map(|(k, v)| (k.index(), v))
            .collect();

        Self {
            station_indices,
            edge_info,
            track_directions,
            junctions,
            station_margin_secs: station_margin.num_seconds(),
            minimum_separation_secs: minimum_separation.num_seconds(),
            ignore_same_direction_platform_conflicts,
            minimum_headway_secs: DEFAULT_MINIMUM_HEADWAY_S,
            junction_clearance_secs: DEFAULT_JUNCTION_CLEARANCE_S,
            max_conflicts: DEFAULT_MAX_CONFLICTS,
            grade_separated_junctions,
            stations,
            edge_blocks,
            train_lengths_m: HashMap::new(),
            passing_junctions,
            junction_branches,
            handedness: TrackHandedness::default(),
            check_platform_length: default_check_platform_length(),
            path_blocks: HashMap::new(),
            edge_lengths_km,
            minimum_path_wait_secs: DEFAULT_MINIMUM_PATH_WAIT_S,
        }
    }

    /// The context a project's `lines` are checked in: its conflict
    /// settings and the lines' train lengths.
    #[must_use]
    pub fn for_project(
        graph: &RailwayGraph,
        station_indices: HashMap<NodeIndex, usize>,
        settings: &ProjectSettings,
        lines: &[Line],
    ) -> Self {
        let mut context = Self::from_graph(
            graph,
            station_indices,
            settings.station_margin,
            settings.minimum_separation,
            settings.ignore_same_direction_platform_conflicts,
        )
        .with_spacing(settings.minimum_headway, settings.junction_clearance)
        .with_handedness(settings.track_handedness)
        .with_lines(lines)
        .with_path_blocks(graph, lines);
        context.check_platform_length = settings.check_platform_length;
        context.minimum_path_wait_secs = settings.minimum_path_wait.num_seconds();
        context
    }

    /// Trains keep to this side on double track.
    #[must_use]
    pub fn with_handedness(mut self, handedness: TrackHandedness) -> Self {
        self.handedness = handedness;
        self
    }

    /// Use these headway and junction clearance times.
    #[must_use]
    pub fn with_spacing(
        mut self,
        minimum_headway: chrono::Duration,
        junction_clearance: chrono::Duration,
    ) -> Self {
        self.minimum_headway_secs = minimum_headway.num_seconds();
        self.junction_clearance_secs = junction_clearance.num_seconds();
        self
    }

    /// Check train lengths against platforms, from the lines that have one.
    #[must_use]
    pub fn with_lines(mut self, lines: &[Line]) -> Self {
        self.train_lengths_m = lines
            .iter()
            .filter_map(|line| Some((line.id, line.train_length_m?)))
            .filter(|(_, length)| length.is_finite() && *length > 0.0)
            .collect();
        self
    }

    /// Check the lines' NIMBY path blocks, placed on their routes with
    /// their track segments. Segments and blocks that do not resolve on a
    /// route are left out.
    #[must_use]
    pub fn with_path_blocks(mut self, graph: &RailwayGraph, lines: &[Line]) -> Self {
        let mut ids: HashMap<String, usize> = HashMap::new();
        let mut number = |id: &str| {
            let next = ids.len();
            *ids.entry(id.to_string()).or_insert(next)
        };
        self.path_blocks = lines
            .iter()
            .filter(|line| !line.path_blocks.is_empty() || !line.path_segments.is_empty())
            .filter_map(|line| {
                let paths = super::path_block::place_paths(line, graph, &mut number).paths;
                let placed = !paths.blocks.is_empty() || !paths.segments.is_empty();
                placed.then_some((line.id, paths))
            })
            .collect();
        self
    }

    /// Stop detection after `max_conflicts` conflicts.
    #[must_use]
    pub fn with_max_conflicts(mut self, max_conflicts: usize) -> Self {
        self.max_conflicts = max_conflicts;
        self
    }
}

/// Meet and platform data of every station with a display index.
fn station_infos(
    graph: &RailwayGraph,
    station_indices: &HashMap<NodeIndex, usize>,
) -> HashMap<usize, StationInfo> {
    station_indices
        .iter()
        .filter_map(|(node, &position)| {
            let Some(Node::Station(station)) = graph.graph.node_weight(*node) else {
                return None;
            };
            let info = StationInfo {
                passing_loop: station.passing_loop,
                platform_lengths_m: station.platforms.iter().map(|p| p.length_m).collect(),
            };
            Some((position, info))
        })
        .collect()
}

/// The edges at `node`, whichever way they point, with the node at each
/// edge's other end.
fn incident_edges(
    graph: &RailwayGraph,
    node: NodeIndex,
) -> impl Iterator<Item = (usize, NodeIndex)> + '_ {
    use petgraph::visit::EdgeRef;
    use petgraph::Direction::{Incoming, Outgoing};

    let outgoing = graph
        .graph
        .edges_directed(node, Outgoing)
        .map(|e| (e.id().index(), e.target()));
    let incoming = graph
        .graph
        .edges_directed(node, Incoming)
        .map(|e| (e.id().index(), e.source()));
    outgoing.chain(incoming)
}

/// Display indices of the junctions next to an edge with two or more tracks.
fn passing_junctions(
    graph: &RailwayGraph,
    station_indices: &HashMap<NodeIndex, usize>,
) -> HashSet<usize> {
    station_indices
        .iter()
        .filter(|(node, _)| graph.is_junction(**node))
        .filter(|(node, _)| {
            incident_edges(graph, **node).any(|(edge, _)| {
                graph
                    .graph
                    .edge_weight(petgraph::stable_graph::EdgeIndex::new(edge))
                    .is_some_and(|segment| segment.tracks.len() >= 2)
            })
        })
        .map(|(_, &position)| position)
        .collect()
}

/// The direction of each edge at each junction, by display index: from
/// the tracks' bearings at the junction when every edge there has one, else
/// from the straight lines to the neighbours when the junction has a
/// position.
fn junction_branches(
    graph: &RailwayGraph,
    station_indices: &HashMap<NodeIndex, usize>,
) -> HashMap<usize, Vec<JunctionBranch>> {
    station_indices
        .iter()
        .filter(|(node, _)| graph.is_junction(**node))
        .filter_map(|(&node, &position)| {
            let branches = track_branches(graph, node).or_else(|| straight_branches(graph, node))?;
            Some((position, branches))
        })
        .collect()
}

/// A compass bearing as a unit vector in canvas coordinates, where north is
/// up (y grows downward).
fn bearing_direction(bearing_deg: f64) -> (f64, f64) {
    let radians = bearing_deg.to_radians();
    (radians.sin(), -radians.cos())
}

/// The edges at `node` in the direction their tracks leave it, when every
/// edge there has a bearing at `node`.
fn track_branches(graph: &RailwayGraph, node: NodeIndex) -> Option<Vec<JunctionBranch>> {
    let branches = incident_edges(graph, node)
        .map(|(edge, _)| {
            let edge_index = petgraph::stable_graph::EdgeIndex::new(edge);
            let (source, _) = graph.graph.edge_endpoints(edge_index)?;
            let segment = graph.graph.edge_weight(edge_index)?;
            let bearing = if source == node {
                segment.source_bearing_deg
            } else {
                segment.target_bearing_deg
            };
            bearing
                .filter(|bearing| bearing.is_finite())
                .map(|bearing| (edge, bearing_direction(bearing)))
        })
        .collect::<Option<Vec<JunctionBranch>>>()?;
    (!branches.is_empty()).then_some(branches)
}

/// The edges at `node` in the direction of the straight lines to their
/// other ends, for the neighbours with a position, when `node` has one.
fn straight_branches(graph: &RailwayGraph, node: NodeIndex) -> Option<Vec<JunctionBranch>> {
    let at = graph.get_station_position(node)?;
    let branches = incident_edges(graph, node)
        .filter_map(|(edge, other)| {
            let to = graph.get_station_position(other)?;
            let (dx, dy) = (to.0 - at.0, to.1 - at.1);
            let length = dx.hypot(dy);
            (length > 0.0).then(|| (edge, (dx / length, dy / length)))
        })
        .collect();
    Some(branches)
}

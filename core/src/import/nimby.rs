//! NIMBY Rails JSON import module
//!
//! Parses NIMBY Rails export files and imports lines into the railway graph.

use chrono::Duration;
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

use crate::auto_layout;
use crate::constants::BASE_MIDNIGHT;
use crate::export::nimby::{route_timings, seconds_from_midnight};
use crate::models::{
    AlternativePlatforms, ExternalBaseline, ExternalRunGroup, ExternalRunRef, Line, Node,
    ProjectSettings, RailwayGraph, RouteSegment, Routes, ScheduleMode, StationNode, Stations,
    TrackHandedness, Tracks,
};

/// The shortest gap between departures an auto schedule repeats at.
const MIN_HEADWAY_S: i64 = 300;
/// Smallest change, in seconds, that counts a stop's wait as edited since
/// the import.
const WAIT_TOLERANCE_S: f64 = 0.5;
/// Run time of a leg whose NIMBY times don't make sense.
const FALLBACK_LEG_S: i64 = 60;
pub(crate) const MILLIS_PER_SECOND: i64 = 1000;

/// Raw NIMBY Rails station from JSON
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbyStation {
    pub id: String,
    pub name: String,
    pub lonlat: (f64, f64),
}

/// Track area within a stop (contains platform info)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbyTrackArea {
    pub platform_name: String,
}

/// Raw NIMBY Rails stop within a line
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbyStop {
    pub idx: usize,
    pub leg_distance: f64,
    pub station_id: String,
    pub arrival: i64,
    pub departure: i64,
    #[serde(default)]
    pub areas: Vec<Vec<NimbyTrackArea>>,
}

/// Raw NIMBY Rails line from JSON
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbyLine {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub code: String,
    pub color: String,
    pub stops: Vec<NimbyStop>,
}

/// A single run (trip) within a shift
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbyRun {
    pub line_id: String,
    pub enter_stop_idx: usize,
    pub exit_stop_idx: usize,
    /// Alternating arrival/departure times in seconds: [arr0, dep0, arr1, dep1, ...]
    pub arrival_departure: Vec<i64>,
}

/// A shift containing multiple runs (operated by one train)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbyShift {
    pub id: String,
    pub name: String,
    pub runs: Vec<NimbyRun>,
}

/// A schedule containing shifts
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbySchedule {
    pub id: String,
    pub name: String,
    pub shifts: Vec<NimbyShift>,
    /// Timezone offset in seconds applied to all run times in this schedule.
    /// NIMBY run times are stored as week-relative UTC seconds; adding this offset
    /// yields in-game local time.
    #[serde(default)]
    pub tz_delta_s: i64,
}

/// Tagged enum for parsing any NIMBY JSON record
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "class")]
pub enum NimbyRecord {
    ExportMeta {
        company_name: String,
        #[serde(default)]
        model_version: u32,
        /// Game clock at export time; a sidecar names the export it was
        /// read alongside by this value.
        #[serde(default)]
        clock_epoch_s: Option<i64>,
    },
    Station {
        id: String,
        name: String,
        lonlat: (f64, f64),
    },
    Line {
        id: String,
        name: String,
        #[serde(default)]
        code: String,
        color: String,
        stops: Vec<NimbyStop>,
    },
    Schedule {
        id: String,
        name: String,
        shifts: Vec<NimbyShift>,
        #[serde(default)]
        tz_delta_s: i64,
    },
    #[serde(other)]
    Other,
}

/// Parsed and categorized import data
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct NimbyImportData {
    pub company_name: String,
    pub stations: HashMap<String, NimbyStation>,
    pub lines: Vec<NimbyLine>,
    pub schedules: Vec<NimbySchedule>,
    /// `ExportMeta.clock_epoch_s` of the export.
    #[serde(default)]
    pub clock_epoch_s: Option<i64>,
}

/// Summary of a line for display in the UI
#[derive(Debug, Clone)]
pub struct NimbyLineSummary {
    pub id: String,
    pub name: String,
    pub code: String,
    pub color: String,
    pub text_color: &'static str,
    pub stop_count: usize,
    pub station_count: usize,
}

/// Calculate readable text color (white or black) based on background luminance
fn calculate_text_color(hex_color: &str) -> &'static str {
    let trimmed = hex_color.trim_start_matches('#');
    if trimmed.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&trimmed[0..2], 16),
            u8::from_str_radix(&trimmed[2..4], 16),
            u8::from_str_radix(&trimmed[4..6], 16),
        ) {
            #[allow(clippy::cast_precision_loss)]
            let luminance = 0.2126 * f64::from(r) / 255.0
                + 0.7152 * f64::from(g) / 255.0
                + 0.0722 * f64::from(b) / 255.0;
            return if luminance < 0.5 { "#fff" } else { "#000" };
        }
    }
    "#fff"
}

impl NimbyImportData {
    /// Get a summary of available lines for the UI
    /// Excludes lines with fewer than 2 stops and lines starting with "D-" (deadhead runs)
    #[must_use]
    pub fn get_line_summaries(&self) -> Vec<NimbyLineSummary> {
        self.lines
            .iter()
            .filter(|line| line.stops.len() >= 2)
            .filter(|line| !line.code.starts_with("D-"))
            .map(|line| {
                let station_count = line
                    .stops
                    .iter()
                    .filter(|s| s.station_id != "0x0" && !is_depot(self, &s.station_id))
                    .count();
                let color = parse_nimby_color(&line.color);
                let text_color = calculate_text_color(&color);
                NimbyLineSummary {
                    id: line.id.clone(),
                    name: line.name.clone(),
                    code: line.code.clone(),
                    color,
                    text_color,
                    stop_count: line.stops.len(),
                    station_count,
                }
            })
            .collect()
    }
}

/// Parse NIMBY Rails JSON content into structured data
///
/// # Errors
/// Returns an error if JSON parsing fails
pub fn parse_nimby_json(content: &str) -> Result<NimbyImportData, String> {
    let records: Vec<NimbyRecord> =
        serde_json::from_str(content).map_err(|e| format!("JSON parse error: {e}"))?;

    let mut data = NimbyImportData::default();

    for record in records {
        match record {
            NimbyRecord::ExportMeta {
                company_name,
                clock_epoch_s,
                ..
            } => {
                data.company_name = company_name;
                data.clock_epoch_s = clock_epoch_s;
            }
            NimbyRecord::Station { id, name, lonlat } => {
                data.stations
                    .insert(id.clone(), NimbyStation { id, name, lonlat });
            }
            NimbyRecord::Line {
                id,
                name,
                code,
                color,
                stops,
            } => {
                data.lines.push(NimbyLine {
                    id,
                    name,
                    code,
                    color,
                    stops,
                });
            }
            NimbyRecord::Schedule {
                id,
                name,
                shifts,
                tz_delta_s,
            } => {
                data.schedules.push(NimbySchedule {
                    id,
                    name,
                    shifts,
                    tz_delta_s,
                });
            }
            NimbyRecord::Other => {}
        }
    }

    Ok(data)
}

/// Convert NIMBY color format (0xAABBGGRR) to CSS hex (#RRGGBB)
#[must_use]
pub fn parse_nimby_color(color: &str) -> String {
    // Format: "0xAABBGGRR" - need to swap BB and RR to get #RRGGBB
    if let Some(hex) = color.strip_prefix("0x") {
        if hex.len() >= 8 {
            let bb = &hex[2..4];
            let gg = &hex[4..6];
            let rr = &hex[6..8];
            return format!("#{rr}{gg}{bb}");
        }
    }
    "#808080".to_string()
}

/// Configuration for NIMBY Rails import
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NimbyImportConfig {
    /// Create new stations/tracks vs use existing infrastructure
    pub create_infrastructure: bool,
    /// IDs of lines to import. `None` imports all lines; `Some(ids)` imports
    /// only the listed lines (an empty list imports nothing).
    pub selected_line_ids: Option<Vec<String>>,
    /// Track handedness setting
    pub handedness: TrackHandedness,
    /// Station spacing in pixels (from `ProjectSettings`)
    pub station_spacing: f64,
    /// Update existing lines instead of creating new ones (match by line code)
    pub update_existing: bool,
}

impl Default for NimbyImportConfig {
    fn default() -> Self {
        Self {
            create_infrastructure: true,
            // Import nothing until lines are selected; `None` must be set
            // explicitly to import every line.
            selected_line_ids: Some(Vec::new()),
            handedness: TrackHandedness::RightHand,
            station_spacing: 2.0 * GRID_SIZE, // default 2 grid squares
            update_existing: false,
        }
    }
}

/// Build a map of how many NIMBY lines use each edge in the graph.
/// This is used to determine the "heaviest" path for spine layout.
fn build_edge_usage_map(
    data: &NimbyImportData,
    station_id_to_node: &HashMap<String, NodeIndex>,
    graph: &RailwayGraph,
) -> HashMap<EdgeIndex, usize> {
    let mut edge_usage: HashMap<EdgeIndex, usize> = HashMap::new();

    // Count edge usage for ALL lines (not just selected) to get accurate spine
    for nimby_line in &data.lines {
        // Skip very short lines and deadhead runs
        if nimby_line.stops.len() < 2 || nimby_line.code.starts_with("D-") {
            continue;
        }

        // Get valid stops (non-null station IDs that exist in graph, excluding depots)
        let valid_stops: Vec<_> = nimby_line
            .stops
            .iter()
            .filter(|s| s.station_id != "0x0" && !is_depot(data, &s.station_id))
            .filter_map(|s| station_id_to_node.get(&s.station_id).copied())
            .collect();

        // Count edges between consecutive stops
        for window in valid_stops.windows(2) {
            let from = window[0];
            let to = window[1];

            // Find edge between these nodes
            if let Some(edge) = graph
                .graph
                .find_edge(from, to)
                .or_else(|| graph.graph.find_edge(to, from))
            {
                *edge_usage.entry(edge).or_insert(0) += 1;
            }
        }
    }

    edge_usage
}

/// Import NIMBY Rails lines into the railway graph
///
/// Uses a two-phase approach:
/// 1. Analyze all lines to find densest paths between station pairs
/// 2. Create infrastructure based on densest paths (so express lines route through local stops)
/// 3. Create routes for each line using pathfinding
///
/// # Arguments
/// * `data` - Parsed NIMBY import data
/// * `config` - Import configuration
/// * `graph` - Railway graph to modify
/// * `existing_line_count` - Number of existing lines (for color offset)
/// * `existing_lines` - Existing lines to update (when `config.update_existing` is true)
///
/// # Returns
/// Vector of created Line objects (empty if updating existing lines)
///
/// # Errors
/// Returns an error if import fails (e.g., station not found in pathfinding mode)
pub fn import_nimby_lines(
    data: &NimbyImportData,
    config: &NimbyImportConfig,
    graph: &mut RailwayGraph,
    existing_line_count: usize,
    mut existing_lines: Option<&mut Vec<Line>>,
) -> Result<Vec<Line>, String> {
    // Filter lines to import (exclude short lines and deadhead runs).
    // `None` imports all lines; `Some(ids)` imports only the listed ids.
    let lines_to_import: Vec<&NimbyLine> = match &config.selected_line_ids {
        None => data.lines.iter().collect(),
        Some(ids) => data.lines.iter().filter(|l| ids.contains(&l.id)).collect(),
    };

    let valid_lines: Vec<&NimbyLine> = lines_to_import
        .into_iter()
        .filter(|line| line.stops.len() >= 2)
        .filter(|line| !line.code.starts_with("D-"))
        .collect();

    if config.create_infrastructure {
        // Collect nodes that already have positions (to preserve them during layout)
        let pinned_nodes: std::collections::HashSet<NodeIndex> = graph
            .graph
            .node_indices()
            .filter(|&idx| {
                graph
                    .graph
                    .node_weight(idx)
                    .and_then(|n| n.as_station())
                    .and_then(|s| s.position)
                    .is_some_and(|(x, y)| x != 0.0 || y != 0.0)
            })
            .collect();

        // Phase 1: Analyze all lines to build segment map
        let segment_map = build_segment_map(&valid_lines, data);
        log::info!("NIMBY import: analyzed {} segment pairs", segment_map.len());

        // Phase 2: Create all stations first (excluding depots)
        let mut station_id_to_node: HashMap<String, NodeIndex> = HashMap::new();
        for nimby_line in &valid_lines {
            for stop in &nimby_line.stops {
                if stop.station_id != "0x0"
                    && !is_depot(data, &stop.station_id)
                    && !station_id_to_node.contains_key(&stop.station_id)
                {
                    let node = find_or_create_station(
                        graph,
                        &stop.station_id,
                        data,
                        true,
                        None, // No connection context during initial station creation
                    )?;
                    station_id_to_node.insert(stop.station_id.clone(), node);
                }
            }
        }
        log::info!(
            "NIMBY import: created {} stations",
            station_id_to_node.len()
        );

        let earlier_edges: std::collections::HashSet<EdgeIndex> =
            graph.graph.edge_indices().collect();

        // Phase 3: Create infrastructure using densest paths
        // Process each unique consecutive station pair across all lines
        create_infrastructure_from_segments(
            graph,
            &segment_map,
            &station_id_to_node,
            config.handedness,
        );

        // Phase 3b: Create edges for consecutive station pairs, using segment map
        // to skip express-only segments that have local alternatives with matching distance
        let consecutive_count = create_consecutive_edges(
            graph,
            &valid_lines,
            &station_id_to_node,
            &segment_map,
            config.handedness,
            data,
        );
        if consecutive_count > 0 {
            log::info!("NIMBY import: created {consecutive_count} additional consecutive edges");
        }

        // Phase 4: Detect and create passing loops using segment map
        let passing_loop_count = create_passing_loops_from_segment_map(
            graph,
            &segment_map,
            &station_id_to_node,
            config.handedness,
        );
        if passing_loop_count > 0 {
            log::info!("NIMBY import: created {passing_loop_count} passing loops");
        }

        orient_single_section_routes(
            graph,
            &valid_lines,
            &station_id_to_node,
            data,
            &earlier_edges,
        );

        // Lay out only the new nodes (preserve existing positions), from the
        // stations' coordinates when they have them
        let settings = ProjectSettings {
            default_node_distance_grid_squares: config.station_spacing / GRID_SIZE,
            ..Default::default()
        };
        let outcome =
            auto_layout::apply_geographic_layout_with_pinned(graph, &settings, &pinned_nodes);
        if outcome == auto_layout::GeographicOutcome::TooFewCoordinates {
            // Build edge usage map for spine detection (uses ALL lines, not just selected)
            let edge_usage = build_edge_usage_map(data, &station_id_to_node, graph);
            log::info!(
                "NIMBY import: built edge usage map with {} edges",
                edge_usage.len()
            );

            auto_layout::apply_layout_with_edge_weights(
                graph,
                1000.0,
                &settings,
                None,
                &pinned_nodes,
                &edge_usage,
            );
        }

        // Infrastructure mode: return empty vec (no Line objects created)
        return Ok(Vec::new());
    }

    // Schedules mode: Create routes for each selected line using pathfinding
    let mut new_lines = Vec::new();
    let mut edge_map: HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>> = HashMap::new();

    for (idx, nimby_line) in valid_lines.iter().enumerate() {
        let nimby_code = if nimby_line.code.is_empty() {
            &nimby_line.name
        } else {
            &nimby_line.code
        };

        // If update mode is enabled, try to find and update an existing line
        if config.update_existing {
            if let Some(ref mut lines) = existing_lines.as_deref_mut() {
                if let Some(existing_line) = lines.iter_mut().find(|l| l.code == *nimby_code) {
                    log::info!("Updating existing line: {nimby_code}");
                    update_existing_line(
                        existing_line,
                        nimby_line,
                        data,
                        config,
                        graph,
                        &mut edge_map,
                    )?;
                    continue;
                }
            }
        }

        // An update adds no line the game runs nowhere.
        if config.update_existing && !has_runs(data, &nimby_line.id) {
            log::info!("Skipping new line without runs: {nimby_code}");
            continue;
        }

        // Create new line if not updating or no match found
        let line = import_single_line(
            nimby_line,
            data,
            config,
            graph,
            &mut edge_map,
            existing_line_count + idx,
        )?;

        if let Some(l) = line {
            new_lines.push(l);
        }
    }

    Ok(new_lines)
}

/// Whether any schedule of the export runs the NIMBY line `line_id`.
fn has_runs(data: &NimbyImportData, line_id: &str) -> bool {
    data.schedules
        .iter()
        .flat_map(|schedule| &schedule.shifts)
        .flat_map(|shift| &shift.runs)
        .any(|run| run.line_id == line_id)
}

/// Create infrastructure (tracks) based on the densest paths found in segment analysis
fn create_infrastructure_from_segments(
    graph: &mut RailwayGraph,
    segment_map: &SegmentMap,
    station_id_to_node: &HashMap<String, NodeIndex>,
    handedness: TrackHandedness,
) {
    // Track which edges we've already created to avoid duplicates
    let mut created_edges: std::collections::HashSet<(NodeIndex, NodeIndex)> =
        std::collections::HashSet::new();

    // For each segment in the map, create edges for the densest path's consecutive pairs
    for ((from_id, to_id), paths) in segment_map {
        // Get the densest path (most intermediate stations)
        let Some(densest) = paths.iter().max_by_key(|p| p.intermediates.len()) else {
            continue;
        };

        // Skip pairs with no intermediates - these are express-only pairs that should
        // use infrastructure from consecutive pairs created by create_consecutive_edges
        if densest.intermediates.is_empty() {
            continue;
        }

        // Build the full station sequence: from -> intermediates -> to
        let mut station_sequence = vec![from_id.as_str()];
        for intermediate in &densest.intermediates {
            station_sequence.push(intermediate.as_str());
        }
        station_sequence.push(to_id.as_str());

        // Create edges for consecutive pairs in this sequence
        for i in 0..(station_sequence.len() - 1) {
            let seg_from = station_sequence[i];
            let seg_to = station_sequence[i + 1];

            let Some(&from_node) = station_id_to_node.get(seg_from) else {
                continue;
            };
            let Some(&to_node) = station_id_to_node.get(seg_to) else {
                continue;
            };

            // Skip if edge already exists (in either direction, or through passing loops)
            if created_edges.contains(&(from_node, to_node))
                || created_edges.contains(&(to_node, from_node))
                || connection_exists(graph, from_node, to_node)
            {
                continue;
            }

            // Check if THIS specific consecutive pair has a denser path in the segment map
            // This prevents creating express-skip edges when a denser local path exists
            let pair_key = (seg_from.to_string(), seg_to.to_string());
            let reverse_pair_key = (seg_to.to_string(), seg_from.to_string());
            // Check both key directions (lines may be stored in either direction)
            let pair_has_denser_path = segment_map
                .get(&pair_key)
                .into_iter()
                .chain(segment_map.get(&reverse_pair_key))
                .flatten()
                .any(|p| !p.intermediates.is_empty());

            if pair_has_denser_path {
                // Skip - this pair has its own denser path that will be processed separately
                continue;
            }

            // Look up distance from segment_map for this consecutive pair
            let pair_key = (seg_from.to_string(), seg_to.to_string());
            let reverse_key = (seg_to.to_string(), seg_from.to_string());
            let distance = segment_map
                .get(&pair_key)
                .or_else(|| segment_map.get(&reverse_key))
                .and_then(|paths| paths.first())
                .map(|p| p.total_distance / METERS_PER_KM);

            // Create the edge
            let tracks = super::shared::create_tracks_with_count(1, handedness);
            graph.add_track(from_node, to_node, tracks, distance);
            created_edges.insert((from_node, to_node));
        }
    }

    log::info!(
        "NIMBY import: created {} track segments",
        created_edges.len()
    );
}

/// Create edges for consecutive station pairs, using the segment map to determine
/// whether a pair should get a direct edge or route through intermediates.
fn create_consecutive_edges(
    graph: &mut RailwayGraph,
    lines: &[&NimbyLine],
    station_id_to_node: &HashMap<String, NodeIndex>,
    segment_map: &SegmentMap,
    handedness: TrackHandedness,
    data: &NimbyImportData,
) -> usize {
    let mut created_edges: std::collections::HashSet<(NodeIndex, NodeIndex)> =
        std::collections::HashSet::new();

    for line in lines {
        // Get actual stations with their original indices (needed for distance calculation)
        // Exclude waypoints and depots
        let stations: Vec<(usize, &NimbyStop)> = line
            .stops
            .iter()
            .enumerate()
            .filter(|(_, s)| s.station_id != "0x0" && !is_depot(data, &s.station_id))
            .collect();

        // Create edges for consecutive station pairs
        for window in stations.windows(2) {
            let (from_idx, from_stop) = &window[0];
            let (to_idx, to_stop) = &window[1];
            let from_id = &from_stop.station_id;
            let to_id = &to_stop.station_id;

            // Calculate total distance including any waypoints between stations
            let total_distance: f64 = line.stops[*from_idx + 1..=*to_idx]
                .iter()
                .map(|s| s.leg_distance)
                .sum();

            let Some(&from_node) = station_id_to_node.get(from_id) else {
                continue;
            };
            let Some(&to_node) = station_id_to_node.get(to_id) else {
                continue;
            };

            // Two stops in a row at one station are no track
            if from_node == to_node {
                continue;
            }

            // Skip if edge already exists (either direction, or through passing loops)
            if created_edges.contains(&(from_node, to_node))
                || created_edges.contains(&(to_node, from_node))
                || connection_exists(graph, from_node, to_node)
            {
                continue;
            }

            // Check segment map - skip if there's an intermediate path with matching distance
            // This ensures express trains route through local infrastructure when distances match
            // BUT: Skip this check for terminal stations (leg_distance=0 at turnarounds)
            // These MUST have edges created regardless of segment map analysis
            //
            // IMPORTANT: Only skip if the intermediate path is SHORTER or EQUAL to the direct path.
            // If the direct path is noticeably shorter, it indicates a dedicated high-speed track
            // (straighter route) that should get its own edge.
            if total_distance > 0.0 {
                let key = (from_id.clone(), to_id.clone());
                let reverse_key = (to_id.clone(), from_id.clone());

                // Check both key directions (lines may be stored in either direction)
                let all_paths: Vec<&SegmentPath> = segment_map
                    .get(&key)
                    .into_iter()
                    .chain(segment_map.get(&reverse_key))
                    .flatten()
                    .collect();

                // If a direct (consecutive) path exists at matching distance, any intermediate
                // path at that distance is from the same corridor, not a different local route
                let has_direct_at_distance = all_paths.iter().any(|p| {
                    p.intermediates.is_empty() && distances_match(p.total_distance, total_distance)
                });

                let has_matching_intermediate_path = !has_direct_at_distance
                    && all_paths
                        .iter()
                        .any(|p| is_same_track_path(p, total_distance));

                if has_matching_intermediate_path {
                    continue;
                }
            }

            let tracks = super::shared::create_tracks_with_count(1, handedness);
            let distance = if total_distance > 0.0 {
                Some(total_distance / METERS_PER_KM)
            } else {
                None
            };
            graph.add_track(from_node, to_node, tracks, distance);
            created_edges.insert((from_node, to_node));
        }
    }

    created_edges.len()
}

/// Store each new track that a line's whole forward route runs over, from
/// its first station to its second and last, in the line's direction. A
/// route of one section runs its track source to target, so a track stored
/// the other way would start both routes at the far end. The first line
/// to claim a track decides; tracks from before this import, or with
/// one-way tracks, keep their direction.
fn orient_single_section_routes(
    graph: &mut RailwayGraph,
    lines: &[&NimbyLine],
    station_id_to_node: &HashMap<String, NodeIndex>,
    data: &NimbyImportData,
    earlier_edges: &std::collections::HashSet<EdgeIndex>,
) {
    let mut claimed: std::collections::HashSet<(NodeIndex, NodeIndex)> =
        std::collections::HashSet::new();
    for line in lines {
        let line_stops = LineStops::new(&line.stops, data);
        let [first, second] = line_stops.forward() else {
            continue;
        };
        let node = |stop: usize| {
            station_id_to_node
                .get(&line.stops[stop].station_id)
                .copied()
        };
        let (Some(from), Some(to)) = (node(first.last), node(second.first)) else {
            continue;
        };
        if !claimed.insert((from.min(to), from.max(to))) {
            continue;
        }
        let Some(edge) = graph.graph.find_edge(to, from) else {
            continue;
        };
        let alone = graph.find_path_between_nodes(from, to) == Some(vec![edge]);
        if alone && !earlier_edges.contains(&edge) && graph.graph.find_edge(from, to).is_none() {
            reverse_track(graph, edge, from, to);
        }
    }
}

/// Store `edge` from `from` to `to` instead, when every track on it runs
/// both ways.
fn reverse_track(graph: &mut RailwayGraph, edge: EdgeIndex, from: NodeIndex, to: NodeIndex) {
    let Some(segment) = graph.graph.edge_weight(edge) else {
        return;
    };
    let both_ways = segment
        .tracks
        .iter()
        .all(|track| track.direction == crate::models::TrackDirection::Bidirectional);
    if !both_ways {
        return;
    }
    let (tracks, distance) = (segment.tracks.clone(), segment.distance);
    graph.graph.remove_edge(edge);
    graph.add_track(from, to, tracks, distance);
}

/// A passing loop candidate with its distance ratio normalized to canonical station ordering
struct NormalizedCandidate<'a> {
    candidate: &'a PassingLoopCandidate,
    /// Distance ratio normalized to canonical ordering (from first to second station alphabetically)
    normalized_ratio: f64,
}

/// Detect passing loops from segment map and create them in the graph.
///
/// A passing loop is detected when a segment A→B has waypoints at positions
/// that match (within tolerance) the normalized waypoint positions of segment B→A.
///
/// Returns the number of passing loops created.
#[allow(clippy::too_many_lines)]
fn create_passing_loops_from_segment_map(
    graph: &mut RailwayGraph,
    segment_map: &SegmentMap,
    station_id_to_node: &HashMap<String, NodeIndex>,
    handedness: TrackHandedness,
) -> usize {
    // Find passing loop candidates by comparing A→B with B→A segments
    let mut candidates: Vec<PassingLoopCandidate> = Vec::new();
    let mut processed: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();

    for ((from_id, to_id), forward_paths) in segment_map {
        // Skip if already processed this pair
        if processed.contains(&(from_id.clone(), to_id.clone()))
            || processed.contains(&(to_id.clone(), from_id.clone()))
        {
            continue;
        }

        // Look for reverse segment B→A
        let reverse_key = (to_id.clone(), from_id.clone());
        let Some(reverse_paths) = segment_map.get(&reverse_key) else {
            continue;
        };

        processed.insert((from_id.clone(), to_id.clone()));
        processed.insert((to_id.clone(), from_id.clone()));

        // Get the path with waypoints (consecutive pairs have waypoint data)
        let forward_path = forward_paths
            .iter()
            .find(|p| !p.waypoint_distances.is_empty());
        let reverse_path = reverse_paths
            .iter()
            .find(|p| !p.waypoint_distances.is_empty());

        let (Some(fwd), Some(rev)) = (forward_path, reverse_path) else {
            continue;
        };

        // Check distances match (same physical track)
        if !distances_match(fwd.total_distance, rev.total_distance) {
            continue;
        }

        let segment_distance = fwd.total_distance;

        // Filter waypoints that are too close to either station (likely station throat routing)
        let valid_fwd_waypoints: Vec<f64> = fwd
            .waypoint_distances
            .iter()
            .filter(|&&d| {
                d >= MIN_PASSING_LOOP_DISTANCE_FROM_STATION
                    && (fwd.total_distance - d) >= MIN_PASSING_LOOP_DISTANCE_FROM_STATION
            })
            .copied()
            .collect();

        let valid_rev_waypoints: Vec<f64> = rev
            .waypoint_distances
            .iter()
            .filter(|&&d| {
                d >= MIN_PASSING_LOOP_DISTANCE_FROM_STATION
                    && (rev.total_distance - d) >= MIN_PASSING_LOOP_DISTANCE_FROM_STATION
            })
            .copied()
            .collect();

        // Normalize reverse waypoint positions (B→A becomes distance from A)
        let normalized_reverse: Vec<f64> = valid_rev_waypoints
            .iter()
            .map(|&d| rev.total_distance - d)
            .collect();

        // Match forward waypoints with normalized reverse waypoints
        // Use a generous tolerance (700m) since waypoint positions can vary
        for &fwd_dist in &valid_fwd_waypoints {
            for &rev_normalized in &normalized_reverse {
                let diff = (fwd_dist - rev_normalized).abs();
                if diff < PASSING_LOOP_WAYPOINT_TOLERANCE {
                    let distance_ratio = fwd_dist / segment_distance;
                    candidates.push(PassingLoopCandidate {
                        between_stations: (from_id.clone(), to_id.clone()),
                        distance_ratio,
                        segment_distance,
                    });
                    break; // One match per forward waypoint
                }
            }
        }
    }

    if candidates.is_empty() {
        return 0;
    }

    // Deduplicate: same segment + similar normalized distance ratio = same passing loop
    let mut unique_loops: BTreeMap<(String, String, i32), PassingLoopCandidate> = BTreeMap::new();

    for candidate in candidates {
        // Use canonical ordering so A→B and B→A deduplicate to the same key
        let (a, b) = &candidate.between_stations;
        let (canonical_pair, needs_flip) = if a < b {
            ((a.clone(), b.clone()), false)
        } else {
            ((b.clone(), a.clone()), true)
        };
        // Normalize the ratio to canonical ordering for deduplication
        let normalized_ratio = if needs_flip {
            1.0 - candidate.distance_ratio
        } else {
            candidate.distance_ratio
        };
        #[allow(clippy::cast_possible_truncation)]
        let quantized_ratio = (normalized_ratio * 20.0).round() as i32;
        let key = (canonical_pair.0, canonical_pair.1, quantized_ratio);
        unique_loops.entry(key).or_insert(candidate);
    }

    log::info!(
        "Passing loop detection: found {} unique candidates",
        unique_loops.len()
    );

    // Group loops by segment (canonical station pair) with normalized distance ratios
    let mut loops_by_segment: BTreeMap<(String, String), Vec<NormalizedCandidate>> =
        BTreeMap::new();
    for candidate in unique_loops.values() {
        let (a, b) = &candidate.between_stations;
        let (canonical, needs_flip) = if a < b {
            ((a.clone(), b.clone()), false)
        } else {
            ((b.clone(), a.clone()), true)
        };
        // If the candidate was stored as B→A but canonical is A→B, flip the ratio
        let normalized_ratio = if needs_flip {
            1.0 - candidate.distance_ratio
        } else {
            candidate.distance_ratio
        };
        loops_by_segment
            .entry(canonical)
            .or_default()
            .push(NormalizedCandidate {
                candidate,
                normalized_ratio,
            });
    }

    let mut loop_count = 0;

    // Process each segment's loops together, sorted by normalized distance ratio
    for ((station_a, station_b), mut segment_loops) in loops_by_segment {
        // Sort by normalized distance ratio so we process loops in order along the segment
        segment_loops.sort_by(|a, b| {
            a.normalized_ratio
                .partial_cmp(&b.normalized_ratio)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Get node indices for both stations
        let (Some(&from_node), Some(&to_node)) = (
            station_id_to_node.get(&station_a),
            station_id_to_node.get(&station_b),
        ) else {
            continue;
        };

        // Check for existing passing loops and filter out candidates that already exist
        let existing_loops = find_existing_passing_loops(graph, from_node, to_node);
        if !existing_loops.is_empty() {
            // Filter out candidates that match existing loops (within tolerance)
            segment_loops.retain(|candidate| {
                !existing_loops.iter().any(|(_, existing_ratio)| {
                    (candidate.normalized_ratio - existing_ratio).abs() < 0.05
                })
            });

            // If all candidates already exist, skip this segment
            if segment_loops.is_empty() {
                continue;
            }

            // There are new candidates to add, but we can't easily insert into existing chain
            // For now, log a warning and skip - this handles the common case of duplicate imports
            log::info!(
                "Warning: Cannot add new passing loops to segment with existing loops: {station_a} -> {station_b}"
            );
            continue;
        }

        // Find the existing edge between these stations
        let edge_to_split = graph
            .graph
            .find_edge(from_node, to_node)
            .or_else(|| graph.graph.find_edge(to_node, from_node));

        let Some(edge_idx) = edge_to_split else {
            continue;
        };

        // Get total segment distance from edge (already in km) or first candidate (in meters, convert to km)
        let edge_weight = graph.graph.edge_weight(edge_idx).cloned();
        let total_distance_km = edge_weight
            .as_ref()
            .and_then(|w| w.distance)
            .unwrap_or_else(|| segment_loops[0].candidate.segment_distance / METERS_PER_KM);

        // Check if edge direction matches our canonical from→to ordering
        let edge_endpoints = graph.graph.edge_endpoints(edge_idx);
        let edge_goes_from_to = edge_endpoints == Some((from_node, to_node));

        // Remove the original edge
        graph.graph.remove_edge(edge_idx);

        // Determine chain direction based on original edge direction
        // If edge was A→B, keep ratios as-is (from A)
        // If edge was B→A, flip ratios (measure from B instead) and reverse order
        let (chain_start, chain_end, flip_ratios) = if edge_goes_from_to {
            (from_node, to_node, false)
        } else {
            (to_node, from_node, true)
        };

        // If we need to flip, reverse the iteration order so loops are created in the right sequence
        // For edge A→B with ratios [0.3, 0.6]: A → Loop@0.3 → Loop@0.6 → B
        // For edge B→A with ratios [0.3, 0.6]: B → Loop@(1-0.6) → Loop@(1-0.3) → A
        //   which means iterate in reverse: [0.6, 0.3] → flip to [0.4, 0.7]
        let loop_iter: Box<dyn Iterator<Item = &NormalizedCandidate>> = if flip_ratios {
            Box::new(segment_loops.iter().rev())
        } else {
            Box::new(segment_loops.iter())
        };

        // Create all loops and edges for this segment (all distances in km)
        let mut prev_node = chain_start;
        let mut prev_distance_km = 0.0;

        for norm_candidate in loop_iter {
            // If we're going in the opposite direction, flip the ratio
            let effective_ratio = if flip_ratios {
                1.0 - norm_candidate.normalized_ratio
            } else {
                norm_candidate.normalized_ratio
            };
            let loop_distance_km = total_distance_km * effective_ratio;

            // Create the passing loop station
            let loop_station = StationNode {
                name: "Passing Loop".to_string(),
                external_id: None,
                lonlat: None,
                position: None,
                passing_loop: true,
                platforms: vec![
                    crate::models::Platform {
                        name: "1".to_string(),
                        length_m: None,
                        arrive_from: Vec::new(),
                    },
                    crate::models::Platform {
                        name: "2".to_string(),
                        length_m: None,
                        arrive_from: Vec::new(),
                    },
                ],
                label_position: None,
            };
            let loop_node = graph.graph.add_node(Node::Station(loop_station));

            // Create edge from previous node to this loop (distances already in km)
            let edge_distance_km = loop_distance_km - prev_distance_km;
            let tracks = super::shared::create_tracks_with_count(1, handedness);
            graph.add_track(prev_node, loop_node, tracks, Some(edge_distance_km));

            prev_node = loop_node;
            prev_distance_km = loop_distance_km;
            loop_count += 1;
        }

        // Create final edge from last loop to destination station (distances already in km)
        let final_distance_km = total_distance_km - prev_distance_km;
        let tracks = super::shared::create_tracks_with_count(1, handedness);
        graph.add_track(prev_node, chain_end, tracks, Some(final_distance_km));
    }

    loop_count
}

/// Import a single line from NIMBY data
#[allow(clippy::too_many_lines)]
fn import_single_line(
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
    config: &NimbyImportConfig,
    graph: &mut RailwayGraph,
    edge_map: &mut HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>>,
    color_seed: usize,
) -> Result<Option<Line>, String> {
    let line_stops = LineStops::new(&nimby_line.stops, data);
    if line_stops.forward().len() < 2 {
        return Ok(None);
    }
    let forward = match build_route(
        nimby_line,
        line_stops.forward(),
        data,
        config,
        graph,
        edge_map,
    ) {
        Ok(route) => route,
        Err(e) => {
            log::warn!("NIMBY import: {e}, skipping");
            return Ok(None);
        }
    };
    if forward.segments.is_empty() {
        return Ok(None);
    }

    let line_color = parse_nimby_color(&nimby_line.color);
    let line_code = if nimby_line.code.is_empty() {
        nimby_line.name.clone()
    } else {
        nimby_line.code.clone()
    };

    let (return_route, return_first_wait, return_start, return_ends) =
        match build_return(nimby_line, &line_stops, data, config, graph, edge_map)? {
            Some(back) => (
                back.segments,
                back.first_wait,
                Some(back.start_stop),
                Some(back.ends),
            ),
            None => (Vec::new(), Duration::zero(), None, None),
        };

    let mut line = Line {
        id: uuid::Uuid::new_v4(),
        name: nimby_line.name.clone(),
        code: line_code,
        color: line_color,
        frequency: Duration::minutes(30),
        thickness: 2.0,
        first_departure: BASE_MIDNIGHT,
        return_first_departure: BASE_MIDNIGHT,
        last_departure: BASE_MIDNIGHT + Duration::hours(22),
        return_last_departure: BASE_MIDNIGHT + Duration::hours(22),
        visible: true,
        schedule_mode: ScheduleMode::Auto,
        days_of_week: crate::models::DaysOfWeek::default(),
        manual_departures: Vec::new(),
        forward_route: forward.segments,
        return_route,
        sync_routes: false, // Don't sync since we built both routes
        auto_train_number_format: "{line} {seq:04}".to_string(),
        default_wait_time: Duration::seconds(30),
        first_stop_wait_time: forward.first_wait,
        return_first_stop_wait_time: return_first_wait,
        #[allow(clippy::cast_precision_loss)]
        sort_index: Some(color_seed as f64),
        sync_departure_offsets: false,
        folder_id: None,
        style: crate::models::LineStyle::default(),
        forward_turnaround: line_stops.turnaround.is_some(),
        return_turnaround: line_stops.turnaround.is_some(),
        external_id: Some(nimby_line.id.clone()),
        external_departures: Vec::new(),
        train_length_m: None,
        min_turnaround_s: None,
        fleet_in_save: None,
        external_template: stop_template(nimby_line),
        external_baseline: None,
        path_blocks: Vec::new(),
        path_segments: Vec::new(),
        stop_segments: Vec::new(),
    };

    // Import schedule data from NIMBY schedules
    let ends = RouteEnds {
        forward: forward.ends,
        return_: return_ends,
    };
    let schedule = import_schedule_for_line(&mut line, nimby_line, &line_stops, &ends, data, graph);
    line.external_baseline =
        external_baseline(&line, graph, forward.start_stop, return_start, schedule);

    Ok(Some(line))
}

/// What the import made of `line`, for the timetable export. `None`, with
/// a warning, when a route has no timing.
fn external_baseline(
    line: &Line,
    graph: &RailwayGraph,
    forward_start_stop: usize,
    return_start_stop: Option<usize>,
    schedule: ScheduleBaseline,
) -> Option<ExternalBaseline> {
    let [forward_times, return_times] =
        match route_timings(line, graph, forward_start_stop, return_start_stop) {
            Ok(timings) => timings,
            Err(e) => {
                log::warn!("NIMBY import: line '{}' cannot be exported: {e}", line.name);
                return None;
            }
        };
    Some(ExternalBaseline {
        forward_start_stop,
        return_start_stop,
        forward_times,
        return_times,
        first_departure_s: seconds_from_midnight(line.first_departure),
        return_first_departure_s: seconds_from_midnight(line.return_first_departure),
        manual_departures: schedule.manual_departures,
        run_groups: schedule.run_groups,
    })
}

/// The line's (arrival, departure) seconds from the run start, per stop.
fn stop_template(nimby_line: &NimbyLine) -> Vec<(i64, i64)> {
    nimby_line
        .stops
        .iter()
        .map(|stop| (stop.arrival, stop.departure))
        .collect()
}

/// Stable key identifying a station for wait-time preservation.
///
/// Prefers the node's `external_id` (the NIMBY station id, unique per physical
/// station). Falls back to a `NodeIndex`-derived key so distinct nodes that share
/// a display name (e.g. two stations both named "Nygård") never collide, which a
/// name-based key would.
fn station_wait_key(graph: &RailwayGraph, node: NodeIndex) -> String {
    let external_id = match &graph.graph[node] {
        Node::Station(s) => s.external_id.as_deref(),
        Node::Junction(j) => j.external_id.as_deref(),
    };
    external_id.map_or_else(|| format!("__node_{}", node.index()), str::to_owned)
}

/// The node each route segment arrives at, in travel direction.
///
/// A segment ends at the edge endpoint it shares with the next segment, and the
/// last segment ends at the endpoint it does not share with the previous one, so
/// edges traversed against their stored direction (return routes) resolve
/// correctly. When neighbouring segments share no endpoint the edge target is
/// used. `None` marks a segment whose edge index no longer resolves.
pub(crate) fn segment_destinations(
    route: &[RouteSegment],
    graph: &RailwayGraph,
) -> Vec<Option<NodeIndex>> {
    let endpoints: Vec<Option<(NodeIndex, NodeIndex)>> = route
        .iter()
        .map(|segment| {
            graph
                .graph
                .edge_endpoints(EdgeIndex::new(segment.edge_index))
        })
        .collect();

    endpoints
        .iter()
        .enumerate()
        .map(|(i, ends)| {
            let (from, to) = (*ends)?;
            let prev = i.checked_sub(1).and_then(|p| endpoints[p]);
            let next = endpoints.get(i + 1).copied().flatten();
            Some(traversal_destination(from, to, prev, next))
        })
        .collect()
}

/// Pick which endpoint of an edge `(from, to)` a train arrives at, given the
/// endpoints of the neighbouring route segments.
fn traversal_destination(
    from: NodeIndex,
    to: NodeIndex,
    prev: Option<(NodeIndex, NodeIndex)>,
    next: Option<(NodeIndex, NodeIndex)>,
) -> NodeIndex {
    let touches = |node: NodeIndex, (a, b): (NodeIndex, NodeIndex)| node == a || node == b;

    if let Some(next) = next {
        if !touches(to, next) && touches(from, next) {
            return from;
        }
        return to;
    }

    match prev {
        Some(prev) if touches(to, prev) && !touches(from, prev) => from,
        _ => to,
    }
}

/// Record wait times from an existing route into `wait_time_map`, keyed by stable
/// station identity (see [`station_wait_key`]).
///
/// Each segment is keyed by the live edge endpoint it arrives at (see
/// [`segment_destinations`]), so the mapping holds whether or not the route
/// contains passing-loop segments. Passing-loop destinations are skipped because
/// they carry no meaningful wait time.
fn collect_segment_wait_times(
    route: &[RouteSegment],
    graph: &RailwayGraph,
    wait_time_map: &mut HashMap<String, Duration>,
) {
    let destinations = segment_destinations(route, graph);
    for (segment, destination) in route.iter().zip(destinations) {
        let Some(to) = destination else {
            // petgraph reuses freed edge slots, so a stored index can fail to
            // resolve after a prior import removed an edge. Skip rather than
            // attach the wait time to an unrelated station.
            log::warn!(
                "NIMBY update: route segment edge index {} no longer resolves; \
                 dropping its preserved wait time",
                segment.edge_index
            );
            continue;
        };
        if is_passing_loop(graph, to) {
            continue;
        }
        wait_time_map.insert(station_wait_key(graph, to), segment.wait_time);
    }
}

/// Check if a node is a passing loop
fn is_passing_loop(graph: &RailwayGraph, node: NodeIndex) -> bool {
    graph.graph[node]
        .as_station()
        .is_some_and(|s| s.passing_loop)
}

/// Give each stop on `route` the wait `wait_time_map` keeps for its
/// station, keyed as [`collect_segment_wait_times`] keys them.
fn apply_preserved_waits(
    route: &mut [RouteSegment],
    graph: &RailwayGraph,
    wait_time_map: &HashMap<String, Duration>,
) {
    let destinations = segment_destinations(route, graph);
    for (segment, destination) in route.iter_mut().zip(destinations) {
        let Some(to) = destination.filter(|_| segment.external_stop_idx.is_some()) else {
            continue;
        };
        if let Some(&preserved_wait) = wait_time_map.get(&station_wait_key(graph, to)) {
            segment.wait_time = preserved_wait;
        }
    }
}

/// The waits a line update keeps from the line's current routes, forward
/// route first.
enum PreservedWaits {
    /// For a line with an import baseline: the waits changed since that
    /// import, by NIMBY stop index, with the station key of the stop. Every
    /// other stop takes the export's wait.
    Edited([HashMap<usize, (String, Duration)>; 2]),
    /// For a line without one: every wait, by station key.
    ByStation([HashMap<String, Duration>; 2]),
}

impl PreservedWaits {
    /// The waits to keep from `line`. A line that does not turn round runs
    /// its return route through the forward route's stations, so it takes
    /// the forward route's waits by station.
    fn of(line: &Line, graph: &RailwayGraph, turns_round: bool) -> Self {
        if let Some(edited) = edited_waits(line, graph) {
            return Self::Edited(edited);
        }
        let mut forward = HashMap::new();
        collect_segment_wait_times(&line.forward_route, graph, &mut forward);
        let back = if turns_round {
            let mut back = HashMap::new();
            collect_segment_wait_times(&line.return_route, graph, &mut back);
            back
        } else {
            forward.clone()
        };
        Self::ByStation([forward, back])
    }

    /// Give `route`, the forward route when `forward`, the waits kept for it.
    fn apply(&self, route: &mut [RouteSegment], graph: &RailwayGraph, forward: bool) {
        let index = usize::from(!forward);
        match self {
            Self::Edited(edited) => apply_edited_waits(route, graph, &edited[index]),
            Self::ByStation(by_station) => apply_preserved_waits(route, graph, &by_station[index]),
        }
    }
}

/// The waits on `line` that differ from its import baseline, per route
/// (forward first) by NIMBY stop index, with the station key of each stop.
/// `None` when the line has no baseline or its routes have no timing.
fn edited_waits(line: &Line, graph: &RailwayGraph) -> Option<[HashMap<usize, (String, Duration)>; 2]> {
    let baseline = line.external_baseline.as_ref()?;
    let [forward_now, return_now] = crate::export::nimby::route_timings(
        line,
        graph,
        baseline.forward_start_stop,
        baseline.return_start_stop,
    )
    .ok()?;
    let routes = [
        (&line.forward_route, &baseline.forward_times, forward_now),
        (&line.return_route, &baseline.return_times, return_now),
    ];
    Some(routes.map(|(route, then, now)| {
        let waits = |times: &[(usize, f64, f64)]| -> HashMap<usize, f64> {
            times.iter().map(|&(stop, arrival, departure)| (stop, departure - arrival)).collect()
        };
        let (then, now) = (waits(then), waits(&now));
        let changed = |stop: usize| {
            matches!((then.get(&stop), now.get(&stop)), (Some(then), Some(now)) if (then - now).abs() >= WAIT_TOLERANCE_S)
        };
        route
            .iter()
            .zip(segment_destinations(route, graph))
            .filter_map(|(segment, to)| {
                let stop = segment.external_stop_idx.filter(|&stop| changed(stop))?;
                Some((stop, (station_wait_key(graph, to?), segment.wait_time)))
            })
            .collect()
    }))
}

/// Give each stop on `route` the wait `edited` keeps for its NIMBY stop
/// index, when the stop is still at the station it was at.
fn apply_edited_waits(
    route: &mut [RouteSegment],
    graph: &RailwayGraph,
    edited: &HashMap<usize, (String, Duration)>,
) {
    let destinations = segment_destinations(route, graph);
    for (segment, to) in route.iter_mut().zip(destinations) {
        let (Some(stop), Some(to)) = (segment.external_stop_idx, to) else {
            continue;
        };
        if let Some((station, wait)) = edited.get(&stop) {
            if *station == station_wait_key(graph, to) {
                segment.wait_time = *wait;
            }
        }
    }
}

/// Update an existing line's routes with new stops and timing from NIMBY data,
/// keeping the waits [`PreservedWaits`] keeps.
fn update_existing_line(
    existing_line: &mut Line,
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
    config: &NimbyImportConfig,
    graph: &mut RailwayGraph,
    edge_map: &mut HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>>,
) -> Result<(), String> {
    let line_stops = LineStops::new(&nimby_line.stops, data);
    let preserved = PreservedWaits::of(existing_line, graph, line_stops.turnaround.is_some());

    let mut forward = build_route(
        nimby_line,
        line_stops.forward(),
        data,
        config,
        graph,
        edge_map,
    )?;
    if forward.segments.is_empty() {
        return Err(format!(
            "No valid route built for line '{}'",
            nimby_line.name
        ));
    }
    preserved.apply(&mut forward.segments, graph, true);

    let (return_route, return_route_first_wait, return_start, return_ends) =
        match build_return(nimby_line, &line_stops, data, config, graph, edge_map)? {
            Some(mut back) => {
                preserved.apply(&mut back.segments, graph, false);
                (back.segments, back.first_wait, Some(back.start_stop), Some(back.ends))
            }
            None => (Vec::new(), Duration::zero(), None, None),
        };

    // Update the existing line with new routes while preserving other properties
    existing_line.forward_route = forward.segments;
    existing_line.return_route = return_route;
    existing_line.first_stop_wait_time = forward.first_wait;
    existing_line.return_first_stop_wait_time = return_route_first_wait;
    existing_line.forward_turnaround = line_stops.turnaround.is_some();
    existing_line.return_turnaround = line_stops.turnaround.is_some();
    existing_line.external_id = Some(nimby_line.id.clone());
    existing_line.external_template = stop_template(nimby_line);

    // The game's runs replace the departures an earlier import made.
    // Departures added by hand carry no run reference and stay.
    existing_line
        .manual_departures
        .retain(|departure| departure.external_ref.is_none());
    let ends = RouteEnds {
        forward: forward.ends,
        return_: return_ends,
    };
    let schedule =
        import_schedule_for_line(existing_line, nimby_line, &line_stops, &ends, data, graph);
    existing_line.external_baseline =
        external_baseline(existing_line, graph, forward.start_stop, return_start, schedule);

    Ok(())
}

/// Connection context for station matching - helps disambiguate stations with same name
struct ConnectionContext {
    /// Node index of the station we're connecting from
    from_node: NodeIndex,
    /// Expected distance between the stations (leg distance from NIMBY)
    leg_distance: f64,
}

/// Find or create a station by NIMBY ID (see [`match_or_create_station`])
/// and give it the export's coordinates.
fn find_or_create_station(
    graph: &mut RailwayGraph,
    nimby_id: &str,
    data: &NimbyImportData,
    create_if_missing: bool,
    connection: Option<&ConnectionContext>,
) -> Result<NodeIndex, String> {
    let idx = match_or_create_station(graph, nimby_id, data, create_if_missing, connection)?;
    let lonlat = data.stations.get(nimby_id).map(|station| station.lonlat);
    if let Some(station) = graph.graph[idx].as_station_mut() {
        station.lonlat = lonlat.or(station.lonlat);
    }
    Ok(idx)
}

/// Find or create a station by NIMBY ID
///
/// Matching priority:
/// 1. `external_id` exact match
/// 2. Name match + edge distance match (if connection context provided)
/// 3. Name match only
fn match_or_create_station(
    graph: &mut RailwayGraph,
    nimby_id: &str,
    data: &NimbyImportData,
    create_if_missing: bool,
    connection: Option<&ConnectionContext>,
) -> Result<NodeIndex, String> {
    // First try to find by external_id
    for (idx, station) in graph.get_all_stations_ordered() {
        if station.external_id.as_deref() == Some(nimby_id) {
            return Ok(idx);
        }
    }

    // Get station data from NIMBY
    let nimby_station = data
        .stations
        .get(nimby_id)
        .ok_or_else(|| format!("Station ID {nimby_id} not found in NIMBY data"))?;

    // Only try name matching in schedules mode (create_if_missing=false)
    // In infrastructure mode, each NIMBY ID represents a distinct physical station,
    // so we should NOT merge stations that happen to share the same name
    if !create_if_missing {
        // Collect all stations with matching name
        let name_matches: Vec<NodeIndex> = graph
            .get_all_stations_ordered()
            .into_iter()
            .filter(|(_, station)| station.name == nimby_station.name)
            .map(|(idx, _)| idx)
            .collect();

        // If we have connection context, prefer matches where edge distance also matches
        if let Some(ctx) = connection {
            for idx in &name_matches {
                if edge_distance_matches(graph, ctx.from_node, *idx, ctx.leg_distance) {
                    return Ok(*idx);
                }
            }
        }

        // Fall back to first name match (without edge distance check)
        if let Some(idx) = name_matches.first() {
            return Ok(*idx);
        }

        return Err(format!(
            "Station '{}' not found in existing infrastructure",
            nimby_station.name
        ));
    }

    // Create new station with empty platforms (will be populated as lines are processed)
    let station = StationNode {
        name: nimby_station.name.clone(),
        external_id: Some(nimby_id.to_string()),
        lonlat: None,
        position: None,
        passing_loop: false,
        platforms: Vec::new(),
        label_position: None,
    };
    let idx = graph.graph.add_node(Node::Station(station));
    Ok(idx)
}

/// Check if a station is a depot (should be excluded from infrastructure)
fn is_depot(data: &NimbyImportData, station_id: &str) -> bool {
    data.stations
        .get(station_id)
        .is_some_and(|s| s.name.contains("[DEP]"))
}

/// Strip cardinal direction suffix (N/E/S/W) from platform names like "4S" -> "4"
pub(crate) fn normalize_platform_name(name: &str) -> String {
    if name.len() > 1 {
        if let Some(last_char) = name.chars().last() {
            if matches!(last_char, 'N' | 'E' | 'S' | 'W') {
                let prefix = &name[..name.len() - 1];
                if prefix.chars().all(|c| c.is_ascii_digit()) {
                    return prefix.to_string();
                }
            }
        }
    }
    name.to_string()
}

/// The platform names a stop lists, main platform first.
///
/// `stop.areas` holds one area list per platform the train may use at this
/// visit: the first is its platform, the rest are alternatives NIMBY Rails
/// sends it to when that one is taken. A turnaround line has a separate stop
/// for each direction, so the lists do not differ by direction. Lists that
/// name no platform are skipped, and a name is listed once.
fn stop_platform_names(stop: &NimbyStop) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in stop
        .areas
        .iter()
        .filter_map(|areas| areas.first())
        .map(|area| normalize_platform_name(&area.platform_name))
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Check if a connection exists between two stations, either directly or through passing loops.
fn connection_exists(graph: &RailwayGraph, from: NodeIndex, to: NodeIndex) -> bool {
    // Direct edge
    if graph.graph.find_edge(from, to).is_some() || graph.graph.find_edge(to, from).is_some() {
        return true;
    }

    // Check for path through passing loops
    !find_existing_passing_loops(graph, from, to).is_empty()
}

/// Find existing passing loops between two stations and their distance ratios.
/// Returns a list of `(NodeIndex, f64)` tuples for all passing loops on the path.
/// Uses BFS to find a path through passing loops.
fn find_existing_passing_loops(
    graph: &RailwayGraph,
    from_node: NodeIndex,
    to_node: NodeIndex,
) -> Vec<(NodeIndex, f64)> {
    use petgraph::Direction;

    // If there's a direct edge, no passing loops exist yet
    if graph.graph.find_edge(from_node, to_node).is_some()
        || graph.graph.find_edge(to_node, from_node).is_some()
    {
        return Vec::new();
    }

    // BFS to find a path through passing loops
    let mut visited = std::collections::HashSet::new();
    let mut queue = std::collections::VecDeque::new();
    let mut parent: std::collections::HashMap<NodeIndex, NodeIndex> =
        std::collections::HashMap::new();

    visited.insert(from_node);
    queue.push_back(from_node);

    while let Some(current) = queue.pop_front() {
        for neighbor in graph
            .graph
            .neighbors_directed(current, Direction::Outgoing)
            .chain(graph.graph.neighbors_directed(current, Direction::Incoming))
        {
            if visited.contains(&neighbor) {
                continue;
            }

            // We can traverse through passing loops or reach the destination
            if neighbor == to_node {
                // Found path! Reconstruct it
                parent.insert(neighbor, current);
                return reconstruct_loop_path(graph, from_node, to_node, &parent);
            }

            // Only traverse through passing loops
            if graph.graph[neighbor]
                .as_station()
                .is_some_and(|s| s.passing_loop)
            {
                visited.insert(neighbor);
                parent.insert(neighbor, current);
                queue.push_back(neighbor);
            }
        }
    }

    // No path found through passing loops
    Vec::new()
}

/// Reconstruct the path and calculate loop ratios.
fn reconstruct_loop_path(
    graph: &RailwayGraph,
    from_node: NodeIndex,
    to_node: NodeIndex,
    parent: &std::collections::HashMap<NodeIndex, NodeIndex>,
) -> Vec<(NodeIndex, f64)> {
    // Reconstruct path from to_node back to from_node
    let mut path = Vec::new();
    let mut current = to_node;
    while current != from_node {
        path.push(current);
        current = match parent.get(&current) {
            Some(&p) => p,
            None => return Vec::new(), // Shouldn't happen
        };
    }
    path.push(from_node);
    path.reverse();

    // Calculate cumulative distances and collect loops
    let mut loops_with_distances = Vec::new();
    let mut cumulative_distance = 0.0;

    for window in path.windows(2) {
        let from = window[0];
        let to = window[1];
        cumulative_distance += get_edge_distance(graph, from, to);

        if graph.graph[to].as_station().is_some_and(|s| s.passing_loop) {
            loops_with_distances.push((to, cumulative_distance));
        }
    }

    convert_to_ratios(loops_with_distances, cumulative_distance)
}

/// Get the distance of the edge between two nodes (in either direction).
fn get_edge_distance(graph: &RailwayGraph, a: NodeIndex, b: NodeIndex) -> f64 {
    let edge = graph
        .graph
        .find_edge(a, b)
        .or_else(|| graph.graph.find_edge(b, a));
    edge.and_then(|e| graph.graph.edge_weight(e))
        .and_then(|w| w.distance)
        .unwrap_or(0.0)
}

/// Convert absolute distances to ratios of total distance.
fn convert_to_ratios(
    loops_with_distances: Vec<(NodeIndex, f64)>,
    total_distance: f64,
) -> Vec<(NodeIndex, f64)> {
    if total_distance <= 0.0 {
        return Vec::new();
    }
    loops_with_distances
        .into_iter()
        .map(|(node, dist)| (node, dist / total_distance))
        .collect()
}

/// Distance matching tolerance (10%)
pub(crate) const DISTANCE_TOLERANCE_PERCENT: f64 = 0.10;
/// Minimum distance tolerance in meters
const DISTANCE_TOLERANCE_MIN_METERS: f64 = 100.0;
/// Minimum distance from station for passing loop waypoints (200m)
/// Waypoints closer than this are likely station throat routing, not passing loops
const MIN_PASSING_LOOP_DISTANCE_FROM_STATION: f64 = 200.0;
/// Maximum distance mismatch for passing loop waypoint matching (700m)
/// Forward/return waypoints within this distance are considered the same passing loop
pub(crate) const PASSING_LOOP_WAYPOINT_TOLERANCE: f64 = 700.0;

/// Check if an edge exists between two nodes with distance matching the expected value
/// Note: existing distance is in km, `expected_distance` is in meters (from NIMBY)
fn edge_distance_matches(
    graph: &RailwayGraph,
    from: NodeIndex,
    to: NodeIndex,
    expected_distance: f64,
) -> bool {
    let edge = graph
        .graph
        .find_edge(from, to)
        .or_else(|| graph.graph.find_edge(to, from));
    if let Some(edge_idx) = edge {
        if let Some(segment) = graph.graph.edge_weight(edge_idx) {
            if let Some(distance) = segment.distance {
                // Convert existing km to meters for comparison
                return distances_match(distance * METERS_PER_KM, expected_distance);
            }
        }
    }
    false
}

/// Grid size in pixels for snapping
const GRID_SIZE: f64 = 30.0;

/// Conversion factor: NIMBY uses meters, graph stores km
pub(crate) const METERS_PER_KM: f64 = 1000.0;

/// A path between two stations with intermediate stops and distance info
#[derive(Debug, Clone)]
struct SegmentPath {
    /// Intermediate station IDs between start and end (not including start/end)
    intermediates: Vec<String>,
    /// Total distance for this segment (sum of `leg_distance` values)
    total_distance: f64,
    /// Waypoint positions as cumulative distances from segment start
    /// Each f64 is the distance from the first station to that waypoint
    waypoint_distances: Vec<f64>,
}

/// Map from station ID pairs to different paths found across all lines, in
/// key order so the infrastructure built from it is the same every run
type SegmentMap = BTreeMap<(String, String), Vec<SegmentPath>>;

/// Check if two distances match within tolerance (10% or 100m, whichever is greater)
fn distances_match(d1: f64, d2: f64) -> bool {
    let diff = (d1 - d2).abs();
    let tolerance = (d1.max(d2) * DISTANCE_TOLERANCE_PERCENT).max(DISTANCE_TOLERANCE_MIN_METERS);
    diff < tolerance
}

/// Check if an intermediate path matches the direct distance and is not a shortcut bypass.
/// Returns true if the intermediate path is equivalent to the same physical track.
fn is_same_track_path(path: &SegmentPath, direct_distance: f64) -> bool {
    !path.intermediates.is_empty()
        && distances_match(path.total_distance, direct_distance)
        // Only consider it the same track if intermediate path is not longer
        // (a longer intermediate path suggests a more circuitous local route,
        // while the direct route may be a dedicated high-speed shortcut)
        && path.total_distance <= direct_distance * 1.02
}

/// Add a path to the segment map if it's not dominated by an existing path.
/// A path is dominated if there's another with same distance but more intermediates.
/// Direct paths (empty intermediates) are never dominated by intermediate paths,
/// since they represent express routes that may need their own edges.
fn add_path_to_segment_map(paths: &mut Vec<SegmentPath>, path: SegmentPath) {
    // Check if dominated by an existing path
    // Direct (consecutive) paths can only be dominated by other direct paths,
    // not by intermediate paths — they serve a different purpose
    let dominated = paths.iter().any(|existing| {
        distances_match(existing.total_distance, path.total_distance)
            && existing.intermediates.len() >= path.intermediates.len()
            && (!path.intermediates.is_empty() || existing.intermediates.is_empty())
    });

    if dominated {
        return;
    }

    // Remove any paths this one dominates (same distance, fewer intermediates)
    // Never remove direct (consecutive) paths — they represent express routes
    let path_dist = path.total_distance;
    let path_len = path.intermediates.len();
    paths.retain(|existing| {
        existing.intermediates.is_empty()
            || !distances_match(existing.total_distance, path_dist)
            || existing.intermediates.len() >= path_len
    });
    paths.push(path);
}

/// Build a segment map analyzing all lines to find paths between station pairs
///
/// For each pair of stations (A, D) that appear across multiple lines, this records
/// all the different paths found (with intermediates and distances). This allows us
/// to later pick the "densest" path (most intermediate stations) for infrastructure.
///
/// Also captures waypoint positions for passing loop detection.
fn build_segment_map(lines: &[&NimbyLine], data: &NimbyImportData) -> SegmentMap {
    let mut map = SegmentMap::new();

    for line in lines {
        // Get all actual station stops (exclude waypoints and depots)
        let stations: Vec<(usize, &NimbyStop)> = line
            .stops
            .iter()
            .enumerate()
            .filter(|(_, s)| s.station_id != "0x0" && !is_depot(data, &s.station_id))
            .collect();

        // For each CONSECUTIVE pair of stations, record the path with waypoints
        // (We only care about consecutive pairs for passing loop detection)
        for window in stations.windows(2) {
            let (from_idx, from_stop) = window[0];
            let (to_idx, _to_stop) = window[1];
            let from_id = &from_stop.station_id;
            let to_id = &window[1].1.station_id;

            // Calculate total distance and collect waypoint positions
            let mut cumulative_dist = 0.0;
            let mut waypoint_distances = Vec::new();

            for stop in &line.stops[from_idx + 1..=to_idx] {
                cumulative_dist += stop.leg_distance;
                if stop.station_id == "0x0" {
                    waypoint_distances.push(cumulative_dist);
                }
            }

            let path = SegmentPath {
                intermediates: Vec::new(), // No intermediates for consecutive pairs
                total_distance: cumulative_dist,
                waypoint_distances,
            };
            let key = (from_id.clone(), to_id.clone());
            let paths = map.entry(key).or_default();
            add_path_to_segment_map(paths, path);
        }

        // Also record non-consecutive pairs for express route analysis (without waypoints)
        for i in 0..stations.len() {
            for j in (i + 2)..stations.len() {
                // Skip consecutive pairs (already handled above)
                let (from_idx, from_stop) = &stations[i];
                let (to_idx, _) = &stations[j];
                let from_id = &from_stop.station_id;
                let to_id = &stations[j].1.station_id;

                // Collect intermediate station IDs
                let intermediates: Vec<String> = stations[i + 1..j]
                    .iter()
                    .map(|(_, s)| s.station_id.clone())
                    .collect();

                // Skip if this path crosses a turnaround (contains duplicate stations or the endpoints)
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                seen.insert(from_id.as_str());
                seen.insert(to_id.as_str());
                let has_duplicates = intermediates.iter().any(|id| !seen.insert(id.as_str()));
                if has_duplicates {
                    continue;
                }

                // Sum distances for all legs between these stations (including waypoints)
                let total_distance: f64 = line.stops[*from_idx + 1..=*to_idx]
                    .iter()
                    .map(|s| s.leg_distance)
                    .sum();

                let path = SegmentPath {
                    intermediates,
                    total_distance,
                    waypoint_distances: Vec::new(), // No waypoint tracking for express paths
                };
                let key = (from_id.clone(), to_id.clone());
                let paths = map.entry(key).or_default();
                add_path_to_segment_map(paths, path);
            }
        }
    }
    map
}

/// Check if existing graph distance matches NIMBY distance within tolerance
/// Note: existing is in km (from graph), `nimby_distance` is in meters
fn distance_matches(existing_km: Option<f64>, nimby_distance: f64) -> bool {
    match existing_km {
        Some(d) if nimby_distance > 0.0 => {
            // Convert existing km to meters for comparison
            let existing_meters = d * METERS_PER_KM;
            let diff = (existing_meters - nimby_distance).abs();
            let tolerance =
                (nimby_distance * DISTANCE_TOLERANCE_PERCENT).max(DISTANCE_TOLERANCE_MIN_METERS);
            diff < tolerance
        }
        _ => false,
    }
}

/// Calculate total distance of a path
fn calculate_path_distance(graph: &RailwayGraph, path: &[EdgeIndex]) -> f64 {
    path.iter()
        .filter_map(|&e| graph.graph.edge_weight(e))
        .filter_map(|seg| seg.distance)
        .sum()
}

/// Walk `edge` from `at`: whether the walk runs against the edge's stored
/// direction, and the node it reaches.
fn step_along_edge(graph: &RailwayGraph, edge: EdgeIndex, at: NodeIndex) -> (bool, NodeIndex) {
    match graph.graph.edge_endpoints(edge) {
        Some((source, target)) if at == target && at != source => (true, source),
        Some((_, target)) => (false, target),
        None => (false, at),
    }
}

/// Get existing edges between two stations using pathfinding
/// Returns None if no path exists (infrastructure should have been created in earlier phases)
fn get_or_create_edges(
    graph: &RailwayGraph,
    edge_map: &mut HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>>,
    from: NodeIndex,
    to: NodeIndex,
    leg_distance: f64,
) -> Option<Vec<EdgeIndex>> {
    // Check cache first
    if let Some(edges) = edge_map.get(&(from, to)) {
        return Some(edges.clone());
    }

    // Try pathfinding - infrastructure should already exist from segment analysis
    if let Some(path) = graph.find_path_between_nodes(from, to) {
        let path_distance = calculate_path_distance(graph, &path);

        // Use this path if distance matches (within tolerance) or if we don't have distance info
        if leg_distance <= 0.0 || distance_matches(Some(path_distance), leg_distance) {
            edge_map.insert((from, to), path.clone());
            return Some(path);
        }

        // Distance doesn't match - check if there's a direct edge that matches better
        let direct_edge = graph
            .graph
            .find_edge(from, to)
            .or_else(|| graph.graph.find_edge(to, from));
        if let Some(edge) = direct_edge {
            let direct_matches = graph
                .graph
                .edge_weight(edge)
                .is_some_and(|seg| distance_matches(seg.distance, leg_distance));
            if direct_matches {
                let result = vec![edge];
                edge_map.insert((from, to), result.clone());
                return Some(result);
            }
        }

        // No better match found - use the path we found anyway (express lines share local tracks)
        edge_map.insert((from, to), path.clone());
        return Some(path);
    }

    // No path found - check for direct edge
    let direct_edge = graph
        .graph
        .find_edge(from, to)
        .or_else(|| graph.graph.find_edge(to, from));
    if let Some(edge) = direct_edge {
        let result = vec![edge];
        edge_map.insert((from, to), result.clone());
        return Some(result);
    }

    // No path and no direct edge - infrastructure should have been created
    None
}

/// The visit where an out-and-back line turns: the one before the first
/// visit to a station the line has already stopped at. `None` for a line
/// with fewer than three visits or none repeated.
fn detect_turnaround(visits: &[Visit], stops: &[NimbyStop]) -> Option<usize> {
    if visits.len() < 3 {
        return None;
    }
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    visits
        .iter()
        .position(|visit| !seen.insert(stops[visit.first].station_id.as_str()))
        .and_then(|repeat| repeat.checked_sub(1))
}

/// Whether a stop is at a station: not a waypoint and not a depot.
pub(crate) fn is_station_stop(stop: &NimbyStop, data: &NimbyImportData) -> bool {
    stop.station_id != "0x0" && !is_depot(data, &stop.station_id)
}

/// One stop of a line at a station, as NIMBY stop indices: the train
/// arrives at `first` and leaves from `last`. Stops in a row at one
/// station, also with a depot run between them, are one visit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Visit {
    first: usize,
    last: usize,
}

/// The line's visits to stations, in order.
fn station_visits(stops: &[NimbyStop], data: &NimbyImportData) -> Vec<Visit> {
    let mut visits: Vec<Visit> = Vec::new();
    for (index, stop) in stops.iter().enumerate() {
        if !is_station_stop(stop, data) {
            continue;
        }
        match visits.last_mut() {
            Some(visit) if stops[visit.first].station_id == stop.station_id => visit.last = index,
            _ => visits.push(Visit {
                first: index,
                last: index,
            }),
        }
    }
    visits
}

/// A line's visits and where its routes split them: the forward route runs
/// from the first visit to the turnaround, and the return route from the
/// turnaround to the last visit.
#[derive(Debug, Clone)]
struct LineStops {
    visits: Vec<Visit>,
    /// Index into `visits` of the turnaround, for an out-and-back line.
    turnaround: Option<usize>,
}

impl LineStops {
    fn new(stops: &[NimbyStop], data: &NimbyImportData) -> Self {
        let visits = station_visits(stops, data);
        let turnaround = detect_turnaround(&visits, stops);
        Self { visits, turnaround }
    }

    fn forward(&self) -> &[Visit] {
        self.turnaround
            .map_or(&self.visits[..], |turn| &self.visits[..=turn])
    }

    /// Empty for a line without a turnaround.
    fn return_(&self) -> &[Visit] {
        self.turnaround.map_or(&[], |turn| &self.visits[turn..])
    }

    /// The stops a route leaves from and arrives at its end at.
    fn span(route: &[Visit]) -> Option<(usize, usize)> {
        Some((route.first()?.last, route.last()?.first))
    }
}

/// A route built from a line's visits.
struct BuiltRoute {
    segments: Vec<RouteSegment>,
    /// The wait at the first station before the train leaves.
    first_wait: Duration,
    /// The NIMBY stop the route leaves from.
    start_stop: usize,
    /// The route's first and last station.
    ends: (NodeIndex, NodeIndex),
}

/// The seconds a train stands at a stop, never negative.
fn dwell(stop: &NimbyStop) -> Duration {
    Duration::seconds((stop.departure - stop.arrival).max(0))
}

/// The return route of a line with a turnaround.
fn build_return(
    nimby_line: &NimbyLine,
    line_stops: &LineStops,
    data: &NimbyImportData,
    config: &NimbyImportConfig,
    graph: &mut RailwayGraph,
    edge_map: &mut HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>>,
) -> Result<Option<BuiltRoute>, String> {
    if line_stops.return_().is_empty() {
        return Ok(None);
    }
    build_route(
        nimby_line,
        line_stops.return_(),
        data,
        config,
        graph,
        edge_map,
    )
    .map(Some)
}

/// Build the route through `visits`, leg by leg over the infrastructure.
/// The train leaves the first visit from its last stop, stands at each
/// visit from its first stop's arrival to its last stop's departure, and
/// ends at the last visit's first stop.
///
/// # Errors
/// When a station cannot be found or no path joins two stations.
fn build_route(
    nimby_line: &NimbyLine,
    visits: &[Visit],
    data: &NimbyImportData,
    config: &NimbyImportConfig,
    graph: &mut RailwayGraph,
    edge_map: &mut HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>>,
) -> Result<BuiltRoute, String> {
    let stops = &nimby_line.stops;
    let (first, rest) = visits
        .split_first()
        .ok_or_else(|| format!("line '{}' has no stations", nimby_line.name))?;
    let start = &stops[first.last];
    let origin = find_or_create_station(
        graph,
        &start.station_id,
        data,
        config.create_infrastructure,
        None,
    )?;
    let mut route = BuiltRoute {
        segments: Vec::new(),
        first_wait: dwell(start),
        start_stop: first.last,
        ends: (origin, origin),
    };
    let mut from = (origin, *first, platforms_at(graph, origin, start));
    for (index, visit) in rest.iter().enumerate() {
        let (prev_node, prev_visit, (prev_platform, prev_alternatives)) = from;
        let arrival = &stops[visit.first];
        let leg_distance: f64 = stops[prev_visit.last + 1..=visit.first]
            .iter()
            .map(|stop| stop.leg_distance)
            .sum();
        let connection = ConnectionContext {
            from_node: prev_node,
            leg_distance,
        };
        let station = find_or_create_station(
            graph,
            &arrival.station_id,
            data,
            config.create_infrastructure,
            Some(&connection),
        )?;
        let edges = get_or_create_edges(graph, edge_map, prev_node, station, leg_distance)
            .ok_or_else(|| {
                format!(
                    "No path from {} to {} for line '{}'",
                    graph.graph[prev_node].display_name(),
                    graph.graph[station].display_name(),
                    nimby_line.name
                )
            })?;
        set_leg_distance(graph, &edges, leg_distance);
        let departure = &stops[visit.last];
        let is_end = index + 1 == rest.len();
        let wait = if is_end {
            dwell(arrival)
        } else {
            Duration::seconds((departure.departure - arrival.arrival).max(0))
        };
        let (destination_platform, destination_alternatives) = platforms_at(graph, station, arrival);
        let profile = leg_profile(&stops[prev_visit.last..=visit.first]);
        let leg = Leg {
            from: prev_node,
            origin_platform: prev_platform,
            destination_platform,
            travel: Some(Duration::seconds(leg_seconds(
                stops[prev_visit.last].departure,
                arrival.arrival,
            ))),
            wait,
            stop: Some(visit.first),
            alternatives: AlternativePlatforms {
                origin: prev_alternatives,
                destination: destination_alternatives,
            },
            profile,
        };
        route.segments.extend(leg_segments(graph, &edges, &leg, config.handedness));
        route.ends.1 = station;
        from = (station, *visit, platforms_at(graph, station, departure));
    }
    Ok(route)
}

/// The time profile of the leg over `stops`, from the departure at the
/// first to the arrival at the last: distance run against seconds since
/// departing, at each waypoint in between (twice when the train stands
/// there). Empty when the leg has no waypoint, or when its distances or
/// times run backward or past the arrival.
fn leg_profile(stops: &[NimbyStop]) -> Vec<(f64, f64)> {
    let Some((first, rest)) = stops.split_first() else {
        return Vec::new();
    };
    let Some((last, waypoints)) = rest.split_last().filter(|(_, waypoints)| !waypoints.is_empty()) else {
        return Vec::new();
    };
    let since = |at: i64| Duration::seconds(at - first.departure).as_seconds_f64();
    let mut distance = 0.0;
    let mut profile = vec![(0.0, 0.0)];
    for stop in waypoints {
        distance += stop.leg_distance;
        profile.push((distance, since(stop.arrival)));
        if stop.departure > stop.arrival {
            profile.push((distance, since(stop.departure)));
        }
    }
    profile.push((distance + last.leg_distance, since(last.arrival)));
    let ordered = profile
        .windows(2)
        .all(|pair| pair[1].0 >= pair[0].0 && pair[1].1 >= pair[0].1);
    let ends_last = profile.last().is_some_and(|&(total, travel)| total > 0.0 && travel > 0.0);
    if ordered && ends_last {
        profile
    } else {
        Vec::new()
    }
}

/// The run time of a leg from its times, or a minute when they don't make
/// sense.
fn leg_seconds(departure: i64, arrival: i64) -> i64 {
    if arrival > departure {
        arrival - departure
    } else {
        FALLBACK_LEG_S
    }
}

/// The platform a stop names at `station` and its alternatives, each added
/// when missing; platform 0 when the stop names none.
fn platforms_at(graph: &mut RailwayGraph, station: NodeIndex, stop: &NimbyStop) -> (usize, Vec<usize>) {
    let mut platforms = stop_platform_names(stop)
        .into_iter()
        .map(|name| super::shared::get_or_add_platform(graph, station, &name));
    let platform = platforms.next().unwrap_or(0);
    let alternatives = platforms.filter(|&alternative| alternative != platform).collect();
    (platform, alternatives)
}

/// Give a leg's single edge the leg's distance when it has none.
fn set_leg_distance(graph: &mut RailwayGraph, edges: &[EdgeIndex], leg_distance: f64) {
    let [edge] = edges else {
        return;
    };
    if leg_distance <= 0.0 {
        return;
    }
    if let Some(segment) = graph
        .graph
        .edge_weight_mut(*edge)
        .filter(|segment| segment.distance.is_none())
    {
        segment.distance = Some(leg_distance / METERS_PER_KM);
    }
}

/// One leg of a route: from a station to the next stop.
pub(crate) struct Leg {
    /// The node the leg leaves from.
    pub from: NodeIndex,
    pub origin_platform: usize,
    pub destination_platform: usize,
    /// The run time over the whole leg; `None` leaves every section to
    /// inherit its timing.
    pub travel: Option<Duration>,
    /// The wait at the leg's last node.
    pub wait: Duration,
    /// The NIMBY stop the leg ends at.
    pub stop: Option<usize>,
    /// The alternatives to `origin_platform` and `destination_platform`.
    pub alternatives: AlternativePlatforms,
    /// Distance run against seconds since departing, from the start of the
    /// leg to its end, with points in between where the timing changes:
    /// the run time follows it. Empty spreads the run time by distance.
    pub profile: Vec<(f64, f64)>,
}

/// The route segments of `leg` over `edges`, walked from `leg.from`: each
/// on the track for its travel direction, the run time spread over the
/// edges by the leg's time profile, or by distance without one, waits at
/// waypoints on the stations and passing loops nearest them, and the wait
/// and stop on the last. The leg's
/// platforms go on its ends. At a station inside the leg, such as a passing
/// loop, the train takes the track `handedness` gives its direction, and
/// may take any other track there when that one is taken.
pub(crate) fn leg_segments(
    graph: &RailwayGraph,
    edges: &[EdgeIndex],
    leg: &Leg,
    handedness: TrackHandedness,
) -> Vec<RouteSegment> {
    let timing = leg
        .travel
        .map(|travel| split_by_profile(graph, (leg.from, edges), travel, &leg.profile));
    let mut at_node = leg.from;
    let mut origin = (leg.origin_platform, leg.alternatives.origin.clone());
    edges
        .iter()
        .enumerate()
        .map(|(i, &edge)| {
            let is_last = i + 1 == edges.len();
            let (traveling_backward, next_node) = step_along_edge(graph, edge, at_node);
            at_node = next_node;
            let destination = if is_last {
                (leg.destination_platform, leg.alternatives.destination.clone())
            } else {
                through_platforms(graph, edge, next_node, !traveling_backward, handedness)
            };
            let (origin_platform, origin_alternatives) =
                std::mem::replace(&mut origin, destination.clone());
            RouteSegment {
                edge_index: edge.index(),
                track_index: graph.select_track_for_direction(edge, traveling_backward),
                origin_platform,
                destination_platform: destination.0,
                duration: timing.as_ref().map(|t| t.runs[i]),
                wait_time: if is_last {
                    leg.wait
                } else {
                    timing.as_ref().map_or(Duration::zero(), |t| t.waits[i])
                },
                external_stop_idx: leg.stop.filter(|_| is_last),
                alternative_platforms: AlternativePlatforms {
                    origin: origin_alternatives,
                    destination: destination.1,
                },
            }
        })
        .collect()
}

/// The platform a train passing through `node` takes on arriving over
/// `edge`, by `handedness` for its direction, and the node's other
/// platforms as its alternatives. Platform 0 and none at a junction.
fn through_platforms(
    graph: &RailwayGraph,
    edge: EdgeIndex,
    node: NodeIndex,
    arriving_at_target: bool,
    handedness: TrackHandedness,
) -> (usize, Vec<usize>) {
    let count = graph.graph[node].as_station().map_or(0, |station| station.platforms.len());
    if count == 0 {
        return (0, Vec::new());
    }
    let platform = graph
        .get_default_platform_for_arrival(edge, arriving_at_target, count, handedness)
        .min(count - 1);
    let alternatives = (0..count).filter(|&other| other != platform).collect();
    (platform, alternatives)
}

/// A leg's run time over its edges: each edge's run, and the wait at the
/// node it ends at.
struct LegTiming {
    runs: Vec<Duration>,
    waits: Vec<Duration>,
}

/// `travel` spread over `edges`, walked from `from`, by `profile`, distance
/// run against seconds since departing. The edges' ends are placed by
/// their distances scaled to the profile's length. A wait at a waypoint
/// within [`PASSING_LOOP_WAYPOINT_TOLERANCE`] of a station or passing loop
/// the leg runs through becomes a wait there; each edge gets the profile's
/// time between its ends, in whole seconds, with the last edge taking the
/// rest. By distance when the profile has no point between its ends or an
/// edge has no distance.
fn split_by_profile(
    graph: &RailwayGraph,
    (from, edges): (NodeIndex, &[EdgeIndex]),
    travel: Duration,
    profile: &[(f64, f64)],
) -> LegTiming {
    let by_distance = || LegTiming {
        runs: split_by_distance(graph, edges, travel),
        waits: vec![Duration::zero(); edges.len()],
    };
    let distances: Option<Vec<f64>> = edges
        .iter()
        .map(|&edge| graph.graph.edge_weight(edge).and_then(|segment| segment.distance))
        .collect();
    let (Some(distances), Some(&(length, _))) = (distances, profile.last()) else {
        return by_distance();
    };
    let total: f64 = distances.iter().sum();
    if profile.len() < 3 || total <= 0.0 {
        return by_distance();
    }
    let ends: Vec<f64> = distances
        .iter()
        .scan(0.0, |run, distance| {
            *run += distance;
            Some(*run / total * length)
        })
        .collect();
    let mut at = from;
    let stands: Vec<bool> = edges
        .iter()
        .map(|&edge| {
            at = step_along_edge(graph, edge, at).1;
            graph.graph[at].as_station().is_some()
        })
        .collect();
    let profile = waits_at_stations(profile, &ends, &stands);
    let mut left = 0.0;
    let mut timing = LegTiming { runs: Vec::new(), waits: Vec::new() };
    for (&end, &stand) in ends.iter().zip(&stands).take(edges.len().saturating_sub(1)) {
        let arrive = profile_seconds(&profile, end, false);
        let leave = if stand { profile_seconds(&profile, end, true) } else { arrive };
        timing.runs.push(whole_seconds(arrive - left));
        timing.waits.push(whole_seconds(leave - arrive));
        left = leave;
    }
    let used = timing
        .runs
        .iter()
        .chain(&timing.waits)
        .fold(Duration::zero(), |sum, &d| sum + d);
    timing.runs.push(travel - used);
    timing.waits.push(Duration::zero());
    timing
}

/// `profile` with each wait at a waypoint moved to the nearest of `ends`
/// where the train can stand (`stands`) within
/// [`PASSING_LOOP_WAYPOINT_TOLERANCE`], when that keeps the profile in
/// order.
fn waits_at_stations(profile: &[(f64, f64)], ends: &[f64], stands: &[bool]) -> Vec<(f64, f64)> {
    let mut moved = profile.to_vec();
    for i in 2..moved.len().saturating_sub(1) {
        let (at, arrive) = moved[i - 1];
        let (still, leave) = moved[i];
        if still > at || leave <= arrive {
            continue;
        }
        let nearest = ends
            .iter()
            .zip(stands)
            .take(ends.len().saturating_sub(1))
            .filter(|&(_, &stand)| stand)
            .map(|(&end, _)| end)
            .filter(|end| (end - at).abs() <= PASSING_LOOP_WAYPOINT_TOLERANCE)
            .min_by(|a, b| (a - at).abs().total_cmp(&(b - at).abs()));
        let Some(end) = nearest else {
            continue;
        };
        let before = moved[i - 2].0;
        let after = moved[i + 1].0;
        if before <= end && end <= after {
            moved[i - 1].0 = end;
            moved[i].0 = end;
        }
    }
    moved
}

/// The seconds `profile` gives at `distance`, interpolated between its
/// points; where the train stands, on arriving, or on `leaving` when set.
fn profile_seconds(profile: &[(f64, f64)], distance: f64, leaving: bool) -> f64 {
    let after = if leaving {
        profile.iter().position(|&(at, _)| at > distance)
    } else {
        profile.iter().position(|&(at, _)| at >= distance)
    };
    let Some(after) = after else {
        return profile.last().map_or(0.0, |&(_, seconds)| seconds);
    };
    let Some(before) = after.checked_sub(1) else {
        return profile[0].1;
    };
    let ((from, start), (to, end)) = (profile[before], profile[after]);
    if to > from {
        start + (end - start) * (distance - from) / (to - from)
    } else {
        start
    }
}

/// `seconds` as a duration, cut to whole seconds; zero when negative.
fn whole_seconds(seconds: f64) -> Duration {
    let exact = std::time::Duration::from_secs_f64(seconds.max(0.0));
    Duration::from_std(exact).map_or(Duration::zero(), |d| Duration::seconds(d.num_seconds()))
}

/// `travel` spread over `edges` by their distances (equally when none has
/// one), in whole seconds, with the last edge taking the rest.
fn split_by_distance(graph: &RailwayGraph, edges: &[EdgeIndex], travel: Duration) -> Vec<Duration> {
    let Some((_, leading)) = edges.split_last() else {
        return Vec::new();
    };
    let distance = |edge: EdgeIndex| graph.graph.edge_weight(edge).and_then(|s| s.distance);
    let total: f64 = edges.iter().filter_map(|&e| distance(e)).sum();
    let millis = travel.num_milliseconds();
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap
    )]
    let share = |edge: EdgeIndex| {
        let seconds = if total > 0.0 {
            (millis as f64 / MILLIS_PER_SECOND as f64 * distance(edge).unwrap_or(1.0) / total)
                as i64
        } else {
            millis / edges.len() as i64 / MILLIS_PER_SECOND
        };
        Duration::seconds(seconds)
    };
    let mut durations: Vec<Duration> = leading.iter().map(|&edge| share(edge)).collect();
    let used = durations.iter().fold(Duration::zero(), |sum, &d| sum + d);
    durations.push(travel - used);
    durations
}

/// A detected passing loop location between two stations
#[derive(Debug, Clone)]
struct PassingLoopCandidate {
    /// Station IDs this loop is between (ordered: from, to on forward journey)
    between_stations: (String, String),
    /// Distance ratio from first station (0.0 to 1.0)
    distance_ratio: f64,
    /// Total distance of the segment between the two stations
    segment_distance: f64,
}

// ============================================================================
// Schedule Import Functions
// ============================================================================

/// Number of seconds in a day.
pub(crate) const SECONDS_PER_DAY: i64 = 86_400;
/// Number of seconds in a week. NIMBY run times are week-relative.
pub(crate) const SECONDS_PER_WEEK: i64 = 7 * SECONDS_PER_DAY;

/// Apply a schedule's timezone offset to a week-relative run time, wrapping at
/// the week boundary so weekday rollover is preserved.
fn apply_tz_delta(raw_time: i64, tz_delta_s: i64) -> i64 {
    // Saturate rather than panic on hostile i64 values from untrusted JSON; the
    // result is folded back into `[0, SECONDS_PER_WEEK)` either way.
    raw_time
        .saturating_add(tz_delta_s)
        .rem_euclid(SECONDS_PER_WEEK)
}

/// The part of a run on a route: the stop it leaves its first visit on the
/// route from and the stop it arrives at its last one at. `None` when the
/// run stops at fewer than two of the route's visits.
fn run_part(route: &[Visit], run: &NimbyRun) -> Option<(usize, usize)> {
    let inside = |stop: usize| run.enter_stop_idx <= stop && stop <= run.exit_stop_idx;
    let start = route.iter().position(|visit| inside(visit.last))?;
    let end = route.iter().rposition(|visit| inside(visit.first))?;
    (end > start).then(|| (route[start].last, route[end].first))
}

/// The run's departure from NIMBY stop `stop`, as exported; `None` for a
/// stop outside the run. `arrival_departure` holds an arrival and a
/// departure per stop from the run's enter stop on.
fn departure_at(run: &NimbyRun, stop: usize) -> Option<i64> {
    let offset = stop
        .checked_sub(run.enter_stop_idx)
        .filter(|_| stop <= run.exit_stop_idx)?;
    run.arrival_departure.get(offset * 2 + 1).copied()
}

/// Collected schedule data for a single direction
struct DirectionSchedule {
    /// Raw departure times (absolute seconds including day offset)
    raw_departures: Vec<i64>,
    /// Normalized departure times (mod 86400), populated after `finalize()`
    departures: Vec<i64>,
    /// Map from normalized departure time to the days it runs on
    departure_days: std::collections::HashMap<i64, crate::models::DaysOfWeek>,
    /// Per normalized departure time, the run with the earliest raw time.
    run_refs: HashMap<i64, (i64, ExternalRunRef)>,
    /// Second and later departures at a time of day on one day, as
    /// (time of day, days): two trains the game runs at the same time.
    repeats: Vec<(i64, crate::models::DaysOfWeek)>,
}

impl DirectionSchedule {
    fn new() -> Self {
        Self {
            raw_departures: Vec::new(),
            departures: Vec::new(),
            departure_days: std::collections::HashMap::new(),
            run_refs: HashMap::new(),
            repeats: Vec::new(),
        }
    }

    fn add_departure(&mut self, time: i64, run_ref: &ExternalRunRef) {
        self.raw_departures.push(time);
        let earliest = self
            .run_refs
            .entry(time.rem_euclid(SECONDS_PER_DAY))
            .or_insert_with(|| (time, run_ref.clone()));
        if time < earliest.0 {
            *earliest = (time, run_ref.clone());
        }
    }

    /// The run a departure at `time_of_day` was imported from.
    fn run_ref(&self, time_of_day: i64) -> Option<ExternalRunRef> {
        self.run_refs
            .get(&time_of_day)
            .map(|(_, run_ref)| run_ref.clone())
    }

    fn finalize(&mut self) {
        if self.raw_departures.is_empty() {
            return;
        }

        // Build map from normalized time to days it appears on
        for &raw_time in &self.raw_departures {
            if let Some(day_flag) = day_of(raw_time) {
                self.departure_days
                    .entry(raw_time % SECONDS_PER_DAY)
                    .or_insert(crate::models::DaysOfWeek::empty())
                    .insert(day_flag);
            }
        }

        // Get unique normalized times
        let mut normalized: Vec<i64> = self.departure_days.keys().copied().collect();
        normalized.sort_unstable();

        self.departures = normalized;
        self.repeats = repeated_departures(&self.raw_departures);
    }

    /// Get the days of week for a specific departure time
    fn get_days_for_departure(&self, time_of_day: i64) -> crate::models::DaysOfWeek {
        self.departure_days
            .get(&time_of_day)
            .copied()
            .unwrap_or_default()
    }

    /// Gaps between consecutive departures of at least `MIN_HEADWAY_S`.
    fn headways(&self) -> impl Iterator<Item = i64> + '_ {
        self.departures
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .filter(|&gap| gap >= MIN_HEADWAY_S)
    }

    /// The longest series of departures `first`, `first + headway`, ...,
    /// `last` that all exist and run on exactly `days`, with its length.
    fn longest_series(
        &self,
        days: crate::models::DaysOfWeek,
        headway: i64,
    ) -> Option<(Series, usize)> {
        let on: std::collections::HashSet<i64> = self
            .departures
            .iter()
            .copied()
            .filter(|&time| self.get_days_for_departure(time) == days)
            .collect();
        let mut best: Option<(Series, usize)> = None;
        let starts = self
            .departures
            .iter()
            .filter(|&&t| on.contains(&t) && !on.contains(&(t - headway)));
        for &first in starts {
            let mut series = Series {
                first,
                last: first,
                headway,
            };
            let mut count = 1;
            while on.contains(&(series.last + headway)) {
                series.last += headway;
                count += 1;
            }
            if best.is_none_or(|(_, longest)| count > longest) {
                best = Some((series, count));
            }
        }
        best
    }
}

/// Departures that repeat a time of day on one day, once per repeat, as
/// (time of day, the days with that many), in time order.
fn repeated_departures(raw_departures: &[i64]) -> Vec<(i64, crate::models::DaysOfWeek)> {
    let mut counts: BTreeMap<(i64, i64), usize> = BTreeMap::new();
    for &raw in raw_departures {
        *counts
            .entry((raw % SECONDS_PER_DAY, raw / SECONDS_PER_DAY))
            .or_default() += 1;
    }
    let mut repeats: BTreeMap<(i64, usize), crate::models::DaysOfWeek> = BTreeMap::new();
    for (&(time_of_day, day), &count) in &counts {
        let Some(day) = day_of(day * SECONDS_PER_DAY) else {
            continue;
        };
        for copy in 1..count {
            *repeats
                .entry((time_of_day, copy))
                .or_insert(crate::models::DaysOfWeek::empty()) |= day;
        }
    }
    repeats
        .into_iter()
        .map(|((time_of_day, _), days)| (time_of_day, days))
        .collect()
}

/// The NIMBY week day a week-relative time falls on.
fn day_of(week_time: i64) -> Option<crate::models::DaysOfWeek> {
    usize::try_from(week_time / SECONDS_PER_DAY)
        .ok()
        .and_then(crate::models::DaysOfWeek::from_index)
}

/// Departures `first + k * headway` from `first` to `last`, in seconds from
/// midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Series {
    first: i64,
    last: i64,
    headway: i64,
}

impl Series {
    fn contains(&self, time_of_day: i64) -> bool {
        (self.first..=self.last).contains(&time_of_day)
            && (time_of_day - self.first) % self.headway == 0
    }
}

/// The auto schedule imported runs fit: one headway, every departure of
/// it one the game runs on every day the line runs. The return series is
/// `None` for a line without a return route.
#[derive(Debug, Clone, Copy)]
struct AutoPattern {
    forward: Series,
    return_: Option<Series>,
}

/// The auto schedule that holds the most departures without one the game
/// does not run, or `None` when no headway repeats a departure. Every
/// direction the line generates journeys for needs a departure in it.
fn find_auto_pattern(
    forward: &DirectionSchedule,
    back: &DirectionSchedule,
    days: crate::models::DaysOfWeek,
    has_return_route: bool,
) -> Option<AutoPattern> {
    let headways: std::collections::BTreeSet<i64> =
        forward.headways().chain(back.headways()).collect();
    let mut best: Option<(AutoPattern, usize)> = None;
    for headway in headways {
        let Some((forward_series, forward_count)) = forward.longest_series(days, headway) else {
            continue;
        };
        let (return_series, return_count) = if has_return_route {
            let Some((series, count)) = back.longest_series(days, headway) else {
                continue;
            };
            (Some(series), count)
        } else {
            (None, 0)
        };
        let covered = forward_count + return_count;
        let repeats = forward_count.max(return_count) >= 2;
        if repeats && best.is_none_or(|(_, most)| covered > most) {
            best = Some((
                AutoPattern {
                    forward: forward_series,
                    return_: return_series,
                },
                covered,
            ));
        }
    }
    best.map(|(pattern, _)| pattern)
}

/// Create a manual departure
fn create_manual_departure(
    time_secs: i64,
    from_station: NodeIndex,
    to_station: NodeIndex,
    train_number: Option<String>,
    days_of_week: crate::models::DaysOfWeek,
    external_ref: Option<ExternalRunRef>,
) -> crate::models::ManualDeparture {
    crate::models::ManualDeparture {
        id: uuid::Uuid::new_v4(),
        time: BASE_MIDNIGHT + Duration::seconds(time_secs),
        from_station,
        to_station,
        days_of_week,
        train_number,
        repeat_interval: None,
        repeat_until: None,
        external_ref,
    }
}

/// Context for processing runs
struct RunProcessingContext<'a> {
    line_stops: &'a LineStops,
    nimby_line: &'a NimbyLine,
}

/// The part of a run that covers a route only in part (short-turn,
/// express, etc.), paired with its shift, deferred for manual-departure
/// conversion.
struct PartialRun<'a> {
    shift: &'a NimbyShift,
    trip: PartialTrip,
    run_ref: ExternalRunRef,
}

/// A partial run's trip: the NIMBY stops it leaves from and ends at, and
/// its departure in local week seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PartialTrip {
    start: usize,
    end: usize,
    departure: i64,
}

impl PartialTrip {
    /// The key manual departures are grouped by: time of day and stops.
    fn key(&self) -> (i64, usize, usize) {
        (self.departure % SECONDS_PER_DAY, self.start, self.end)
    }
}

/// Where a run's first part went, with the local week time it went in at.
#[derive(Debug, Clone, Copy)]
enum RunPlacement {
    Forward(i64),
    Return(i64),
    Partial(PartialTrip),
    /// The run stops at fewer than two visits of either route.
    Unplaced,
}

/// One run of a line with what it is imported with: its shift, the owning
/// schedule's timezone offset and its reference.
struct ScheduledRun<'a> {
    run: &'a NimbyRun,
    shift: &'a NimbyShift,
    /// Applied so all collected times are in-game local time.
    tz_delta_s: i64,
    run_ref: ExternalRunRef,
}

/// Put the run's part on `route` in the route's schedule when it covers the
/// route whole, or with the partial runs. `None` when the run has no part
/// on the route.
fn place_part<'a>(
    scheduled: &ScheduledRun<'a>,
    route: &[Visit],
    schedule: &mut DirectionSchedule,
    whole: fn(i64) -> RunPlacement,
    partial_runs: &mut Vec<PartialRun<'a>>,
) -> Option<RunPlacement> {
    let (start, end) = run_part(route, scheduled.run)?;
    let departure = apply_tz_delta(departure_at(scheduled.run, start)?, scheduled.tz_delta_s);
    if Some((start, end)) == LineStops::span(route) {
        schedule.add_departure(departure, &scheduled.run_ref);
        return Some(whole(departure));
    }
    let trip = PartialTrip {
        start,
        end,
        departure,
    };
    partial_runs.push(PartialRun {
        shift: scheduled.shift,
        trip,
        run_ref: scheduled.run_ref.clone(),
    });
    Some(RunPlacement::Partial(trip))
}

/// Process a single run: each of its parts goes to the schedule of the
/// route it covers whole, or with the partial runs. Returns where its first
/// part went.
fn process_run<'a>(
    scheduled: &ScheduledRun<'a>,
    ctx: &RunProcessingContext<'_>,
    forward_schedule: &mut DirectionSchedule,
    return_schedule: &mut DirectionSchedule,
    partial_runs: &mut Vec<PartialRun<'a>>,
) -> RunPlacement {
    let forward = place_part(
        scheduled,
        ctx.line_stops.forward(),
        forward_schedule,
        RunPlacement::Forward,
        partial_runs,
    );
    let back = place_part(
        scheduled,
        ctx.line_stops.return_(),
        return_schedule,
        RunPlacement::Return,
        partial_runs,
    );
    forward.or(back).unwrap_or_else(|| {
        log::warn!(
            "NIMBY import: line '{}' run (enter={}, exit={}) stops at fewer than two stations of a route; not imported",
            ctx.nimby_line.name,
            scheduled.run.enter_stop_idx,
            scheduled.run.exit_stop_idx,
        );
        RunPlacement::Unplaced
    })
}

/// Runs of one line, classified by direction.
struct LineRuns<'a> {
    forward: DirectionSchedule,
    return_: DirectionSchedule,
    partial: Vec<PartialRun<'a>>,
    /// Every run with its local week-relative departure, in time order.
    departures: Vec<(i64, ExternalRunRef)>,
    /// Where each run in `departures` went.
    placements: Vec<RunPlacement>,
}

/// Collect runs from all schedules for a specific line
fn collect_runs_for_line<'a>(
    data: &'a NimbyImportData,
    nimby_line: &'a NimbyLine,
    line_stops: &LineStops,
) -> LineRuns<'a> {
    let mut forward_schedule = DirectionSchedule::new();
    let mut return_schedule = DirectionSchedule::new();
    let mut partial_runs = Vec::new();
    let mut departures = Vec::new();

    let ctx = RunProcessingContext {
        line_stops,
        nimby_line,
    };

    let matching_runs = data
        .schedules
        .iter()
        .flat_map(|schedule| {
            schedule
                .shifts
                .iter()
                .flat_map(move |shift| {
                    shift
                        .runs
                        .iter()
                        .enumerate()
                        .map(move |(run_index, run)| (run, shift, run_index))
                })
                .map(move |(run, shift, run_index)| (run, shift, run_index, schedule))
        })
        .filter(|(run, _, _, _)| run.line_id == nimby_line.id);

    for (run, shift, run_index, schedule) in matching_runs {
        let run_ref = ExternalRunRef {
            schedule_id: schedule.id.clone(),
            shift_id: shift.id.clone(),
            run_index,
            enter_stop_idx: Some(run.enter_stop_idx),
            exit_stop_idx: Some(run.exit_stop_idx),
        };
        let departure = run.arrival_departure.get(1).copied().unwrap_or(0);
        let local_departure = apply_tz_delta(departure, schedule.tz_delta_s);
        let scheduled = ScheduledRun {
            run,
            shift,
            tz_delta_s: schedule.tz_delta_s,
            run_ref,
        };
        let placement = process_run(
            &scheduled,
            &ctx,
            &mut forward_schedule,
            &mut return_schedule,
            &mut partial_runs,
        );
        departures.push((local_departure, scheduled.run_ref, placement));
    }
    departures.sort_by_key(|(time, _, _)| *time);
    let (departures, placements) = departures
        .into_iter()
        .map(|(time, run_ref, placement)| ((time, run_ref), placement))
        .unzip();

    LineRuns {
        forward: forward_schedule,
        return_: return_schedule,
        partial: partial_runs,
        departures,
        placements,
    }
}

/// Manual departures the import made, by time of day.
type ManualsByTime = HashMap<i64, uuid::Uuid>;
/// Manual departures the import made of partial runs, by
/// [`PartialTrip::key`].
type ManualsByTrip = HashMap<(i64, usize, usize), uuid::Uuid>;

/// What the import made runs into: the auto pattern, when the line has one,
/// and the manual departures of each kind.
#[derive(Debug, Default)]
struct RunTargets {
    auto: Option<AutoPattern>,
    forward: ManualsByTime,
    return_: ManualsByTime,
    partial: ManualsByTrip,
}

/// What the schedule import did with the runs, for the export baseline.
#[derive(Debug, Default)]
struct ScheduleBaseline {
    manual_departures: Vec<(uuid::Uuid, i64)>,
    run_groups: Vec<(usize, ExternalRunGroup)>,
}

impl RunTargets {
    fn fits_auto(&self, time: i64, series: impl Fn(&AutoPattern) -> Option<Series>) -> bool {
        self.auto
            .and_then(|auto| series(&auto))
            .is_some_and(|series| series.contains(time % SECONDS_PER_DAY))
    }

    /// Where a run went; `None` for the forward auto schedule.
    fn group(&self, placement: RunPlacement) -> Option<ExternalRunGroup> {
        let manual = |made: &ManualsByTime, time: i64| {
            Some(
                made.get(&(time % SECONDS_PER_DAY))
                    .map_or(ExternalRunGroup::Unscheduled, |&id| {
                        ExternalRunGroup::Manual(id)
                    }),
            )
        };
        match placement {
            RunPlacement::Forward(time) if self.fits_auto(time, |auto| Some(auto.forward)) => None,
            RunPlacement::Forward(time) => manual(&self.forward, time),
            RunPlacement::Return(time) if self.fits_auto(time, |auto| auto.return_) => {
                Some(ExternalRunGroup::Return)
            }
            RunPlacement::Return(time) => manual(&self.return_, time),
            RunPlacement::Partial(trip) => Some(
                self.partial
                    .get(&trip.key())
                    .map_or(ExternalRunGroup::Unscheduled, |&id| {
                        ExternalRunGroup::Manual(id)
                    }),
            ),
            RunPlacement::Unplaced => Some(ExternalRunGroup::Unscheduled),
        }
    }

    fn baseline(&self, placements: &[RunPlacement]) -> ScheduleBaseline {
        let mut manual_departures: Vec<(uuid::Uuid, i64)> = [&self.forward, &self.return_]
            .into_iter()
            .flatten()
            .map(|(&time, &id)| (id, time))
            .chain(self.partial.iter().map(|(&(time, _, _), &id)| (id, time)))
            .collect();
        manual_departures.sort_unstable_by_key(|&(id, time)| (time, id));
        ScheduleBaseline {
            manual_departures,
            run_groups: placements
                .iter()
                .enumerate()
                .filter_map(|(index, &placement)| self.group(placement).map(|group| (index, group)))
                .collect(),
        }
    }
}

/// Add the departures `series` does not hold as manual departures for a
/// direction, and one more for each repeat of a departure, and return them
/// by time of day. With no series, every departure becomes a manual one.
fn add_irregular_departures(
    line: &mut Line,
    schedule: &DirectionSchedule,
    series: Option<Series>,
    (origin, destination): (NodeIndex, NodeIndex),
) -> ManualsByTime {
    let mut made = ManualsByTime::new();
    let irregular = schedule
        .departures
        .iter()
        .filter(|&&dep| !series.is_some_and(|series| series.contains(dep)))
        .map(|&dep| (dep, schedule.get_days_for_departure(dep)));
    for (dep, days) in irregular.chain(schedule.repeats.iter().copied()) {
        let departure =
            create_manual_departure(dep, origin, destination, None, days, schedule.run_ref(dep));
        made.entry(dep).or_insert(departure.id);
        line.manual_departures.push(departure);
    }
    made
}

/// The first and last station of each route the import built.
struct RouteEnds {
    forward: (NodeIndex, NodeIndex),
    return_: Option<(NodeIndex, NodeIndex)>,
}

/// The days any run of the line leaves on.
fn run_days(placements: &[RunPlacement]) -> crate::models::DaysOfWeek {
    placements
        .iter()
        .filter_map(|placement| match *placement {
            RunPlacement::Forward(time) | RunPlacement::Return(time) => day_of(time),
            RunPlacement::Partial(trip) => day_of(trip.departure),
            RunPlacement::Unplaced => None,
        })
        .fold(crate::models::DaysOfWeek::empty(), |days, day| days | day)
}

/// Import schedule data for a line from NIMBY schedules. The auto schedule
/// holds only departures the game runs, on every day the line runs; every
/// other run becomes a manual departure.
fn import_schedule_for_line(
    line: &mut Line,
    nimby_line: &NimbyLine,
    line_stops: &LineStops,
    ends: &RouteEnds,
    data: &NimbyImportData,
    graph: &RailwayGraph,
) -> ScheduleBaseline {
    // Collect and classify all runs
    let LineRuns {
        forward: mut forward_schedule,
        return_: mut return_schedule,
        partial: partial_runs,
        departures,
        placements,
    } = collect_runs_for_line(data, nimby_line, line_stops);
    line.external_departures = departures;
    let mut targets = RunTargets::default();

    forward_schedule.finalize();
    return_schedule.finalize();

    if placements
        .iter()
        .all(|p| matches!(p, RunPlacement::Unplaced))
    {
        line.schedule_mode = ScheduleMode::Manual;
        return targets.baseline(&placements);
    }

    line.days_of_week = run_days(&placements);
    targets.auto = find_auto_pattern(
        &forward_schedule,
        &return_schedule,
        line.days_of_week,
        !line.return_route.is_empty(),
    );
    match targets.auto {
        Some(auto) => {
            line.schedule_mode = ScheduleMode::Auto;
            line.frequency = Duration::seconds(auto.forward.headway);
            line.first_departure = BASE_MIDNIGHT + Duration::seconds(auto.forward.first);
            line.last_departure = BASE_MIDNIGHT + Duration::seconds(auto.forward.last);
            if let Some(back) = auto.return_ {
                line.return_first_departure = BASE_MIDNIGHT + Duration::seconds(back.first);
                line.return_last_departure = BASE_MIDNIGHT + Duration::seconds(back.last);
            }
        }
        None => line.schedule_mode = ScheduleMode::Manual,
    }
    targets.forward = add_irregular_departures(
        line,
        &forward_schedule,
        targets.auto.map(|auto| auto.forward),
        ends.forward,
    );
    if let Some(return_ends) = ends.return_ {
        targets.return_ = add_irregular_departures(
            line,
            &return_schedule,
            targets.auto.and_then(|auto| auto.return_),
            return_ends,
        );
    }

    // Add partial runs as manual departures
    // Group by normalized time to track days
    targets.partial = add_partial_runs_as_manual(line, &partial_runs, nimby_line, data, graph);
    targets.baseline(&placements)
}

/// Data for a partial run grouped by departure time and stops
struct PartialRunData {
    days: crate::models::DaysOfWeek,
    from_station: NodeIndex,
    to_station: NodeIndex,
    train_number: Option<String>,
    external_ref: ExternalRunRef,
}

/// Build a lookup from NIMBY station id to the project node it was imported as.
/// Stations imported from NIMBY carry the station id in `external_id`.
fn build_station_id_to_node(graph: &RailwayGraph) -> HashMap<String, NodeIndex> {
    graph
        .get_all_stations_ordered()
        .into_iter()
        .filter_map(|(idx, station)| station.external_id.map(|id| (id, idx)))
        .collect()
}

/// Resolve a NIMBY stop index to a project node, walking inward toward `toward`
/// past waypoints ("0x0") and depots until a real, mapped station is found.
/// `toward` is the run's opposite endpoint, so walking inward stays within the
/// run's covered stop range.
fn resolve_stop_to_node(
    stop_idx: usize,
    toward: usize,
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
    station_id_to_node: &HashMap<String, NodeIndex>,
) -> Option<NodeIndex> {
    let mut cursor = stop_idx;

    loop {
        let stop = nimby_line.stops.get(cursor)?;
        let is_waypoint_or_depot = stop.station_id == "0x0" || is_depot(data, &stop.station_id);
        if !is_waypoint_or_depot {
            if let Some(&node) = station_id_to_node.get(&stop.station_id) {
                return Some(node);
            }
        }
        if cursor == toward {
            return None;
        }
        cursor = if toward > cursor {
            cursor + 1
        } else {
            cursor - 1
        };
    }
}

/// Add partial runs as manual departures from their first station to their
/// last, one per time of day and stops with the days it runs on. Returns
/// the departures made, by [`PartialTrip::key`].
fn add_partial_runs_as_manual(
    line: &mut Line,
    partial_runs: &[PartialRun<'_>],
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
    graph: &RailwayGraph,
) -> ManualsByTrip {
    let station_id_to_node = build_station_id_to_node(graph);

    let mut partial_by_trip: BTreeMap<(i64, usize, usize), PartialRunData> = BTreeMap::new();

    for PartialRun {
        shift,
        trip,
        run_ref,
    } in partial_runs
    {
        let resolve = |stop: usize, toward: usize| {
            resolve_stop_to_node(stop, toward, nimby_line, data, &station_id_to_node)
        };
        let (Some(from_station), Some(to_station)) =
            (resolve(trip.start, trip.end), resolve(trip.end, trip.start))
        else {
            log::warn!(
                "NIMBY import: dropping partial run on line '{}' (stops {} to {}): could not resolve endpoints to stations",
                nimby_line.name,
                trip.start,
                trip.end,
            );
            continue;
        };

        let day_flag = day_of(trip.departure).unwrap_or(crate::models::DaysOfWeek::ALL_DAYS);

        partial_by_trip
            .entry(trip.key())
            .and_modify(|data| data.days.insert(day_flag))
            .or_insert(PartialRunData {
                days: day_flag,
                from_station,
                to_station,
                train_number: Some(shift.name.clone()),
                external_ref: run_ref.clone(),
            });
    }

    let mut made = ManualsByTrip::new();
    for (key, data) in partial_by_trip {
        let departure = create_manual_departure(
            key.0,
            data.from_station,
            data.to_station,
            data.train_number,
            data.days,
            Some(data.external_ref),
        );
        made.insert(key, departure.id);
        line.manual_departures.push(departure);
    }
    made
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_nimby_color() {
        // Format: 0xAABBGGRR → #RRGGBB
        assert_eq!(parse_nimby_color("0xff1a35fc"), "#fc351a"); // ABGR fc351a → RGB fc351a (red)
        assert_eq!(parse_nimby_color("0xfffc351a"), "#1a35fc"); // ABGR 1a35fc → RGB 1a35fc (blue)
        assert_eq!(parse_nimby_color("0xff18f0ff"), "#fff018"); // ABGR fff018 → RGB fff018 (yellow)
        assert_eq!(parse_nimby_color("invalid"), "#808080");
    }

    #[test]
    fn test_parse_basic_json() {
        let json = r#"[
            {"class":"ExportMeta", "company_name":"Test Co", "model_version":1},
            {"class":"Station", "id":"0x1", "name":"Station A", "lonlat":[10.0, 59.0]},
            {"class":"Station", "id":"0x2", "name":"Station B", "lonlat":[11.0, 60.0]}
        ]"#;

        let data = parse_nimby_json(json).unwrap();
        assert_eq!(data.company_name, "Test Co");
        assert_eq!(data.stations.len(), 2);
        assert_eq!(data.stations.get("0x1").unwrap().name, "Station A");
    }

    #[test]
    fn test_parse_line_with_stops() {
        let json = r#"[
            {"class":"Station", "id":"0x1", "name":"A", "lonlat":[10.0, 59.0]},
            {"class":"Station", "id":"0x2", "name":"B", "lonlat":[11.0, 60.0]},
            {"class":"Line", "id":"0x100", "name":"Test Line", "code":"T1", "color":"0xff112233", "stops":[
                {"class":"Stop", "idx":0, "leg_distance":0, "station_id":"0x1", "arrival":0, "departure":60},
                {"class":"Stop", "idx":1, "leg_distance":1000, "station_id":"0x2", "arrival":120, "departure":180}
            ]}
        ]"#;

        let data = parse_nimby_json(json).unwrap();
        assert_eq!(data.lines.len(), 1);
        assert_eq!(data.lines[0].name, "Test Line");
        assert_eq!(data.lines[0].stops.len(), 2);
        assert_eq!(data.lines[0].stops[0].station_id, "0x1");
    }

    #[test]
    fn test_line_summary() {
        let json = r#"[
            {"class":"Station", "id":"0x1", "name":"A", "lonlat":[10.0, 59.0]},
            {"class":"Line", "id":"0x100", "name":"Test", "code":"T1", "color":"0xff112233", "stops":[
                {"class":"Stop", "idx":0, "leg_distance":0, "station_id":"0x1", "arrival":0, "departure":60},
                {"class":"Stop", "idx":1, "leg_distance":1000, "station_id":"0x0", "arrival":120, "departure":120}
            ]}
        ]"#;

        let data = parse_nimby_json(json).unwrap();
        let summaries = data.get_line_summaries();

        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].stop_count, 2);
        assert_eq!(summaries[0].station_count, 1); // 0x0 is not a station
        assert_eq!(summaries[0].color, "#332211"); // ABGR 0xff112233 -> RGB #332211
    }

    /// Environment variable pointing at a real NIMBY Rails export used by the
    /// integration-style tests below. When unset, those tests skip so clean
    /// checkouts (and CI) stay green without the large local fixture.
    const TIMETABLE_ENV: &str = "NIMBY_TIMETABLE_JSON";

    /// Read the real timetable export named by `TIMETABLE_ENV`, or `None` when
    /// the variable is unset or the file is missing.
    fn load_real_timetable() -> Option<String> {
        let Ok(path) = std::env::var(TIMETABLE_ENV) else {
            eprintln!("skipping: set {TIMETABLE_ENV} to a NIMBY export to run this test");
            return None;
        };
        match std::fs::read_to_string(&path) {
            Ok(json) => Some(json),
            Err(e) => {
                eprintln!("skipping: could not read {path}: {e}");
                None
            }
        }
    }

    #[test]
    fn test_r14_schedule_import() {
        let Some(json) = load_real_timetable() else {
            return;
        };

        let data = parse_nimby_json(&json).unwrap();

        // Find R14 line
        let r14 = data
            .lines
            .iter()
            .find(|l| l.name == "R14 Kongsvinger - Drammen")
            .expect("R14 not found");

        println!("R14 line id: {}", r14.id);
        println!("R14 stop count: {}", r14.stops.len());

        // First import infrastructure for all lines to build the graph
        let mut graph = RailwayGraph::default();
        let infra_config = NimbyImportConfig {
            create_infrastructure: true,
            selected_line_ids: None, // Import all for infrastructure
            ..Default::default()
        };
        let _ = import_nimby_lines(&data, &infra_config, &mut graph, 0, None).unwrap();

        println!(
            "Graph has {} nodes and {} edges",
            graph.graph.node_count(),
            graph.graph.edge_count()
        );

        // Now import just R14 as a line (using existing infrastructure)
        let config = NimbyImportConfig {
            create_infrastructure: false,
            selected_line_ids: Some(vec![r14.id.clone()]),
            ..Default::default()
        };
        let lines = import_nimby_lines(&data, &config, &mut graph, 0, None).unwrap();

        assert_eq!(lines.len(), 1);
        let line = &lines[0];

        println!("\n=== R14 Schedule Import Results ===");
        println!("Name: {}", line.name);
        println!("Forward route length: {}", line.forward_route.len());
        println!("Return route length: {}", line.return_route.len());
        println!("Schedule Mode: {:?}", line.schedule_mode);
        println!("Days of Week: {}", line.days_of_week.to_display_string());
        println!(
            "Frequency: {} seconds ({} min)",
            line.frequency.num_seconds(),
            line.frequency.num_minutes()
        );
        println!("First Departure: {}", line.first_departure.format("%H:%M"));
        println!("Last Departure: {}", line.last_departure.format("%H:%M"));
        println!(
            "Return First Departure: {}",
            line.return_first_departure.format("%H:%M")
        );
        println!(
            "Return Last Departure: {}",
            line.return_last_departure.format("%H:%M")
        );
        println!("Manual Departures: {}", line.manual_departures.len());

        // Show all manual departures with station names
        for (i, dep) in line.manual_departures.iter().enumerate() {
            let from_name = graph.get_station_name(dep.from_station).unwrap_or("?");
            let to_name = graph.get_station_name(dep.to_station).unwrap_or("?");
            println!(
                "  Manual {}: {} days={} from={} to={} train={:?}",
                i,
                dep.time.format("%H:%M"),
                dep.days_of_week.to_display_string(),
                from_name,
                to_name,
                dep.train_number
            );
        }

        // Basic sanity checks
        assert!(
            line.frequency.num_seconds() > 0,
            "Should have detected a frequency"
        );
        assert_eq!(line.frequency.num_minutes(), 60);

        // Departure times are in-game local time, i.e. include the schedule's
        // tz_delta_s (3600s for R14). The forward pattern base departs at :09;
        // with the +1h timezone offset applied this is 00:09 local (raw 23:09).
        assert_eq!(
            line.first_departure.format("%H:%M").to_string(),
            "00:09",
            "forward first departure should reflect tz_delta_s (+1h)"
        );
        assert_eq!(
            line.return_first_departure.format("%H:%M").to_string(),
            "06:30",
            "return first departure should reflect tz_delta_s (+1h)"
        );
    }

    #[test]
    fn test_find_station_prefers_external_id_over_duplicate_name() {
        use crate::models::{Node, StationNode};

        // Two nodes share the name "Sinsen" but have different external ids.
        let mut graph = RailwayGraph::default();
        let make = |name: &str, ext: &str| {
            Node::Station(StationNode {
                name: name.to_string(),
                external_id: Some(ext.to_string()),
                lonlat: None,
                position: Some((0.0, 0.0)),
                passing_loop: false,
                platforms: vec![],
                label_position: None,
            })
        };
        let sinsen_rail = graph.graph.add_node(make("Sinsen", "0x10"));
        let sinsen_metro = graph.graph.add_node(make("Sinsen", "0x20"));

        let data = NimbyImportData {
            company_name: "T".to_string(),
            stations: [
                (
                    "0x10".to_string(),
                    NimbyStation {
                        id: "0x10".to_string(),
                        name: "Sinsen".to_string(),
                        lonlat: (0.0, 0.0),
                    },
                ),
                (
                    "0x20".to_string(),
                    NimbyStation {
                        id: "0x20".to_string(),
                        name: "Sinsen".to_string(),
                        lonlat: (0.0, 0.0),
                    },
                ),
            ]
            .into_iter()
            .collect(),
            lines: Vec::new(),
            schedules: Vec::new(),
            clock_epoch_s: None,
        };

        // Schedules mode (create_if_missing=false): binding "0x20" must resolve
        // to the metro node, not the first name match (rail).
        let idx = find_or_create_station(&mut graph, "0x20", &data, false, None).unwrap();
        assert_eq!(idx, sinsen_metro);
        assert_ne!(idx, sinsen_rail);
    }

    /// A stop at Stavanger as L5 lists it: platform 4, or 6 when 4 is taken.
    fn stavanger_stop(idx: usize) -> NimbyStop {
        let areas = |names: &[&str]| {
            names
                .iter()
                .map(|name| NimbyTrackArea { platform_name: (*name).to_string() })
                .collect()
        };
        NimbyStop {
            idx,
            leg_distance: 0.0,
            station_id: "0x1".to_string(),
            arrival: 1289,
            departure: 1319,
            areas: vec![areas(&["4S", "4", "4"]), areas(&["6S", "6", "6"])],
        }
    }

    #[test]
    fn a_leg_runs_its_edges_in_the_times_its_waypoints_give() {
        use crate::models::{Track, TrackDirection};
        // Hell - Skatval - Stjørdal, 4 km each in the project and 10 km in
        // the game, with a waypoint at half the distance reached after two
        // thirds of the five minutes.
        let mut graph = RailwayGraph::default();
        let mut station = |name: &str| graph.add_or_get_station(name.to_string());
        let (hell, skatval, stjordal) = (station("Hell"), station("Skatval"), station("Stjørdal"));
        let single = || vec![Track { direction: TrackDirection::Bidirectional }];
        let north = graph.add_track(hell, skatval, single(), Some(4.0));
        let south = graph.add_track(skatval, stjordal, single(), Some(4.0));
        let stop = |station_id: &str, leg_distance: f64, arrival: i64, departure: i64| NimbyStop {
            idx: 0,
            leg_distance,
            station_id: station_id.to_string(),
            arrival,
            departure,
            areas: Vec::new(),
        };
        let stops = [
            stop("0x1", 0.0, 0, 0),
            stop("0x0", 5000.0, 200, 200),
            stop("0x2", 5000.0, 300, 330),
        ];
        let durations = |profile: Vec<(f64, f64)>| {
            let leg = Leg {
                from: hell,
                origin_platform: 0,
                destination_platform: 0,
                travel: Some(Duration::seconds(300)),
                wait: Duration::zero(),
                stop: Some(2),
                alternatives: AlternativePlatforms::default(),
                profile,
            };
            leg_segments(&graph, &[north, south], &leg, TrackHandedness::RightHand)
                .iter()
                .map(|segment| segment.duration.map(|d| d.num_seconds()))
                .collect::<Vec<_>>()
        };

        assert_eq!(leg_profile(&stops), [(0.0, 0.0), (5000.0, 200.0), (10000.0, 300.0)]);
        assert_eq!(durations(leg_profile(&stops)), [Some(200), Some(100)]);
        assert_eq!(durations(leg_profile(&[stops[0].clone(), stops[2].clone()])), [Some(150), Some(150)]);
    }

    #[test]
    fn a_wait_at_a_waypoint_by_a_passing_loop_is_a_wait_there() {
        use crate::models::{Track, TrackDirection};
        // Hell - Skatval - Stjørdal as above, the waypoint 400 m short of
        // Skatval in the game, where the train waits a minute.
        let mut graph = RailwayGraph::default();
        let mut station = |name: &str| graph.add_or_get_station(name.to_string());
        let (hell, skatval, stjordal) = (station("Hell"), station("Skatval"), station("Stjørdal"));
        let single = || vec![Track { direction: TrackDirection::Bidirectional }];
        let north = graph.add_track(hell, skatval, single(), Some(4.0));
        let south = graph.add_track(skatval, stjordal, single(), Some(4.0));
        let stop = |station_id: &str, leg_distance: f64, arrival: i64, departure: i64| NimbyStop {
            idx: 0,
            leg_distance,
            station_id: station_id.to_string(),
            arrival,
            departure,
            areas: Vec::new(),
        };
        let stops = [stop("0x1", 0.0, 0, 0), stop("0x0", 4600.0, 150, 210), stop("0x2", 5400.0, 300, 300)];
        let leg = Leg {
            from: hell,
            origin_platform: 0,
            destination_platform: 0,
            travel: Some(Duration::seconds(300)),
            wait: Duration::zero(),
            stop: Some(2),
            alternatives: AlternativePlatforms::default(),
            profile: leg_profile(&stops),
        };
        let timing: Vec<(i64, i64)> = leg_segments(&graph, &[north, south], &leg, TrackHandedness::RightHand)
            .iter()
            .map(|s| (s.duration.map_or(-1, |d| d.num_seconds()), s.wait_time.num_seconds()))
            .collect();
        assert_eq!(timing, [(150, 60), (90, 0)]);
    }

    #[test]
    fn a_leg_through_a_loop_takes_the_loop_track_for_its_direction() {
        use crate::models::{Platform, Track, TrackDirection};
        let mut graph = RailwayGraph::default();
        let mut station = |name: &str, platforms: usize, passing_loop: bool| {
            let node = graph.add_or_get_station(name.to_string());
            let station = graph.graph[node].as_station_mut().unwrap();
            station.passing_loop = passing_loop;
            station.platforms = (1..=platforms)
                .map(|n| Platform { name: n.to_string(), length_m: None, arrive_from: Vec::new() })
                .collect();
            node
        };
        let (hell, skatval, stjordal) =
            (station("Hell", 3, false), station("Skatval", 2, true), station("Stjørdal", 4, false));
        let single = || vec![Track { direction: TrackDirection::Bidirectional }];
        let north = graph.add_track(hell, skatval, single(), Some(4.0));
        let south = graph.add_track(skatval, stjordal, single(), Some(5.0));
        let leg = |from| Leg {
            from,
            origin_platform: 2,
            destination_platform: 3,
            travel: None,
            wait: Duration::zero(),
            stop: Some(1),
            alternatives: AlternativePlatforms { origin: vec![1], destination: vec![0] },
            profile: Vec::new(),
        };
        let platforms = |segments: &[RouteSegment]| -> Vec<(usize, usize, AlternativePlatforms)> {
            segments
                .iter()
                .map(|s| (s.origin_platform, s.destination_platform, s.alternative_platforms.clone()))
                .collect()
        };
        let alternatives = |origin: &[usize], destination: &[usize]| AlternativePlatforms {
            origin: origin.to_vec(),
            destination: destination.to_vec(),
        };

        let outbound = leg_segments(&graph, &[north, south], &leg(hell), TrackHandedness::RightHand);
        assert_eq!(
            platforms(&outbound),
            [(2, 1, alternatives(&[1], &[0])), (1, 3, alternatives(&[0], &[0]))],
            "right-hand running arrives on the loop's last track"
        );
        let inbound = leg_segments(&graph, &[south, north], &leg(stjordal), TrackHandedness::RightHand);
        assert_eq!(
            platforms(&inbound),
            [(2, 0, alternatives(&[1], &[1])), (0, 3, alternatives(&[1], &[0]))],
            "the other direction takes the first track"
        );
    }

    #[test]
    fn a_stop_lists_its_platform_first_and_then_its_alternatives() {
        assert_eq!(stop_platform_names(&stavanger_stop(8)), ["4", "6"]);
        let repeated = NimbyStop {
            areas: vec![
                vec![NimbyTrackArea { platform_name: "7S".to_string() }],
                vec![NimbyTrackArea { platform_name: "7N".to_string() }],
                Vec::new(),
            ],
            ..stavanger_stop(8)
        };
        assert_eq!(stop_platform_names(&repeated), ["7"]);
        let none = NimbyStop { areas: Vec::new(), ..stavanger_stop(8) };
        assert!(stop_platform_names(&none).is_empty());
    }

    #[test]
    fn both_directions_of_a_turnaround_stop_at_its_first_platform() {
        let mut graph = RailwayGraph::default();
        let station = graph.add_or_get_station("Stavanger".to_string());
        for stop in [stavanger_stop(8), stavanger_stop(9)] {
            let (platform, alternatives) = platforms_at(&mut graph, station, &stop);
            let names: Vec<String> = std::iter::once(platform)
                .chain(alternatives)
                .map(|index| graph.graph[station].as_station().unwrap().platforms[index].name.clone())
                .collect();
            assert_eq!(names, ["4", "6"]);
        }
    }

    /// A direction schedule with departures at each time of day on every
    /// day of the week.
    fn every_day(times: &[i64]) -> DirectionSchedule {
        let run_ref = ExternalRunRef {
            schedule_id: "0x6000000000001".to_string(),
            shift_id: "0x1dc1e0d".to_string(),
            run_index: 0,
            enter_stop_idx: None,
            exit_stop_idx: None,
        };
        let mut schedule = DirectionSchedule::new();
        for day in 0..7 {
            for &time in times {
                schedule.add_departure(day * SECONDS_PER_DAY + time, &run_ref);
            }
        }
        schedule.finalize();
        schedule
    }

    #[test]
    fn a_series_holds_only_departures_at_the_exact_headway() {
        // 10:16 is a minute off the 2-hour series from 06:15; it must not
        // be pulled onto the series as 10:15.
        let hour = 3600;
        let schedule = every_day(&[6 * hour + 900, 8 * hour + 900, 10 * hour + 960]);
        let (series, count) = schedule
            .longest_series(crate::models::DaysOfWeek::ALL_DAYS, 2 * hour)
            .expect("a series");
        assert_eq!(
            (series.first, series.last, count),
            (6 * hour + 900, 8 * hour + 900, 2)
        );
        assert!(!series.contains(10 * hour + 960));
        assert!(
            !series.contains(10 * hour + 900),
            "10:15 is not a departure"
        );
    }

    #[test]
    fn test_station_count_excludes_depots() {
        let json = r#"[
            {"class":"Station", "id":"0x1", "name":"A", "lonlat":[10.0, 59.0]},
            {"class":"Station", "id":"0x2", "name":"B [DEP]", "lonlat":[10.0, 59.0]},
            {"class":"Station", "id":"0x3", "name":"C", "lonlat":[11.0, 60.0]},
            {"class":"Line", "id":"0x100", "name":"Test", "code":"T1", "color":"0xff112233", "stops":[
                {"class":"Stop", "idx":0, "leg_distance":0, "station_id":"0x1", "arrival":0, "departure":60},
                {"class":"Stop", "idx":1, "leg_distance":1000, "station_id":"0x2", "arrival":120, "departure":120},
                {"class":"Stop", "idx":2, "leg_distance":1000, "station_id":"0x3", "arrival":240, "departure":300}
            ]}
        ]"#;

        let data = parse_nimby_json(json).unwrap();
        let summaries = data.get_line_summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].stop_count, 3);
        // Depot stop (B [DEP]) is excluded from the station count.
        assert_eq!(summaries[0].station_count, 2);
    }

    #[test]
    fn test_selected_line_ids_none_vs_empty() {
        let json = r#"[
            {"class":"Station", "id":"0x1", "name":"A", "lonlat":[10.0, 59.0]},
            {"class":"Station", "id":"0x2", "name":"B", "lonlat":[11.0, 60.0]},
            {"class":"Line", "id":"0x100", "name":"L1", "code":"L1", "color":"0xff112233", "stops":[
                {"class":"Stop", "idx":0, "leg_distance":0, "station_id":"0x1", "arrival":0, "departure":60},
                {"class":"Stop", "idx":1, "leg_distance":1000, "station_id":"0x2", "arrival":120, "departure":180}
            ]}
        ]"#;
        let data = parse_nimby_json(json).unwrap();

        // Empty selection imports nothing (infrastructure mode creates no nodes).
        let mut graph_empty = RailwayGraph::default();
        let cfg_empty = NimbyImportConfig {
            create_infrastructure: true,
            selected_line_ids: Some(Vec::new()),
            ..Default::default()
        };
        import_nimby_lines(&data, &cfg_empty, &mut graph_empty, 0, None).unwrap();
        assert_eq!(
            graph_empty.graph.node_count(),
            0,
            "empty selection must import nothing"
        );

        // None imports all lines.
        let mut graph_all = RailwayGraph::default();
        let cfg_all = NimbyImportConfig {
            create_infrastructure: true,
            selected_line_ids: None,
            ..Default::default()
        };
        import_nimby_lines(&data, &cfg_all, &mut graph_all, 0, None).unwrap();
        assert!(
            graph_all.graph.node_count() >= 2,
            "None must import all lines"
        );
    }

    #[test]
    fn test_last_departure_excludes_off_pattern() {
        // Hourly pattern at :00 for 05:00..=08:00, plus a single off-pattern
        // departure at 08:37.
        let base = 5 * 3600;
        let off_pattern = base + 3 * 3600 + 37 * 60; // 08:37
        let mut times: Vec<i64> = (0..=3).map(|hour| base + hour * 3600).collect();
        times.push(off_pattern);
        let schedule = every_day(&times);
        let pattern = find_auto_pattern(
            &schedule,
            &DirectionSchedule::new(),
            crate::models::DaysOfWeek::ALL_DAYS,
            false,
        )
        .expect("hourly pattern");

        assert_eq!(pattern.forward.headway, 3600);
        // last_departure is the last ON-pattern departure (08:00), not 08:37.
        assert_eq!(pattern.forward.last, base + 3 * 3600);
        assert!(
            !pattern.forward.contains(off_pattern),
            "08:37 is off-pattern and would be emitted as a manual departure only"
        );
    }

    /// NIMBY data for a 3-station line A -> B -> C used by the update tests.
    fn three_station_nimby_data() -> NimbyImportData {
        let nimby_station = |id: &str, name: &str| {
            (
                id.to_string(),
                NimbyStation {
                    id: id.to_string(),
                    name: name.to_string(),
                    lonlat: (0.0, 0.0),
                },
            )
        };
        let nimby_stop = |idx: usize, id: &str, leg: f64, arr: i64| NimbyStop {
            idx,
            leg_distance: leg,
            station_id: id.to_string(),
            arrival: arr,
            departure: arr + 60,
            areas: Vec::new(),
        };
        NimbyImportData {
            company_name: "Test".to_string(),
            stations: [
                nimby_station("0x1", "Station A"),
                nimby_station("0x2", "Station B"),
                nimby_station("0x3", "Station C"),
            ]
            .into_iter()
            .collect(),
            schedules: Vec::new(),
            lines: vec![NimbyLine {
                id: "0x100".to_string(),
                name: "Test Line".to_string(),
                code: "T1".to_string(),
                color: "0xffff0000".to_string(),
                stops: vec![
                    nimby_stop(0, "0x1", 0.0, 0),
                    nimby_stop(1, "0x2", 10000.0, 360),
                    nimby_stop(2, "0x3", 10000.0, 720),
                ],
            }],
            clock_epoch_s: None,
        }
    }

    /// The destination station name of a route segment (via its edge endpoint).
    fn dest_name(graph: &RailwayGraph, seg: &RouteSegment) -> String {
        let (_, to) = graph
            .graph
            .edge_endpoints(EdgeIndex::new(seg.edge_index))
            .unwrap();
        graph.graph[to].display_name()
    }

    #[test]
    fn test_update_existing_line_with_passing_loop() {
        use crate::models::{
            Line, Node, Platform, RouteSegment, StationNode, Track, TrackDirection,
        };
        use chrono::Duration;

        // Create a simple graph: A -- B -- C
        let mut graph = RailwayGraph::default();

        let mut station = |name: &str, ext: &str, x: f64| {
            graph.graph.add_node(Node::Station(StationNode {
                name: name.to_string(),
                external_id: Some(ext.to_string()),
                lonlat: None,
                position: Some((x, 0.0)),
                passing_loop: false,
                platforms: vec![],
                label_position: None,
            }))
        };
        let station_a = station("Station A", "0x1", 0.0);
        let station_b = station("Station B", "0x2", 100.0);
        let station_c = station("Station C", "0x3", 200.0);

        // Create edges A-B and B-C
        let tracks = vec![Track {
            direction: TrackDirection::Bidirectional,
        }];
        let edge_ab = graph.add_track(station_a, station_b, tracks.clone(), Some(10.0));
        let edge_bc = graph.add_track(station_b, station_c, tracks.clone(), Some(10.0));

        // Build a route segment referencing `edge` with the given wait time.
        let segment = |edge: EdgeIndex, wait_min: i64| RouteSegment {
            edge_index: edge.index(),
            track_index: 0,
            origin_platform: 0,
            destination_platform: 0,
            duration: Some(Duration::minutes(5)),
            wait_time: Duration::minutes(wait_min),
            external_stop_idx: None,
            alternative_platforms: AlternativePlatforms::default(),
        };

        // Create an existing line A -> B -> C with custom wait times
        let mut existing_line = Line::create_from_ids(&["Test Line".to_string()], 0)
            .into_iter()
            .next()
            .unwrap();
        existing_line.code = "T1".to_string();
        existing_line.sync_routes = false;
        existing_line.forward_route = vec![
            segment(edge_ab, 2), // Custom wait time at B
            segment(edge_bc, 3), // Custom wait time at C
        ];

        // Verify initial state
        assert_eq!(existing_line.forward_route.len(), 2);
        assert_eq!(existing_line.forward_route[0].wait_time.num_minutes(), 2);
        assert_eq!(existing_line.forward_route[1].wait_time.num_minutes(), 3);

        // Now add a passing loop between A and B (split edge_ab into two edges)
        let passing_loop = graph.graph.add_node(Node::Station(StationNode {
            name: "Passing Loop".to_string(),
            external_id: None,
            lonlat: None,
            position: Some((50.0, 0.0)),
            passing_loop: true,
            platforms: vec![
                Platform {
                    name: "1".to_string(),
                    length_m: None,
                    arrive_from: Vec::new(),
                },
                Platform {
                    name: "2".to_string(),
                    length_m: None,
                    arrive_from: Vec::new(),
                },
            ],
            label_position: None,
        }));

        // Remove old edge and create two new edges
        graph.graph.remove_edge(edge_ab);
        let _edge_a_loop = graph.add_track(station_a, passing_loop, tracks.clone(), Some(5.0));
        let _edge_loop_b = graph.add_track(passing_loop, station_b, tracks.clone(), Some(5.0));

        // Now the graph is: A -- PassingLoop -- B -- C
        // The line's route still references the old edge_ab which is now invalid

        let nimby_data = three_station_nimby_data();

        let config = NimbyImportConfig {
            create_infrastructure: false,
            update_existing: true,
            ..Default::default()
        };

        let mut edge_map = HashMap::new();

        // Update the existing line
        let result = update_existing_line(
            &mut existing_line,
            &nimby_data.lines[0],
            &nimby_data,
            &config,
            &mut graph,
            &mut edge_map,
        );

        assert!(result.is_ok(), "Update should succeed: {result:?}");

        // Route now goes through the passing loop: A->Loop, Loop->B, B->C
        assert_eq!(
            existing_line.forward_route.len(),
            3,
            "Should have 3 segments (A->Loop, Loop->B, B->C)"
        );

        // The stale A->B segment index now resolves to the reused A->Loop slot, so
        // its custom wait lands on the passing loop and is skipped. B takes the
        // NIMBY timing (1 minute); C keeps its custom wait.
        let seg_to_b = &existing_line.forward_route[1]; // Loop -> B
        assert_eq!(dest_name(&graph, seg_to_b), "Station B");
        assert_eq!(
            seg_to_b.wait_time.num_minutes(),
            1,
            "Wait time at B should fall back to the NIMBY timing"
        );

        let seg_to_c = &existing_line.forward_route[2]; // B -> C
        assert_eq!(dest_name(&graph, seg_to_c), "Station C");
        assert_eq!(
            seg_to_c.wait_time.num_minutes(),
            3,
            "Wait time at C should be preserved"
        );

        let seg_to_loop = &existing_line.forward_route[0]; // A -> Loop
        assert_eq!(dest_name(&graph, seg_to_loop), "Passing Loop");

        // The user sets a custom wait at B on the rerouted line.
        existing_line.forward_route[1].wait_time = Duration::minutes(2);

        // Second update pass: the route already contains the passing-loop
        // segment (A->Loop, Loop->B, B->C), so segment count differs from stop
        // count. The line now has an import baseline, so only B, edited since
        // the first pass, keeps its wait; C takes the export's.
        let result2 = update_existing_line(
            &mut existing_line,
            &nimby_data.lines[0],
            &nimby_data,
            &config,
            &mut graph,
            &mut edge_map,
        );
        assert!(result2.is_ok(), "Second update should succeed: {result2:?}");

        assert_eq!(
            existing_line.forward_route.len(),
            3,
            "Route should still have 3 segments after the second pass"
        );

        let seg_to_b = &existing_line.forward_route[1];
        assert_eq!(dest_name(&graph, seg_to_b), "Station B");
        assert_eq!(
            seg_to_b.wait_time.num_minutes(),
            2,
            "Wait time at B must stay 2 after the second pass (not shifted from C)"
        );

        let seg_to_c = &existing_line.forward_route[2];
        assert_eq!(dest_name(&graph, seg_to_c), "Station C");
        assert_eq!(
            seg_to_c.wait_time.num_minutes(),
            1,
            "C was not edited since the first pass, so the export's wait wins"
        );
    }

    #[test]
    fn test_update_preserves_wait_times_for_duplicate_station_names() {
        use crate::models::{Line, Node, RouteSegment, StationNode, Track, TrackDirection};
        use chrono::Duration;

        // Two distinct stations share the display name "Nygård" (the real Bybanen 1
        // case). A name key would collide; the external-id key must not.
        let mut graph = RailwayGraph::default();
        let mut station = |name: &str, ext: &str, x: f64| {
            graph.graph.add_node(Node::Station(StationNode {
                name: name.to_string(),
                external_id: Some(ext.to_string()),
                lonlat: None,
                position: Some((x, 0.0)),
                passing_loop: false,
                platforms: vec![],
                label_position: None,
            }))
        };
        let start = station("Start", "0x1", 0.0);
        let nygard_a = station("Nygård", "0x2", 100.0);
        let nygard_b = station("Nygård", "0x3", 200.0);

        let tracks = vec![Track {
            direction: TrackDirection::Bidirectional,
        }];
        let edge_1 = graph.add_track(start, nygard_a, tracks.clone(), Some(10.0));
        let edge_2 = graph.add_track(nygard_a, nygard_b, tracks.clone(), Some(10.0));

        let segment = |edge: EdgeIndex, wait_min: i64| RouteSegment {
            edge_index: edge.index(),
            track_index: 0,
            origin_platform: 0,
            destination_platform: 0,
            duration: Some(Duration::minutes(5)),
            wait_time: Duration::minutes(wait_min),
            external_stop_idx: None,
            alternative_platforms: AlternativePlatforms::default(),
        };

        let mut existing_line = Line::create_from_ids(&["Bybanen 1".to_string()], 0)
            .into_iter()
            .next()
            .unwrap();
        existing_line.code = "B1".to_string();
        existing_line.sync_routes = false;
        // Two different custom wait times at the two same-named Nygård stops.
        existing_line.forward_route = vec![segment(edge_1, 2), segment(edge_2, 4)];

        let nimby_station = |id: &str, name: &str| {
            (
                id.to_string(),
                NimbyStation {
                    id: id.to_string(),
                    name: name.to_string(),
                    lonlat: (0.0, 0.0),
                },
            )
        };
        let nimby_stop = |idx: usize, id: &str, leg: f64, arr: i64| NimbyStop {
            idx,
            leg_distance: leg,
            station_id: id.to_string(),
            arrival: arr,
            departure: arr + 60,
            areas: Vec::new(),
        };
        let nimby_data = NimbyImportData {
            company_name: "Test".to_string(),
            stations: [
                nimby_station("0x1", "Start"),
                nimby_station("0x2", "Nygård"),
                nimby_station("0x3", "Nygård"),
            ]
            .into_iter()
            .collect(),
            schedules: Vec::new(),
            lines: vec![NimbyLine {
                id: "0x100".to_string(),
                name: "Bybanen 1".to_string(),
                code: "B1".to_string(),
                color: "0xffff0000".to_string(),
                stops: vec![
                    nimby_stop(0, "0x1", 0.0, 0),
                    nimby_stop(1, "0x2", 10000.0, 360),
                    nimby_stop(2, "0x3", 10000.0, 720),
                ],
            }],
            clock_epoch_s: None,
        };

        let config = NimbyImportConfig {
            create_infrastructure: false,
            update_existing: true,
            ..Default::default()
        };
        let mut edge_map = HashMap::new();

        let result = update_existing_line(
            &mut existing_line,
            &nimby_data.lines[0],
            &nimby_data,
            &config,
            &mut graph,
            &mut edge_map,
        );
        assert!(result.is_ok(), "Update should succeed: {result:?}");

        assert_eq!(existing_line.forward_route.len(), 2);

        // Both same-named stations keep their own wait time; neither overwrites
        // the other.
        let (_, first_dest) = graph
            .graph
            .edge_endpoints(EdgeIndex::new(existing_line.forward_route[0].edge_index))
            .unwrap();
        let (_, second_dest) = graph
            .graph
            .edge_endpoints(EdgeIndex::new(existing_line.forward_route[1].edge_index))
            .unwrap();
        assert_eq!(first_dest, nygard_a);
        assert_eq!(second_dest, nygard_b);
        assert_eq!(
            existing_line.forward_route[0].wait_time.num_minutes(),
            2,
            "First Nygård (0x2) must keep its 2-minute wait time"
        );
        assert_eq!(
            existing_line.forward_route[1].wait_time.num_minutes(),
            4,
            "Second Nygård (0x3) must keep its 4-minute wait time, not be overwritten"
        );
    }

    #[test]
    fn test_update_preserves_wait_times_on_reversed_return_route() {
        use crate::models::{Line, Node, RouteSegment, StationNode, Track, TrackDirection};
        use chrono::Duration;

        // A -> B -> C and back. The return route runs both edges against their
        // stored direction, so each segment ends at the edge source.
        let mut graph = RailwayGraph::default();
        let mut station = |name: &str, ext: &str, x: f64| {
            graph.graph.add_node(Node::Station(StationNode {
                name: name.to_string(),
                external_id: Some(ext.to_string()),
                lonlat: None,
                position: Some((x, 0.0)),
                passing_loop: false,
                platforms: vec![],
                label_position: None,
            }))
        };
        let station_a = station("Station A", "0x1", 0.0);
        let station_b = station("Station B", "0x2", 100.0);
        let station_c = station("Station C", "0x3", 200.0);

        let tracks = vec![Track {
            direction: TrackDirection::Bidirectional,
        }];
        let edge_ab = graph.add_track(station_a, station_b, tracks.clone(), Some(10.0));
        let edge_bc = graph.add_track(station_b, station_c, tracks, Some(10.0));

        let segment = |edge: EdgeIndex, wait_min: i64| RouteSegment {
            edge_index: edge.index(),
            track_index: 0,
            origin_platform: 0,
            destination_platform: 0,
            duration: Some(Duration::minutes(5)),
            wait_time: Duration::minutes(wait_min),
            external_stop_idx: None,
            alternative_platforms: AlternativePlatforms::default(),
        };

        let mut existing_line = Line::create_from_ids(&["Test Line".to_string()], 0)
            .into_iter()
            .next()
            .unwrap();
        existing_line.code = "T1".to_string();
        existing_line.sync_routes = false;
        existing_line.forward_route = vec![segment(edge_ab, 2), segment(edge_bc, 3)];
        existing_line.return_route = vec![segment(edge_bc, 2), segment(edge_ab, 5)];

        let mut nimby_data = three_station_nimby_data();
        let return_stops = [(3, "0x2", 1080), (4, "0x1", 1440)];
        nimby_data.lines[0]
            .stops
            .extend(return_stops.iter().map(|&(idx, id, arrival)| NimbyStop {
                idx,
                leg_distance: 10000.0,
                station_id: id.to_string(),
                arrival,
                departure: arrival + 60,
                areas: Vec::new(),
            }));

        let config = NimbyImportConfig {
            create_infrastructure: false,
            update_existing: true,
            ..Default::default()
        };
        let mut edge_map = HashMap::new();

        let result = update_existing_line(
            &mut existing_line,
            &nimby_data.lines[0],
            &nimby_data,
            &config,
            &mut graph,
            &mut edge_map,
        );
        assert!(result.is_ok(), "Update should succeed: {result:?}");

        let waits = |route: &[RouteSegment]| -> Vec<i64> {
            route.iter().map(|s| s.wait_time.num_minutes()).collect()
        };
        assert_eq!(
            waits(&existing_line.forward_route),
            vec![2, 3],
            "Forward waits at B and C must not take the return route's waits"
        );
        assert_eq!(
            waits(&existing_line.return_route),
            vec![2, 5],
            "Return waits at B and A must be preserved"
        );
    }

    #[test]
    fn test_apply_tz_delta_no_panic_on_extreme_values() {
        // Hostile i64 inputs from untrusted JSON must not overflow/panic.
        let out = apply_tz_delta(i64::MAX, i64::MAX);
        assert!((0..SECONDS_PER_WEEK).contains(&out));
        let out = apply_tz_delta(i64::MIN, i64::MIN);
        assert!((0..SECONDS_PER_WEEK).contains(&out));
    }

    #[test]
    fn test_apply_tz_delta_normal_offsets() {
        // Positive offset within the week.
        assert_eq!(apply_tz_delta(0, 3600), 3600);
        // Zero offset is identity within range.
        assert_eq!(apply_tz_delta(3600, 0), 3600);
        // Negative offset crossing the week start wraps via rem_euclid.
        assert_eq!(apply_tz_delta(0, -3600), SECONDS_PER_WEEK - 3600);
        // Offset larger than a week folds back into range.
        assert_eq!(apply_tz_delta(0, SECONDS_PER_WEEK + 100), 100);
    }

    #[test]
    fn test_auto_pattern_rejects_sub_five_minute_gaps() {
        // Gaps under 300s (4 minutes here) are too short to repeat.
        let schedule = every_day(&[0, 240, 480, 720]);
        let pattern = find_auto_pattern(
            &schedule,
            &DirectionSchedule::new(),
            crate::models::DaysOfWeek::ALL_DAYS,
            false,
        );
        assert!(pattern.is_none());
    }

    #[test]
    fn test_resolve_stop_to_node() {
        use crate::models::{Node, StationNode};

        // NIMBY line: waypoint, real station, depot, real station.
        let nimby_station = |id: &str, name: &str| {
            (
                id.to_string(),
                NimbyStation {
                    id: id.to_string(),
                    name: name.to_string(),
                    lonlat: (0.0, 0.0),
                },
            )
        };
        let nimby_stop = |idx: usize, id: &str| NimbyStop {
            idx,
            leg_distance: 0.0,
            station_id: id.to_string(),
            arrival: 0,
            departure: 0,
            areas: Vec::new(),
        };
        let data = NimbyImportData {
            company_name: "Test".to_string(),
            stations: [
                nimby_station("0x10", "Real A"),
                nimby_station("0x20", "Depot [DEP]"),
                nimby_station("0x30", "Real B"),
            ]
            .into_iter()
            .collect(),
            schedules: Vec::new(),
            lines: Vec::new(),
            clock_epoch_s: None,
        };
        let nimby_line = NimbyLine {
            id: "0x100".to_string(),
            name: "L".to_string(),
            code: "L".to_string(),
            color: "0xffff0000".to_string(),
            stops: vec![
                nimby_stop(0, "0x0"),  // waypoint
                nimby_stop(1, "0x10"), // real A
                nimby_stop(2, "0x20"), // depot
                nimby_stop(3, "0x30"), // real B
            ],
        };

        let mut graph = RailwayGraph::default();
        let mut station = |ext: &str, name: &str| {
            graph.graph.add_node(Node::Station(StationNode {
                name: name.to_string(),
                external_id: Some(ext.to_string()),
                lonlat: None,
                position: Some((0.0, 0.0)),
                passing_loop: false,
                platforms: vec![],
                label_position: None,
            }))
        };
        let node_a = station("0x10", "Real A");
        let node_b = station("0x30", "Real B");
        let station_id_to_node = build_station_id_to_node(&graph);

        // Waypoint at index 0, walking inward (toward the far end) reaches Real A.
        assert_eq!(
            resolve_stop_to_node(0, 3, &nimby_line, &data, &station_id_to_node),
            Some(node_a)
        );
        // Depot at index 2 is skipped; walking inward toward index 0 reaches Real A.
        assert_eq!(
            resolve_stop_to_node(2, 0, &nimby_line, &data, &station_id_to_node),
            Some(node_a)
        );
        // Depot at index 2 walking outward toward the end reaches Real B.
        assert_eq!(
            resolve_stop_to_node(2, 3, &nimby_line, &data, &station_id_to_node),
            Some(node_b)
        );
        // enter == exit on a waypoint yields None (nothing real to walk to).
        assert_eq!(
            resolve_stop_to_node(0, 0, &nimby_line, &data, &station_id_to_node),
            None
        );
        // enter == exit on a real station yields that station.
        assert_eq!(
            resolve_stop_to_node(1, 1, &nimby_line, &data, &station_id_to_node),
            Some(node_a)
        );
        // Out-of-range start index yields None.
        assert_eq!(
            resolve_stop_to_node(99, 99, &nimby_line, &data, &station_id_to_node),
            None
        );
    }

    #[test]
    fn imported_stations_keep_the_export_coordinates() {
        let json = r#"[
            {"class":"Station", "id":"0x1", "name":"Bergen", "lonlat":[5.3351, 60.3895]},
            {"class":"Station", "id":"0x2", "name":"Voss", "lonlat":[6.4157, 60.6289]},
            {"class":"Line", "id":"0x100", "name":"L1", "code":"L1", "color":"0xff112233", "stops":[
                {"class":"Stop", "idx":0, "leg_distance":0, "station_id":"0x1", "arrival":0, "departure":60},
                {"class":"Stop", "idx":1, "leg_distance":1000, "station_id":"0x2", "arrival":120, "departure":180}
            ]}
        ]"#;
        let data = parse_nimby_json(json).unwrap();
        let mut graph = RailwayGraph::default();
        let config = NimbyImportConfig {
            create_infrastructure: true,
            selected_line_ids: None,
            ..Default::default()
        };
        import_nimby_lines(&data, &config, &mut graph, 0, None).unwrap();
        let lonlat = |name: &str| {
            graph
                .graph
                .node_weights()
                .filter_map(Node::as_station)
                .find(|station| station.name == name)
                .and_then(|station| station.lonlat)
        };
        assert_eq!(lonlat("Bergen"), Some((5.3351, 60.3895)));
        assert_eq!(lonlat("Voss"), Some((6.4157, 60.6289)));
    }
}

//! NIMBY Rails JSON import module
//!
//! Parses NIMBY Rails export files and imports lines into the railway graph.

use chrono::Duration;
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

use crate::auto_layout::{self, GeographicHints};
use crate::constants::BASE_MIDNIGHT;
use crate::export::nimby::{route_timings, seconds_from_midnight};
use crate::models::{
    ExternalBaseline, ExternalRunGroup, ExternalRunRef, Line, Node, ProjectSettings, RailwayGraph,
    RouteSegment, Routes, ScheduleMode, StationNode, Stations, TrackHandedness, Tracks,
};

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

        // Apply geographic-aware layout only to new nodes (preserve existing positions)
        let geo_hints = build_geographic_hints(graph, data);
        log::info!(
            "NIMBY import: built geographic hints for {} stations",
            geo_hints.len()
        );

        let settings = ProjectSettings {
            default_node_distance_grid_squares: config.station_spacing / GRID_SIZE,
            ..Default::default()
        };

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
            Some(&geo_hints),
            &pinned_nodes,
            &edge_usage,
        );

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
    let mut forward_route: Vec<RouteSegment> = Vec::new();
    let mut prev_station: Option<(NodeIndex, &NimbyStop, usize)> = None; // (idx, stop, platform_idx)
    let mut first_stop_wait_time = Duration::zero();
    let mut forward_start_stop = 0;

    // Detect turnaround (furthest point before line starts returning)
    let turnaround_idx = detect_turnaround(&nimby_line.stops, data);

    // Track accumulated distance from skipped waypoints
    let mut accumulated_distance: f64 = 0.0;

    // Process stops to build route
    for (stop_idx, stop) in nimby_line.stops.iter().enumerate() {
        // Accumulate distance from waypoints
        if stop.station_id == "0x0" {
            accumulated_distance += stop.leg_distance;
            continue;
        }

        // Skip depots, but accumulate their distance
        if is_depot(data, &stop.station_id) {
            accumulated_distance += stop.leg_distance;
            continue;
        }

        // Total leg distance includes any skipped waypoints and depots
        let total_leg_distance = accumulated_distance + stop.leg_distance;
        accumulated_distance = 0.0; // Reset for next segment

        // Build connection context if we have a previous station
        let connection = prev_station.map(|(prev_idx, _, _)| ConnectionContext {
            from_node: prev_idx,
            leg_distance: total_leg_distance,
        });

        // Get or create station (with connection context for better matching)
        let station_idx = find_or_create_station(
            graph,
            &stop.station_id,
            data,
            config.create_infrastructure,
            connection.as_ref(),
        )?;

        // Add platform to station if present in stop data and get its index
        let platform_idx = get_platform_from_stop(stop, Direction::Forward).map_or(0, |name| {
            super::shared::get_or_add_platform(graph, station_idx, &name)
        });

        // Capture first stop wait time
        if prev_station.is_none() {
            first_stop_wait_time = Duration::seconds((stop.departure - stop.arrival).max(0));
            forward_start_stop = stop_idx;
        }

        // Create edge(s) and route segment(s) if we have a previous station
        if let Some((prev_idx, prev_stop, prev_platform_idx)) = prev_station {
            let Some(edges) =
                get_or_create_edges(graph, edge_map, prev_idx, station_idx, total_leg_distance)
            else {
                // No path found - skip this line
                log::warn!(
                    "NIMBY import: No path from {:?} to {:?} for line '{}', skipping",
                    graph.graph[prev_idx].display_name(),
                    graph.graph[station_idx].display_name(),
                    nimby_line.name
                );
                return Ok(None);
            };

            // Calculate total travel time for this leg
            let total_travel_secs = if stop.arrival > prev_stop.departure {
                stop.arrival - prev_stop.departure
            } else {
                60 // Default 1 minute if timing doesn't make sense
            };

            // Calculate wait time (departure - arrival) - only applies to last edge
            let wait_duration = Duration::seconds((stop.departure - stop.arrival).max(0));

            // Distribute travel time proportionally across edges based on distance
            let total_distance: f64 = edges
                .iter()
                .filter_map(|&e| graph.graph.edge_weight(e))
                .filter_map(|seg| seg.distance)
                .sum();

            // Set distance on new single edge if we have distance data and it's not already set
            let should_set_distance = edges.len() == 1
                && total_leg_distance > 0.0
                && graph
                    .graph
                    .edge_weight(edges[0])
                    .is_some_and(|s| s.distance.is_none());
            if should_set_distance {
                if let Some(track_segment) = graph.graph.edge_weight_mut(edges[0]) {
                    track_segment.distance = Some(total_leg_distance / METERS_PER_KM);
                }
            }

            // Track remaining time for multi-edge paths to avoid truncation loss
            let mut remaining_secs = total_travel_secs;

            let mut at_node = prev_idx;
            for (i, &edge_idx) in edges.iter().enumerate() {
                let is_last = i == edges.len() - 1;

                // Calculate travel time for this edge
                #[allow(clippy::cast_precision_loss, clippy::cast_possible_wrap)]
                let edge_duration = if edges.len() == 1 {
                    // Single edge: use exact NIMBY timing (no distribution needed)
                    Duration::seconds(total_travel_secs)
                } else if is_last {
                    // Last edge gets remaining time (avoids truncation loss)
                    Duration::seconds(remaining_secs)
                } else if total_distance > 0.0 {
                    // Distribute proportionally by distance
                    let edge_dist = graph
                        .graph
                        .edge_weight(edge_idx)
                        .and_then(|s| s.distance)
                        .unwrap_or(1.0);
                    #[allow(clippy::cast_possible_truncation)]
                    let secs = (total_travel_secs as f64 * edge_dist / total_distance) as i64;
                    remaining_secs -= secs;
                    Duration::seconds(secs)
                } else {
                    // Equal distribution if no distance info
                    #[allow(clippy::cast_possible_truncation)]
                    let secs = total_travel_secs / edges.len() as i64;
                    remaining_secs -= secs;
                    Duration::seconds(secs)
                };

                let (traveling_backward, next_node) = step_along_edge(graph, edge_idx, at_node);
                at_node = next_node;
                let track_index = graph.select_track_for_direction(edge_idx, traveling_backward);

                forward_route.push(RouteSegment {
                    edge_index: edge_idx.index(),
                    track_index,
                    origin_platform: prev_platform_idx,
                    destination_platform: platform_idx,
                    duration: Some(edge_duration),
                    wait_time: if is_last {
                        wait_duration
                    } else {
                        Duration::zero()
                    },
                    external_stop_idx: is_last.then_some(stop_idx),
                });
            }
        }

        prev_station = Some((station_idx, stop, platform_idx));

        // If we've reached turnaround point, stop forward route here
        if turnaround_idx == Some(stop_idx) {
            break;
        }
    }

    // Need at least one route segment
    if forward_route.is_empty() {
        return Ok(None);
    }

    // Create line with forward route
    let line_color = parse_nimby_color(&nimby_line.color);
    let line_code = if nimby_line.code.is_empty() {
        nimby_line.name.clone()
    } else {
        nimby_line.code.clone()
    };

    // Build return route if there's a turnaround
    let (return_route, return_route_first_wait, return_start_stop) =
        if let Some(turnaround) = turnaround_idx {
            build_return_route(&nimby_line.stops, turnaround, data, config, graph, edge_map)?
        } else {
            (Vec::new(), Duration::zero(), None)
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
        forward_route,
        return_route,
        sync_routes: false, // Don't sync since we built both routes
        auto_train_number_format: "{line} {seq:04}".to_string(),
        default_wait_time: Duration::seconds(30),
        first_stop_wait_time,
        return_first_stop_wait_time: return_route_first_wait,
        #[allow(clippy::cast_precision_loss)]
        sort_index: Some(color_seed as f64),
        sync_departure_offsets: false,
        folder_id: None,
        style: crate::models::LineStyle::default(),
        forward_turnaround: turnaround_idx.is_some(),
        return_turnaround: turnaround_idx.is_some(),
        external_id: Some(nimby_line.id.clone()),
        external_departures: Vec::new(),
        train_length_m: None,
        min_turnaround_s: None,
        fleet_in_save: None,
        external_template: stop_template(nimby_line),
        external_baseline: None,
    };

    // Import schedule data from NIMBY schedules
    let max_stop_idx = nimby_line.stops.len().saturating_sub(1);
    let schedule = import_schedule_for_line(
        &mut line,
        nimby_line,
        turnaround_idx,
        max_stop_idx,
        data,
        graph,
    );
    line.external_baseline = external_baseline(
        &line,
        graph,
        forward_start_stop,
        return_start_stop,
        schedule,
    );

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
fn segment_destinations(route: &[RouteSegment], graph: &RailwayGraph) -> Vec<Option<NodeIndex>> {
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

/// Update an existing line's routes with new stops and timing from NIMBY data,
/// while preserving the existing wait times at stations.
#[allow(clippy::too_many_lines)]
fn update_existing_line(
    existing_line: &mut Line,
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
    config: &NimbyImportConfig,
    graph: &mut RailwayGraph,
    edge_map: &mut HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>>,
) -> Result<(), String> {
    // Build a map of stable station key -> wait_time from existing routes.
    //
    // The key is the station's external id (falling back to a node-derived key),
    // so stations that share a display name keep distinct wait times. Each
    // segment's destination is read from its live edge endpoint.
    let mut wait_time_map: HashMap<String, Duration> = HashMap::new();

    collect_segment_wait_times(&existing_line.forward_route, graph, &mut wait_time_map);

    if detect_turnaround(&nimby_line.stops, data).is_some() {
        collect_segment_wait_times(&existing_line.return_route, graph, &mut wait_time_map);
    }

    // Build new routes using the same logic as import_single_line
    let mut forward_route: Vec<RouteSegment> = Vec::new();
    let mut prev_station: Option<(NodeIndex, &NimbyStop, usize)> = None;
    let mut first_stop_wait_time = Duration::zero();

    let turnaround_idx = detect_turnaround(&nimby_line.stops, data);
    let mut accumulated_distance: f64 = 0.0;

    for (stop_idx, stop) in nimby_line.stops.iter().enumerate() {
        if stop.station_id == "0x0" {
            accumulated_distance += stop.leg_distance;
            continue;
        }

        if is_depot(data, &stop.station_id) {
            accumulated_distance += stop.leg_distance;
            continue;
        }

        let total_leg_distance = accumulated_distance + stop.leg_distance;
        accumulated_distance = 0.0;

        let connection = prev_station.map(|(prev_idx, _, _)| ConnectionContext {
            from_node: prev_idx,
            leg_distance: total_leg_distance,
        });

        let station_idx = find_or_create_station(
            graph,
            &stop.station_id,
            data,
            config.create_infrastructure,
            connection.as_ref(),
        )?;

        let platform_idx = get_platform_from_stop(stop, Direction::Forward).map_or(0, |name| {
            super::shared::get_or_add_platform(graph, station_idx, &name)
        });

        if prev_station.is_none() {
            first_stop_wait_time = Duration::seconds((stop.departure - stop.arrival).max(0));
        }

        if let Some((prev_idx, prev_stop, prev_platform_idx)) = prev_station {
            let Some(edges) =
                get_or_create_edges(graph, edge_map, prev_idx, station_idx, total_leg_distance)
            else {
                return Err(format!(
                    "No path from {:?} to {:?} for line '{}'",
                    graph.graph[prev_idx].display_name(),
                    graph.graph[station_idx].display_name(),
                    nimby_line.name
                ));
            };

            let total_travel_secs = if stop.arrival > prev_stop.departure {
                stop.arrival - prev_stop.departure
            } else {
                60
            };

            // Use preserved wait time if available, otherwise use NIMBY timing
            let nimby_wait = Duration::seconds((stop.departure - stop.arrival).max(0));
            let wait_duration = wait_time_map
                .get(&station_wait_key(graph, station_idx))
                .copied()
                .unwrap_or(nimby_wait);

            let total_distance: f64 = edges
                .iter()
                .filter_map(|&e| graph.graph.edge_weight(e))
                .filter_map(|seg| seg.distance)
                .sum();

            let mut remaining_secs = total_travel_secs;

            let mut at_node = prev_idx;
            for (i, &edge_idx) in edges.iter().enumerate() {
                let is_last = i == edges.len() - 1;

                #[allow(clippy::cast_precision_loss, clippy::cast_possible_wrap)]
                let edge_duration = if edges.len() == 1 {
                    Duration::seconds(total_travel_secs)
                } else if is_last {
                    Duration::seconds(remaining_secs)
                } else if total_distance > 0.0 {
                    let edge_dist = graph
                        .graph
                        .edge_weight(edge_idx)
                        .and_then(|s| s.distance)
                        .unwrap_or(1.0);
                    #[allow(clippy::cast_possible_truncation)]
                    let secs = (total_travel_secs as f64 * edge_dist / total_distance) as i64;
                    remaining_secs -= secs;
                    Duration::seconds(secs)
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    let secs = total_travel_secs / edges.len() as i64;
                    remaining_secs -= secs;
                    Duration::seconds(secs)
                };

                let (traveling_backward, next_node) = step_along_edge(graph, edge_idx, at_node);
                at_node = next_node;
                let track_index = graph.select_track_for_direction(edge_idx, traveling_backward);

                forward_route.push(RouteSegment {
                    edge_index: edge_idx.index(),
                    track_index,
                    origin_platform: prev_platform_idx,
                    destination_platform: platform_idx,
                    duration: Some(edge_duration),
                    wait_time: if is_last {
                        wait_duration
                    } else {
                        Duration::zero()
                    },
                    external_stop_idx: is_last.then_some(stop_idx),
                });
            }
        }

        prev_station = Some((station_idx, stop, platform_idx));

        if turnaround_idx == Some(stop_idx) {
            break;
        }
    }

    if forward_route.is_empty() {
        return Err(format!(
            "No valid route built for line '{}'",
            nimby_line.name
        ));
    }

    // Build return route if there's a turnaround
    let (return_route, return_route_first_wait) = if let Some(turnaround) = turnaround_idx {
        let (mut route, first_wait, _) =
            build_return_route(&nimby_line.stops, turnaround, data, config, graph, edge_map)?;

        // Apply preserved wait times to return route
        let destinations = segment_destinations(&route, graph);
        for (segment, destination) in route.iter_mut().zip(destinations) {
            let Some(to) = destination else {
                continue;
            };
            if let Some(&preserved_wait) = wait_time_map.get(&station_wait_key(graph, to)) {
                segment.wait_time = preserved_wait;
            }
        }

        (route, first_wait)
    } else {
        (Vec::new(), Duration::zero())
    };

    // Update the existing line with new routes while preserving other properties
    existing_line.forward_route = forward_route;
    existing_line.return_route = return_route;
    existing_line.first_stop_wait_time = first_stop_wait_time;
    existing_line.return_first_stop_wait_time = return_route_first_wait;
    existing_line.forward_turnaround = turnaround_idx.is_some();
    existing_line.return_turnaround = turnaround_idx.is_some();
    existing_line.external_id = Some(nimby_line.id.clone());
    existing_line.external_template = stop_template(nimby_line);
    existing_line.external_baseline = None;

    Ok(())
}

/// Connection context for station matching - helps disambiguate stations with same name
struct ConnectionContext {
    /// Node index of the station we're connecting from
    from_node: NodeIndex,
    /// Expected distance between the stations (leg distance from NIMBY)
    leg_distance: f64,
}

/// Find or create a station by NIMBY ID
///
/// Matching priority:
/// 1. `external_id` exact match
/// 2. Name match + edge distance match (if connection context provided)
/// 3. Name match only
fn find_or_create_station(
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

/// Direction of travel through a stop, used to select the matching platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Forward,
    Return,
}

/// Extract the platform name for the given direction from a stop's areas.
///
/// `stop.areas` is a list of per-direction area-lists (typically 2: forward and
/// return). The forward direction uses the first list, the return direction the
/// second. When only one area-list exists, both directions fall back to it.
fn get_platform_from_stop(stop: &NimbyStop, direction: Direction) -> Option<String> {
    let area_list = match direction {
        Direction::Forward => stop.areas.first(),
        Direction::Return => stop.areas.get(1).or_else(|| stop.areas.first()),
    };
    area_list?
        .first()
        .map(|area| normalize_platform_name(&area.platform_name))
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

/// Build geographic hints from NIMBY lonlat data for use with `auto_layout`
#[must_use]
pub fn build_geographic_hints(graph: &RailwayGraph, data: &NimbyImportData) -> GeographicHints {
    let mut lonlat_map = HashMap::new();

    for node_idx in graph.graph.node_indices() {
        if let Some(station) = graph
            .graph
            .node_weight(node_idx)
            .and_then(|n| n.as_station())
        {
            if let Some(ext_id) = &station.external_id {
                if let Some(nimby_station) = data.stations.get(ext_id) {
                    lonlat_map.insert(node_idx, nimby_station.lonlat);
                }
            }
        }
    }

    GeographicHints::new(lonlat_map)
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

/// Detect if a line has a turnaround (out-and-back pattern)
/// Returns the index of the turnaround station (furthest point before returning)
fn detect_turnaround(stops: &[NimbyStop], data: &NimbyImportData) -> Option<usize> {
    if stops.len() < 3 {
        return None;
    }

    // Collect station indices (excluding waypoints and depots)
    let station_stops: Vec<(usize, &str)> = stops
        .iter()
        .enumerate()
        .filter(|(_, s)| s.station_id != "0x0" && !is_depot(data, &s.station_id))
        .map(|(idx, s)| (idx, s.station_id.as_str()))
        .collect();

    if station_stops.len() < 3 {
        return None;
    }

    // Find the first station that appears more than once
    // (same pattern as build_segment_map turnaround detection)
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (i, (_, station_id)) in station_stops.iter().enumerate() {
        if !seen.insert(station_id) {
            // This station was already seen - turnaround is the previous station
            if i > 0 {
                return Some(station_stops[i - 1].0);
            }
            return None;
        }
    }

    // No repeated stations - no turnaround
    None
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

/// Build return route from turnaround point back to start. Returns the
/// route, the wait at its first stop and that stop's index.
fn build_return_route(
    stops: &[NimbyStop],
    turnaround_idx: usize,
    data: &NimbyImportData,
    config: &NimbyImportConfig,
    graph: &mut RailwayGraph,
    edge_map: &mut HashMap<(NodeIndex, NodeIndex), Vec<EdgeIndex>>,
) -> Result<(Vec<RouteSegment>, Duration, Option<usize>), String> {
    let mut return_route = Vec::new();
    let mut prev_station: Option<(NodeIndex, &NimbyStop, usize)> = None; // (idx, stop, platform_idx)
    let mut accumulated_distance: f64 = 0.0;
    let mut first_stop_wait_time = Duration::zero();
    let mut start_stop = None;

    // Get the turnaround station ID - we need to find the LAST occurrence before
    // the actual return route starts (after depot area)
    let turnaround_station_id = stops.get(turnaround_idx).map(|s| s.station_id.as_str());

    // Find the last occurrence of the turnaround station in the return portion
    // This handles cases like: Drammen → [Depot] → Drammen → Oslo → ...
    // where we want to start from the second Drammen
    let return_start_idx = if let Some(turnaround_id) = turnaround_station_id {
        // Look for the last occurrence of turnaround station before a different station appears
        let mut last_turnaround_idx = turnaround_idx;
        for (i, stop) in stops.iter().enumerate().skip(turnaround_idx) {
            // Skip waypoints and depots
            if stop.station_id == "0x0" || is_depot(data, &stop.station_id) {
                continue;
            }
            if stop.station_id == turnaround_id {
                last_turnaround_idx = i;
            } else {
                // Found a different station, stop looking
                break;
            }
        }
        last_turnaround_idx
    } else {
        turnaround_idx
    };

    // Process stops from the actual return start point
    for (stop_idx, stop) in stops.iter().enumerate().skip(return_start_idx) {
        // Accumulate distance from waypoints
        if stop.station_id == "0x0" {
            accumulated_distance += stop.leg_distance;
            continue;
        }

        // Skip depots, but accumulate their distance
        if is_depot(data, &stop.station_id) {
            accumulated_distance += stop.leg_distance;
            continue;
        }

        // Total leg distance includes any skipped waypoints and depots
        let total_leg_distance = accumulated_distance + stop.leg_distance;
        accumulated_distance = 0.0;

        // Capture first stop wait time
        if prev_station.is_none() {
            first_stop_wait_time = Duration::seconds((stop.departure - stop.arrival).max(0));
            start_stop = Some(stop_idx);
        }

        // Build connection context if we have a previous station
        let connection = prev_station.map(|(prev_idx, _, _)| ConnectionContext {
            from_node: prev_idx,
            leg_distance: total_leg_distance,
        });

        let station_idx = find_or_create_station(
            graph,
            &stop.station_id,
            data,
            config.create_infrastructure,
            connection.as_ref(),
        )?;

        // Add platform to station if present in stop data and get its index
        let platform_idx = get_platform_from_stop(stop, Direction::Return).map_or(0, |name| {
            super::shared::get_or_add_platform(graph, station_idx, &name)
        });

        if let Some((prev_idx, prev_stop, prev_platform_idx)) = prev_station {
            let Some(edges) =
                get_or_create_edges(graph, edge_map, prev_idx, station_idx, total_leg_distance)
            else {
                return Err(format!(
                    "No path from {} to {} in return route",
                    graph.graph[prev_idx].display_name(),
                    graph.graph[station_idx].display_name()
                ));
            };

            // Calculate total travel time for this leg
            let total_travel_secs = if stop.arrival > prev_stop.departure {
                stop.arrival - prev_stop.departure
            } else {
                60
            };

            let wait_duration = Duration::seconds((stop.departure - stop.arrival).max(0));

            // Distribute travel time proportionally across edges based on distance
            let total_distance: f64 = edges
                .iter()
                .filter_map(|&e| graph.graph.edge_weight(e))
                .filter_map(|seg| seg.distance)
                .sum();

            // Track remaining time for multi-edge paths to avoid truncation loss
            let mut remaining_secs = total_travel_secs;

            let mut at_node = prev_idx;
            for (i, &edge_idx) in edges.iter().enumerate() {
                let is_last = i == edges.len() - 1;

                // Calculate travel time for this edge
                #[allow(clippy::cast_precision_loss, clippy::cast_possible_wrap)]
                let edge_duration = if edges.len() == 1 {
                    // Single edge: use exact NIMBY timing (no distribution needed)
                    Duration::seconds(total_travel_secs)
                } else if is_last {
                    // Last edge gets remaining time (avoids truncation loss)
                    Duration::seconds(remaining_secs)
                } else if total_distance > 0.0 {
                    // Distribute proportionally by distance
                    let edge_dist = graph
                        .graph
                        .edge_weight(edge_idx)
                        .and_then(|s| s.distance)
                        .unwrap_or(1.0);
                    #[allow(clippy::cast_possible_truncation)]
                    let secs = (total_travel_secs as f64 * edge_dist / total_distance) as i64;
                    remaining_secs -= secs;
                    Duration::seconds(secs)
                } else {
                    // Equal distribution if no distance info
                    #[allow(clippy::cast_possible_truncation)]
                    let secs = total_travel_secs / edges.len() as i64;
                    remaining_secs -= secs;
                    Duration::seconds(secs)
                };

                let (traveling_backward, next_node) = step_along_edge(graph, edge_idx, at_node);
                at_node = next_node;
                let track_index = graph.select_track_for_direction(edge_idx, traveling_backward);

                return_route.push(RouteSegment {
                    edge_index: edge_idx.index(),
                    track_index,
                    origin_platform: prev_platform_idx,
                    destination_platform: platform_idx,
                    duration: Some(edge_duration),
                    wait_time: if is_last {
                        wait_duration
                    } else {
                        Duration::zero()
                    },
                    external_stop_idx: is_last.then_some(stop_idx),
                });
            }
        }

        prev_station = Some((station_idx, stop, platform_idx));
    }

    Ok((return_route, first_stop_wait_time, start_stop))
}

// ============================================================================
// Schedule Import Functions
// ============================================================================

/// Number of seconds in a day.
const SECONDS_PER_DAY: i64 = 86_400;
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

/// Classification of a run based on its stop range relative to the line's turnaround point
#[derive(Debug, Clone, Copy, PartialEq)]
enum RunType {
    /// Covers the full loop (enter=0, exit=max)
    FullLoop,
    /// Forward journey only (enter=0, `exit=turnaround_idx`)
    ForwardOnly,
    /// Return journey only (`enter=turnaround_idx`, exit=max)
    ReturnOnly,
    /// Partial route (short-turn, express, etc.)
    Partial,
}

/// Classify a run based on its stop range
/// Uses a tolerance of ±2 stops for turnaround matching to handle depot areas
fn classify_run(run: &NimbyRun, turnaround_idx: Option<usize>, max_stop_idx: usize) -> RunType {
    let Some(turnaround) = turnaround_idx else {
        // No turnaround: only FullLoop or Partial
        if run.enter_stop_idx == 0 && run.exit_stop_idx == max_stop_idx {
            return RunType::FullLoop;
        }
        return RunType::Partial;
    };

    // Check if the exit/enter is near the turnaround (within ±2 stops for depot areas)
    let is_near_turnaround_exit =
        run.exit_stop_idx >= turnaround.saturating_sub(2) && run.exit_stop_idx <= turnaround + 2;
    let is_near_turnaround_enter =
        run.enter_stop_idx >= turnaround.saturating_sub(2) && run.enter_stop_idx <= turnaround + 2;

    if run.enter_stop_idx == 0 && run.exit_stop_idx == max_stop_idx {
        RunType::FullLoop
    } else if run.enter_stop_idx == 0 && is_near_turnaround_exit {
        RunType::ForwardOnly
    } else if is_near_turnaround_enter && run.exit_stop_idx == max_stop_idx {
        RunType::ReturnOnly
    } else {
        RunType::Partial
    }
}

/// Detect the most common interval between departures (in seconds)
/// Returns None if there are fewer than 2 departures
fn detect_frequency(departures: &[i64]) -> Option<Duration> {
    if departures.len() < 2 {
        return None;
    }

    let mut sorted = departures.to_vec();
    sorted.sort_unstable();

    // Calculate all gaps
    let gaps: Vec<i64> = sorted.windows(2).map(|w| w[1] - w[0]).collect();

    if gaps.is_empty() {
        return None;
    }

    // Round gaps to nearest minute for grouping
    let rounded_gaps: Vec<i64> = gaps.iter().map(|&g| ((g + 30) / 60) * 60).collect();

    // Count occurrences of each gap
    let mut gap_counts: HashMap<i64, usize> = HashMap::new();
    for gap in &rounded_gaps {
        *gap_counts.entry(*gap).or_insert(0) += 1;
    }

    // Find the most common gap
    let most_common = gap_counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(gap, _)| gap)?;

    // Don't return very short frequencies (less than 5 minutes)
    if most_common < 300 {
        return None;
    }

    Some(Duration::seconds(most_common))
}

/// Check if a departure time fits the pattern first + N*frequency (within 2 minutes tolerance)
fn fits_frequency_pattern(departure: i64, first: i64, frequency_secs: i64) -> bool {
    if frequency_secs <= 0 {
        return false;
    }
    let offset = departure - first;
    // Use rem_euclid to get positive remainder (handles negative offsets correctly)
    let remainder = offset.rem_euclid(frequency_secs);
    // Allow 2 minutes tolerance
    remainder < 120 || remainder > (frequency_secs - 120)
}

/// Find the departure time that, when used as the pattern base, matches the most departures.
/// This handles cases where early departures (e.g., positioning runs from a turnaround)
/// are on a different timing offset than the main schedule pattern.
fn find_best_first_departure(departures: &[i64], frequency_secs: i64) -> Option<i64> {
    if departures.is_empty() {
        return None;
    }
    if departures.len() == 1 {
        return Some(departures[0]);
    }

    // For each departure, count how many others match its pattern
    let mut best_candidate = departures[0];
    let mut best_match_count = 0;

    for &candidate in departures {
        let match_count = departures
            .iter()
            .filter(|&&dep| fits_frequency_pattern(dep, candidate, frequency_secs))
            .count();

        if match_count > best_match_count {
            best_match_count = match_count;
            best_candidate = candidate;
        }
    }

    Some(best_candidate)
}

/// Collected schedule data for a single direction
struct DirectionSchedule {
    /// Raw departure times (absolute seconds including day offset)
    raw_departures: Vec<i64>,
    /// Normalized departure times (mod 86400), populated after `finalize()`
    departures: Vec<i64>,
    /// Map from normalized departure time to the days it runs on
    departure_days: std::collections::HashMap<i64, crate::models::DaysOfWeek>,
    first_departure: Option<i64>,
    last_departure: Option<i64>,
    frequency: Option<Duration>,
    /// Days of week that the regular schedule operates on
    days_of_week: crate::models::DaysOfWeek,
    /// Per normalized departure time, the run with the earliest raw time.
    run_refs: HashMap<i64, (i64, ExternalRunRef)>,
}

impl DirectionSchedule {
    fn new() -> Self {
        Self {
            raw_departures: Vec::new(),
            departures: Vec::new(),
            departure_days: std::collections::HashMap::new(),
            first_departure: None,
            last_departure: None,
            frequency: None,
            days_of_week: crate::models::DaysOfWeek::empty(),
            run_refs: HashMap::new(),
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
        use crate::models::DaysOfWeek;

        if self.raw_departures.is_empty() {
            return;
        }

        // Build map from normalized time to days it appears on
        for &raw_time in &self.raw_departures {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let day_idx = (raw_time / SECONDS_PER_DAY) as usize;
            let time_of_day = raw_time % SECONDS_PER_DAY;

            if let Some(day_flag) = DaysOfWeek::from_index(day_idx) {
                self.departure_days
                    .entry(time_of_day)
                    .or_insert(DaysOfWeek::empty())
                    .insert(day_flag);
            }
        }

        // Get unique normalized times
        let mut normalized: Vec<i64> = self.departure_days.keys().copied().collect();
        normalized.sort_unstable();

        self.frequency = detect_frequency(&normalized);

        // Find the best first_departure - the one that maximizes matches with the frequency pattern
        // This handles cases where early departures are on a different offset than the main schedule
        self.first_departure = if let Some(freq) = self.frequency {
            find_best_first_departure(&normalized, freq.num_seconds())
        } else {
            normalized.first().copied()
        };

        // Derive last_departure from the departures that fit the auto pattern, so
        // the generated window does not extend past the real pattern. Off-pattern
        // departures are emitted purely as manual departures elsewhere; including
        // them here would represent the final trip twice (auto window + manual).
        self.last_departure = match (self.first_departure, self.frequency) {
            (Some(first), Some(freq)) => normalized
                .iter()
                .rev()
                .find(|&&dep| fits_frequency_pattern(dep, first, freq.num_seconds()))
                .or_else(|| normalized.last())
                .copied(),
            _ => normalized.last().copied(),
        };

        // Calculate overall days_of_week as the union of all departures' days
        // This represents the days the schedule operates on
        self.days_of_week = self
            .departure_days
            .values()
            .fold(DaysOfWeek::empty(), |acc, days| acc | *days);

        self.departures = normalized;
    }

    /// Get the days of week for a specific departure time
    fn get_days_for_departure(&self, time_of_day: i64) -> crate::models::DaysOfWeek {
        self.departure_days
            .get(&time_of_day)
            .copied()
            .unwrap_or_default()
    }
}

/// Check if a node is a passing loop
fn is_passing_loop(graph: &RailwayGraph, node: NodeIndex) -> bool {
    graph.graph[node]
        .as_station()
        .is_some_and(|s| s.passing_loop)
}

/// Get the origin and destination stations for the forward direction
/// Uses the station path to get correct termini regardless of edge direction
/// Skips passing loops to find actual terminal stations
fn get_forward_route_endpoints(
    line: &Line,
    graph: &RailwayGraph,
) -> Option<(NodeIndex, NodeIndex)> {
    let station_path = line.get_station_path(graph);
    // Find first non-passing-loop station
    let origin = station_path
        .iter()
        .find(|&&n| !is_passing_loop(graph, n))
        .copied()?;
    // Find last non-passing-loop station
    let destination = station_path
        .iter()
        .rev()
        .find(|&&n| !is_passing_loop(graph, n))
        .copied()?;
    Some((origin, destination))
}

/// Get the origin and destination stations for the return direction
/// Uses the station path - return goes from last station back to first
/// Skips passing loops to find actual terminal stations
fn get_return_route_endpoints(line: &Line, graph: &RailwayGraph) -> Option<(NodeIndex, NodeIndex)> {
    let station_path = line.get_station_path(graph);
    // Return is the reverse of forward
    // Find last non-passing-loop station (origin of return)
    let origin = station_path
        .iter()
        .rev()
        .find(|&&n| !is_passing_loop(graph, n))
        .copied()?;
    // Find first non-passing-loop station (destination of return)
    let destination = station_path
        .iter()
        .find(|&&n| !is_passing_loop(graph, n))
        .copied()?;
    Some((origin, destination))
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

/// Get the return departure time from a full loop run at the turnaround point
/// The turnaround station is both the last forward stop (arrival) and first return stop (departure)
fn get_return_departure_from_full_loop(
    run: &NimbyRun,
    turnaround_idx: Option<usize>,
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
) -> Option<i64> {
    let turnaround = turnaround_idx?;

    // First try the turnaround station itself - this is where the return journey starts
    let turnaround_stop = nimby_line.stops.get(turnaround)?;
    if turnaround_stop.station_id != "0x0" && !is_depot(data, &turnaround_stop.station_id) {
        // The turnaround station is a real station - use its departure time
        let dep_idx = turnaround * 2 + 1;
        if let Some(&dep) = run.arrival_departure.get(dep_idx) {
            return Some(dep);
        }
    }

    // If turnaround is a waypoint/depot, find the first real station after it
    for (offset, stop) in nimby_line.stops.iter().skip(turnaround + 1).enumerate() {
        if stop.station_id == "0x0" {
            continue;
        }
        if is_depot(data, &stop.station_id) {
            continue;
        }

        let stop_idx = turnaround + 1 + offset;
        let dep_idx = stop_idx * 2 + 1;
        if let Some(&dep) = run.arrival_departure.get(dep_idx) {
            return Some(dep);
        }
    }
    None
}

/// Get the departure time from a return-only run
/// Uses `enter_stop_idx` to find the first real station
fn get_return_departure_from_return_only(
    run: &NimbyRun,
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
) -> Option<i64> {
    // Find first real station starting from enter_stop_idx
    // Track position within the run's arrival_departure array
    let mut run_stop_count = 0;
    for stop in nimby_line.stops.iter().skip(run.enter_stop_idx) {
        // Skip waypoints
        if stop.station_id == "0x0" {
            run_stop_count += 1;
            continue;
        }
        // Skip depots
        if is_depot(data, &stop.station_id) {
            run_stop_count += 1;
            continue;
        }

        // For return-only runs, arrival_departure is indexed relative to the run's start
        // So the first stop (enter_stop_idx) is at index 0 in arrival_departure
        let dep_idx = run_stop_count * 2 + 1;
        return run.arrival_departure.get(dep_idx).copied();
    }
    None
}

/// Context for processing runs
struct RunProcessingContext<'a> {
    turnaround_idx: Option<usize>,
    max_stop_idx: usize,
    nimby_line: &'a NimbyLine,
    data: &'a NimbyImportData,
}

/// A partial (short-turn/express) run paired with its shift and the owning
/// schedule's timezone offset, deferred for manual-departure conversion.
struct PartialRun<'a> {
    run: &'a NimbyRun,
    shift: &'a NimbyShift,
    tz_delta_s: i64,
    run_ref: ExternalRunRef,
}

/// Where a run's departure went, with the local week time it went in at.
#[derive(Debug, Clone, Copy)]
enum RunPlacement {
    Forward(i64),
    /// `None` when the run has no station to leave from.
    Return(Option<i64>),
    Partial(i64),
}

/// Process a single run and add to appropriate schedule.
/// `tz_delta_s` is the owning schedule's timezone offset, applied so all
/// collected times are in-game local time.
fn process_run<'a>(
    run: &'a NimbyRun,
    shift: &'a NimbyShift,
    tz_delta_s: i64,
    run_ref: ExternalRunRef,
    ctx: &RunProcessingContext<'_>,
    forward_schedule: &mut DirectionSchedule,
    return_schedule: &mut DirectionSchedule,
    partial_runs: &mut Vec<PartialRun<'a>>,
) -> RunPlacement {
    let departure_time = run.arrival_departure.get(1).copied().unwrap_or(0);
    let local_departure = apply_tz_delta(departure_time, tz_delta_s);
    let run_type = classify_run(run, ctx.turnaround_idx, ctx.max_stop_idx);

    match run_type {
        RunType::FullLoop => {
            forward_schedule.add_departure(local_departure, &run_ref);
            if let Some(return_dep) = get_return_departure_from_full_loop(
                run,
                ctx.turnaround_idx,
                ctx.nimby_line,
                ctx.data,
            ) {
                return_schedule.add_departure(apply_tz_delta(return_dep, tz_delta_s), &run_ref);
            }
            RunPlacement::Forward(local_departure)
        }
        RunType::ForwardOnly => {
            forward_schedule.add_departure(local_departure, &run_ref);
            RunPlacement::Forward(local_departure)
        }
        RunType::ReturnOnly => {
            let dep = get_return_departure_from_return_only(run, ctx.nimby_line, ctx.data)
                .map(|dep| apply_tz_delta(dep, tz_delta_s));
            if let Some(dep) = dep {
                return_schedule.add_departure(dep, &run_ref);
            }
            RunPlacement::Return(dep)
        }
        RunType::Partial => {
            partial_runs.push(PartialRun {
                run,
                shift,
                tz_delta_s,
                run_ref,
            });
            RunPlacement::Partial(local_departure)
        }
    }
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
    turnaround_idx: Option<usize>,
    max_stop_idx: usize,
) -> LineRuns<'a> {
    let mut forward_schedule = DirectionSchedule::new();
    let mut return_schedule = DirectionSchedule::new();
    let mut partial_runs = Vec::new();
    let mut departures = Vec::new();

    let ctx = RunProcessingContext {
        turnaround_idx,
        max_stop_idx,
        nimby_line,
        data,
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
        let placement = process_run(
            run,
            shift,
            schedule.tz_delta_s,
            run_ref.clone(),
            &ctx,
            &mut forward_schedule,
            &mut return_schedule,
            &mut partial_runs,
        );
        departures.push((local_departure, run_ref, placement));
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

/// The auto schedule imported runs fit, in seconds from midnight.
#[derive(Debug, Clone, Copy)]
struct AutoPattern {
    first_forward: Option<i64>,
    first_return: Option<i64>,
    headway_s: i64,
}

/// What the import made runs into: the auto pattern, when the line has one,
/// and the manual departures of each kind.
#[derive(Debug, Default)]
struct RunTargets {
    auto: Option<AutoPattern>,
    forward: ManualsByTime,
    return_: ManualsByTime,
    partial: ManualsByTime,
}

/// What the schedule import did with the runs, for the export baseline.
#[derive(Debug, Default)]
struct ScheduleBaseline {
    manual_departures: Vec<(uuid::Uuid, i64)>,
    run_groups: Vec<(usize, ExternalRunGroup)>,
}

impl RunTargets {
    fn fits_auto(&self, time: i64, first: impl Fn(&AutoPattern) -> Option<i64>) -> bool {
        self.auto.is_some_and(|auto| {
            first(&auto).is_some_and(|first| {
                fits_frequency_pattern(time % SECONDS_PER_DAY, first, auto.headway_s)
            })
        })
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
            RunPlacement::Forward(time) if self.fits_auto(time, |auto| auto.first_forward) => None,
            RunPlacement::Forward(time) => manual(&self.forward, time),
            RunPlacement::Return(Some(time)) if self.fits_auto(time, |auto| auto.first_return) => {
                Some(ExternalRunGroup::Return)
            }
            RunPlacement::Return(Some(time)) => manual(&self.return_, time),
            RunPlacement::Return(None) => Some(ExternalRunGroup::Unscheduled),
            RunPlacement::Partial(time) => manual(&self.partial, time),
        }
    }

    fn baseline(&self, placements: &[RunPlacement]) -> ScheduleBaseline {
        let mut manual_departures: Vec<(uuid::Uuid, i64)> =
            [&self.forward, &self.return_, &self.partial]
                .into_iter()
                .flatten()
                .map(|(&time, &id)| (id, time))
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

/// Add irregular departures as manual departures for a direction, and
/// return them by time of day
fn add_irregular_departures(
    line: &mut Line,
    schedule: &DirectionSchedule,
    first_departure: i64,
    freq_secs: i64,
    origin: NodeIndex,
    destination: NodeIndex,
) -> ManualsByTime {
    let mut made = ManualsByTime::new();
    for &dep in &schedule.departures {
        if !fits_frequency_pattern(dep, first_departure, freq_secs) {
            let days = schedule.get_days_for_departure(dep);
            let departure = create_manual_departure(
                dep,
                origin,
                destination,
                None,
                days,
                schedule.run_ref(dep),
            );
            made.insert(dep, departure.id);
            line.manual_departures.push(departure);
        }
    }
    made
}

/// Add all departures as manual departures for a direction, and return
/// them by time of day
fn add_all_as_manual(
    line: &mut Line,
    schedule: &DirectionSchedule,
    origin: NodeIndex,
    destination: NodeIndex,
) -> ManualsByTime {
    let mut made = ManualsByTime::new();
    for &dep in &schedule.departures {
        let days = schedule.get_days_for_departure(dep);
        let departure =
            create_manual_departure(dep, origin, destination, None, days, schedule.run_ref(dep));
        made.insert(dep, departure.id);
        line.manual_departures.push(departure);
    }
    made
}

/// Import schedule data for a line from NIMBY schedules
#[allow(clippy::too_many_lines)]
fn import_schedule_for_line(
    line: &mut Line,
    nimby_line: &NimbyLine,
    turnaround_idx: Option<usize>,
    max_stop_idx: usize,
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
    } = collect_runs_for_line(data, nimby_line, turnaround_idx, max_stop_idx);
    line.external_departures = departures;
    let mut targets = RunTargets::default();

    forward_schedule.finalize();
    return_schedule.finalize();

    let has_forward = !forward_schedule.departures.is_empty();
    let has_return = !return_schedule.departures.is_empty();

    if !has_forward && !has_return && partial_runs.is_empty() {
        line.schedule_mode = ScheduleMode::Manual;
        return targets.baseline(&placements);
    }

    // Get route endpoints once
    let forward_endpoints = get_forward_route_endpoints(line, graph);
    let return_endpoints = get_return_route_endpoints(line, graph);

    // Determine frequency
    let base_frequency = forward_schedule.frequency.or(return_schedule.frequency);

    if let Some(frequency) = base_frequency {
        // Set up auto schedule
        line.schedule_mode = ScheduleMode::Auto;
        line.frequency = frequency;

        // Set days_of_week as the union of forward and return schedule days
        line.days_of_week = forward_schedule.days_of_week | return_schedule.days_of_week;

        if let Some(first) = forward_schedule.first_departure {
            line.first_departure = BASE_MIDNIGHT + Duration::seconds(first);
        }
        if let Some(last) = forward_schedule.last_departure {
            line.last_departure = BASE_MIDNIGHT + Duration::seconds(last);
        }
        if let Some(first) = return_schedule.first_departure {
            line.return_first_departure = BASE_MIDNIGHT + Duration::seconds(first);
        }
        if let Some(last) = return_schedule.last_departure {
            line.return_last_departure = BASE_MIDNIGHT + Duration::seconds(last);
        }

        let freq_secs = frequency.num_seconds();
        targets.auto = Some(AutoPattern {
            first_forward: forward_schedule.first_departure,
            first_return: return_schedule.first_departure,
            headway_s: freq_secs,
        });

        // Add irregular forward departures
        if let (Some(first_fwd), Some((origin, dest))) =
            (forward_schedule.first_departure, forward_endpoints)
        {
            targets.forward = add_irregular_departures(
                line,
                &forward_schedule,
                first_fwd,
                freq_secs,
                origin,
                dest,
            );
        }

        // Add irregular return departures
        if let (Some(first_ret), Some((origin, dest))) =
            (return_schedule.first_departure, return_endpoints)
        {
            targets.return_ = add_irregular_departures(
                line,
                &return_schedule,
                first_ret,
                freq_secs,
                origin,
                dest,
            );
        }
    } else {
        // No consistent frequency - all manual
        line.schedule_mode = ScheduleMode::Manual;

        // Set days_of_week as the union of forward and return schedule days
        line.days_of_week = forward_schedule.days_of_week | return_schedule.days_of_week;

        if let Some((origin, dest)) = forward_endpoints {
            targets.forward = add_all_as_manual(line, &forward_schedule, origin, dest);
        }
        if let Some((origin, dest)) = return_endpoints {
            targets.return_ = add_all_as_manual(line, &return_schedule, origin, dest);
        }
    }

    // Add partial runs as manual departures
    // Group by normalized time to track days
    targets.partial = add_partial_runs_as_manual(line, &partial_runs, nimby_line, data, graph);
    targets.baseline(&placements)
}

/// Data for a partial run grouped by departure time
struct PartialRunData {
    days: crate::models::DaysOfWeek,
    from_station: Option<NodeIndex>,
    to_station: Option<NodeIndex>,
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

/// Add partial runs as manual departures, grouping by time to track days.
/// From/to stations are resolved from the NIMBY line's stop list (enter/exit
/// indices are NIMBY stop indices, not route-segment indices), which keeps the
/// direction correct: return-half stops appear later in the list, so their nodes
/// map back to the return direction naturally. Returns the departures made,
/// by time of day.
fn add_partial_runs_as_manual(
    line: &mut Line,
    partial_runs: &[PartialRun<'_>],
    nimby_line: &NimbyLine,
    data: &NimbyImportData,
    graph: &RailwayGraph,
) -> ManualsByTime {
    let station_id_to_node = build_station_id_to_node(graph);

    let mut partial_by_time: std::collections::HashMap<i64, PartialRunData> =
        std::collections::HashMap::new();

    for PartialRun {
        run,
        shift,
        tz_delta_s,
        run_ref,
    } in partial_runs
    {
        let raw_departure = run.arrival_departure.get(1).copied().unwrap_or(0);
        let departure_time = apply_tz_delta(raw_departure, *tz_delta_s);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let day_idx = (departure_time / SECONDS_PER_DAY) as usize;
        let normalized = departure_time % SECONDS_PER_DAY;

        let from_station = resolve_stop_to_node(
            run.enter_stop_idx,
            run.exit_stop_idx,
            nimby_line,
            data,
            &station_id_to_node,
        );
        let to_station = resolve_stop_to_node(
            run.exit_stop_idx,
            run.enter_stop_idx,
            nimby_line,
            data,
            &station_id_to_node,
        );

        if from_station.is_none() || to_station.is_none() {
            log::warn!(
                "NIMBY import: dropping partial run on line '{}' (enter={}, exit={}): could not resolve endpoints to stations",
                nimby_line.name,
                run.enter_stop_idx,
                run.exit_stop_idx,
            );
            continue;
        }

        let day_flag = crate::models::DaysOfWeek::from_index(day_idx)
            .unwrap_or(crate::models::DaysOfWeek::ALL_DAYS);

        partial_by_time
            .entry(normalized)
            .and_modify(|data| data.days.insert(day_flag))
            .or_insert(PartialRunData {
                days: day_flag,
                from_station,
                to_station,
                train_number: Some(shift.name.clone()),
                external_ref: run_ref.clone(),
            });
    }

    let mut made = ManualsByTime::new();
    for (time, data) in partial_by_time {
        if let (Some(from_station), Some(to_station)) = (data.from_station, data.to_station) {
            let departure = create_manual_departure(
                time,
                from_station,
                to_station,
                data.train_number,
                data.days,
                Some(data.external_ref),
            );
            made.insert(time, departure.id);
            line.manual_departures.push(departure);
        }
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

    #[test]
    fn test_platform_direction_selection() {
        // A stop with two per-direction area lists: forward platform "2", return "1".
        let stop = NimbyStop {
            idx: 0,
            leg_distance: 0.0,
            station_id: "0x1".to_string(),
            arrival: 0,
            departure: 0,
            areas: vec![
                vec![NimbyTrackArea {
                    platform_name: "2".to_string(),
                }],
                vec![NimbyTrackArea {
                    platform_name: "1".to_string(),
                }],
            ],
        };
        assert_eq!(
            get_platform_from_stop(&stop, Direction::Forward).as_deref(),
            Some("2")
        );
        assert_eq!(
            get_platform_from_stop(&stop, Direction::Return).as_deref(),
            Some("1")
        );

        // With only one area list, both directions fall back to it.
        let single = NimbyStop {
            areas: vec![vec![NimbyTrackArea {
                platform_name: "3".to_string(),
            }]],
            ..stop.clone()
        };
        assert_eq!(
            get_platform_from_stop(&single, Direction::Forward).as_deref(),
            Some("3")
        );
        assert_eq!(
            get_platform_from_stop(&single, Direction::Return).as_deref(),
            Some("3")
        );
    }

    #[test]
    fn test_detect_frequency_rounds_to_nearest_minute() {
        // A 3599s gap must round to 3600 (60 min), not floor to 3540.
        let departures = vec![0, 3599, 7198];
        let freq = detect_frequency(&departures).expect("frequency detected");
        assert_eq!(freq.num_seconds(), 3600);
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
        // departure at 08:37 (well outside the 2-minute tolerance).
        let base = 5 * 3600;
        let mut schedule = DirectionSchedule::new();
        let run_ref = ExternalRunRef {
            schedule_id: "0x6000000000001".to_string(),
            shift_id: "0x1dc1e0d".to_string(),
            run_index: 0,
            enter_stop_idx: None,
            exit_stop_idx: None,
        };
        for hour in 0..=3 {
            schedule.add_departure(base + hour * 3600, &run_ref);
        }
        let off_pattern = base + 3 * 3600 + 37 * 60; // 08:37
        schedule.add_departure(off_pattern, &run_ref);

        schedule.finalize();

        let freq = schedule.frequency.expect("hourly frequency detected");
        assert_eq!(freq.num_seconds(), 3600);

        let first = schedule.first_departure.expect("first departure");
        let last = schedule.last_departure.expect("last departure");

        // last_departure is the last ON-pattern departure (08:00), not 08:37.
        assert_eq!(last, base + 3 * 3600, "last_departure must ignore 08:37");
        assert!(
            !fits_frequency_pattern(off_pattern, first, freq.num_seconds()),
            "08:37 is off-pattern and would be emitted as a manual departure only"
        );
        assert!(
            fits_frequency_pattern(last, first, freq.num_seconds()),
            "last_departure itself must fit the pattern"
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

    /// A stop's forward and return platforms both resolve and differ.
    fn stop_has_directional_platforms(stop: &NimbyStop) -> bool {
        if stop.areas.len() < 2 {
            return false;
        }
        let fwd = get_platform_from_stop(stop, Direction::Forward);
        let ret = get_platform_from_stop(stop, Direction::Return);
        matches!((fwd, ret), (Some(f), Some(r)) if f != r)
    }

    #[test]
    fn test_real_data_forward_return_platforms_differ() {
        let Some(json) = load_real_timetable() else {
            return;
        };
        let data = parse_nimby_json(&json).unwrap();

        // At least one real stop must expose different forward/return platforms,
        // proving direction is threaded through platform selection.
        let found = data
            .lines
            .iter()
            .flat_map(|line| &line.stops)
            .any(stop_has_directional_platforms);
        assert!(
            found,
            "real export should contain a stop whose forward/return platforms differ"
        );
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
        // count. The endpoint-based mapping must keep wait times on the correct
        // stations instead of shifting C's wait onto B.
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
            3,
            "Wait time at C must stay 3 after the second pass"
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
    fn test_detect_frequency_rejects_sub_five_minute_gaps() {
        // A dominant gap under 300s (4 minutes here) must be rejected as too short.
        let departures = vec![0, 240, 480, 720];
        assert!(detect_frequency(&departures).is_none());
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
}

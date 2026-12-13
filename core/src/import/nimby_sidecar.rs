//! NIMBY Rails infrastructure sidecar, schema v1
//! (`docs/agent-api/sidecar-schema-v1.md`): real track counts, loops,
//! platform lengths and block signals read from the game, applied to the
//! graph the NIMBY importer built from the timetable export.

use std::collections::{HashMap, HashSet, VecDeque};

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use petgraph::visit::EdgeRef;
use petgraph::Direction;
use serde::Deserialize;

use super::nimby::{
    leg_segments, normalize_platform_name, segment_destinations, Leg, DISTANCE_TOLERANCE_PERCENT,
    METERS_PER_KM, PASSING_LOOP_WAYPOINT_TOLERANCE,
};
use crate::conflict::place_paths;
use crate::models::{
    AlternativePlatforms, BlockBoundary, BlockDirection, Junction, Junctions, Line, Node,
    PathBlock, PathSegment, Platform, Project, StopSegments, RailwayGraph, RouteSegment, StationNode, StopPosition, Track,
    TrackDirection, TrackHandedness, Tracks,
};
use crate::ops::{split_edge_with_node, RemovedSlots};

/// The only `schema` value this reader accepts.
pub const SIDECAR_SCHEMA: &str = "nimby-railgraph-sidecar";
/// The only `version` this reader accepts.
pub const SIDECAR_VERSION: u32 = 1;
/// A split point this close to an existing chain node (in sidecar km) uses
/// the node instead of splitting next to it.
const NODE_SNAP_KM: f64 = 0.05;
/// Tracks of a crossing loop when the sidecar leaves `tracks` out.
const DEFAULT_LOOP_TRACKS: usize = 2;
/// Name of a crossing loop when the sidecar leaves `name` out.
const DEFAULT_LOOP_NAME: &str = "Passing Loop";
/// How many ids a summary warning lists before it only counts.
const MAX_LISTED_IDS: usize = 5;
/// Degrees between a bearing and its reverse.
const HALF_TURN_DEG: f64 = 180.0;
/// Degrees in a full compass turn.
const FULL_TURN_DEG: f64 = 360.0;

#[derive(Debug, Deserialize)]
struct Header {
    schema: String,
    version: u32,
}

/// A parsed sidecar. Unknown fields are ignored.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Sidecar {
    #[serde(default)]
    pub source: SidecarSource,
    #[serde(default)]
    pub stations: Vec<SidecarStation>,
    #[serde(default)]
    pub sections: Vec<SidecarSection>,
    #[serde(default)]
    pub lines: Vec<SidecarLine>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SidecarSource {
    /// `clock_epoch_s` of the export the sidecar was read alongside.
    #[serde(default)]
    pub export_clock_epoch_s: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarStation {
    pub id: String,
    #[serde(default)]
    pub platforms: Vec<SidecarPlatform>,
    /// (longitude, latitude) in degrees.
    #[serde(default)]
    pub lonlat: Option<(f64, f64)>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarPlatform {
    pub name: String,
    #[serde(default)]
    pub length_m: Option<f64>,
    #[serde(default)]
    pub arrive_from: Option<Vec<String>>,
}

/// Direction of a track, relative to the section's `from` -> `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidecarTrackDirection {
    Bidirectional,
    Forward,
    Backward,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarTrack {
    pub direction: SidecarTrackDirection,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarTrackChange {
    pub km: f64,
    pub tracks: Vec<SidecarTrack>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarLoop {
    pub km: f64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub usable_length_m: Option<f64>,
    #[serde(default)]
    pub tracks: Option<usize>,
    #[serde(default)]
    pub stops: bool,
}

/// Direction a block signal governs, relative to the section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidecarBlockDirection {
    Forward,
    Backward,
    Both,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarBlock {
    pub km: f64,
    pub track: usize,
    pub direction: SidecarBlockDirection,
    #[serde(default)]
    pub signal_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarJunction {
    pub km: f64,
    #[serde(default)]
    pub to_station: Option<String>,
    /// The diverging route crosses an opposing track at grade. Default true.
    #[serde(default)]
    pub flat: Option<bool>,
    /// Direction of the section's track at the junction toward `to`, in
    /// degrees clockwise from north.
    #[serde(default)]
    pub along_bearing_deg: Option<f64>,
    /// Direction of the branch where it leaves the junction, in degrees
    /// clockwise from north.
    #[serde(default)]
    pub branch_bearing_deg: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarSection {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub length_km: Option<f64>,
    #[serde(default)]
    pub tracks: Option<Vec<SidecarTrack>>,
    #[serde(default)]
    pub track_changes: Vec<SidecarTrackChange>,
    #[serde(default)]
    pub loops: Vec<SidecarLoop>,
    #[serde(default)]
    pub blocks: Vec<SidecarBlock>,
    #[serde(default)]
    pub junctions: Vec<SidecarJunction>,
    /// Stations trains between `from` and `to` pass without stopping, in
    /// order from `from`. An entry with `via` describes no track of its own.
    #[serde(default)]
    pub via: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SidecarLine {
    pub id: String,
    #[serde(default)]
    pub train_length_m: Option<f64>,
    #[serde(default)]
    pub min_turnaround_s: Option<i64>,
    #[serde(default)]
    pub trains: Option<u32>,
    #[serde(default)]
    pub tracks: Vec<SidecarTrackChoice>,
    /// The line's path blocks. When given, they replace the line's own; an
    /// empty list clears them.
    #[serde(default)]
    pub path_blocks: Option<Vec<SidecarPathBlock>>,
    /// The game's track segments along the line's path, in travel order.
    /// When given, they replace the line's own; an empty list clears them.
    #[serde(default)]
    pub path_segments: Option<Vec<SidecarPathSegment>>,
    /// The track segments a train stands on at each stop where it stands.
    /// When given, they replace the line's own; an empty list clears them.
    #[serde(default)]
    pub stop_segments: Option<Vec<SidecarStopSegments>>,
}

/// The track segments a train stands on at one stop of its line.
#[derive(Debug, Clone, Deserialize)]
pub struct SidecarStopSegments {
    /// Index of the stop in the NIMBY line's stops.
    pub stop: usize,
    /// NIMBY station id of the stop.
    pub station: String,
    /// First and last position in the line's `path_segments`, both
    /// included.
    pub segments: (usize, usize),
}

impl SidecarStopSegments {
    fn to_model(&self) -> StopSegments {
        StopSegments {
            stop: self.stop,
            station: self.station.clone(),
            segments: self.segments,
        }
    }
}

/// A track segment the game reserves as one, on a line's path.
#[derive(Debug, Clone, Deserialize)]
pub struct SidecarPathSegment {
    pub id: SidecarSegmentId,
    pub enter: SidecarStopPosition,
    pub exit: SidecarStopPosition,
    /// Track near a stop with alternative platforms.
    #[serde(default)]
    pub alt: bool,
}

/// A track segment's NIMBY id, as a number or a string.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum SidecarSegmentId {
    Number(u64),
    Text(String),
}

impl SidecarSegmentId {
    fn to_model(&self) -> String {
        match self {
            Self::Number(id) => id.to_string(),
            Self::Text(id) => id.clone(),
        }
    }
}

impl SidecarPathSegment {
    fn to_model(&self) -> PathSegment {
        PathSegment {
            id: self.id.to_model(),
            enter: self.enter.to_model(),
            exit: self.exit.to_model(),
            alt: self.alt,
        }
    }
}

/// A path signal on a line's path and the stretch it reserves, up to the
/// next path signal facing the train or the next block balise.
#[derive(Debug, Clone, Deserialize)]
pub struct SidecarPathBlock {
    /// NIMBY id of the path signal.
    pub signal: String,
    pub enter: SidecarStopPosition,
    pub exit: SidecarStopPosition,
    /// The first and last of the line's `path_segments` the block covers.
    #[serde(default)]
    pub segments: Option<(usize, usize)>,
}

/// A point on a line's path between two consecutive stops.
#[derive(Debug, Clone, Deserialize)]
pub struct SidecarStopPosition {
    /// NIMBY station id of the stop the line leaves.
    pub from: String,
    /// NIMBY station id of the next stop, in travel order.
    pub to: String,
    /// Distance along the line's path from `from`.
    pub km: f64,
}

impl SidecarStopPosition {
    fn to_model(&self) -> StopPosition {
        StopPosition {
            from: self.from.clone(),
            to: self.to.clone(),
            km: self.km,
        }
    }
}

impl SidecarPathBlock {
    fn to_model(&self) -> PathBlock {
        PathBlock {
            signal: self.signal.clone(),
            enter: self.enter.to_model(),
            exit: self.exit.to_model(),
            segments: self.segments,
        }
    }
}

/// The track a line uses between two of its stops, from `km` along its
/// path from `from` to the next choice for the pair or to `to`.
#[derive(Debug, Clone, Deserialize)]
pub struct SidecarTrackChoice {
    /// NIMBY station id of the stop the line leaves.
    pub from: String,
    /// NIMBY station id of the next stop, in travel order.
    pub to: String,
    #[serde(default)]
    pub km: f64,
    /// Which of the tracks usable in the line's direction, from 0.
    pub nth: usize,
}

/// What applying a sidecar did, and what it could not use.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SidecarReport {
    pub warnings: Vec<String>,
    pub sections_applied: usize,
    pub loops_replaced: usize,
    pub loops_inserted: usize,
    /// Junction nodes inserted for track changes and junctions.
    pub junctions_inserted: usize,
    pub branches_connected: usize,
    pub blocks: usize,
    pub edges_retracked: usize,
    pub platforms_matched: usize,
    pub lines_matched: usize,
    /// Route segments given a track by `lines[].tracks`.
    pub tracks_chosen: usize,
    /// Path blocks set on lines by `lines[].path_blocks`.
    pub path_blocks: usize,
    /// Track segments set on lines by `lines[].path_segments`.
    pub path_segments: usize,
    /// Stops set on lines by `lines[].stop_segments`.
    pub stop_segments: usize,
    /// Edges of the importer's direct paths removed once their lines run
    /// another way: through a branch's junction or a through route's
    /// stations.
    pub direct_edges_removed: usize,
    /// `sections[]` entries with `via` whose lines were rerouted.
    pub through_routes: usize,
    /// Node and edge slots removed, for their generations: a removed slot
    /// can be refilled by a node of the same name before the import ends.
    pub removed: RemovedSlots,
}

impl SidecarReport {
    /// One line with the counts, for logs.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "sections={} through_routes={} loops_replaced={} loops_inserted={} junctions_inserted={} branches={} direct_edges_removed={} direct_nodes_removed={} blocks={} edges_retracked={} platforms={} lines={} tracks_chosen={} path_blocks={} path_segments={} stop_segments={} warnings={}",
            self.sections_applied,
            self.through_routes,
            self.loops_replaced,
            self.loops_inserted,
            self.junctions_inserted,
            self.branches_connected,
            self.direct_edges_removed,
            self.removed.nodes.len(),
            self.blocks,
            self.edges_retracked,
            self.platforms_matched,
            self.lines_matched,
            self.tracks_chosen,
            self.path_blocks,
            self.path_segments,
            self.stop_segments,
            self.warnings.len()
        )
    }

    fn warn(&mut self, message: String) {
        log::warn!("NIMBY sidecar: {message}");
        self.warnings.push(message);
    }

    /// One warning for every id in `ids`, listing the first few.
    fn warn_ids(&mut self, what: &str, ids: &[&str]) {
        if ids.is_empty() {
            return;
        }
        let listed = ids
            .iter()
            .take(MAX_LISTED_IDS)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let more = ids.len().saturating_sub(MAX_LISTED_IDS);
        let tail = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        self.warn(format!("{} {what}: {listed}{tail}", ids.len()));
    }
}

/// Parse a sidecar, refusing any schema or version but v1.
///
/// # Errors
/// When the text is not JSON, names another schema or version, or does not
/// match schema v1.
pub fn parse_sidecar(text: &str) -> Result<Sidecar, String> {
    let header: Header =
        serde_json::from_str(text).map_err(|e| format!("not a sidecar file: {e}"))?;
    if header.schema != SIDECAR_SCHEMA {
        return Err(format!(
            "sidecar schema is '{}', expected '{SIDECAR_SCHEMA}'",
            header.schema
        ));
    }
    if header.version != SIDECAR_VERSION {
        return Err(format!(
            "sidecar version {} is not supported, only version {SIDECAR_VERSION}",
            header.version
        ));
    }
    serde_json::from_str(text).map_err(|e| format!("sidecar does not match schema v1: {e}"))
}

/// Warn when the sidecar was read alongside another export than this one.
pub fn check_clock(
    sidecar: &Sidecar,
    export_clock_epoch_s: Option<i64>,
    report: &mut SidecarReport,
) {
    let (Some(sidecar_clock), Some(export_clock)) =
        (sidecar.source.export_clock_epoch_s, export_clock_epoch_s)
    else {
        return;
    };
    if sidecar_clock != export_clock {
        report.warn(format!(
            "sidecar was read alongside the export at clock {sidecar_clock}, this export is at clock {export_clock}"
        ));
    }
}

/// Imported stations by NIMBY id.
fn stations_by_id(graph: &RailwayGraph) -> HashMap<String, NodeIndex> {
    graph
        .graph
        .node_indices()
        .filter_map(|node| {
            let id = graph.graph[node].as_station()?.external_id.clone()?;
            Some((id, node))
        })
        .collect()
}

/// Apply every section to the graph: tracks, loops, junctions and blocks.
/// Lines already in the project follow each split, and their track choices
/// are corrected on every edge whose tracks changed.
pub fn apply_sections(project: &mut Project, sidecar: &Sidecar, report: &mut SidecarReport) {
    let stations = stations_by_id(&project.graph);
    let mut retracked: HashSet<usize> = HashSet::new();
    for section in sidecar.sections.iter().filter(|section| section.via.is_empty()) {
        let Some((from, to)) = section_ends(section, &stations, report) else {
            continue;
        };
        let Some(chain) = find_chain(&project.graph, from, to) else {
            report.warn(format!(
                "section {} -> {} maps to no chain of edges through loops and junctions; skipped",
                section.from, section.to
            ));
            continue;
        };
        let mut chain = SectionChain::new(&project.graph, chain);
        let Some(scale) = chain.scale(section, report) else {
            continue;
        };
        let context = SectionContext {
            section,
            scale,
            ends: (from, to),
            stations: &stations,
        };
        replace_and_insert_loops(project, &mut chain, &context, report);
        insert_junctions(project, &mut chain, &context, report);
        retracked.extend(apply_tracks(&mut project.graph, &chain, &context));
        apply_blocks(&mut project.graph, &chain, &context, report);
        report.sections_applied += 1;
    }
    report.edges_retracked = retracked.len();
    let graph = &project.graph;
    for line in &mut project.lines {
        let uses_retracked = line
            .forward_route
            .iter()
            .chain(&line.return_route)
            .any(|segment| retracked.contains(&segment.edge_index));
        if uses_retracked {
            line.validate_and_fix_track_indices(graph);
        }
    }
}

fn section_ends(
    section: &SidecarSection,
    stations: &HashMap<String, NodeIndex>,
    report: &mut SidecarReport,
) -> Option<(NodeIndex, NodeIndex)> {
    let from = stations.get(&section.from);
    let to = stations.get(&section.to);
    if let (Some(&from), Some(&to)) = (from, to) {
        return Some((from, to));
    }
    report.warn(format!(
        "section {} -> {} names a station the project does not have; skipped",
        section.from, section.to
    ));
    None
}

/// Whether a chain may pass through `node`: a passing loop or a junction.
fn is_chain_node(graph: &RailwayGraph, node: NodeIndex) -> bool {
    match &graph.graph[node] {
        Node::Station(station) => station.passing_loop,
        Node::Junction(_) => true,
    }
}

/// The fewest edges from `from` to `to` that pass only through passing
/// loops and junctions, each with whether it runs source -> target in the
/// `from` -> `to` direction.
#[must_use]
pub fn find_chain(
    graph: &RailwayGraph,
    from: NodeIndex,
    to: NodeIndex,
) -> Option<Vec<(EdgeIndex, bool)>> {
    let mut came_from: HashMap<NodeIndex, (NodeIndex, EdgeIndex, bool)> = HashMap::new();
    let mut queue = VecDeque::from([from]);
    let mut seen = HashSet::from([from]);
    while let Some(node) = queue.pop_front() {
        let outgoing = graph
            .graph
            .edges_directed(node, Direction::Outgoing)
            .map(|edge| (edge.id(), edge.target(), true));
        let incoming = graph
            .graph
            .edges_directed(node, Direction::Incoming)
            .map(|edge| (edge.id(), edge.source(), false));
        for (edge, next, along) in outgoing.chain(incoming) {
            if next != to && (!is_chain_node(graph, next) || seen.contains(&next)) {
                continue;
            }
            came_from.insert(next, (node, edge, along));
            if next == to {
                return Some(walk_back(&came_from, from, to));
            }
            seen.insert(next);
            queue.push_back(next);
        }
    }
    None
}

/// Whether a sidecar section may start or end at `node`: a station that is
/// not a passing loop, or any station with a NIMBY id.
fn is_section_end(graph: &RailwayGraph, node: NodeIndex) -> bool {
    graph.graph[node]
        .as_station()
        .is_some_and(|station| !station.passing_loop || station.external_id.is_some())
}

/// A pair of stations that `find_chain` joins, the way the sidecar importer
/// matches a section: the edges from `from` to `to`, each with whether it
/// runs source -> target in that direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationSection {
    pub from: NodeIndex,
    pub to: NodeIndex,
    pub edges: Vec<(EdgeIndex, bool)>,
}

/// The section ends reachable from `from` through passing loops and
/// junctions only, with a higher index than `from`.
fn section_ends_from(graph: &RailwayGraph, from: NodeIndex) -> Vec<NodeIndex> {
    let mut ends = Vec::new();
    let mut seen = HashSet::from([from]);
    let mut queue = VecDeque::from([from]);
    while let Some(node) = queue.pop_front() {
        for next in graph.graph.neighbors_undirected(node) {
            if !seen.insert(next) {
                continue;
            }
            if is_section_end(graph, next) && next.index() > from.index() {
                ends.push(next);
            }
            if is_chain_node(graph, next) {
                queue.push_back(next);
            }
        }
    }
    ends.sort_unstable();
    ends
}

/// Every station pair a sidecar section can name, in node index order: each
/// pair joined by a chain of edges through passing loops and junctions only,
/// with the chain `find_chain` picks. Ends are stations that are not passing
/// loops, or that have a NIMBY id.
#[must_use]
pub fn station_sections(graph: &RailwayGraph) -> Vec<StationSection> {
    let mut starts: Vec<NodeIndex> = graph
        .graph
        .node_indices()
        .filter(|&node| is_section_end(graph, node))
        .collect();
    starts.sort_unstable();
    starts
        .into_iter()
        .flat_map(|from| {
            section_ends_from(graph, from)
                .into_iter()
                .filter_map(move |to| {
                    find_chain(graph, from, to).map(|edges| StationSection { from, to, edges })
                })
        })
        .collect()
}

fn walk_back(
    came_from: &HashMap<NodeIndex, (NodeIndex, EdgeIndex, bool)>,
    from: NodeIndex,
    to: NodeIndex,
) -> Vec<(EdgeIndex, bool)> {
    let mut chain = Vec::new();
    let mut node = to;
    while node != from {
        let Some(&(previous, edge, along)) = came_from.get(&node) else {
            break;
        };
        chain.push((edge, along));
        node = previous;
    }
    chain.reverse();
    chain
}

/// One edge of a section's chain, with its span in graph km from `from`.
#[derive(Debug, Clone, Copy)]
struct ChainEdge {
    edge: EdgeIndex,
    /// The edge runs source -> target in the section's direction.
    along: bool,
    start: f64,
    end: f64,
}

impl ChainEdge {
    /// Distance from the edge's source to chain position `at`.
    fn offset_from_source(&self, at: f64) -> f64 {
        if self.along {
            at - self.start
        } else {
            self.end - at
        }
    }
}

/// A section's edges in order from `from` to `to`.
struct SectionChain {
    edges: Vec<ChainEdge>,
    total: f64,
}

impl SectionChain {
    fn new(graph: &RailwayGraph, chain: Vec<(EdgeIndex, bool)>) -> Self {
        let mut edges = Vec::with_capacity(chain.len());
        let mut at = 0.0;
        for (edge, along) in chain {
            let length = graph
                .graph
                .edge_weight(edge)
                .and_then(|segment| segment.distance)
                .unwrap_or(0.0);
            edges.push(ChainEdge {
                edge,
                along,
                start: at,
                end: at + length,
            });
            at += length;
        }
        Self { edges, total: at }
    }

    /// Sidecar km per graph km, with a warning when the two lengths differ
    /// by more than the importer's distance tolerance. `None` when the chain
    /// has no distances to place anything by.
    fn scale(&self, section: &SidecarSection, report: &mut SidecarReport) -> Option<f64> {
        if self.total <= 0.0 {
            report.warn(format!(
                "section {} -> {} has no track distances to place km values by; skipped",
                section.from, section.to
            ));
            return None;
        }
        let Some(length_km) = section.length_km.filter(|km| *km > 0.0) else {
            return Some(1.0);
        };
        if (length_km - self.total).abs() > self.total * DISTANCE_TOLERANCE_PERCENT {
            report.warn(format!(
                "section {} -> {} is {length_km} km in the sidecar but {:.3} km in the project",
                section.from, section.to, self.total
            ));
        }
        Some(length_km / self.total)
    }

    /// Nodes between the chain's edges, with their chain positions.
    fn inner_nodes(&self, graph: &RailwayGraph) -> Vec<(NodeIndex, f64)> {
        self.edges
            .windows(2)
            .filter_map(|pair| {
                let node = shared_node(graph, pair[0].edge, pair[1].edge)?;
                Some((node, pair[0].end))
            })
            .collect()
    }

    /// The chain node within `NODE_SNAP_KM` of chain position `at`, the
    /// section's ends included.
    fn node_near(
        &self,
        graph: &RailwayGraph,
        at: f64,
        snap: f64,
        ends: (NodeIndex, NodeIndex),
    ) -> Option<NodeIndex> {
        if at <= snap {
            return Some(ends.0);
        }
        if at >= self.total - snap {
            return Some(ends.1);
        }
        self.inner_nodes(graph)
            .into_iter()
            .find(|(_, position)| (position - at).abs() <= snap)
            .map(|(node, _)| node)
    }

    /// The chain edge that holds chain position `at`.
    fn edge_at(&self, at: f64) -> Option<usize> {
        self.edges
            .iter()
            .position(|edge| at < edge.end)
            .or_else(|| self.edges.len().checked_sub(1))
    }

    /// Split the chain edge holding `at` through `node`; returns false when
    /// `at` lies on no edge's interior.
    fn split(&mut self, project: &mut Project, at: f64, node: NodeIndex) -> bool {
        let Some(index) = self.edge_at(at) else {
            return false;
        };
        let edge = self.edges[index];
        let length = edge.end - edge.start;
        if length <= 0.0 {
            return false;
        }
        let fraction = edge.offset_from_source(at) / length;
        place_between(&mut project.graph, edge.edge, node, fraction);
        let is_junction = project.graph.graph[node].is_junction();
        let (first, second) = split_edge_with_node(project, edge.edge, node, fraction, is_junction);
        let (near, far) = if edge.along {
            (first, second)
        } else {
            (second, first)
        };
        let halves = [
            ChainEdge {
                edge: near,
                along: edge.along,
                start: edge.start,
                end: at,
            },
            ChainEdge {
                edge: far,
                along: edge.along,
                start: at,
                end: edge.end,
            },
        ];
        self.edges.splice(index..=index, halves);
        true
    }
}

fn shared_node(graph: &RailwayGraph, a: EdgeIndex, b: EdgeIndex) -> Option<NodeIndex> {
    let (a1, a2) = graph.graph.edge_endpoints(a)?;
    let (b1, b2) = graph.graph.edge_endpoints(b)?;
    [a1, a2].into_iter().find(|node| *node == b1 || *node == b2)
}

/// Put `node` at `fraction` of the way from `edge`'s source to its target,
/// when both ends have a position.
fn place_between(graph: &mut RailwayGraph, edge: EdgeIndex, node: NodeIndex, fraction: f64) {
    let position = graph
        .graph
        .edge_endpoints(edge)
        .and_then(|(source, target)| {
            let (sx, sy) = graph.graph.node_weight(source)?.position()?;
            let (tx, ty) = graph.graph.node_weight(target)?.position()?;
            Some((sx + (tx - sx) * fraction, sy + (ty - sy) * fraction))
        });
    if let Some(weight) = graph.graph.node_weight_mut(node) {
        weight.set_position(position);
    }
}

/// What one section's application needs besides the chain.
struct SectionContext<'a> {
    section: &'a SidecarSection,
    /// Sidecar km per graph km.
    scale: f64,
    ends: (NodeIndex, NodeIndex),
    stations: &'a HashMap<String, NodeIndex>,
}

impl SectionContext<'_> {
    /// Chain position (graph km) of a sidecar km value.
    fn at(&self, km: f64) -> f64 {
        km / self.scale
    }

    fn snap(&self) -> f64 {
        NODE_SNAP_KM / self.scale
    }

    fn name(&self) -> String {
        format!("{} -> {}", self.section.from, self.section.to)
    }
}

/// Numbered loop platforms, each `length_m` long, keeping the names of
/// platforms the loop already has.
fn loop_platforms(existing: &[Platform], tracks: usize, length_m: Option<f64>) -> Vec<Platform> {
    (0..tracks.max(1))
        .map(|index| Platform {
            name: existing
                .get(index)
                .map_or_else(|| (index + 1).to_string(), |platform| platform.name.clone()),
            length_m,
            arrive_from: Vec::new(),
        })
        .collect()
}

/// Rename and re-platform an existing loop node.
fn update_loop(graph: &mut RailwayGraph, node: NodeIndex, sidecar_loop: &SidecarLoop) {
    let Some(station) = graph
        .graph
        .node_weight_mut(node)
        .and_then(Node::as_station_mut)
    else {
        return;
    };
    if let Some(name) = &sidecar_loop.name {
        station.name.clone_from(name);
    }
    let tracks = sidecar_loop
        .tracks
        .unwrap_or(station.platforms.len().max(DEFAULT_LOOP_TRACKS));
    station.platforms = loop_platforms(&station.platforms, tracks, sidecar_loop.usable_length_m);
}

fn new_loop(sidecar_loop: &SidecarLoop) -> StationNode {
    StationNode {
        name: sidecar_loop
            .name
            .clone()
            .unwrap_or_else(|| DEFAULT_LOOP_NAME.to_string()),
        position: None,
        passing_loop: true,
        platforms: loop_platforms(
            &[],
            sidecar_loop.tracks.unwrap_or(DEFAULT_LOOP_TRACKS),
            sidecar_loop.usable_length_m,
        ),
        label_position: None,
        external_id: None,
        lonlat: None,
    }
}

/// Loops that are not NIMBY stations replace the nearest synthesized loop
/// node within the importer's waypoint tolerance, or split the chain.
fn replace_and_insert_loops(
    project: &mut Project,
    chain: &mut SectionChain,
    context: &SectionContext,
    report: &mut SidecarReport,
) {
    let tolerance = PASSING_LOOP_WAYPOINT_TOLERANCE / METERS_PER_KM / context.scale;
    let mut candidates: Vec<(NodeIndex, f64)> = chain
        .inner_nodes(&project.graph)
        .into_iter()
        .filter(|(node, _)| {
            project.graph.graph[*node]
                .as_station()
                .is_some_and(|station| station.passing_loop && station.external_id.is_none())
        })
        .collect();
    let mut inserts = Vec::new();
    for sidecar_loop in context.section.loops.iter().filter(|l| !l.stops) {
        let at = context.at(sidecar_loop.km);
        let nearest = candidates
            .iter()
            .enumerate()
            .filter(|(_, (_, position))| (position - at).abs() <= tolerance)
            .min_by(|(_, (_, a)), (_, (_, b))| (a - at).abs().total_cmp(&(b - at).abs()))
            .map(|(index, _)| index);
        match nearest {
            Some(index) => {
                let (node, _) = candidates.swap_remove(index);
                update_loop(&mut project.graph, node, sidecar_loop);
                report.loops_replaced += 1;
            }
            None => inserts.push((at, sidecar_loop)),
        }
    }
    for (at, sidecar_loop) in inserts {
        if chain
            .node_near(&project.graph, at, context.snap(), context.ends)
            .is_some()
        {
            report.warn(format!(
                "section {}: loop at km {} sits on an existing node; skipped",
                context.name(),
                sidecar_loop.km
            ));
            continue;
        }
        let node = project
            .graph
            .graph
            .add_node(Node::Station(new_loop(sidecar_loop)));
        if chain.split(project, at, node) {
            report.loops_inserted += 1;
        } else {
            project.graph.graph.remove_node(node);
        }
    }
}

/// Track changes and junctions split the chain with a junction node, or use
/// a chain node already at their km.
fn insert_junctions(
    project: &mut Project,
    chain: &mut SectionChain,
    context: &SectionContext,
    report: &mut SidecarReport,
) {
    let changes = context
        .section
        .track_changes
        .iter()
        .map(|change| (change.km, None));
    let junctions = context
        .section
        .junctions
        .iter()
        .map(|junction| (junction.km, Some(junction)));
    for (km, junction) in changes.chain(junctions) {
        let at = context.at(km);
        let existing = chain.node_near(&project.graph, at, context.snap(), context.ends);
        let Some(node) = existing.or_else(|| split_with_junction(project, chain, at, report))
        else {
            continue;
        };
        if let Some(junction) = junction {
            let branch_edge = connect_branch(project, node, at, chain, junction, context, report);
            set_junction_bearings(&mut project.graph, chain, node, junction, branch_edge);
        }
    }
}

/// Split the chain at `at` with a new junction; `None` when `at` lies on no
/// edge's interior.
fn split_with_junction(
    project: &mut Project,
    chain: &mut SectionChain,
    at: f64,
    report: &mut SidecarReport,
) -> Option<NodeIndex> {
    let node = project.graph.add_junction(Junction {
        name: None,
        position: None,
        routing_rules: Vec::new(),
        label_position: None,
        external_id: None,
        grade_separated: false,
    });
    if !chain.split(project, at, node) {
        project.graph.graph.remove_node(node);
        return None;
    }
    report.junctions_inserted += 1;
    Some(node)
}

/// Mark the junction's grade separation and join it to the branch station
/// when the importer built that station. When the importer built a path
/// from a section end to the branch station beside the section, its lines
/// run through the junction instead. Returns the edge that leaves the
/// junction toward the branch station.
fn connect_branch(
    project: &mut Project,
    node: NodeIndex,
    at: f64,
    chain: &SectionChain,
    junction: &SidecarJunction,
    context: &SectionContext,
    report: &mut SidecarReport,
) -> Option<EdgeIndex> {
    let graph = &mut project.graph;
    let Some(existing) = graph.get_junction_mut(node) else {
        report.warn(format!(
            "section {}: junction at km {} falls on a station; skipped",
            context.name(),
            junction.km
        ));
        return None;
    };
    existing.grade_separated = !junction.flat.unwrap_or(true);
    let branch = junction
        .to_station
        .as_ref()
        .and_then(|id| context.stations.get(id).copied())?;
    let (from, to) = context.ends;
    if branch == from || branch == to {
        return None;
    }
    if let Some(joined) = branch_path(graph, chain, node, node, branch) {
        return joined.first().map(|&(edge, _)| edge);
    }
    let direct = direct_branch(graph, chain, node, from, branch, at)
        .map(|direct| (direct, true))
        .or_else(|| {
            direct_branch(graph, chain, node, to, branch, chain.total - at).map(|d| (d, false))
        });
    let tracks = super::shared::create_tracks_with_count(1, project.settings.track_handedness);
    let (branch_end, length) = direct
        .as_ref()
        .map_or((branch, None), |(direct, _)| (direct.branch_end, Some(direct.length)));
    let branch_edge = project.graph.add_track(node, branch_end, tracks, length);
    report.branches_connected += 1;
    if let Some((direct, from_start)) = direct {
        if let Some(mut path) = chain_path(&project.graph, chain, direct.end, from_start, node) {
            path.push(branch_edge);
            reroute_direct_branch(project, &path, &direct, report);
        }
    }
    Some(branch_edge)
}

/// The edges from `start` to the branch station through passing loops and
/// junctions (`find_chain`), when they share no edge with the section and,
/// from a section end, do not pass the junction.
fn branch_path(
    graph: &RailwayGraph,
    chain: &SectionChain,
    junction: NodeIndex,
    start: NodeIndex,
    branch: NodeIndex,
) -> Option<Vec<(EdgeIndex, bool)>> {
    let path = find_chain(graph, start, branch)?;
    let beside = path.iter().all(|&(edge, _)| {
        let on_section = chain.edges.iter().any(|chain_edge| chain_edge.edge == edge);
        let passes_junction = start != junction
            && graph
                .graph
                .edge_endpoints(edge)
                .is_some_and(|(source, target)| source == junction || target == junction);
        !on_section && !passes_junction
    });
    beside.then_some(path)
}

/// The importer's path from a section end to a branch station, the part of
/// it that runs beside the section up to the junction.
struct DirectBranch {
    /// The path's edges from `end` up to and including the one that reaches
    /// past the junction's distance from `end`.
    shared: Vec<EdgeIndex>,
    /// The nodes between the shared edges.
    inner: Vec<NodeIndex>,
    end: NodeIndex,
    /// Where the last shared edge ends: the branch station, or the first
    /// node of the path past the junction.
    branch_end: NodeIndex,
    /// The branch length from the junction to `branch_end`.
    length: f64,
}

/// The importer's path from `end` to the branch station, when it runs beside
/// the section and is longer than `along`, the junction's distance from
/// `end`.
fn direct_branch(
    graph: &RailwayGraph,
    chain: &SectionChain,
    junction: NodeIndex,
    end: NodeIndex,
    branch: NodeIndex,
    along: f64,
) -> Option<DirectBranch> {
    let path = branch_path(graph, chain, junction, end, branch)?;
    let mut reached = 0.0;
    let mut shared = Vec::new();
    let mut inner = Vec::new();
    for (edge, forward) in path {
        let (source, target) = graph.graph.edge_endpoints(edge)?;
        reached += graph.graph.edge_weight(edge)?.distance?;
        let at = if forward { target } else { source };
        shared.push(edge);
        if reached > along {
            return Some(DirectBranch {
                shared,
                inner,
                end,
                branch_end: at,
                length: reached - along,
            });
        }
        inner.push(at);
    }
    None
}

/// The chain's edges from section end `end` to `node`, in order from `end`:
/// the chain's own order from its start, else reversed.
fn chain_path(
    graph: &RailwayGraph,
    chain: &SectionChain,
    end: NodeIndex,
    from_start: bool,
    node: NodeIndex,
) -> Option<Vec<EdgeIndex>> {
    let mut edges: Vec<EdgeIndex> = chain.edges.iter().map(|edge| edge.edge).collect();
    if !from_start {
        edges.reverse();
    }
    let mut at = end;
    let mut path = Vec::new();
    for edge in edges {
        if at == node {
            return Some(path);
        }
        let (source, target) = graph.graph.edge_endpoints(edge)?;
        at = if source == at { target } else { source };
        path.push(edge);
    }
    (at == node).then_some(path)
}

/// Run every line on the shared edges over `path` instead: along the chain
/// from the section end to the junction, then the branch edge. Each run
/// over the shared edges keeps its run time, spread over the new edges by
/// distance, its wait and its stop. Shared edges no line uses any more go,
/// and so do the loops and junctions between them left with no edges.
fn reroute_direct_branch(
    project: &mut Project,
    path: &[EdgeIndex],
    direct: &DirectBranch,
    report: &mut SidecarReport,
) {
    let graph = &project.graph;
    let handedness = project.settings.track_handedness;
    for line in &mut project.lines {
        reroute_route(&mut line.forward_route, graph, (direct, path), false, handedness);
        reroute_route(&mut line.return_route, graph, (direct, path), true, handedness);
    }
    for &edge in &direct.shared {
        if project
            .lines
            .iter()
            .any(|line| line.uses_edge(edge.index()))
        {
            continue;
        }
        project.graph.graph.remove_edge(edge);
        report.direct_edges_removed += 1;
        report.removed.edges.push(edge.index());
    }
    for &node in &direct.inner {
        let graph = &mut project.graph.graph;
        if graph.neighbors_undirected(node).next().is_none() {
            graph.remove_node(node);
            report.removed.nodes.push(node.index());
        }
    }
}

/// Replace each run over the shared edges in `route` by `path` (section
/// end to `branch_end`) in travel order. The neighbouring segments tell the
/// order; a route of one segment runs the edge source to target, or the
/// other way when `against_by_default`.
fn reroute_route(
    route: &mut Vec<RouteSegment>,
    graph: &RailwayGraph,
    (direct, path): (&DirectBranch, &[EdgeIndex]),
    against_by_default: bool,
    handedness: TrackHandedness,
) {
    let shared: Vec<usize> = direct.shared.iter().map(|edge| edge.index()).collect();
    if !route
        .iter()
        .any(|segment| shared.contains(&segment.edge_index))
    {
        return;
    }
    let arrives_at = segment_destinations(route, graph);
    let single = route.len() == 1;
    let mut rerouted = Vec::with_capacity(route.len() + path.len());
    let mut index = 0;
    while index < route.len() {
        if !starts_with_run(&route[index..], &shared) {
            rerouted.push(route[index].clone());
            index += 1;
            continue;
        }
        let last = index + shared.len() - 1;
        let toward_branch = if single {
            let (source, target) = graph
                .graph
                .edge_endpoints(direct.shared[0])
                .unwrap_or_default();
            (if against_by_default { target } else { source }) == direct.end
        } else {
            arrives_at[last] != Some(direct.end)
        };
        let run = &route[index..=last];
        rerouted.extend(rerouted_run(graph, run, toward_branch, (direct, path), handedness));
        index = last + 1;
    }
    *route = rerouted;
}

/// Run every line on the direct chain of a `sections[]` entry with `via`
/// over its stations instead, without stopping at them, as
/// [`reroute_direct_branch`] reroutes a branch. One entry covers both
/// directions. An entry with no direct chain in the graph has nothing to
/// reroute.
pub fn apply_through_routes(project: &mut Project, sidecar: &Sidecar, report: &mut SidecarReport) {
    let stations = stations_by_id(&project.graph);
    for section in sidecar.sections.iter().filter(|section| !section.via.is_empty()) {
        let ids = std::iter::once(&section.from)
            .chain(&section.via)
            .chain(std::iter::once(&section.to));
        let Some(nodes) = ids.map(|id| stations.get(id).copied()).collect::<Option<Vec<_>>>() else {
            report.warn(format!(
                "through route {} -> {} names a station the project does not have; skipped",
                section.from, section.to
            ));
            continue;
        };
        let (Some(&from), Some(&to)) = (nodes.first(), nodes.last()) else {
            continue;
        };
        let Some(direct) = find_chain(&project.graph, from, to) else {
            continue;
        };
        let Some(path) = through_path(&project.graph, &nodes) else {
            report.warn(format!(
                "through route {} -> {} has no chain of edges through its via stations; skipped",
                section.from, section.to
            ));
            continue;
        };
        let branch = DirectBranch {
            shared: direct.iter().map(|&(edge, _)| edge).collect(),
            inner: chain_inner_nodes(&project.graph, from, &direct),
            end: from,
            branch_end: to,
            length: path_length(&project.graph, &path),
        };
        reroute_direct_branch(project, &path, &branch, report);
        report.through_routes += 1;
    }
}

/// The edges from the first of `nodes` to the last through each of them,
/// passing only loops and junctions between two of them.
fn through_path(graph: &RailwayGraph, nodes: &[NodeIndex]) -> Option<Vec<EdgeIndex>> {
    nodes.windows(2).try_fold(Vec::new(), |mut path, pair| {
        let chain = find_chain(graph, pair[0], pair[1])?;
        path.extend(chain.into_iter().map(|(edge, _)| edge));
        Some(path)
    })
}

/// The nodes between the edges of `chain`, walked from `from`.
fn chain_inner_nodes(graph: &RailwayGraph, from: NodeIndex, chain: &[(EdgeIndex, bool)]) -> Vec<NodeIndex> {
    let mut at = from;
    let mut nodes: Vec<NodeIndex> = chain
        .iter()
        .filter_map(|&(edge, _)| {
            let (source, target) = graph.graph.edge_endpoints(edge)?;
            at = if source == at { target } else { source };
            Some(at)
        })
        .collect();
    nodes.pop();
    nodes
}

/// The summed distance of `path`, in km.
fn path_length(graph: &RailwayGraph, path: &[EdgeIndex]) -> f64 {
    path.iter()
        .filter_map(|&edge| graph.graph.edge_weight(edge).and_then(|segment| segment.distance))
        .sum()
}

/// Whether `route` starts with every shared edge, in either order.
fn starts_with_run(route: &[RouteSegment], shared: &[usize]) -> bool {
    let Some(run) = route.get(..shared.len()) else {
        return false;
    };
    let edges = run.iter().map(|segment| segment.edge_index);
    edges.clone().eq(shared.iter().copied()) || edges.eq(shared.iter().rev().copied())
}

/// The segments of `path` for one run over the shared edges: the run's
/// total time (when every segment has one), its first origin platform, and
/// the destination platform, wait and stop of its last segment.
fn rerouted_run(
    graph: &RailwayGraph,
    run: &[RouteSegment],
    toward_branch: bool,
    (direct, path): (&DirectBranch, &[EdgeIndex]),
    handedness: TrackHandedness,
) -> Vec<RouteSegment> {
    let (Some(first), Some(last)) = (run.first(), run.last()) else {
        return Vec::new();
    };
    let (from, edges) = if toward_branch {
        (direct.end, path.to_vec())
    } else {
        (direct.branch_end, path.iter().rev().copied().collect())
    };
    let leg = Leg {
        from,
        origin_platform: first.origin_platform,
        destination_platform: last.destination_platform,
        travel: run_time(run),
        wait: last.wait_time,
        stop: last.external_stop_idx,
        alternatives: AlternativePlatforms {
            origin: first.alternative_platforms.origin.clone(),
            destination: last.alternative_platforms.destination.clone(),
        },
        profile: run_profile(graph, run),
    };
    leg_segments(graph, &edges, &leg, handedness)
}

/// The time from the start of `run` to its arrival at its last node: its
/// runs and the waits before its last segment. `None` when a segment has no
/// duration.
fn run_time(run: &[RouteSegment]) -> Option<chrono::Duration> {
    let waits = run
        .split_last()
        .map_or(chrono::Duration::zero(), |(_, leading)| leading.iter().map(|s| s.wait_time).sum());
    run.iter()
        .map(|segment| segment.duration)
        .sum::<Option<chrono::Duration>>()
        .map(|runs| runs + waits)
}

/// The time profile `run` keeps: distance run against seconds since it
/// started, at the end of each of its segments, twice where it waits before
/// its last. Empty when a segment has no duration or its edge no distance.
fn run_profile(graph: &RailwayGraph, run: &[RouteSegment]) -> Vec<(f64, f64)> {
    let mut profile = vec![(0.0, 0.0)];
    let (mut distance, mut seconds) = (0.0, 0.0);
    for (i, segment) in run.iter().enumerate() {
        let edge = graph.graph.edge_weight(EdgeIndex::new(segment.edge_index));
        let (Some(length), Some(duration)) = (edge.and_then(|e| e.distance), segment.duration) else {
            return Vec::new();
        };
        distance += length;
        seconds += duration.as_seconds_f64();
        profile.push((distance, seconds));
        if i + 1 < run.len() && segment.wait_time > chrono::Duration::zero() {
            seconds += segment.wait_time.as_seconds_f64();
            profile.push((distance, seconds));
        }
    }
    profile
}

/// Give the edges at a sidecar junction the track bearings the sidecar
/// read there: the section's half toward `to` the along bearing, the half
/// toward `from` its reverse, and the branch edge the branch bearing.
fn set_junction_bearings(
    graph: &mut RailwayGraph,
    chain: &SectionChain,
    node: NodeIndex,
    junction: &SidecarJunction,
    branch_edge: Option<EdgeIndex>,
) {
    if !graph.graph[node].is_junction() {
        return;
    }
    let along = junction.along_bearing_deg;
    let halves = chain
        .edges
        .windows(2)
        .find(|pair| shared_node(graph, pair[0].edge, pair[1].edge) == Some(node))
        .map(|pair| (pair[0].edge, pair[1].edge));
    if let Some((toward_from, toward_to)) = halves {
        set_bearing(graph, toward_from, node, along.map(|b| b + HALF_TURN_DEG));
        set_bearing(graph, toward_to, node, along);
    }
    if let Some(edge) = branch_edge {
        set_bearing(graph, edge, node, junction.branch_bearing_deg);
    }
}

/// Set `edge`'s bearing where it leaves `node`, within 0 to 360 degrees.
fn set_bearing(graph: &mut RailwayGraph, edge: EdgeIndex, node: NodeIndex, bearing: Option<f64>) {
    let Some(bearing) = bearing.filter(|bearing| bearing.is_finite()) else {
        return;
    };
    let Some((source, _)) = graph.graph.edge_endpoints(edge) else {
        return;
    };
    let Some(segment) = graph.graph.edge_weight_mut(edge) else {
        return;
    };
    let bearing = Some(bearing.rem_euclid(FULL_TURN_DEG));
    if source == node {
        segment.source_bearing_deg = bearing;
    } else {
        segment.target_bearing_deg = bearing;
    }
}

fn track_direction(direction: SidecarTrackDirection, along: bool) -> TrackDirection {
    match (direction, along) {
        (SidecarTrackDirection::Bidirectional, _) => TrackDirection::Bidirectional,
        (SidecarTrackDirection::Forward, true) | (SidecarTrackDirection::Backward, false) => {
            TrackDirection::Forward
        }
        (SidecarTrackDirection::Backward, true) | (SidecarTrackDirection::Forward, false) => {
            TrackDirection::Backward
        }
    }
}

fn block_direction(direction: SidecarBlockDirection, along: bool) -> BlockDirection {
    match (direction, along) {
        (SidecarBlockDirection::Both, _) => BlockDirection::Both,
        (SidecarBlockDirection::Forward, true) | (SidecarBlockDirection::Backward, false) => {
            BlockDirection::Forward
        }
        (SidecarBlockDirection::Backward, true) | (SidecarBlockDirection::Forward, false) => {
            BlockDirection::Backward
        }
    }
}

/// The track layout in force at chain position `at`: the last change at or
/// before it, else the section's own.
fn tracks_at<'a>(context: &SectionContext<'a>, at: f64) -> Option<&'a [SidecarTrack]> {
    context
        .section
        .track_changes
        .iter()
        .filter(|change| context.at(change.km) <= at)
        .max_by(|a, b| a.km.total_cmp(&b.km))
        .map(|change| change.tracks.as_slice())
        .or(context.section.tracks.as_deref())
}

/// Set each chain edge's tracks, oriented to the edge. Returns the edges
/// whose tracks changed.
fn apply_tracks(
    graph: &mut RailwayGraph,
    chain: &SectionChain,
    context: &SectionContext,
) -> Vec<usize> {
    let mut changed = Vec::new();
    for edge in &chain.edges {
        let Some(layout) = tracks_at(context, (edge.start + edge.end) / 2.0) else {
            continue;
        };
        let tracks: Vec<Track> = layout
            .iter()
            .map(|track| Track {
                direction: track_direction(track.direction, edge.along),
            })
            .collect();
        let Some(segment) = graph.graph.edge_weight_mut(edge.edge) else {
            continue;
        };
        if !tracks.is_empty() && segment.tracks != tracks {
            segment.tracks = tracks;
            changed.push(edge.edge.index());
        }
    }
    changed
}

/// Replace the chain edges' blocks with the section's, measured from each
/// edge's source.
fn apply_blocks(
    graph: &mut RailwayGraph,
    chain: &SectionChain,
    context: &SectionContext,
    report: &mut SidecarReport,
) {
    for edge in &chain.edges {
        if let Some(segment) = graph.graph.edge_weight_mut(edge.edge) {
            segment.blocks.clear();
        }
    }
    for block in &context.section.blocks {
        let at = context.at(block.km);
        let Some(edge) = chain.edge_at(at).map(|index| chain.edges[index]) else {
            continue;
        };
        let Some(segment) = graph.graph.edge_weight_mut(edge.edge) else {
            continue;
        };
        if block.track >= segment.tracks.len() {
            report.warn(format!(
                "section {}: block at km {} names track {} of {}; skipped",
                context.name(),
                block.km,
                block.track,
                segment.tracks.len()
            ));
            continue;
        }
        segment.blocks.push(BlockBoundary {
            at_km: edge
                .offset_from_source(at)
                .clamp(0.0, edge.end - edge.start),
            track: block.track,
            direction: block_direction(block.direction, edge.along),
            signal_id: block.signal_id.clone(),
        });
        segment.blocks.sort_by(|a, b| a.at_km.total_cmp(&b.at_km));
        report.blocks += 1;
    }
}

/// Set station coordinates, and platform lengths and arrival sides on the
/// stations' platforms, matched by normalized platform name.
pub fn apply_stations(graph: &mut RailwayGraph, sidecar: &Sidecar, report: &mut SidecarReport) {
    let stations = stations_by_id(graph);
    let mut missing: Vec<&str> = Vec::new();
    let mut unmatched: Vec<String> = Vec::new();
    for sidecar_station in &sidecar.stations {
        let Some(station) = stations
            .get(&sidecar_station.id)
            .and_then(|&node| graph.graph.node_weight_mut(node))
            .and_then(Node::as_station_mut)
        else {
            missing.push(&sidecar_station.id);
            continue;
        };
        if sidecar_station.lonlat.is_some() {
            station.lonlat = sidecar_station.lonlat;
        }
        for sidecar_platform in &sidecar_station.platforms {
            let name = normalize_platform_name(&sidecar_platform.name);
            let Some(platform) = station
                .platforms
                .iter_mut()
                .find(|platform| normalize_platform_name(&platform.name) == name)
            else {
                unmatched.push(format!("{} {}", sidecar_station.id, sidecar_platform.name));
                continue;
            };
            if sidecar_platform.length_m.is_some() {
                platform.length_m = sidecar_platform.length_m;
            }
            if let Some(arrive_from) = &sidecar_platform.arrive_from {
                platform.arrive_from.clone_from(arrive_from);
            }
            report.platforms_matched += 1;
        }
    }
    report.warn_ids("sidecar stations are not in the project", &missing);
    let unmatched: Vec<&str> = unmatched.iter().map(String::as_str).collect();
    report.warn_ids(
        "sidecar platforms match no platform a line uses",
        &unmatched,
    );
}

/// Set train length, turnaround, fleet, track choices and path blocks on
/// lines by NIMBY line id.
pub fn apply_lines(
    lines: &mut [Line],
    graph: &RailwayGraph,
    sidecar: &Sidecar,
    report: &mut SidecarReport,
) {
    let by_id: HashMap<&str, &SidecarLine> = sidecar
        .lines
        .iter()
        .map(|line| (line.id.as_str(), line))
        .collect();
    let mut matched: HashSet<&str> = HashSet::new();
    for line in lines.iter_mut() {
        let Some(sidecar_line) = line.external_id.as_deref().and_then(|id| by_id.get(id)) else {
            continue;
        };
        if sidecar_line.train_length_m.is_some() {
            line.train_length_m = sidecar_line.train_length_m;
        }
        if sidecar_line.min_turnaround_s.is_some() {
            line.min_turnaround_s = sidecar_line.min_turnaround_s;
        }
        if sidecar_line.trains.is_some() {
            line.fleet_in_save = sidecar_line.trains;
        }
        let unused = choose_tracks(line, graph, &sidecar_line.tracks, report);
        let pairs: Vec<String> = unused
            .iter()
            .map(|choice| format!("{} {} -> {}", sidecar_line.id, choice.from, choice.to))
            .collect();
        let pairs: Vec<&str> = pairs.iter().map(String::as_str).collect();
        report.warn_ids("sidecar track choices name stop pairs their line does not run", &pairs);
        set_paths(line, graph, sidecar_line, report);
        matched.insert(sidecar_line.id.as_str());
        report.lines_matched += 1;
    }
    let missing: Vec<&str> = sidecar
        .lines
        .iter()
        .map(|line| line.id.as_str())
        .filter(|id| !matched.contains(id))
        .collect();
    report.warn_ids("sidecar lines are not in the project", &missing);
}

/// Replace `line`'s path blocks and track segments with the sidecar
/// line's, when it gives them, and warn about blocks without a segment
/// range or with one outside the segments, and about segments and blocks
/// that are not on the line's routes.
fn set_paths(
    line: &mut Line,
    graph: &RailwayGraph,
    sidecar_line: &SidecarLine,
    report: &mut SidecarReport,
) {
    if let Some(blocks) = &sidecar_line.path_blocks {
        line.path_blocks = blocks.iter().map(SidecarPathBlock::to_model).collect();
        report.path_blocks += line.path_blocks.len();
    }
    if let Some(segments) = &sidecar_line.path_segments {
        line.path_segments = segments.iter().map(SidecarPathSegment::to_model).collect();
        report.path_segments += line.path_segments.len();
    }
    if let Some(stands) = &sidecar_line.stop_segments {
        line.stop_segments = stands.iter().map(SidecarStopSegments::to_model).collect();
        report.stop_segments += line.stop_segments.len();
    }
    if sidecar_line.path_blocks.is_none()
        && sidecar_line.path_segments.is_none()
        && sidecar_line.stop_segments.is_none()
    {
        return;
    }
    let id = &sidecar_line.id;
    let named = |blocks: Vec<&PathBlock>| -> Vec<String> {
        blocks.iter().map(|block| format!("{id} {}", block.signal)).collect()
    };
    let count = line.path_segments.len();
    let without = named(line.path_blocks.iter().filter(|b| b.segments.is_none()).collect());
    let outside = named(
        line.path_blocks
            .iter()
            .filter(|b| b.segments.is_some() && b.segment_range(count).is_none())
            .collect(),
    );
    let placed = place_paths(line, graph, &mut |_| 0);
    let unplaced: Vec<String> = placed
        .unplaced_segments
        .iter()
        .map(|&i| format!("{id} {}", line.path_segments[i].id))
        .collect();
    let dropped = named(placed.dropped_blocks.iter().map(|&i| &line.path_blocks[i]).collect());
    let stand = |stand: &StopSegments| format!("{id} stop {}", stand.stop);
    let stands_outside: Vec<String> = line
        .stop_segments
        .iter()
        .filter(|s| s.segments.0 > s.segments.1 || s.segments.1 >= count)
        .map(stand)
        .collect();
    let stands_off: Vec<String> = placed
        .unplaced_stands
        .iter()
        .map(|&i| stand(&line.stop_segments[i]))
        .collect();
    for (what, ids) in [
        ("sidecar path blocks without segments", without),
        ("sidecar path blocks with segments outside their line's path segments", outside),
        ("sidecar path segments not on their line's routes", unplaced),
        ("sidecar path blocks whose signal is not on their line's routes", dropped),
        ("sidecar stop segments outside their line's path segments", stands_outside),
        ("sidecar stop segments whose stop is not on their line's routes", stands_off),
    ] {
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        report.warn_ids(what, &ids);
    }
}

/// Give each section of `line` between two stops the track `choices` name
/// for that stop pair, and return the choices for pairs the line does not
/// run. A choice's `km` goes to the nearest section boundary of the pair's
/// path.
fn choose_tracks<'a>(
    line: &mut Line,
    graph: &RailwayGraph,
    choices: &'a [SidecarTrackChoice],
    report: &mut SidecarReport,
) -> Vec<&'a SidecarTrackChoice> {
    if choices.is_empty() {
        return Vec::new();
    }
    let mut used = vec![false; choices.len()];
    let starts = [route_start(line, true, graph), route_start(line, false, graph)];
    for (route, start) in [&mut line.forward_route, &mut line.return_route].into_iter().zip(starts) {
        for leg in route_legs(route, graph, start) {
            let (Some(from), Some(to)) = (station_id(graph, leg.from), station_id(graph, leg.to)) else {
                continue;
            };
            let mut picks: Vec<(usize, f64, usize)> = Vec::new();
            for (index, choice) in choices.iter().enumerate() {
                if choice.from == from && choice.to == to {
                    used[index] = true;
                    picks.push((nearest_boundary(&leg.starts_km, choice.km), choice.km, choice.nth));
                }
            }
            picks.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
            for (position, step) in leg.steps.iter().enumerate() {
                let Some(&(_, _, nth)) = picks.iter().rev().find(|(boundary, _, _)| *boundary <= position) else {
                    continue;
                };
                if let Some(track) = nth_usable_track(graph, step.edge, step.backward, nth) {
                    route[step.segment].track_index = track;
                    report.tracks_chosen += 1;
                }
            }
        }
    }
    choices
        .iter()
        .zip(used)
        .filter(|(_, used)| !used)
        .map(|(choice, _)| choice)
        .collect()
}

/// One section of a leg: its route segment, edge and travel direction.
pub(crate) struct LegStep {
    pub(crate) segment: usize,
    pub(crate) edge: EdgeIndex,
    pub(crate) backward: bool,
}

/// The part of a route between two stops.
pub(crate) struct RouteLeg {
    pub(crate) from: NodeIndex,
    pub(crate) to: NodeIndex,
    pub(crate) steps: Vec<LegStep>,
    /// Distance from `from` to the start of each step, then to `to`.
    pub(crate) starts_km: Vec<f64>,
}

/// Where `line`'s forward or return route starts, as its journeys run it.
pub(crate) fn route_start(line: &Line, forward: bool, graph: &RailwayGraph) -> Option<NodeIndex> {
    crate::train_journey::TrainJourney::line_route_nodes(line, forward, graph)
        .first()
        .copied()
        .flatten()
}

/// The legs of `route` between its stops: its first node and each node a
/// segment with a NIMBY stop arrives at. A route of one segment runs from
/// `start` when that is one of its edge's ends.
pub(crate) fn route_legs(route: &[RouteSegment], graph: &RailwayGraph, start: Option<NodeIndex>) -> Vec<RouteLeg> {
    let one_way = |only: &RouteSegment, start: NodeIndex| {
        let (source, target) = graph.graph.edge_endpoints(EdgeIndex::new(only.edge_index))?;
        match start {
            s if s == source => Some(target),
            s if s == target => Some(source),
            _ => None,
        }
    };
    let destinations = match (route, start) {
        ([only], Some(start)) if one_way(only, start).is_some() => vec![one_way(only, start)],
        _ => segment_destinations(route, graph),
    };
    let Some(first) = route.first().zip(destinations.first().copied().flatten()).and_then(|(segment, to)| {
        let (source, target) = graph.graph.edge_endpoints(EdgeIndex::new(segment.edge_index))?;
        Some(if to == target { source } else { target })
    }) else {
        return Vec::new();
    };
    let mut legs = Vec::new();
    let mut at = first;
    let mut leg = RouteLeg { from: first, to: first, steps: Vec::new(), starts_km: vec![0.0] };
    for (index, (segment, to)) in route.iter().zip(destinations).enumerate() {
        let edge = EdgeIndex::new(segment.edge_index);
        let (Some(to), Some((source, _))) = (to, graph.graph.edge_endpoints(edge)) else {
            return legs;
        };
        let distance = graph.graph.edge_weight(edge).and_then(|s| s.distance).unwrap_or(0.0);
        leg.steps.push(LegStep { segment: index, edge, backward: source != at });
        leg.starts_km.push(leg.starts_km.last().copied().unwrap_or(0.0) + distance);
        at = to;
        if segment.external_stop_idx.is_some() {
            leg.to = to;
            let next = RouteLeg { from: to, to, steps: Vec::new(), starts_km: vec![0.0] };
            legs.push(std::mem::replace(&mut leg, next));
        }
    }
    legs
}

/// The NIMBY id of the station at `node`.
pub(crate) fn station_id(graph: &RailwayGraph, node: NodeIndex) -> Option<&str> {
    graph.graph[node].as_station()?.external_id.as_deref()
}

/// The index in `boundaries` nearest to `km`.
fn nearest_boundary(boundaries: &[f64], km: f64) -> usize {
    boundaries
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - km).abs().total_cmp(&(b.1 - km).abs()))
        .map_or(0, |(index, _)| index)
}

/// The `nth` track of `edge` usable travelling backward (target to
/// source) or forward, clamped to the last such track.
fn nth_usable_track(graph: &RailwayGraph, edge: EdgeIndex, backward: bool, nth: usize) -> Option<usize> {
    let usable: Vec<usize> = graph
        .graph
        .edge_weight(edge)?
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| {
            track.direction == TrackDirection::Bidirectional
                || track.direction == if backward { TrackDirection::Backward } else { TrackDirection::Forward }
        })
        .map(|(index, _)| index)
        .collect();
    usable.get(nth.min(usable.len().checked_sub(1)?)).copied()
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::import::create_tracks_with_count;
    use crate::models::{RouteSegment, TrackHandedness};

    /// Voss -> Dale is given against the stored Dale -> Voss edge.
    const REVERSED_SIDECAR: &str = r#"{
        "schema": "nimby-railgraph-sidecar",
        "version": 1,
        "source": {"company": "NSB", "export_clock_epoch_s": 1703297479},
        "sections": [
            {"from": "0x4", "to": "0x3", "length_km": 40.0,
             "tracks": [{"direction": "forward"}, {"direction": "backward"}],
             "loops": [{"km": 10.0, "name": "Evanger kryssingsspor", "usable_length_m": 560, "tracks": 2, "stops": false}],
             "blocks": [
                {"km": 5.0, "track": 0, "direction": "forward", "signal_id": "3101.2"},
                {"km": 25.0, "track": 1, "direction": "both", "signal_id": "3102.1"}
             ]},
            {"from": "0x2", "to": "0x3", "length_km": 30.0,
             "tracks": [{"direction": "bidirectional"}],
             "track_changes": [{"km": 20.0, "tracks": [{"direction": "forward"}, {"direction": "backward"}]}]}
        ],
        "future_field": {"ignored": true}
    }"#;

    fn add_station(project: &mut Project, name: &str, id: &str, x: f64) -> NodeIndex {
        project.graph.graph.add_node(Node::Station(StationNode {
            name: name.to_string(),
            position: Some((x, 0.0)),
            passing_loop: false,
            platforms: loop_platforms(&[], 2, None),
            label_position: None,
            external_id: Some(id.to_string()),
            lonlat: None,
        }))
    }

    fn segment(edge: EdgeIndex, wait_s: i64, stop: Option<usize>) -> RouteSegment {
        RouteSegment {
            edge_index: edge.index(),
            track_index: 0,
            origin_platform: 0,
            destination_platform: 0,
            duration: Some(Duration::minutes(20)),
            wait_time: Duration::seconds(wait_s),
            external_stop_idx: stop,
            alternative_platforms: AlternativePlatforms::default(),
        }
    }

    /// Arna -> Dale -> Voss, with a line running Voss -> Dale -> Arna and back.
    fn vossebanen() -> (Project, [NodeIndex; 3]) {
        let mut project = Project::empty();
        let arna = add_station(&mut project, "Arna", "0x2", 0.0);
        let dale = add_station(&mut project, "Dale", "0x3", 300.0);
        let voss = add_station(&mut project, "Voss", "0x4", 700.0);
        let single = || create_tracks_with_count(1, TrackHandedness::RightHand);
        let arna_dale = project.graph.add_track(arna, dale, single(), Some(30.0));
        let dale_voss = project.graph.add_track(dale, voss, single(), Some(40.0));
        let mut line = Line::create_from_ids(&["R40".to_string()], 0).remove(0);
        line.external_id = Some("0x10".to_string());
        line.forward_route = vec![
            segment(dale_voss, 60, Some(3)),
            segment(arna_dale, 0, Some(5)),
        ];
        line.return_route = vec![
            segment(arna_dale, 60, Some(7)),
            segment(dale_voss, 0, Some(9)),
        ];
        project.lines.push(line);
        (project, [arna, dale, voss])
    }

    #[test]
    fn a_through_route_runs_the_express_over_the_stations_it_passes() {
        // RE10 runs Tønsberg - Holmestrand on its own edge; F5 stops at
        // Skoppum between them on the same track.
        let mut project = Project::empty();
        let tonsberg = add_station(&mut project, "Tønsberg", "0x1", 0.0);
        let skoppum = add_station(&mut project, "Skoppum", "0x2", 100.0);
        let holmestrand = add_station(&mut project, "Holmestrand", "0x3", 250.0);
        let single = || create_tracks_with_count(1, TrackHandedness::RightHand);
        let first = project.graph.add_track(tonsberg, skoppum, single(), Some(10.0));
        let second = project.graph.add_track(skoppum, holmestrand, single(), Some(15.5));
        let express = project.graph.add_track(tonsberg, holmestrand, single(), Some(25.7));
        let mut re10 = Line::create_from_ids(&["RE10".to_string()], 0).remove(0);
        re10.forward_route = vec![RouteSegment {
            duration: Some(Duration::seconds(1020)),
            ..segment(express, 60, Some(4))
        }];
        re10.return_route = vec![segment(express, 60, Some(9))];
        let mut f5 = Line::create_from_ids(&["F5".to_string()], 0).remove(0);
        f5.forward_route = vec![segment(first, 30, Some(1)), segment(second, 30, Some(2))];
        project.lines = vec![re10, f5];
        let sidecar = Sidecar {
            sections: vec![SidecarSection {
                from: "0x1".to_string(),
                to: "0x3".to_string(),
                length_km: None,
                tracks: None,
                track_changes: Vec::new(),
                loops: Vec::new(),
                blocks: Vec::new(),
                junctions: Vec::new(),
                via: vec!["0x2".to_string()],
            }],
            ..Sidecar::default()
        };
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert_eq!(report.sections_applied, 0, "a through route describes no track");
        apply_through_routes(&mut project, &sidecar, &mut report);

        let re10 = &project.lines[0];
        let edges = |route: &[RouteSegment]| route.iter().map(|s| s.edge_index).collect::<Vec<_>>();
        assert_eq!(edges(&re10.forward_route), [first.index(), second.index()]);
        assert_eq!(edges(&re10.return_route), [second.index(), first.index()]);
        let waits: Vec<i64> = re10.forward_route.iter().map(|s| s.wait_time.num_seconds()).collect();
        assert_eq!(waits, [0, 60], "no stop at Skoppum, the Holmestrand wait stays");
        assert_eq!(re10.forward_route[1].external_stop_idx, Some(4));
        let run_s: i64 = re10.forward_route.iter().filter_map(|s| s.duration).map(|d| d.num_seconds()).sum();
        assert_eq!(run_s, 1020, "the run time is kept, split by distance");
        assert!(project.graph.graph.edge_weight(express).is_none(), "the express edge goes");
        assert_eq!(report.through_routes, 1);
        assert_eq!(report.direct_edges_removed, 1);
    }

    #[test]
    fn track_choices_pick_the_nth_track_for_the_direction_from_their_km() {
        // Oslo S - Lillestrøm on four tracks (two each way), split 8.6 km
        // out by a loop node.
        let mut project = Project::empty();
        let oslo = add_station(&mut project, "Oslo S", "0x1", 0.0);
        let lillestrom = add_station(&mut project, "Lillestrøm", "0x2", 500.0);
        let split = passing_loop(&mut project, 400.0);
        let four = || {
            [TrackDirection::Forward, TrackDirection::Forward, TrackDirection::Backward, TrackDirection::Backward]
                .into_iter()
                .map(|direction| Track { direction })
                .collect::<Vec<_>>()
        };
        let outer = project.graph.add_track(oslo, split, four(), Some(8.6));
        let inner = project.graph.add_track(split, lillestrom, four(), Some(1.4));
        let mut line = Line::create_from_ids(&["R14".to_string()], 0).remove(0);
        line.external_id = Some("0x14".to_string());
        line.forward_route = vec![segment(outer, 0, None), segment(inner, 60, Some(1))];
        line.return_route = vec![segment(inner, 0, None), segment(outer, 60, Some(3))];
        project.lines.push(line);
        let choice = |from: &str, to: &str, km: f64, nth: usize| SidecarTrackChoice {
            from: from.to_string(),
            to: to.to_string(),
            km,
            nth,
        };
        let sidecar = Sidecar {
            lines: vec![SidecarLine {
                id: "0x14".to_string(),
                train_length_m: None,
                min_turnaround_s: None,
                trains: None,
                path_blocks: None,
                path_segments: None,
                stop_segments: None,
                tracks: vec![
                    // The second track toward Lillestrøm on the last 1.4 km.
                    choice("0x1", "0x2", 8.5, 1),
                    // The second track back from Lillestrøm all the way.
                    choice("0x2", "0x1", 0.0, 1),
                    choice("0x1", "0x9", 0.0, 1),
                ],
            }],
            ..Sidecar::default()
        };
        let mut report = SidecarReport::default();
        apply_lines(&mut project.lines, &project.graph, &sidecar, &mut report);

        let tracks = |route: &[RouteSegment]| route.iter().map(|s| s.track_index).collect::<Vec<_>>();
        let line = &project.lines[0];
        assert_eq!(tracks(&line.forward_route), [0, 1], "km 8.5 goes to the boundary at 8.6");
        assert_eq!(tracks(&line.return_route), [3, 3], "the second of the backward tracks");
        assert_eq!(report.tracks_chosen, 3);
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(report.warnings[0].contains("0x14 0x1 -> 0x9"), "{:?}", report.warnings);
    }

    fn edge(graph: &RailwayGraph, from: NodeIndex, to: NodeIndex) -> EdgeIndex {
        graph.graph.find_edge(from, to).expect("edge")
    }

    fn walk(route: &[RouteSegment], graph: &RailwayGraph, start: NodeIndex) -> Vec<NodeIndex> {
        let mut nodes = vec![start];
        for segment in route {
            let (source, target) = graph
                .graph
                .edge_endpoints(EdgeIndex::new(segment.edge_index))
                .expect("edge");
            let at = *nodes.last().expect("node");
            assert!(at == source || at == target, "route breaks at {at:?}");
            nodes.push(if at == source { target } else { source });
        }
        nodes
    }

    #[test]
    fn reversed_sections_flip_directions_km_and_blocks() {
        let (mut project, [arna, dale, voss]) = vossebanen();
        let sidecar = parse_sidecar(REVERSED_SIDECAR).expect("parse");
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(
            (
                report.sections_applied,
                report.loops_inserted,
                report.junctions_inserted
            ),
            (2, 1, 1)
        );

        let graph = &project.graph;
        let evanger = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].display_name() == "Evanger kryssingsspor")
            .expect("loop");
        // The loop sits 10 km from Voss, so 30 km along the Dale -> Voss edge.
        let dale_evanger = edge(graph, dale, evanger);
        let evanger_voss = edge(graph, evanger, voss);
        assert_eq!(graph.graph[dale_evanger].distance, Some(30.0));
        assert_eq!(graph.graph[evanger_voss].distance, Some(10.0));
        assert_eq!(graph.graph[evanger].position(), Some((600.0, 0.0)));
        for half in [dale_evanger, evanger_voss] {
            let directions: Vec<TrackDirection> = graph.graph[half]
                .tracks
                .iter()
                .map(|t| t.direction)
                .collect();
            assert_eq!(
                directions,
                vec![TrackDirection::Backward, TrackDirection::Forward]
            );
        }
        let near_voss = &graph.graph[evanger_voss].blocks;
        assert_eq!(near_voss.len(), 1);
        assert_eq!(
            (
                near_voss[0].at_km,
                near_voss[0].track,
                near_voss[0].direction
            ),
            (5.0, 0, BlockDirection::Backward)
        );
        let near_dale = &graph.graph[dale_evanger].blocks;
        assert_eq!(
            (
                near_dale[0].at_km,
                near_dale[0].direction,
                near_dale[0].signal_id.as_deref()
            ),
            (15.0, BlockDirection::Both, Some("3102.1"))
        );

        // The track change splits Arna -> Dale at km 20 with a junction.
        let junction = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].is_junction())
            .expect("junction");
        assert_eq!(
            graph.graph[edge(graph, arna, junction)].distance,
            Some(20.0)
        );
        let double: Vec<TrackDirection> = graph.graph[edge(graph, junction, dale)]
            .tracks
            .iter()
            .map(|t| t.direction)
            .collect();
        assert_eq!(
            double,
            vec![TrackDirection::Forward, TrackDirection::Backward]
        );
        assert!(!graph.graph[junction]
            .as_junction()
            .is_some_and(|j| j.grade_separated));

        // The line runs over every half in travel order, waits at Dale and
        // nowhere else, and its track choices fit the new tracks.
        let line = &mut project.lines[0];
        assert_eq!(
            walk(&line.forward_route, graph, voss),
            vec![voss, evanger, dale, junction, arna]
        );
        assert_eq!(
            walk(&line.return_route, graph, arna),
            vec![arna, junction, dale, evanger, voss]
        );
        let waits: Vec<(i64, Option<usize>)> = line
            .forward_route
            .iter()
            .map(|s| (s.wait_time.num_seconds(), s.external_stop_idx))
            .collect();
        assert_eq!(
            waits,
            vec![(0, None), (60, Some(3)), (0, None), (0, Some(5))]
        );
        assert_eq!(line.validate_and_fix_track_indices(graph), 0);
    }

    #[test]
    fn applying_a_sidecar_twice_changes_nothing_more() {
        let (mut project, _) = vossebanen();
        let sidecar = parse_sidecar(REVERSED_SIDECAR).expect("parse");
        apply_sections(&mut project, &sidecar, &mut SidecarReport::default());
        let once = project.graph.clone();
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert_eq!(
            (
                report.loops_inserted,
                report.loops_replaced,
                report.junctions_inserted
            ),
            (0, 1, 0)
        );
        assert_eq!(project.graph.graph.node_count(), once.graph.node_count());
        assert_eq!(project.graph.graph.edge_count(), once.graph.edge_count());
    }

    #[test]
    fn only_version_one_of_the_schema_is_read() {
        assert!(parse_sidecar(REVERSED_SIDECAR).is_ok());
        let newer = REVERSED_SIDECAR.replace("\"version\": 1", "\"version\": 2");
        assert!(parse_sidecar(&newer).is_err_and(|e| e.contains("version 2")));
        let other = REVERSED_SIDECAR.replace("nimby-railgraph-sidecar", "railgraph-layout");
        assert!(parse_sidecar(&other).is_err_and(|e| e.contains("railgraph-layout")));
        assert!(parse_sidecar("[]").is_err());
    }

    #[test]
    fn station_sections_join_stations_through_loops_and_junctions_only() {
        let mut project = Project::empty();
        let bergen = add_station(&mut project, "Bergen", "0x1", 0.0);
        let arna = add_station(&mut project, "Arna", "0x2", 200.0);
        let dale = add_station(&mut project, "Dale", "0x3", 400.0);
        let voss = add_station(&mut project, "Voss", "0x4", 400.0);
        let passing = project.graph.graph.add_node(Node::Station(StationNode {
            name: "Ulriken".to_string(),
            position: Some((100.0, 0.0)),
            passing_loop: true,
            platforms: loop_platforms(&[], 2, None),
            label_position: None,
            external_id: None,
            lonlat: None,
        }));
        let fork = project.graph.add_junction(Junction {
            name: None,
            position: None,
            routing_rules: Vec::new(),
            label_position: None,
            external_id: None,
            grade_separated: false,
        });
        let single = || create_tracks_with_count(1, TrackHandedness::RightHand);
        let bergen_loop = project
            .graph
            .add_track(bergen, passing, single(), Some(4.0));
        let loop_arna = project.graph.add_track(passing, arna, single(), Some(4.0));
        let arna_fork = project.graph.add_track(arna, fork, single(), Some(10.0));
        let dale_fork = project.graph.add_track(dale, fork, single(), Some(20.0));
        let fork_voss = project.graph.add_track(fork, voss, single(), Some(30.0));

        let section = |from, to, edges| StationSection { from, to, edges };
        assert_eq!(
            station_sections(&project.graph),
            vec![
                section(bergen, arna, vec![(bergen_loop, true), (loop_arna, true)]),
                section(arna, dale, vec![(arna_fork, true), (dale_fork, false)]),
                section(arna, voss, vec![(arna_fork, true), (fork_voss, true)]),
                section(dale, voss, vec![(dale_fork, true), (fork_voss, true)]),
            ],
            "Bergen - Dale passes the stopping station Arna, so it is no section"
        );
    }

    /// Oxnered -> Mellerud with a junction 30 km out to Halden.
    const HALDEN_JUNCTION_SIDECAR: &str = r#"{
        "schema": "nimby-railgraph-sidecar",
        "version": 1,
        "sections": [
            {"from": "0x21", "to": "0x22", "length_km": 40.0,
             "junctions": [{"km": 30.0, "to_station": "0x20", "flat": false}]}
        ]
    }"#;

    /// Sarpsborg - Halden - Oxnered, with Halden - Oxnered a direct
    /// 120 km track, and Oxnered - Mellerud. A line runs Sarpsborg -
    /// Halden - Oxnered and back.
    fn halden() -> (Project, [NodeIndex; 4]) {
        let mut project = Project::empty();
        let sarpsborg = add_station(&mut project, "Sarpsborg", "0x23", 0.0);
        let halden = add_station(&mut project, "Halden", "0x20", 100.0);
        let oxnered = add_station(&mut project, "Oxnered", "0x21", 600.0);
        let mellerud = add_station(&mut project, "Mellerud", "0x22", 800.0);
        let single = || create_tracks_with_count(1, TrackHandedness::RightHand);
        let sarpsborg_halden = project
            .graph
            .add_track(sarpsborg, halden, single(), Some(20.0));
        let halden_oxnered = project
            .graph
            .add_track(halden, oxnered, single(), Some(120.0));
        project
            .graph
            .add_track(oxnered, mellerud, single(), Some(40.0));
        let mut line = Line::create_from_ids(&["F2".to_string()], 0).remove(0);
        let timed = |edge: EdgeIndex, minutes: i64, wait_s: i64, stop: usize| RouteSegment {
            duration: Some(Duration::minutes(minutes)),
            ..segment(edge, wait_s, Some(stop))
        };
        line.forward_route = vec![
            timed(sarpsborg_halden, 20, 60, 1),
            timed(halden_oxnered, 60, 120, 2),
        ];
        line.return_route = vec![
            timed(halden_oxnered, 60, 60, 4),
            timed(sarpsborg_halden, 20, 0, 5),
        ];
        project.lines.push(line);
        (project, [sarpsborg, halden, oxnered, mellerud])
    }

    /// Each station a reference journey of line `line` stops at (no loops
    /// or junctions), with its times.
    fn station_times(
        project: &Project,
        line: usize,
    ) -> Vec<Vec<(NodeIndex, chrono::NaiveDateTime, chrono::NaiveDateTime)>> {
        let graph = &project.graph;
        crate::train_journey::TrainJourney::reference_journeys(&project.lines[line], graph)
            .into_iter()
            .flatten()
            .map(|journey| {
                journey
                    .station_times
                    .into_iter()
                    .filter(|&(node, _, _)| {
                        graph.graph[node]
                            .as_station()
                            .is_some_and(|station| !station.passing_loop)
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn lines_on_a_direct_branch_edge_run_through_the_junction() {
        let (mut project, [sarpsborg, halden, oxnered, _]) = halden();
        let before = station_times(&project, 0);
        let sidecar = parse_sidecar(HALDEN_JUNCTION_SIDECAR).expect("parse");
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(
            (report.branches_connected, report.direct_edges_removed),
            (1, 1)
        );

        let graph = &project.graph;
        assert!(
            graph.graph.find_edge(halden, oxnered).is_none()
                && graph.graph.find_edge(oxnered, halden).is_none(),
            "the direct edge goes once no line uses it"
        );
        let junction = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].is_junction())
            .expect("junction");
        assert_eq!(
            graph.graph[edge(graph, junction, halden)].distance,
            Some(90.0)
        );
        let line = &project.lines[0];
        assert_eq!(
            walk(&line.forward_route, graph, sarpsborg),
            vec![sarpsborg, halden, junction, oxnered]
        );
        assert_eq!(
            walk(&line.return_route, graph, oxnered),
            vec![oxnered, junction, halden, sarpsborg]
        );
        let timing = |route: &[RouteSegment]| -> Vec<(i64, i64, Option<usize>)> {
            route
                .iter()
                .map(|s| {
                    (
                        s.duration.map_or(0, |d| d.num_seconds()),
                        s.wait_time.num_seconds(),
                        s.external_stop_idx,
                    )
                })
                .collect()
        };
        // 60 minutes split 90 km : 30 km, the wait and stop on the last part.
        assert_eq!(
            timing(&line.forward_route),
            vec![(1200, 60, Some(1)), (2700, 0, None), (900, 120, Some(2))]
        );
        assert_eq!(
            timing(&line.return_route),
            vec![(900, 0, None), (2700, 60, Some(4)), (1200, 0, Some(5))]
        );
        assert_eq!(
            station_times(&project, 0),
            before,
            "the stops keep their times"
        );
    }

    #[test]
    fn an_import_with_the_sidecar_routes_lines_through_the_junction() {
        let export = r#"[
            {"class":"Station", "id":"0x23", "name":"Sarpsborg", "lonlat":[11.1, 59.28]},
            {"class":"Station", "id":"0x20", "name":"Halden", "lonlat":[11.39, 59.12]},
            {"class":"Station", "id":"0x21", "name":"Oxnered", "lonlat":[12.27, 58.33]},
            {"class":"Station", "id":"0x22", "name":"Mellerud", "lonlat":[12.46, 58.70]},
            {"class":"Line", "id":"0x400", "name":"F2", "code":"F2", "color":"0xff112233", "stops":[
                {"idx":0, "leg_distance":0, "station_id":"0x23", "arrival":0, "departure":60},
                {"idx":1, "leg_distance":20000, "station_id":"0x20", "arrival":1260, "departure":1320},
                {"idx":2, "leg_distance":120000, "station_id":"0x21", "arrival":4920, "departure":5040}
            ]},
            {"class":"Line", "id":"0x401", "name":"VA71", "code":"VA71", "color":"0xff332211", "stops":[
                {"idx":0, "leg_distance":0, "station_id":"0x21", "arrival":0, "departure":60},
                {"idx":1, "leg_distance":40000, "station_id":"0x22", "arrival":1860, "departure":1920}
            ]}
        ]"#;
        let data = crate::import::nimby::parse_nimby_json(export).expect("export");
        let config = |create_infrastructure| crate::import::NimbyImportConfig {
            create_infrastructure,
            selected_line_ids: None,
            ..Default::default()
        };
        let mut project = Project::empty();
        crate::import::import_nimby_lines(&data, &config(true), &mut project.graph, 0, None)
            .expect("infrastructure");
        let sidecar = parse_sidecar(HALDEN_JUNCTION_SIDECAR).expect("parse");
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert_eq!(report.direct_edges_removed, 1, "{:?}", report.warnings);
        project.lines =
            crate::import::import_nimby_lines(&data, &config(false), &mut project.graph, 0, None)
                .expect("lines");

        let graph = &project.graph;
        let station = |id: &str| {
            graph
                .graph
                .node_indices()
                .find(|&n| {
                    graph.graph[n]
                        .as_station()
                        .is_some_and(|s| s.external_id.as_deref() == Some(id))
                })
                .expect("station")
        };
        let junction = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].is_junction())
            .expect("junction");
        let f2 = project.lines.iter().find(|l| l.code == "F2").expect("F2");
        let (sarpsborg, halden, oxnered) = (station("0x23"), station("0x20"), station("0x21"));
        assert_eq!(
            walk(&f2.forward_route, graph, sarpsborg),
            vec![sarpsborg, halden, junction, oxnered]
        );
    }

    /// Trollhättan -> Uddevalla with a junction to Öxnered 21.2 km from
    /// Uddevalla, and a crossing loop on the shared part.
    const UDDEVALLA_JUNCTION_SIDECAR: &str = r#"{
        "schema": "nimby-railgraph-sidecar",
        "version": 1,
        "sections": [
            {"from": "0x30", "to": "0x32", "length_km": 30.1,
             "loops": [{"km": 21.1, "name": "Grohed kryssingsspor", "stops": false}],
             "junctions": [{"km": 8.9, "to_station": "0x31"}]}
        ]
    }"#;

    fn passing_loop(project: &mut Project, x: f64) -> NodeIndex {
        project.graph.graph.add_node(Node::Station(StationNode {
            name: DEFAULT_LOOP_NAME.to_string(),
            position: Some((x, 0.0)),
            passing_loop: true,
            platforms: loop_platforms(&[], 2, None),
            label_position: None,
            external_id: None,
            lonlat: None,
        }))
    }

    /// Trollhättan - Uddevalla (VT6) and Öxnered - Uddevalla (VT7), each two
    /// edges joined by a loop the importer made from a waypoint. In the game
    /// both run the same 21.2 km into Uddevalla.
    fn uddevalla() -> (Project, [NodeIndex; 5]) {
        let mut project = Project::empty();
        let trollhattan = add_station(&mut project, "Trollhättan", "0x30", 0.0);
        let oxnered = add_station(&mut project, "Öxnered", "0x31", 50.0);
        let uddevalla = add_station(&mut project, "Uddevalla", "0x32", 600.0);
        let vt6_loop = passing_loop(&mut project, 420.0);
        let vt7_loop = passing_loop(&mut project, 430.0);
        let single = || create_tracks_with_count(1, TrackHandedness::RightHand);
        let mut track = |a, b, km| project.graph.add_track(a, b, single(), Some(km));
        let trollhattan_loop = track(trollhattan, vt6_loop, 21.1);
        let vt6_loop_uddevalla = track(vt6_loop, uddevalla, 9.0);
        let oxnered_loop = track(oxnered, vt7_loop, 13.9);
        let vt7_loop_uddevalla = track(vt7_loop, uddevalla, 8.7);
        let timed = |edge: EdgeIndex, seconds: i64, wait_s: i64, stop: Option<usize>| RouteSegment {
            duration: Some(Duration::seconds(seconds)),
            ..segment(edge, wait_s, stop)
        };
        let line = |code: &str, forward, return_route| {
            let mut line = Line::create_from_ids(&[code.to_string()], 0).remove(0);
            line.forward_route = forward;
            line.return_route = return_route;
            line
        };
        project.lines.push(line(
            "VT7",
            vec![
                timed(oxnered_loop, 840, 0, None),
                timed(vt7_loop_uddevalla, 480, 120, Some(1)),
            ],
            vec![
                timed(vt7_loop_uddevalla, 480, 0, None),
                timed(oxnered_loop, 840, 0, Some(3)),
            ],
        ));
        project.lines.push(line(
            "VT6",
            vec![
                timed(trollhattan_loop, 1260, 0, None),
                timed(vt6_loop_uddevalla, 540, 60, Some(1)),
            ],
            vec![
                timed(vt6_loop_uddevalla, 540, 0, None),
                timed(trollhattan_loop, 1260, 0, Some(3)),
            ],
        ));
        (
            project,
            [trollhattan, oxnered, uddevalla, vt6_loop, vt7_loop],
        )
    }

    #[test]
    fn lines_beside_a_branch_through_a_loop_run_through_the_junction() {
        let (mut project, [trollhattan, oxnered, uddevalla, vt6_loop, vt7_loop]) = uddevalla();
        let before = [station_times(&project, 0), station_times(&project, 1)];
        let sidecar = parse_sidecar(UDDEVALLA_JUNCTION_SIDECAR).expect("parse");
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(
            (report.branches_connected, report.direct_edges_removed),
            (1, 2)
        );
        assert_eq!(report.removed.nodes, vec![vt7_loop.index()]);

        let graph = &project.graph;
        assert!(
            graph.graph.node_weight(vt7_loop).is_none(),
            "the loop on the shared part goes with its edges"
        );
        let junction = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].is_junction())
            .expect("junction");
        let branch_km = graph.graph[edge(graph, junction, oxnered)]
            .distance
            .expect("branch length");
        assert!((branch_km - 1.4).abs() < 1e-9, "{branch_km}");
        let vt7 = &project.lines[0];
        assert_eq!(
            walk(&vt7.forward_route, graph, oxnered),
            vec![oxnered, junction, vt6_loop, uddevalla]
        );
        assert_eq!(
            walk(&vt7.return_route, graph, uddevalla),
            vec![uddevalla, vt6_loop, junction, oxnered]
        );
        assert_eq!(
            walk(&project.lines[1].forward_route, graph, trollhattan),
            vec![trollhattan, junction, vt6_loop, uddevalla]
        );
        let ends = |route: &[RouteSegment]| -> (i64, Vec<(i64, Option<usize>)>) {
            let total = route
                .iter()
                .filter_map(|s| s.duration)
                .map(|d| d.num_seconds())
                .sum();
            let stops = route
                .iter()
                .map(|s| (s.wait_time.num_seconds(), s.external_stop_idx))
                .collect();
            (total, stops)
        };
        assert_eq!(
            ends(&vt7.forward_route),
            (1320, vec![(0, None), (0, None), (120, Some(1))])
        );
        assert_eq!(
            ends(&vt7.return_route),
            (1320, vec![(0, None), (0, None), (0, Some(3))])
        );
        assert_eq!(
            [station_times(&project, 0), station_times(&project, 1)],
            before,
            "the stops keep their times"
        );

        let edges = project.graph.graph.edge_count();
        let mut again = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut again);
        assert_eq!(
            (again.branches_connected, project.graph.graph.edge_count()),
            (0, edges),
            "a second application finds the branch already joined"
        );
    }

    #[test]
    fn a_branch_path_past_the_junction_keeps_its_far_part() {
        let (mut project, [_, oxnered, uddevalla, vt6_loop, vt7_loop]) = uddevalla();
        // A second loop 0.8 km out of Öxnered, past the junction's 21.2 km
        // from Uddevalla.
        let far_loop = passing_loop(&mut project, 60.0);
        let oxnered_loop = edge(&project.graph, oxnered, vt7_loop);
        split_edge_with_node(&mut project, oxnered_loop, far_loop, 0.8 / 13.9, false);
        let run_time = |line: &Line| -> i64 {
            line.forward_route
                .iter()
                .filter_map(|s| s.duration)
                .map(|d| d.num_seconds())
                .sum()
        };
        let before = run_time(&project.lines[0]);
        let sidecar = parse_sidecar(UDDEVALLA_JUNCTION_SIDECAR).expect("parse");
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.direct_edges_removed, 2);
        assert_eq!(report.removed.nodes, vec![vt7_loop.index()]);

        let graph = &project.graph;
        let junction = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].is_junction())
            .expect("junction");
        let branch_km = graph.graph[edge(graph, junction, far_loop)]
            .distance
            .expect("branch length");
        assert!((branch_km - 0.6).abs() < 1e-9, "{branch_km}");
        let vt7 = &project.lines[0];
        assert_eq!(
            walk(&vt7.forward_route, graph, oxnered),
            vec![oxnered, far_loop, junction, vt6_loop, uddevalla]
        );
        assert_eq!(run_time(vt7), before);

        let edges = project.graph.graph.edge_count();
        let mut again = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut again);
        assert_eq!(
            (again.branches_connected, project.graph.graph.edge_count()),
            (0, edges),
            "the junction already reaches Öxnered through the far loop"
        );
    }

    #[test]
    fn two_junctions_to_one_station_each_get_their_own_branch() {
        let (mut project, [trollhattan, oxnered, uddevalla, vt6_loop, _]) = uddevalla();
        // F2 runs the importer's direct Trollhättan - Öxnered edge, which
        // the game joins to the section 7.5 km out.
        let direct = project.graph.add_track(
            trollhattan,
            oxnered,
            create_tracks_with_count(1, TrackHandedness::RightHand),
            Some(8.86),
        );
        let mut f2 = Line::create_from_ids(&["F2".to_string()], 0).remove(0);
        f2.forward_route = vec![segment(direct, 60, Some(1))];
        project.lines.push(f2);
        let sidecar = UDDEVALLA_JUNCTION_SIDECAR.replace(
            r#""junctions": [{"km": 8.9, "to_station": "0x31"}]"#,
            r#""junctions": [{"km": 7.5, "to_station": "0x31"}, {"km": 8.9, "to_station": "0x31"}]"#,
        );
        let sidecar = parse_sidecar(&sidecar).expect("parse");
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.branches_connected, 2);

        let graph = &project.graph;
        let junction_after = |from: NodeIndex| {
            graph
                .graph
                .neighbors_undirected(from)
                .find(|&n| graph.graph[n].is_junction())
                .expect("junction")
        };
        let first = junction_after(trollhattan);
        let second = junction_after(vt6_loop);
        assert_ne!(first, second);
        assert_eq!(
            walk(&project.lines[2].forward_route, graph, trollhattan),
            vec![trollhattan, first, oxnered]
        );
        assert_eq!(
            walk(&project.lines[0].forward_route, graph, oxnered),
            vec![oxnered, second, vt6_loop, uddevalla]
        );
    }

    /// Voss -> Myrdal with a junction to Flåm, and the track bearings there.
    const BEARING_SIDECAR: &str = r#"{
        "schema": "nimby-railgraph-sidecar",
        "version": 1,
        "sections": [
            {"from": "0x4", "to": "0x5", "length_km": 10.0,
             "junctions": [{"km": 4.0, "to_station": "0x6",
                            "along_bearing_deg": 200.0, "branch_bearing_deg": 75.0}]}
        ]
    }"#;

    #[test]
    fn junction_bearings_go_on_the_edges_at_the_junction() {
        let mut project = Project::empty();
        let voss = add_station(&mut project, "Voss", "0x4", 0.0);
        let myrdal = add_station(&mut project, "Myrdal", "0x5", 200.0);
        let flam = add_station(&mut project, "Flåm", "0x6", 200.0);
        let single = || create_tracks_with_count(1, TrackHandedness::RightHand);
        // Stored against the section, with bearings at both stations.
        let host = project
            .graph
            .add_track(myrdal, voss, single(), Some(10.0));
        let segment = &mut project.graph.graph[host];
        segment.source_bearing_deg = Some(10.0);
        segment.target_bearing_deg = Some(95.0);
        project.graph.add_track(voss, flam, single(), Some(10.0));
        let sidecar = parse_sidecar(BEARING_SIDECAR).expect("parse");
        let mut report = SidecarReport::default();
        apply_sections(&mut project, &sidecar, &mut report);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);

        let graph = &project.graph;
        let junction = graph
            .graph
            .node_indices()
            .find(|&n| graph.graph[n].is_junction())
            .expect("junction");
        let bearings = |from, to| {
            let segment = &graph.graph[edge(graph, from, to)];
            (segment.source_bearing_deg, segment.target_bearing_deg)
        };
        assert_eq!(bearings(myrdal, junction), (Some(10.0), Some(200.0)));
        assert_eq!(bearings(junction, voss), (Some(20.0), Some(95.0)));
        assert_eq!(bearings(junction, flam), (Some(75.0), None));
    }

    #[test]
    fn sidecar_stations_give_their_coordinates() {
        let mut project = Project::empty();
        let voss = add_station(&mut project, "Voss", "0x3", 0.0);
        let dale = add_station(&mut project, "Dale", "0x4", 100.0);
        let sidecar = parse_sidecar(
            r#"{
            "schema": "nimby-railgraph-sidecar",
            "version": 1,
            "stations": [
                {"id": "0x3", "name": "Voss", "lonlat": [6.4157, 60.6289]},
                {"id": "0x4", "name": "Dale"}
            ]
        }"#,
        )
        .expect("parse");
        let mut report = SidecarReport::default();
        apply_stations(&mut project.graph, &sidecar, &mut report);
        let lonlat = |node: NodeIndex| project.graph.graph[node].as_station().and_then(|s| s.lonlat);
        assert_eq!(lonlat(voss), Some((6.4157, 60.6289)));
        assert_eq!(lonlat(dale), None, "a station the sidecar gives no lonlat keeps its own");
    }

    /// The R40 line of `vossebanen` with track segments Voss - Dale (101),
    /// Dale - Arna (102, near alternative platforms when `alt`) and one on
    /// a stop pair the project lacks (103), and path blocks: 3101.2 from
    /// Voss to that stop pair, 3102.1 at a signal off the line, 3103.1 with
    /// a range past the segments, 3104.1 without segments, and 3106.1 with
    /// only the segment the project lacks.
    fn path_sidecar(alt: bool) -> Sidecar {
        let at = |from: &str, to: &str, km: f64| format!(r#"{{"from": "{from}", "to": "{to}", "km": {km:.1}}}"#);
        let block = |signal: &str, enter: String, segments: &str| {
            format!(r#"{{"signal": "{signal}", "enter": {enter}, "exit": {}{segments}}}"#, at("0x2", "0x9", 1.0))
        };
        let segment = |id: &str, enter: String, exit: String, alt: bool| {
            format!(r#"{{"id": {id}, "enter": {enter}, "exit": {exit}, "alt": {alt}}}"#)
        };
        let segments = [
            segment("101", at("0x4", "0x3", 0.0), at("0x4", "0x3", 40.0), false),
            segment(r#""102""#, at("0x4", "0x3", 40.0), at("0x3", "0x2", 30.0), alt),
            segment("103", at("0x2", "0x9", 0.0), at("0x2", "0x9", 1.0), false),
        ]
        .join(", ");
        let blocks = [
            block("3101.2", at("0x4", "0x3", 1.0), r#", "segments": [0, 2]"#),
            block("3102.1", at("0x4", "0x2", 1.0), r#", "segments": [0, 0]"#),
            block("3103.1", at("0x4", "0x3", 1.0), r#", "segments": [1, 5]"#),
            block("3104.1", at("0x4", "0x3", 1.0), ""),
            block("3106.1", at("0x4", "0x3", 2.0), r#", "segments": [2, 2]"#),
        ]
        .join(", ");
        parse_sidecar(&format!(
            r#"{{"schema": "nimby-railgraph-sidecar", "version": 1,
                "lines": [{{"id": "0x10", "path_segments": [{segments}], "path_blocks": [{blocks}]}}]}}"#
        ))
        .expect("parse")
    }

    #[test]
    fn path_blocks_and_segments_are_stored_on_their_line_with_what_is_off_its_routes() {
        let (mut project, _) = vossebanen();
        let mut report = SidecarReport::default();
        apply_lines(&mut project.lines, &project.graph, &path_sidecar(true), &mut report);

        let line = &project.lines[0];
        let ids: Vec<(&str, bool)> = line.path_segments.iter().map(|s| (s.id.as_str(), s.alt)).collect();
        assert_eq!(ids, [("101", false), ("102", true), ("103", false)]);
        let ranges: Vec<Option<(usize, usize)>> = line.path_blocks.iter().map(|b| b.segments).collect();
        assert_eq!(ranges, [Some((0, 2)), Some((0, 0)), Some((1, 5)), None, Some((2, 2))]);
        assert_eq!((report.path_blocks, report.path_segments), (5, 3));
        assert_eq!(
            report.warnings,
            [
                "1 sidecar path blocks without segments: 0x10 3104.1",
                "1 sidecar path blocks with segments outside their line's path segments: 0x10 3103.1",
                "1 sidecar path segments not on their line's routes: 0x10 103",
                "2 sidecar path blocks whose signal is not on their line's routes: 0x10 3102.1, 0x10 3106.1",
            ]
        );
    }

    /// The waits at path signals of two R40 trains ten minutes apart, with
    /// `path_sidecar(alt)` applied.
    fn r40_waits(alt: bool) -> Vec<i64> {
        use crate::conflict::{detect_line_conflicts, ConflictType, SerializableConflictContext};
        let (mut project, _) = vossebanen();
        apply_lines(&mut project.lines, &project.graph, &path_sidecar(alt), &mut SidecarReport::default());
        let line = &mut project.lines[0];
        line.frequency = Duration::minutes(10);
        line.last_departure = line.first_departure + Duration::minutes(10);
        let journeys: Vec<_> = crate::train_journey::TrainJourney::generate_journeys(
            &project.lines,
            &project.graph,
            Some(chrono::Weekday::Mon),
        )
        .into_values()
        .collect();
        let indices = project.graph.graph.node_indices().enumerate().map(|(i, n)| (n, i)).collect();
        let ctx =
            SerializableConflictContext::for_project(&project.graph, indices, &project.settings, &project.lines);
        detect_line_conflicts(&journeys, &ctx)
            .0
            .iter()
            .filter(|c| c.conflict_type == ConflictType::PathBlocked)
            .map(|c| c.overlap_s)
            .collect()
    }

    #[test]
    fn a_block_ending_on_a_stop_pair_the_project_lacks_waits_for_its_placed_segments() {
        // The second train reaches 3101.2 at 05:10:30; the first reserved
        // Voss - Dale - Arna at 05:00:30 and reaches Arna at 05:41.
        assert_eq!(r40_waits(false), [1830]);
    }

    #[test]
    fn segments_near_stops_with_alternative_platforms_are_not_waited_for() {
        // Without Dale - Arna, the second train waits until the first,
        // with no known length, leaves the end of Voss - Dale it stands on
        // at Dale, at 05:21.
        assert_eq!(r40_waits(true), [630]);
    }

    #[test]
    fn a_rerouted_run_keeps_its_waits_and_their_place_in_its_time() {
        // Voss - Dale 40 km and Dale - Arna 30 km, 20 minutes each, with a
        // minute at Dale.
        let (project, _) = vossebanen();
        let run = &project.lines[0].forward_route;
        assert_eq!(run_time(run), Some(Duration::seconds(2460)));
        assert_eq!(
            run_profile(&project.graph, run),
            [(0.0, 0.0), (40.0, 1200.0), (40.0, 1260.0), (70.0, 2460.0)]
        );
    }

    #[test]
    fn a_segment_through_a_terminus_is_placed_on_both_routes() {
        // From 1 km before Arna on the way in to 1 km out again: the train
        // holds it from arriving until it has left on the return route.
        let (mut project, _) = vossebanen();
        let at = |from: &str, to: &str, km: f64| crate::models::StopPosition {
            from: from.to_string(),
            to: to.to_string(),
            km,
        };
        let line = &mut project.lines[0];
        line.path_segments = vec![crate::models::PathSegment {
            id: "104".to_string(),
            enter: at("0x3", "0x2", 29.0),
            exit: at("0x2", "0x3", 1.0),
            alt: false,
        }];
        let arna_dale = line.forward_route[1].edge_index;
        let placed = place_paths(&project.lines[0], &project.graph, &mut |_| 0);

        assert!(placed.unplaced_segments.is_empty());
        let on_routes: Vec<(bool, usize, f64, f64)> = placed
            .paths
            .segments
            .iter()
            .map(|s| (s.forward, s.enter.edge, s.enter.fraction * 30.0, s.exit.fraction * 30.0))
            .collect();
        assert_eq!(on_routes.len(), 2, "{on_routes:?}");
        let close = |(forward, edge, enter, exit): (bool, usize, f64, f64), want: (bool, f64, f64)| {
            forward == want.0 && edge == arna_dale && (enter - want.1).abs() < 1e-9 && (exit - want.2).abs() < 1e-9
        };
        assert!(close(on_routes[0], (true, 29.0, 30.0)), "{on_routes:?}");
        assert!(close(on_routes[1], (false, 0.0, 1.0)), "{on_routes:?}");
    }

    #[test]
    fn a_sidecar_line_without_paths_keeps_them_and_empty_lists_clear_them() {
        let (mut project, _) = vossebanen();
        apply_lines(&mut project.lines, &project.graph, &path_sidecar(false), &mut SidecarReport::default());
        let line_only = |paths: &str| {
            parse_sidecar(&format!(
                r#"{{"schema": "nimby-railgraph-sidecar", "version": 1,
                    "lines": [{{"id": "0x10", "train_length_m": 210.0{paths}}}]}}"#
            ))
            .expect("parse")
        };
        apply_lines(&mut project.lines, &project.graph, &line_only(""), &mut SidecarReport::default());
        assert_eq!(project.lines[0].path_blocks.len(), 5);
        assert_eq!(project.lines[0].path_segments.len(), 3);
        let cleared = line_only(r#", "path_blocks": [], "path_segments": []"#);
        apply_lines(&mut project.lines, &project.graph, &cleared, &mut SidecarReport::default());
        assert!(project.lines[0].path_blocks.is_empty());
        assert!(project.lines[0].path_segments.is_empty());
    }

    #[test]
    fn a_project_with_path_blocks_and_segments_saves_and_loads_unchanged() {
        let (mut project, _) = vossebanen();
        apply_lines(&mut project.lines, &project.graph, &path_sidecar(true), &mut SidecarReport::default());
        apply_lines(&mut project.lines, &project.graph, &stand_sidecar(), &mut SidecarReport::default());
        let bytes = project.serialize_to_bytes().expect("save");
        let loaded = Project::from_bytes(&bytes).expect("load");
        assert_eq!(loaded.lines[0].path_blocks, project.lines[0].path_blocks);
        assert_eq!(loaded.lines[0].path_segments, project.lines[0].path_segments);
        assert_eq!(loaded.lines[0].stop_segments, project.lines[0].stop_segments);
        assert_eq!(loaded.lines[0].path_blocks.len(), 5);
        assert_eq!(loaded.lines[0].path_segments.len(), 3);
        assert_eq!(loaded.lines[0].stop_segments.len(), 4);
    }

    /// R40's stop segments: at Dale (stop 3) and again at Dale (stop 4, a
    /// second listing), one whose stop 6 is at no stop of its routes, and
    /// one with a range outside its three path segments.
    fn stand_sidecar() -> Sidecar {
        parse_sidecar(
            r#"{"schema": "nimby-railgraph-sidecar", "version": 1, "lines": [{"id": "0x10", "stop_segments": [
                {"stop": 3, "station": "0x3", "segments": [0, 0]},
                {"stop": 4, "station": "0x3", "segments": [0, 1]},
                {"stop": 6, "station": "0x4", "segments": [0, 0]},
                {"stop": 5, "station": "0x2", "segments": [1, 3]}
            ]}]}"#,
        )
        .expect("parse")
    }

    #[test]
    fn a_return_route_of_one_section_is_placed_from_where_the_line_turns() {
        // L4 runs Bergen - Arna over one section and back; the way back
        // starts at Arna, where the way out ends.
        let mut project = Project::empty();
        let bergen = add_station(&mut project, "Bergen", "0x1", 0.0);
        let arna = add_station(&mut project, "Arna", "0x2", 300.0);
        let single = || create_tracks_with_count(1, TrackHandedness::RightHand);
        let section = project.graph.add_track(bergen, arna, single(), Some(9.0));
        let mut line = Line::create_from_ids(&["L4".to_string()], 0).remove(0);
        line.external_id = Some("0x40".to_string());
        line.forward_route = vec![segment(section, 0, Some(2))];
        line.return_route = vec![segment(section, 0, Some(4))];
        project.lines.push(line);
        let sidecar = parse_sidecar(
            r#"{"schema": "nimby-railgraph-sidecar", "version": 1, "lines": [{"id": "0x40",
                "path_segments": [
                    {"id": 1, "enter": {"from": "0x1", "to": "0x2", "km": 0.5}, "exit": {"from": "0x1", "to": "0x2", "km": 8.5}},
                    {"id": 2, "enter": {"from": "0x2", "to": "0x1", "km": 0.5}, "exit": {"from": "0x2", "to": "0x1", "km": 8.5}}
                ],
                "stop_segments": [{"stop": 4, "station": "0x1", "segments": [1, 1]}]}]}"#,
        )
        .expect("parse");
        let mut report = SidecarReport::default();
        apply_lines(&mut project.lines, &project.graph, &sidecar, &mut report);

        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let placed = place_paths(&project.lines[0], &project.graph, &mut |_| 0).paths;
        let back = &placed.segments[1];
        assert!(!back.forward);
        assert_eq!(back.enter.from_node, arna.index());
        assert_eq!(placed.stands.len(), 1);
        assert_eq!(placed.stands[0].at.from_node, arna.index());
    }

    #[test]
    fn stop_segments_are_stored_on_their_line_and_placed_at_their_stops() {
        let (mut project, _) = vossebanen();
        apply_lines(&mut project.lines, &project.graph, &path_sidecar(false), &mut SidecarReport::default());
        let mut report = SidecarReport::default();
        apply_lines(&mut project.lines, &project.graph, &stand_sidecar(), &mut report);

        let line = &project.lines[0];
        let stops: Vec<(usize, &str, (usize, usize))> =
            line.stop_segments.iter().map(|s| (s.stop, s.station.as_str(), s.segments)).collect();
        assert_eq!(stops, [(3, "0x3", (0, 0)), (4, "0x3", (0, 1)), (6, "0x4", (0, 0)), (5, "0x2", (1, 3))]);
        assert_eq!(report.stop_segments, 4);
        let stand_warnings: Vec<&String> =
            report.warnings.iter().filter(|w| w.contains("stop segments")).collect();
        assert_eq!(
            stand_warnings,
            [
                "1 sidecar stop segments outside their line's path segments: 0x10 stop 5",
                "1 sidecar stop segments whose stop is not on their line's routes: 0x10 stop 6",
            ]
        );
        let dale = place_paths(line, &project.graph, &mut |_| 0).paths.stands;
        let at_dale = crate::conflict::PathAnchor {
            from_node: project.graph.graph.edge_endpoints(EdgeIndex::new(line.forward_route[0].edge_index)).map_or(0, |(_, voss)| voss.index()),
            edge: line.forward_route[0].edge_index,
            fraction: 1.0,
        };
        let placed: Vec<(bool, crate::conflict::PathAnchor, Vec<usize>)> = dale.into_iter().map(|s| (s.forward, s.at, s.segments)).collect();
        assert_eq!(placed, [(true, at_dale, vec![0]), (true, at_dale, vec![0, 1])]);
    }
}

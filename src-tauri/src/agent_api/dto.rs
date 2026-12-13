//! JSON shapes returned by the agent API read tools. Graph objects are named
//! by `ObjectId` strings (`node:12@3`, `edge:57@1`); lines, views and folders
//! by `line:<uuid>`, `view:<uuid>` and `folder:<uuid>`.

use chrono::{NaiveDateTime, Weekday};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use railgraph_core::conflict::{Conflict, ConflictGroup, ConflictType, StationCrossing};
use railgraph_core::models::{
    BlockBoundary, BlockDirection, DaysOfWeek, GraphView, Legend, Line, LineFolder,
    ManualDeparture, Node, Platform, ProjectSettings, RailwayGraph, RouteSegment, TrackDirection,
};
use railgraph_core::ops::{IdGenerations, ObjectId};
use railgraph_core::train_journey::TrainJourney;
use serde::Serialize;

/// Format of times of day on lines.
const TIME_OF_DAY_FORMAT: &str = "%H:%M:%S";
/// Format of event times (journeys, conflicts): weekday and time of day.
const EVENT_TIME_FORMAT: &str = "%a %H:%M:%S";

pub fn time_of_day(time: NaiveDateTime) -> String {
    time.format(TIME_OF_DAY_FORMAT).to_string()
}

pub fn event_time(time: NaiveDateTime) -> String {
    time.format(EVENT_TIME_FORMAT).to_string()
}

fn duration_s(duration: chrono::Duration) -> i64 {
    duration.num_seconds()
}

/// A train's direction on its line: `forward` or `return`.
pub fn direction(is_forward: bool) -> &'static str {
    if is_forward {
        "forward"
    } else {
        "return"
    }
}

/// Ids for graph objects under the current generations.
pub struct Ids<'a> {
    pub generations: &'a IdGenerations,
    pub graph: &'a RailwayGraph,
}

impl Ids<'_> {
    pub fn node(&self, index: NodeIndex) -> String {
        self.generations.node_id(index).to_string()
    }

    pub fn edge(&self, index: usize) -> String {
        self.generations.edge_id(EdgeIndex::new(index)).to_string()
    }

    pub fn node_name(&self, index: NodeIndex) -> String {
        self.graph
            .graph
            .node_weight(index)
            .map(Node::display_name)
            .unwrap_or_default()
    }
}

#[derive(Debug, Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub rev: u64,
    pub nodes: usize,
    pub stations: usize,
    pub junctions: usize,
    pub sections: usize,
    pub lines: usize,
    pub views: usize,
    pub folders: usize,
    pub can_undo: bool,
    pub can_redo: bool,
}

/// A platform with what the NIMBY sidecar records about it.
#[derive(Debug, Serialize)]
pub struct PlatformDto {
    pub name: String,
    /// Usable length in metres, when known.
    pub length_m: Option<f64>,
    /// NIMBY ids of the neighbour stations trains may arrive from; empty
    /// means from either side.
    pub arrive_from: Vec<String>,
}

impl PlatformDto {
    fn new(platform: &Platform) -> Self {
        Self {
            name: platform.name.clone(),
            length_m: platform.length_m,
            arrive_from: platform.arrive_from.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct NodeDto {
    pub id: String,
    pub kind: &'static str,
    pub name: String,
    pub passing_loop: bool,
    pub platforms: Vec<String>,
    pub position: Option<(f64, f64)>,
    pub external_id: Option<String>,
    /// The platforms in `platforms` order, with lengths and arrival sides.
    pub platform_details: Vec<PlatformDto>,
    /// Junctions only: whether movements cross on different levels, so the
    /// junction rule does not apply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grade_separated: Option<bool>,
}

impl NodeDto {
    pub fn new(ids: &Ids, index: NodeIndex, node: &Node) -> Self {
        let id = ids.node(index);
        match node {
            Node::Station(station) => Self {
                id,
                kind: "station",
                name: station.name.clone(),
                passing_loop: station.passing_loop,
                platforms: station.platforms.iter().map(|p| p.name.clone()).collect(),
                position: station.position,
                external_id: station.external_id.clone(),
                platform_details: station.platforms.iter().map(PlatformDto::new).collect(),
                grade_separated: None,
            },
            Node::Junction(junction) => Self {
                id,
                kind: "junction",
                name: node.display_name(),
                passing_loop: false,
                platforms: Vec::new(),
                position: junction.position,
                external_id: junction.external_id.clone(),
                platform_details: Vec::new(),
                grade_separated: Some(junction.grade_separated),
            },
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SectionDto {
    pub id: String,
    pub from: String,
    pub to: String,
    pub from_name: String,
    pub to_name: String,
    /// Direction of each track: `both`, `forward` (from to to) or `backward`.
    pub tracks: Vec<&'static str>,
    pub distance: Option<f64>,
    pub default_platform_from: Option<usize>,
    pub default_platform_to: Option<usize>,
    /// Block signals on the section's tracks; empty when the whole section
    /// is one block per track.
    pub blocks: Vec<BlockDto>,
}

/// A block boundary on one track of a section.
#[derive(Debug, Serialize)]
pub struct BlockDto {
    /// Distance from the section's `from` node, in km.
    pub at_km: f64,
    /// Index into the section's tracks.
    pub track: usize,
    /// `forward` (from to to), `backward` or `both`.
    pub direction: &'static str,
    /// NIMBY signal id, when known.
    pub signal_id: Option<String>,
}

impl BlockDto {
    pub fn new(block: &BlockBoundary) -> Self {
        Self {
            at_km: block.at_km,
            track: block.track,
            direction: match block.direction {
                BlockDirection::Forward => "forward",
                BlockDirection::Backward => "backward",
                BlockDirection::Both => "both",
            },
            signal_id: block.signal_id.clone(),
        }
    }
}

pub fn track_direction(direction: TrackDirection) -> &'static str {
    match direction {
        TrackDirection::Bidirectional => "both",
        TrackDirection::Forward => "forward",
        TrackDirection::Backward => "backward",
    }
}

#[derive(Debug, Serialize)]
pub struct LineSummaryDto {
    pub id: String,
    pub name: String,
    pub code: String,
    pub color: String,
    pub visible: bool,
    pub folder: Option<String>,
    pub schedule_mode: String,
    pub forward_segments: usize,
    pub return_segments: usize,
    pub frequency_s: i64,
    pub first_departure: String,
    pub last_departure: String,
    pub manual_departures: usize,
}

fn schedule_mode(line: &Line) -> String {
    format!("{:?}", line.schedule_mode)
}

impl LineSummaryDto {
    pub fn new(line: &Line) -> Self {
        Self {
            id: ObjectId::Line(line.id).to_string(),
            name: line.name.clone(),
            code: line.code.clone(),
            color: line.color.clone(),
            visible: line.visible,
            folder: line.folder_id.map(|id| ObjectId::Folder(id).to_string()),
            schedule_mode: schedule_mode(line),
            forward_segments: line.forward_route.len(),
            return_segments: line.return_route.len(),
            frequency_s: duration_s(line.frequency),
            first_departure: time_of_day(line.first_departure),
            last_departure: time_of_day(line.last_departure),
            manual_departures: line.manual_departures.len(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SegmentDto {
    pub edge: String,
    pub track: usize,
    pub origin_platform: usize,
    pub destination_platform: usize,
    pub duration_s: Option<i64>,
    pub wait_s: i64,
    /// Platforms the train may take at the origin when its own is held.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub origin_alternatives: Vec<usize>,
    /// Platforms the train may take at the destination when its own is held.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub destination_alternatives: Vec<usize>,
}

impl SegmentDto {
    fn new(ids: &Ids, segment: &RouteSegment) -> Self {
        Self {
            edge: ids.edge(segment.edge_index),
            track: segment.track_index,
            origin_platform: segment.origin_platform,
            destination_platform: segment.destination_platform,
            duration_s: segment.duration.map(duration_s),
            wait_s: duration_s(segment.wait_time),
            origin_alternatives: segment.alternative_platforms.origin.clone(),
            destination_alternatives: segment.alternative_platforms.destination.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ManualDepartureDto {
    pub id: String,
    pub time: String,
    pub from: String,
    pub to: String,
    pub days: Vec<String>,
    pub train_number: Option<String>,
    pub repeat_interval_s: Option<i64>,
    pub repeat_until: Option<String>,
}

const WEEKDAYS: [(Weekday, DaysOfWeek); 7] = [
    (Weekday::Mon, DaysOfWeek::MONDAY),
    (Weekday::Tue, DaysOfWeek::TUESDAY),
    (Weekday::Wed, DaysOfWeek::WEDNESDAY),
    (Weekday::Thu, DaysOfWeek::THURSDAY),
    (Weekday::Fri, DaysOfWeek::FRIDAY),
    (Weekday::Sat, DaysOfWeek::SATURDAY),
    (Weekday::Sun, DaysOfWeek::SUNDAY),
];

fn day_names(days: DaysOfWeek) -> Vec<String> {
    WEEKDAYS
        .into_iter()
        .filter(|(_, flag)| days.contains(*flag))
        .map(|(day, _)| day.to_string())
        .collect()
}

impl ManualDepartureDto {
    fn new(ids: &Ids, departure: &ManualDeparture) -> Self {
        Self {
            id: departure.id.to_string(),
            time: time_of_day(departure.time),
            from: ids.node(departure.from_station),
            to: ids.node(departure.to_station),
            days: day_names(departure.days_of_week),
            train_number: departure.train_number.clone(),
            repeat_interval_s: departure.repeat_interval.map(duration_s),
            repeat_until: departure.repeat_until.map(time_of_day),
        }
    }
}

/// Whether the return route mirrors the forward route, and whether return
/// departures follow forward departure changes.
#[derive(Debug, Serialize)]
pub struct SyncDto {
    pub routes: bool,
    pub departure_offsets: bool,
}

/// Whether trains turn around at the end of each route.
#[derive(Debug, Serialize)]
pub struct TurnaroundDto {
    pub forward: bool,
    #[serde(rename = "return")]
    pub return_route: bool,
}

#[derive(Debug, Serialize)]
pub struct LineDto {
    pub id: String,
    pub name: String,
    pub code: String,
    pub color: String,
    pub thickness: f64,
    pub style: String,
    pub visible: bool,
    pub folder: Option<String>,
    pub sort_index: Option<f64>,
    pub schedule_mode: String,
    pub days: Vec<String>,
    pub frequency_s: i64,
    pub first_departure: String,
    pub last_departure: String,
    pub return_first_departure: String,
    pub return_last_departure: String,
    pub train_number_format: String,
    pub default_wait_s: i64,
    pub first_stop_wait_s: i64,
    pub return_first_stop_wait_s: i64,
    pub sync: SyncDto,
    pub turnaround: TurnaroundDto,
    pub forward_route: Vec<SegmentDto>,
    pub return_route: Vec<SegmentDto>,
    pub manual_departures: Vec<ManualDepartureDto>,
    /// The NIMBY line id, for lines imported from NIMBY Rails.
    pub external_id: Option<String>,
    /// Train length in metres, checked against platform lengths.
    pub train_length_m: Option<f64>,
    /// Shortest terminus turnaround in seconds, for the solver.
    pub min_turnaround_s: Option<i64>,
    /// Trains the NIMBY save runs on the line.
    pub fleet_in_save: Option<u32>,
}

impl LineDto {
    pub fn new(ids: &Ids, line: &Line) -> Self {
        Self {
            id: ObjectId::Line(line.id).to_string(),
            name: line.name.clone(),
            code: line.code.clone(),
            color: line.color.clone(),
            thickness: line.thickness,
            style: format!("{:?}", line.style),
            visible: line.visible,
            folder: line.folder_id.map(|id| ObjectId::Folder(id).to_string()),
            sort_index: line.sort_index,
            schedule_mode: schedule_mode(line),
            days: day_names(line.days_of_week),
            frequency_s: duration_s(line.frequency),
            first_departure: time_of_day(line.first_departure),
            last_departure: time_of_day(line.last_departure),
            return_first_departure: time_of_day(line.return_first_departure),
            return_last_departure: time_of_day(line.return_last_departure),
            train_number_format: line.auto_train_number_format.clone(),
            default_wait_s: duration_s(line.default_wait_time),
            first_stop_wait_s: duration_s(line.first_stop_wait_time),
            return_first_stop_wait_s: duration_s(line.return_first_stop_wait_time),
            sync: SyncDto {
                routes: line.sync_routes,
                departure_offsets: line.sync_departure_offsets,
            },
            turnaround: TurnaroundDto {
                forward: line.forward_turnaround,
                return_route: line.return_turnaround,
            },
            forward_route: line
                .forward_route
                .iter()
                .map(|s| SegmentDto::new(ids, s))
                .collect(),
            return_route: line
                .return_route
                .iter()
                .map(|s| SegmentDto::new(ids, s))
                .collect(),
            manual_departures: line
                .manual_departures
                .iter()
                .map(|d| ManualDepartureDto::new(ids, d))
                .collect(),
            external_id: line.external_id.clone(),
            train_length_m: line.train_length_m,
            min_turnaround_s: line.min_turnaround_s,
            fleet_in_save: line.fleet_in_save,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ViewDto {
    pub id: String,
    pub name: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub edges: Vec<String>,
    pub source_line: Option<String>,
}

impl ViewDto {
    pub fn new(ids: &Ids, view: &GraphView) -> Self {
        Self {
            id: ObjectId::View(view.id).to_string(),
            name: view.name.clone(),
            from: view.station_range.map(|(from, _)| ids.node(from)),
            to: view.station_range.map(|(_, to)| ids.node(to)),
            edges: view
                .edge_path
                .iter()
                .flatten()
                .map(|&edge| ids.edge(edge))
                .collect(),
            source_line: view.source_line_id.map(|id| ObjectId::Line(id).to_string()),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct FolderDto {
    pub id: String,
    pub name: String,
    pub color: String,
    pub parent: Option<String>,
    pub collapsed: bool,
    pub sort_index: Option<f64>,
}

impl FolderDto {
    pub fn new(folder: &LineFolder) -> Self {
        Self {
            id: ObjectId::Folder(folder.id).to_string(),
            name: folder.name.clone(),
            color: folder.color.clone(),
            parent: folder
                .parent_folder_id
                .map(|id| ObjectId::Folder(id).to_string()),
            collapsed: folder.collapsed,
            sort_index: folder.sort_index,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SettingsDto {
    pub track_handedness: String,
    pub line_sort_mode: String,
    pub default_node_distance_grid_squares: f64,
    pub minimum_separation_s: i64,
    pub station_margin_s: i64,
    pub ignore_same_direction_platform_conflicts: bool,
    pub minimum_headway_s: i64,
    pub junction_clearance_s: i64,
    /// Whether new nodes without a position are laid out automatically.
    pub auto_layout_enabled: bool,
    /// Whether stops at platforms shorter than the train are reported.
    pub check_platform_length: bool,
    /// Shortest wait at a NIMBY path signal that is reported.
    pub minimum_path_wait_s: i64,
}

impl SettingsDto {
    pub fn new(settings: &ProjectSettings) -> Self {
        Self {
            track_handedness: format!("{:?}", settings.track_handedness),
            line_sort_mode: format!("{:?}", settings.line_sort_mode),
            default_node_distance_grid_squares: settings.default_node_distance_grid_squares,
            minimum_separation_s: duration_s(settings.minimum_separation),
            station_margin_s: duration_s(settings.station_margin),
            ignore_same_direction_platform_conflicts: settings
                .ignore_same_direction_platform_conflicts,
            minimum_headway_s: duration_s(settings.minimum_headway),
            junction_clearance_s: duration_s(settings.junction_clearance),
            auto_layout_enabled: settings.auto_layout_enabled,
            check_platform_length: settings.check_platform_length,
            minimum_path_wait_s: duration_s(settings.minimum_path_wait),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LegendDto {
    pub show_conflicts: bool,
    pub show_line_blocks: bool,
    pub spacing_mode: String,
}

impl LegendDto {
    pub fn new(legend: &Legend) -> Self {
        Self {
            show_conflicts: legend.show_conflicts,
            show_line_blocks: legend.show_line_blocks,
            spacing_mode: format!("{:?}", legend.spacing_mode),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct HistoryEntryDto {
    pub label: String,
    pub source: String,
}

#[derive(Debug, Serialize)]
pub struct UndoHistoryDto {
    /// Newest first: the first entry is what undo reverts next.
    pub undo: Vec<HistoryEntryDto>,
    /// Newest first: the first entry is what redo applies next.
    pub redo: Vec<HistoryEntryDto>,
}

#[derive(Debug, Serialize)]
pub struct StopDto {
    pub node: String,
    pub name: String,
    pub arrival: String,
    pub departure: String,
}

#[derive(Debug, Serialize)]
pub struct JourneyDto {
    pub id: String,
    pub line: String,
    pub train_number: String,
    pub direction: &'static str,
    pub departure: String,
    pub stops: Vec<StopDto>,
}

impl JourneyDto {
    pub fn new(ids: &Ids, journey: &TrainJourney) -> Self {
        Self {
            id: journey.id.to_string(),
            line: ObjectId::Line(journey.line_id).to_string(),
            train_number: journey.train_number.clone(),
            direction: direction(journey.is_forward),
            departure: event_time(journey.departure_time),
            stops: journey
                .station_times
                .iter()
                .map(|&(node, arrival, departure)| StopDto {
                    node: ids.node(node),
                    name: ids.node_name(node),
                    arrival: event_time(arrival),
                    departure: event_time(departure),
                })
                .collect(),
        }
    }
}

pub fn conflict_type_name(kind: ConflictType) -> &'static str {
    match kind {
        ConflictType::HeadOn => "head_on",
        ConflictType::Overtaking => "overtaking",
        ConflictType::BlockViolation => "block_violation",
        ConflictType::PlatformViolation => "platform_violation",
        ConflictType::InvalidMeet => "invalid_meet",
        ConflictType::PlatformTooShort => "platform_too_short",
        ConflictType::Headway => "headway",
        ConflictType::Junction => "junction",
        ConflictType::PathBlocked => "path_blocked",
    }
}

/// Every conflict type name `conflict_type_name` returns.
pub const CONFLICT_TYPE_NAMES: [&str; 9] = [
    "head_on",
    "overtaking",
    "block_violation",
    "platform_violation",
    "invalid_meet",
    "platform_too_short",
    "headway",
    "junction",
    "path_blocked",
];

#[derive(Debug, Serialize)]
pub struct ConflictDto {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub time: String,
    pub node1: Option<String>,
    pub node2: Option<String>,
    pub edge: Option<String>,
    pub journey1: String,
    pub journey2: String,
    pub platform: Option<usize>,
    /// Position between the two nodes, 0 to 1.
    pub position: f64,
    pub timing_uncertain: bool,
    pub line1: String,
    pub line2: String,
    pub direction1: &'static str,
    pub direction2: &'static str,
    pub overlap_s: i64,
}

impl ConflictDto {
    pub fn new(ids: &Ids, station_nodes: &[NodeIndex], conflict: &Conflict) -> Self {
        let node = |position: usize| station_nodes.get(position).map(|&n| ids.node(n));
        Self {
            kind: conflict_type_name(conflict.conflict_type),
            time: event_time(conflict.time),
            node1: node(conflict.station1_idx),
            node2: node(conflict.station2_idx),
            edge: conflict.edge_index.map(|edge| ids.edge(edge)),
            journey1: conflict.journey1_id.clone(),
            journey2: conflict.journey2_id.clone(),
            platform: conflict.platform_idx,
            position: conflict.position,
            timing_uncertain: conflict.timing_uncertain,
            line1: ObjectId::Line(conflict.line1_id).to_string(),
            line2: ObjectId::Line(conflict.line2_id).to_string(),
            direction1: direction(conflict.forward1),
            direction2: direction(conflict.forward2),
            overlap_s: conflict.overlap_s,
        }
    }
}

/// Conflicts of one type at one place between trains of the same two lines
/// running the same directions. The conflict fields are the group's first
/// conflict, except `overlap_s`, the longest overlap in the group.
#[derive(Debug, Serialize)]
pub struct ConflictGroupDto {
    #[serde(flatten)]
    pub conflict: ConflictDto,
    pub count: usize,
    pub first_time: String,
    pub period: Option<i64>,
}

impl ConflictGroupDto {
    pub fn new(ids: &Ids, station_nodes: &[NodeIndex], group: &ConflictGroup) -> Self {
        let mut conflict = ConflictDto::new(ids, station_nodes, &group.first);
        conflict.overlap_s = group.max_overlap_s;
        Self {
            conflict,
            count: group.count,
            first_time: event_time(group.first_time),
            period: group.period_s,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CrossingDto {
    pub time: String,
    pub node: Option<String>,
    pub journey1: String,
    pub journey2: String,
}

impl CrossingDto {
    pub fn new(ids: &Ids, station_nodes: &[NodeIndex], crossing: &StationCrossing) -> Self {
        Self {
            time: event_time(crossing.time),
            node: station_nodes
                .get(crossing.station_idx)
                .map(|&n| ids.node(n)),
            journey1: crossing.journey1_id.clone(),
            journey2: crossing.journey2_id.clone(),
        }
    }
}

/// A chain of sections between two stations through passing loops and
/// junctions only: what one sidecar section names.
#[derive(Debug, Serialize)]
pub struct StationSectionDto {
    pub from: String,
    pub to: String,
    pub from_name: String,
    pub to_name: String,
    /// NIMBY station ids, which the sidecar's `from` and `to` take.
    pub from_external_id: Option<String>,
    pub to_external_id: Option<String>,
    /// Section ids (edges) in order from `from` to `to`.
    pub edges: Vec<String>,
    /// Sum of the sections' distances in km; null when one has none.
    pub distance_km: Option<f64>,
}

impl StationSectionDto {
    pub fn new(ids: &Ids, from: NodeIndex, to: NodeIndex, edges: &[(EdgeIndex, bool)]) -> Self {
        let external_id = |node: NodeIndex| {
            ids.graph
                .graph
                .node_weight(node)
                .and_then(Node::as_station)
                .and_then(|station| station.external_id.clone())
        };
        Self {
            from: ids.node(from),
            to: ids.node(to),
            from_name: ids.node_name(from),
            to_name: ids.node_name(to),
            from_external_id: external_id(from),
            to_external_id: external_id(to),
            edges: edges
                .iter()
                .map(|(edge, _)| ids.edge(edge.index()))
                .collect(),
            distance_km: edges
                .iter()
                .map(|(edge, _)| ids.graph.graph.edge_weight(*edge).and_then(|e| e.distance))
                .sum(),
        }
    }
}

/// One page of a list. Pass `next_cursor` back as `cursor` for the next page.
#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub total: usize,
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    /// The rev the list was read at.
    pub rev: u64,
}

#[derive(Debug, Serialize)]
pub struct ConflictPage<T> {
    pub total: usize,
    pub truncated: bool,
    pub counts_by_type: std::collections::BTreeMap<&'static str, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<usize>,
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub rev: u64,
    pub listed: usize,
    /// The day covered, or "week".
    pub day: String,
    /// Set when the call named no day: how to ask for the whole week.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// A read result and the rev it was read at, under the same lock. Pass the
/// rev as `expected_rev` to apply a write only to the project as read.
#[derive(Debug, Serialize)]
pub struct AtRev<T> {
    #[serde(flatten)]
    pub data: T,
    pub rev: u64,
}

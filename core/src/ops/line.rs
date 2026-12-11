//! Line ops (inventory S1, S4-S6, S17-S37).

use chrono::{Duration, NaiveDateTime};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use serde::{Deserialize, Serialize};

use super::{ApplyCtx, FieldSet, ObjectId, OpError, OpOutcome};
use crate::constants::BASE_MIDNIGHT;
use crate::models::{Line, LineSortMode, LineStyle, Project, RouteSegment, StationPosition};

/// Name prefix of lines created without a name: "Line 1", "Line 2", ...
const DEFAULT_LINE_NAME_PREFIX: &str = "Line";
/// Sort index of the first line in Manual sort mode, less one.
const SORT_INDEX_BEFORE_FIRST: f64 = -1.0;

/// Which route of a line an op edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteDirection {
    Forward,
    Return,
}

impl From<RouteDirection> for crate::models::RouteDirection {
    fn from(direction: RouteDirection) -> Self {
        match direction {
            RouteDirection::Forward => Self::Forward,
            RouteDirection::Return => Self::Return,
        }
    }
}

impl From<crate::models::RouteDirection> for RouteDirection {
    fn from(direction: crate::models::RouteDirection) -> Self {
        match direction {
            crate::models::RouteDirection::Forward => Self::Forward,
            crate::models::RouteDirection::Return => Self::Return,
        }
    }
}

/// Which end of a route an op edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteEnd {
    Start,
    End,
}

impl From<RouteEnd> for StationPosition {
    fn from(end: RouteEnd) -> Self {
        match end {
            RouteEnd::Start => Self::Start,
            RouteEnd::End => Self::End,
        }
    }
}

/// Which platform of a route segment an op sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlatformEnd {
    /// The platform the segment departs from.
    Origin,
    /// The platform the segment arrives at.
    Destination,
    /// The stop between segment `segment - 1` and segment `segment`: the
    /// arrival platform of the first and the departure platform of the second.
    Both,
}

/// A single line field (line editor General tab and turnarounds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum LineField {
    Name(String),
    Code(String),
    /// CSS colour, for example `#E4002B`.
    Color(String),
    /// Drawing width, greater than 0.
    Thickness(f64),
    Style(LineStyle),
    /// Wait time given to stops added later, in seconds.
    DefaultWaitS(i64),
    /// Whether the return route mirrors the forward route.
    SyncRoutes(bool),
    ForwardTurnaround(bool),
    ReturnTurnaround(bool),
}

impl LineField {
    /// The field's wire name, as in the `field` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Name(_) => "name",
            Self::Code(_) => "code",
            Self::Color(_) => "color",
            Self::Thickness(_) => "thickness",
            Self::Style(_) => "style",
            Self::DefaultWaitS(_) => "default_wait_s",
            Self::SyncRoutes(_) => "sync_routes",
            Self::ForwardTurnaround(_) => "forward_turnaround",
            Self::ReturnTurnaround(_) => "return_turnaround",
        }
    }
}

/// Route stops are numbered from 0 at the start of the route; segment `n`
/// runs from stop `n` to stop `n + 1`. Times are in seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum LineOp {
    /// Create a line with default settings. Without a name it is called
    /// "Line N" with the lowest free N.
    CreateLine {
        name: Option<String>,
    },
    DuplicateLine {
        line: ObjectId,
    },
    DeleteLine {
        line: ObjectId,
    },
    SetLineVisible {
        line: ObjectId,
        visible: bool,
    },
    SetLineField {
        line: ObjectId,
        field: LineField,
    },
    /// Build an empty route along the shortest path between two stations.
    CreateRouteBetween {
        line: ObjectId,
        direction: RouteDirection,
        from: ObjectId,
        to: ObjectId,
    },
    /// Extend a route to a station at its start or end, along the shortest path.
    ExtendRoute {
        line: ObjectId,
        direction: RouteDirection,
        at: RouteEnd,
        station: ObjectId,
    },
    /// Remove the first or last stop. A route keeps at least one segment.
    RemoveEndStop {
        line: ObjectId,
        direction: RouteDirection,
        at: RouteEnd,
    },
    /// Travel time of one segment; `null` lets the previous time cover it.
    SetSegmentDuration {
        line: ObjectId,
        direction: RouteDirection,
        segment: usize,
        duration_s: Option<i64>,
    },
    /// Departure time at a stop (1 or later), counted from the route start;
    /// sets the travel time of the segment that arrives there.
    SetCumulativeTime {
        line: ObjectId,
        direction: RouteDirection,
        stop: usize,
        time_s: i64,
    },
    /// Wait time at a stop; stop 0 is the first stop.
    SetWaitTime {
        line: ObjectId,
        direction: RouteDirection,
        stop: usize,
        wait_s: i64,
    },
    SetTrack {
        line: ObjectId,
        direction: RouteDirection,
        segment: usize,
        track: usize,
    },
    SetPlatform {
        line: ObjectId,
        direction: RouteDirection,
        segment: usize,
        end: PlatformEnd,
        platform: usize,
    },
    /// Shift auto-schedule departures by `delta_s`. Without a direction both
    /// routes and every manual departure move.
    ShiftLine {
        line: ObjectId,
        direction: Option<RouteDirection>,
        delta_s: i64,
    },
}

impl LineOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "CreateLine",
        "DuplicateLine",
        "DeleteLine",
        "SetLineVisible",
        "SetLineField",
        "CreateRouteBetween",
        "ExtendRoute",
        "RemoveEndStop",
        "SetSegmentDuration",
        "SetCumulativeTime",
        "SetWaitTime",
        "SetTrack",
        "SetPlatform",
        "ShiftLine",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::CreateLine { .. } => "CreateLine",
            Self::DuplicateLine { .. } => "DuplicateLine",
            Self::DeleteLine { .. } => "DeleteLine",
            Self::SetLineVisible { .. } => "SetLineVisible",
            Self::SetLineField { .. } => "SetLineField",
            Self::CreateRouteBetween { .. } => "CreateRouteBetween",
            Self::ExtendRoute { .. } => "ExtendRoute",
            Self::RemoveEndStop { .. } => "RemoveEndStop",
            Self::SetSegmentDuration { .. } => "SetSegmentDuration",
            Self::SetCumulativeTime { .. } => "SetCumulativeTime",
            Self::SetWaitTime { .. } => "SetWaitTime",
            Self::SetTrack { .. } => "SetTrack",
            Self::SetPlatform { .. } => "SetPlatform",
            Self::ShiftLine { .. } => "ShiftLine",
        }
    }
}

/// The UUID of a line id.
///
/// # Errors
/// `InvalidArgument` when `id` is not a line id.
pub(super) fn line_uuid(id: &ObjectId) -> Result<uuid::Uuid, OpError> {
    match id {
        ObjectId::Line(uuid) => Ok(*uuid),
        other => Err(OpError::InvalidArgument(format!(
            "{other} is not a line id"
        ))),
    }
}

/// The line named by `id`.
///
/// # Errors
/// `InvalidArgument` for a non-line id, `NotFound` for an unknown line.
pub(super) fn line_mut<'a>(lines: &'a mut [Line], id: &ObjectId) -> Result<&'a mut Line, OpError> {
    let uuid = line_uuid(id)?;
    lines
        .iter_mut()
        .find(|line| line.id == uuid)
        .ok_or_else(|| OpError::NotFound(id.to_string()))
}

/// An undoable change to one line's fields.
pub(super) fn line_changed(id: &ObjectId, coalesce_key: Option<String>) -> OpOutcome {
    OpOutcome {
        touched: vec![*id],
        coalesce_key,
        ..OpOutcome::changed(FieldSet::LINES)
    }
}

/// A non-negative number of seconds.
///
/// # Errors
/// `InvalidArgument` when negative or out of range.
pub(super) fn non_negative_seconds(seconds: i64, name: &str) -> Result<Duration, OpError> {
    if seconds < 0 {
        return Err(OpError::InvalidArgument(format!(
            "{name} must not be negative, got {seconds} s"
        )));
    }
    seconds_duration(seconds, name)
}

/// A number of seconds as a duration.
///
/// # Errors
/// `InvalidArgument` when out of range.
pub(super) fn seconds_duration(seconds: i64, name: &str) -> Result<Duration, OpError> {
    Duration::try_seconds(seconds)
        .ok_or_else(|| OpError::InvalidArgument(format!("{name} is out of range: {seconds} s")))
}

/// A time given as seconds after midnight of the schedule's base day.
///
/// # Errors
/// `InvalidArgument` when out of range.
pub(super) fn time_of_day(seconds: i64, name: &str) -> Result<NaiveDateTime, OpError> {
    shifted(BASE_MIDNIGHT, seconds_duration(seconds, name)?, name)
}

/// `time` moved by `delta`.
///
/// # Errors
/// `InvalidArgument` when the result is out of range.
pub(super) fn shifted(
    time: NaiveDateTime,
    delta: Duration,
    name: &str,
) -> Result<NaiveDateTime, OpError> {
    time.checked_add_signed(delta)
        .ok_or_else(|| OpError::InvalidArgument(format!("{name} is out of range")))
}

/// The station named by `id`.
///
/// # Errors
/// The id's resolve error, or `InvalidArgument` for a junction.
pub(super) fn resolve_station(
    project: &Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
) -> Result<NodeIndex, OpError> {
    let index = ctx.resolve_node(project, id)?;
    let is_station = project
        .graph
        .graph
        .node_weight(index)
        .is_some_and(|node| node.as_station().is_some());
    if !is_station {
        return Err(OpError::InvalidArgument(format!("{id} is not a station")));
    }
    Ok(index)
}

fn next_line_name(lines: &[Line]) -> String {
    // One of the first `lines.len() + 1` names is always free.
    (1..=lines.len() + 1)
        .map(|number| format!("{DEFAULT_LINE_NAME_PREFIX} {number}"))
        .find(|name| !lines.iter().any(|line| &line.name == name))
        .unwrap_or_else(|| DEFAULT_LINE_NAME_PREFIX.to_string())
}

/// The sort index for a line appended in Manual sort mode, or `None` in the
/// other modes.
fn next_sort_index(project: &Project) -> Option<f64> {
    if project.settings.line_sort_mode != LineSortMode::Manual {
        return None;
    }
    let max = project
        .lines
        .iter()
        .filter_map(|line| line.sort_index)
        .fold(SORT_INDEX_BEFORE_FIRST, f64::max);
    Some(max + 1.0)
}

fn route_mut(line: &mut Line, direction: RouteDirection) -> &mut Vec<RouteSegment> {
    match direction {
        RouteDirection::Forward => &mut line.forward_route,
        RouteDirection::Return => &mut line.return_route,
    }
}

fn segment_mut(route: &mut [RouteSegment], segment: usize) -> Result<&mut RouteSegment, OpError> {
    let len = route.len();
    route.get_mut(segment).ok_or_else(|| {
        OpError::InvalidArgument(format!(
            "segment {segment} is out of range: the route has {len} segments"
        ))
    })
}

/// Forward-route edits mirror into the return route when the line keeps them
/// in sync; return-route edits do not.
fn sync_after_edit(line: &mut Line, direction: RouteDirection) {
    if direction == RouteDirection::Forward {
        line.apply_route_sync_if_enabled();
    }
}

fn time_key(id: &ObjectId, direction: RouteDirection, what: &str, index: usize) -> String {
    format!("{id}:{direction:?}:{what}:{index}")
}

/// Apply one line op.
///
/// # Errors
/// `NotFound`, `StaleId` or `InvalidArgument` for bad ids and values.
pub(super) fn apply(
    project: &mut Project,
    op: &LineOp,
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    match op {
        LineOp::CreateLine { name } => Ok(create_line(project, name.as_deref())),
        LineOp::DuplicateLine { line } => duplicate_line(project, line),
        LineOp::DeleteLine { line } => delete_line(project, line),
        LineOp::SetLineVisible { line, visible } => {
            line_mut(&mut project.lines, line)?.visible = *visible;
            Ok(line_changed(line, None))
        }
        LineOp::SetLineField { line, field } => set_line_field(project, line, field),
        LineOp::CreateRouteBetween {
            line,
            direction,
            from,
            to,
        } => create_route_between(project, ctx, line, *direction, (from, to)),
        LineOp::ExtendRoute {
            line,
            direction,
            at,
            station,
        } => extend_route(project, ctx, line, *direction, *at, station),
        LineOp::RemoveEndStop {
            line,
            direction,
            at,
        } => remove_end_stop(project, line, *direction, *at),
        LineOp::SetSegmentDuration {
            line,
            direction,
            segment,
            duration_s,
        } => set_segment_duration(project, line, *direction, *segment, *duration_s),
        LineOp::SetCumulativeTime {
            line,
            direction,
            stop,
            time_s,
        } => set_cumulative_time(project, line, *direction, *stop, *time_s),
        LineOp::SetWaitTime {
            line,
            direction,
            stop,
            wait_s,
        } => set_wait_time(project, line, *direction, *stop, *wait_s),
        LineOp::SetTrack {
            line,
            direction,
            segment,
            track,
        } => set_track(project, line, *direction, *segment, *track),
        LineOp::SetPlatform {
            line,
            direction,
            segment,
            end,
            platform,
        } => set_platform(project, line, *direction, *segment, *end, *platform),
        LineOp::ShiftLine {
            line,
            direction,
            delta_s,
        } => shift_line(project, line, *direction, *delta_s),
    }
}

fn create_line(project: &mut Project, name: Option<&str>) -> OpOutcome {
    let name = name.map_or_else(|| next_line_name(&project.lines), str::to_string);
    let mut created = Line::create_from_ids(&[name], project.lines.len());
    let sort_index = next_sort_index(project);
    for line in &mut created {
        line.sort_index = sort_index;
    }
    let ids: Vec<ObjectId> = created.iter().map(|line| ObjectId::Line(line.id)).collect();
    project.lines.extend(created);
    OpOutcome {
        touched: ids.clone(),
        created: ids,
        ..OpOutcome::changed(FieldSet::LINES)
    }
}

fn duplicate_line(project: &mut Project, id: &ObjectId) -> Result<OpOutcome, OpError> {
    let sort_index = next_sort_index(project);
    let mut duplicated = line_mut(&mut project.lines, id)?.duplicate();
    if sort_index.is_some() {
        duplicated.sort_index = sort_index;
    }
    let new_id = ObjectId::Line(duplicated.id);
    project.lines.push(duplicated);
    Ok(OpOutcome {
        touched: vec![new_id],
        created: vec![new_id],
        ..OpOutcome::changed(FieldSet::LINES)
    })
}

fn delete_line(project: &mut Project, id: &ObjectId) -> Result<OpOutcome, OpError> {
    let uuid = line_uuid(id)?;
    let index = project
        .lines
        .iter()
        .position(|line| line.id == uuid)
        .ok_or_else(|| OpError::NotFound(id.to_string()))?;
    project.lines.remove(index);
    Ok(line_changed(id, None))
}

fn set_line_field(
    project: &mut Project,
    id: &ObjectId,
    field: &LineField,
) -> Result<OpOutcome, OpError> {
    let line = line_mut(&mut project.lines, id)?;
    match field {
        LineField::Name(name) => line.name.clone_from(name),
        LineField::Code(code) => line.code.clone_from(code),
        LineField::Color(color) => line.color.clone_from(color),
        LineField::Thickness(thickness) => {
            if !thickness.is_finite() || *thickness <= 0.0 {
                return Err(OpError::InvalidArgument(format!(
                    "thickness must be a positive number, got {thickness}"
                )));
            }
            line.thickness = *thickness;
        }
        LineField::Style(style) => line.style = *style,
        LineField::DefaultWaitS(seconds) => {
            line.default_wait_time = non_negative_seconds(*seconds, "default wait")?;
        }
        LineField::SyncRoutes(sync) => line.sync_routes = *sync,
        LineField::ForwardTurnaround(turnaround) => line.forward_turnaround = *turnaround,
        LineField::ReturnTurnaround(turnaround) => line.return_turnaround = *turnaround,
    }
    Ok(line_changed(id, Some(format!("{id}:{}", field.name()))))
}

fn create_route_between(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
    direction: RouteDirection,
    (from, to): (&ObjectId, &ObjectId),
) -> Result<OpOutcome, OpError> {
    let from_index = resolve_station(project, ctx, from)?;
    let to_index = resolve_station(project, ctx, to)?;
    let handedness = project.settings.track_handedness;
    let graph = &project.graph;
    let line = line_mut(&mut project.lines, id)?;
    if !route_mut(line, direction).is_empty() {
        return Err(OpError::InvalidArgument(
            "the route is not empty; extend it with ExtendRoute".to_string(),
        ));
    }
    if !line.create_route_between_stations(
        from_index,
        to_index,
        graph,
        direction.into(),
        handedness,
    ) {
        return Err(OpError::InvalidArgument(format!(
            "no path from {from} to {to}"
        )));
    }
    Ok(line_changed(id, None))
}

fn extend_route(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
    direction: RouteDirection,
    at: RouteEnd,
    station: &ObjectId,
) -> Result<OpOutcome, OpError> {
    let station_index = resolve_station(project, ctx, station)?;
    let handedness = project.settings.track_handedness;
    let graph = &project.graph;
    let line = line_mut(&mut project.lines, id)?;
    if route_mut(line, direction).is_empty() {
        return Err(OpError::InvalidArgument(
            "the route is empty; start it with CreateRouteBetween".to_string(),
        ));
    }
    if !line.add_station_to_route(
        station_index,
        graph,
        direction.into(),
        at.into(),
        handedness,
    ) {
        return Err(OpError::InvalidArgument(format!(
            "no path between the route and {station}"
        )));
    }
    Ok(line_changed(id, None))
}

fn remove_end_stop(
    project: &mut Project,
    id: &ObjectId,
    direction: RouteDirection,
    at: RouteEnd,
) -> Result<OpOutcome, OpError> {
    let line = line_mut(&mut project.lines, id)?;
    let route = route_mut(line, direction);
    if route.len() <= 1 {
        return Err(OpError::InvalidArgument(
            "a route keeps at least one segment".to_string(),
        ));
    }
    match at {
        RouteEnd::Start => {
            route.remove(0);
        }
        RouteEnd::End => {
            route.pop();
        }
    }
    sync_after_edit(line, direction);
    Ok(line_changed(id, None))
}

fn set_segment_duration(
    project: &mut Project,
    id: &ObjectId,
    direction: RouteDirection,
    segment: usize,
    duration_s: Option<i64>,
) -> Result<OpOutcome, OpError> {
    let duration = duration_s
        .map(|seconds| non_negative_seconds(seconds, "duration"))
        .transpose()?;
    let line = line_mut(&mut project.lines, id)?;
    segment_mut(route_mut(line, direction), segment)?.duration = duration;
    sync_after_edit(line, direction);
    Ok(line_changed(id, Some(time_key(id, direction, "duration", segment))))
}

fn set_cumulative_time(
    project: &mut Project,
    id: &ObjectId,
    direction: RouteDirection,
    stop: usize,
    time_s: i64,
) -> Result<OpOutcome, OpError> {
    let Some(segment) = stop.checked_sub(1) else {
        return Err(OpError::InvalidArgument(
            "the first stop is always at 0 s; set stop 1 or later".to_string(),
        ));
    };
    let line = line_mut(&mut project.lines, id)?;
    let route = route_mut(line, direction);
    segment_mut(route, segment)?;
    let before: i64 = route[..segment]
        .iter()
        .map(|s| (s.duration.unwrap_or_else(Duration::zero) + s.wait_time).num_seconds())
        .sum();
    let departure_before = before + route[segment].wait_time.num_seconds();
    let duration_s = time_s - departure_before;
    if duration_s < 0 {
        return Err(OpError::InvalidArgument(format!(
            "stop {stop} cannot depart at {time_s} s: the previous stop departs at {departure_before} s"
        )));
    }
    route[segment].duration = Some(seconds_duration(duration_s, "time")?);
    sync_after_edit(line, direction);
    Ok(line_changed(id, Some(time_key(id, direction, "cumulative", stop))))
}

fn set_wait_time(
    project: &mut Project,
    id: &ObjectId,
    direction: RouteDirection,
    stop: usize,
    wait_s: i64,
) -> Result<OpOutcome, OpError> {
    let wait = non_negative_seconds(wait_s, "wait time")?;
    let line = line_mut(&mut project.lines, id)?;
    match (direction, stop.checked_sub(1)) {
        (RouteDirection::Forward, None) => line.first_stop_wait_time = wait,
        (RouteDirection::Return, None) => line.return_first_stop_wait_time = wait,
        (_, Some(segment)) => segment_mut(route_mut(line, direction), segment)?.wait_time = wait,
    }
    sync_after_edit(line, direction);
    Ok(line_changed(id, Some(time_key(id, direction, "wait", stop))))
}

fn set_track(
    project: &mut Project,
    id: &ObjectId,
    direction: RouteDirection,
    segment: usize,
    track: usize,
) -> Result<OpOutcome, OpError> {
    let graph = &project.graph;
    let line = line_mut(&mut project.lines, id)?;
    let route_segment = segment_mut(route_mut(line, direction), segment)?;
    let track_count = graph
        .graph
        .edge_weight(EdgeIndex::new(route_segment.edge_index))
        .map_or(0, |section| section.tracks.len());
    if track >= track_count {
        return Err(OpError::InvalidArgument(format!(
            "track {track} is out of range: the section has {track_count} tracks"
        )));
    }
    route_segment.track_index = track;
    Ok(line_changed(id, None))
}

fn set_platform(
    project: &mut Project,
    id: &ObjectId,
    direction: RouteDirection,
    segment: usize,
    end: PlatformEnd,
    platform: usize,
) -> Result<OpOutcome, OpError> {
    let line = line_mut(&mut project.lines, id)?;
    let route = route_mut(line, direction);
    match end {
        PlatformEnd::Origin => segment_mut(route, segment)?.origin_platform = platform,
        PlatformEnd::Destination => segment_mut(route, segment)?.destination_platform = platform,
        PlatformEnd::Both => {
            let Some(arriving) = segment.checked_sub(1) else {
                return Err(OpError::InvalidArgument(
                    "Both needs a stop between two segments: segment 1 or later".to_string(),
                ));
            };
            segment_mut(route, segment)?.origin_platform = platform;
            segment_mut(route, arriving)?.destination_platform = platform;
        }
    }
    Ok(line_changed(id, None))
}

fn shift_line(
    project: &mut Project,
    id: &ObjectId,
    direction: Option<RouteDirection>,
    delta_s: i64,
) -> Result<OpOutcome, OpError> {
    const NAME: &str = "shifted departure";
    let delta = seconds_duration(delta_s, "delta")?;
    let line = line_mut(&mut project.lines, id)?;
    if direction != Some(RouteDirection::Return) {
        line.first_departure = shifted(line.first_departure, delta, NAME)?;
        line.last_departure = shifted(line.last_departure, delta, NAME)?;
    }
    if direction != Some(RouteDirection::Forward) {
        line.return_first_departure = shifted(line.return_first_departure, delta, NAME)?;
        line.return_last_departure = shifted(line.return_last_departure, delta, NAME)?;
    }
    if direction.is_none() {
        for departure in &mut line.manual_departures {
            departure.time = shifted(departure.time, delta, NAME)?;
            departure.repeat_until = departure
                .repeat_until
                .map(|until| shifted(until, delta, NAME))
                .transpose()?;
        }
    }
    Ok(line_changed(id, None))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::models::{ManualDeparture, RailwayGraph, Stations, Track, TrackDirection, Tracks};
    use crate::ops::IdGenerations;

    fn track(direction: TrackDirection) -> Track {
        Track { direction }
    }

    /// Bergen - Arna - Voss - Myrdal, single track except double between
    /// Arna and Voss, with line "R10" running Bergen - Voss both ways.
    pub(in crate::ops) fn fixture() -> Project {
        let mut project = Project::empty();
        let graph: &mut RailwayGraph = &mut project.graph;
        let bergen = graph.add_or_get_station("Bergen".to_string());
        let arna = graph.add_or_get_station("Arna".to_string());
        let voss = graph.add_or_get_station("Voss".to_string());
        let myrdal = graph.add_or_get_station("Myrdal".to_string());
        let single = || vec![track(TrackDirection::Bidirectional)];
        graph.add_track(bergen, arna, single(), Some(8.0));
        graph.add_track(
            arna,
            voss,
            vec![
                track(TrackDirection::Forward),
                track(TrackDirection::Backward),
            ],
            Some(60.0),
        );
        graph.add_track(voss, myrdal, single(), Some(30.0));
        let mut line = Line::create_from_ids(&["R10".to_string()], 0).remove(0);
        assert!(line.create_route_between_stations(
            bergen,
            voss,
            &project.graph,
            crate::models::RouteDirection::Forward,
            project.settings.track_handedness,
        ));
        project.lines.push(line);
        project
    }

    pub(in crate::ops) fn r10(project: &Project) -> ObjectId {
        ObjectId::Line(project.lines[0].id)
    }

    pub(in crate::ops) fn node(project: &Project, name: &str) -> ObjectId {
        let index = project.graph.get_station_index(name).expect("station");
        IdGenerations::default().node_id(index)
    }

    pub(in crate::ops) fn run(project: &mut Project, op: &LineOp) -> Result<OpOutcome, OpError> {
        let generations = IdGenerations::default();
        apply(
            project,
            op,
            &ApplyCtx {
                generations: &generations,
                files: None,
            },
        )
    }

    fn line(project: &Project) -> &Line {
        &project.lines[0]
    }

    #[test]
    fn create_line_picks_the_next_free_name_and_sorts_last_in_manual_mode() {
        let mut project = fixture();
        project.lines[0].name = "Line 1".to_string();
        project.lines[0].sort_index = Some(4.0);
        let outcome = run(&mut project, &LineOp::CreateLine { name: None }).expect("create");
        let created = &project.lines[1];
        assert_eq!(created.name, "Line 2");
        assert_eq!(created.sort_index, None);
        assert_eq!(outcome.created, vec![ObjectId::Line(created.id)]);
        assert_eq!(outcome.changed, FieldSet::LINES);

        project.settings.line_sort_mode = LineSortMode::Manual;
        run(
            &mut project,
            &LineOp::CreateLine {
                name: Some("Flåmsbana".to_string()),
            },
        )
        .expect("create");
        assert_eq!(project.lines[2].name, "Flåmsbana");
        assert_eq!(project.lines[2].sort_index, Some(5.0));
    }

    #[test]
    fn duplicate_line_copies_under_a_new_id_and_name() {
        let mut project = fixture();
        project.lines[0].sort_index = Some(2.0);
        let id = r10(&project);
        let outcome = run(&mut project, &LineOp::DuplicateLine { line: id }).expect("duplicate");
        let copy = &project.lines[1];
        assert_eq!(copy.name, "R10 (1)");
        assert_ne!(copy.id, project.lines[0].id);
        assert_eq!(copy.forward_route, project.lines[0].forward_route);
        assert_eq!(
            copy.sort_index,
            Some(2.0),
            "other modes keep the copied index"
        );
        assert_eq!(outcome.created, vec![ObjectId::Line(copy.id)]);

        project.settings.line_sort_mode = LineSortMode::Manual;
        run(&mut project, &LineOp::DuplicateLine { line: id }).expect("duplicate");
        assert_eq!(project.lines[2].sort_index, Some(3.0));
    }

    #[test]
    fn delete_line_removes_it_and_unknown_lines_are_not_found() {
        let mut project = fixture();
        let id = r10(&project);
        run(&mut project, &LineOp::DeleteLine { line: id }).expect("delete");
        assert!(project.lines.is_empty());
        assert_eq!(
            run(&mut project, &LineOp::DeleteLine { line: id }),
            Err(OpError::NotFound(id.to_string()))
        );
        let node = ObjectId::Node(0, 0);
        assert!(matches!(
            run(&mut project, &LineOp::DeleteLine { line: node }),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn set_line_visible_and_every_line_field() {
        let mut project = fixture();
        let id = r10(&project);
        run(
            &mut project,
            &LineOp::SetLineVisible {
                line: id,
                visible: false,
            },
        )
        .expect("hide");
        assert!(!line(&project).visible);

        let fields = [
            LineField::Name("R10 Vossebanen".to_string()),
            LineField::Code("R10".to_string()),
            LineField::Color("#E4002B".to_string()),
            LineField::Thickness(3.5),
            LineField::Style(LineStyle::Double),
            LineField::DefaultWaitS(45),
            LineField::SyncRoutes(false),
            LineField::ForwardTurnaround(true),
            LineField::ReturnTurnaround(true),
        ];
        for field in fields {
            let outcome = run(
                &mut project,
                &LineOp::SetLineField {
                    line: id,
                    field: field.clone(),
                },
            )
            .expect("set field");
            assert_eq!(outcome.coalesce_key, Some(format!("{id}:{}", field.name())));
        }
        let l = line(&project);
        assert_eq!(l.name, "R10 Vossebanen");
        assert_eq!(l.code, "R10");
        assert_eq!(l.color, "#E4002B");
        assert!((l.thickness - 3.5).abs() < f64::EPSILON);
        assert_eq!(l.style, LineStyle::Double);
        assert_eq!(l.default_wait_time, Duration::seconds(45));
        assert!(!l.sync_routes);
        assert!(l.forward_turnaround && l.return_turnaround);

        for bad in [
            LineField::Thickness(0.0),
            LineField::Thickness(f64::NAN),
            LineField::DefaultWaitS(-1),
        ] {
            assert!(matches!(
                run(
                    &mut project,
                    &LineOp::SetLineField {
                        line: id,
                        field: bad
                    }
                ),
                Err(OpError::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn create_route_between_fills_an_empty_route_only() {
        let mut project = fixture();
        let id = r10(&project);
        let (bergen, myrdal) = (node(&project, "Bergen"), node(&project, "Myrdal"));
        project.lines[0].forward_route.clear();
        project.lines[0].return_route.clear();
        run(
            &mut project,
            &LineOp::CreateRouteBetween {
                line: id,
                direction: RouteDirection::Forward,
                from: bergen,
                to: myrdal,
            },
        )
        .expect("create route");
        assert_eq!(line(&project).forward_route.len(), 3);
        assert_eq!(line(&project).return_route.len(), 3, "forward routes sync");

        let again = LineOp::CreateRouteBetween {
            line: id,
            direction: RouteDirection::Forward,
            from: bergen,
            to: myrdal,
        };
        assert!(matches!(
            run(&mut project, &again),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn route_ops_reject_stale_station_ids() {
        let mut project = fixture();
        let id = r10(&project);
        let ObjectId::Node(index, generation) = node(&project, "Myrdal") else {
            panic!("node id");
        };
        let stale = ObjectId::Node(index, generation + 1);
        let op = LineOp::ExtendRoute {
            line: id,
            direction: RouteDirection::Forward,
            at: RouteEnd::End,
            station: stale,
        };
        assert_eq!(
            run(&mut project, &op),
            Err(OpError::StaleId(stale.to_string()))
        );
    }

    #[test]
    fn extend_route_adds_stops_at_either_end_and_syncs_the_return_route() {
        let mut project = fixture();
        let id = r10(&project);
        let myrdal = node(&project, "Myrdal");
        run(
            &mut project,
            &LineOp::ExtendRoute {
                line: id,
                direction: RouteDirection::Forward,
                at: RouteEnd::End,
                station: myrdal,
            },
        )
        .expect("extend");
        assert_eq!(line(&project).forward_route.len(), 3);
        assert_eq!(line(&project).return_route.len(), 3);

        project.lines[0].return_route.clear();
        let empty = LineOp::ExtendRoute {
            line: id,
            direction: RouteDirection::Return,
            at: RouteEnd::Start,
            station: myrdal,
        };
        assert!(matches!(
            run(&mut project, &empty),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn remove_end_stop_trims_either_end_but_keeps_one_segment() {
        let mut project = fixture();
        let id = r10(&project);
        let second_edge = line(&project).forward_route[1].edge_index;
        run(
            &mut project,
            &LineOp::RemoveEndStop {
                line: id,
                direction: RouteDirection::Forward,
                at: RouteEnd::Start,
            },
        )
        .expect("remove");
        assert_eq!(line(&project).forward_route.len(), 1);
        assert_eq!(line(&project).forward_route[0].edge_index, second_edge);
        assert_eq!(line(&project).return_route.len(), 1, "forward routes sync");
        let last = LineOp::RemoveEndStop {
            line: id,
            direction: RouteDirection::Forward,
            at: RouteEnd::End,
        };
        assert!(matches!(
            run(&mut project, &last),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn segment_duration_syncs_forward_edits_only() {
        let mut project = fixture();
        let id = r10(&project);
        project.lines[0].return_route[0].duration = Some(Duration::minutes(9));
        run(
            &mut project,
            &LineOp::SetSegmentDuration {
                line: id,
                direction: RouteDirection::Return,
                segment: 1,
                duration_s: Some(240),
            },
        )
        .expect("return duration");
        assert_eq!(
            line(&project).return_route[1].duration,
            Some(Duration::seconds(240))
        );
        assert_eq!(
            line(&project).return_route[0].duration,
            Some(Duration::minutes(9))
        );

        run(
            &mut project,
            &LineOp::SetSegmentDuration {
                line: id,
                direction: RouteDirection::Forward,
                segment: 0,
                duration_s: Some(600),
            },
        )
        .expect("forward duration");
        assert_eq!(
            line(&project).forward_route[0].duration,
            Some(Duration::seconds(600))
        );
        assert!(
            line(&project)
                .return_route
                .iter()
                .all(|s| s.duration.is_none()),
            "route sync clears return durations"
        );
        let out_of_range = LineOp::SetSegmentDuration {
            line: id,
            direction: RouteDirection::Forward,
            segment: 2,
            duration_s: None,
        };
        assert!(matches!(
            run(&mut project, &out_of_range),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn cumulative_time_sets_the_arriving_segment() {
        let mut project = fixture();
        let id = r10(&project);
        project.lines[0].forward_route[0].duration = Some(Duration::seconds(300));
        project.lines[0].forward_route[0].wait_time = Duration::seconds(30);
        project.lines[0].forward_route[1].wait_time = Duration::seconds(60);
        // Stop 2 departs at 300 + 30 + d + 60.
        run(
            &mut project,
            &LineOp::SetCumulativeTime {
                line: id,
                direction: RouteDirection::Forward,
                stop: 2,
                time_s: 1290,
            },
        )
        .expect("cumulative");
        assert_eq!(
            line(&project).forward_route[1].duration,
            Some(Duration::seconds(900))
        );

        for (stop, time_s) in [(0, 10), (2, 300)] {
            let op = LineOp::SetCumulativeTime {
                line: id,
                direction: RouteDirection::Forward,
                stop,
                time_s,
            };
            assert!(matches!(
                run(&mut project, &op),
                Err(OpError::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn wait_time_covers_the_first_stop_and_later_stops() {
        let mut project = fixture();
        let id = r10(&project);
        for (direction, stop, wait_s) in [
            (RouteDirection::Forward, 0, 20),
            (RouteDirection::Return, 0, 25),
            (RouteDirection::Forward, 1, 90),
        ] {
            run(
                &mut project,
                &LineOp::SetWaitTime {
                    line: id,
                    direction,
                    stop,
                    wait_s,
                },
            )
            .expect("wait");
        }
        let l = line(&project);
        assert_eq!(l.first_stop_wait_time, Duration::seconds(20));
        assert_eq!(l.return_first_stop_wait_time, Duration::seconds(25));
        assert_eq!(l.forward_route[0].wait_time, Duration::seconds(90));
        let negative = LineOp::SetWaitTime {
            line: id,
            direction: RouteDirection::Forward,
            stop: 1,
            wait_s: -5,
        };
        assert!(matches!(
            run(&mut project, &negative),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn set_track_checks_the_section_track_count() {
        let mut project = fixture();
        let id = r10(&project);
        run(
            &mut project,
            &LineOp::SetTrack {
                line: id,
                direction: RouteDirection::Forward,
                segment: 1,
                track: 1,
            },
        )
        .expect("track");
        assert_eq!(line(&project).forward_route[1].track_index, 1);
        let single = LineOp::SetTrack {
            line: id,
            direction: RouteDirection::Forward,
            segment: 0,
            track: 1,
        };
        assert!(matches!(
            run(&mut project, &single),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn set_platform_sets_one_or_both_ends_without_route_sync() {
        let mut project = fixture();
        let id = r10(&project);
        let return_before = line(&project).return_route.clone();
        let set = |project: &mut Project, segment, end, platform| {
            run(
                project,
                &LineOp::SetPlatform {
                    line: id,
                    direction: RouteDirection::Forward,
                    segment,
                    end,
                    platform,
                },
            )
        };
        set(&mut project, 0, PlatformEnd::Origin, 1).expect("origin");
        set(&mut project, 1, PlatformEnd::Destination, 1).expect("destination");
        set(&mut project, 1, PlatformEnd::Both, 1).expect("both");
        let forward = &line(&project).forward_route;
        assert_eq!(forward[0].origin_platform, 1);
        assert_eq!(forward[0].destination_platform, 1);
        assert_eq!(forward[1].origin_platform, 1);
        assert_eq!(forward[1].destination_platform, 1);
        assert_eq!(line(&project).return_route, return_before);
        assert!(matches!(
            set(&mut project, 0, PlatformEnd::Both, 0),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn shift_line_moves_one_or_both_directions() {
        let mut project = fixture();
        let id = r10(&project);
        let before = line(&project).clone();
        project.lines[0].manual_departures.push(ManualDeparture {
            id: uuid::Uuid::new_v4(),
            time: before.first_departure,
            from_station: NodeIndex::new(0),
            to_station: NodeIndex::new(2),
            days_of_week: crate::models::DaysOfWeek::ALL_DAYS,
            train_number: None,
            repeat_interval: Some(Duration::hours(1)),
            repeat_until: Some(before.last_departure),
            external_ref: None,
        });
        let four_minutes = Duration::seconds(240);
        run(
            &mut project,
            &LineOp::ShiftLine {
                line: id,
                direction: Some(RouteDirection::Forward),
                delta_s: 240,
            },
        )
        .expect("shift forward");
        let l = line(&project);
        assert_eq!(l.first_departure, before.first_departure + four_minutes);
        assert_eq!(l.last_departure, before.last_departure + four_minutes);
        assert_eq!(l.return_first_departure, before.return_first_departure);
        assert_eq!(l.manual_departures[0].time, before.first_departure);

        run(
            &mut project,
            &LineOp::ShiftLine {
                line: id,
                direction: None,
                delta_s: -240,
            },
        )
        .expect("shift both");
        let l = line(&project);
        assert_eq!(l.first_departure, before.first_departure);
        assert_eq!(
            l.return_first_departure,
            before.return_first_departure - four_minutes
        );
        assert_eq!(
            l.return_last_departure,
            before.return_last_departure - four_minutes
        );
        assert_eq!(
            l.manual_departures[0].time,
            before.first_departure - four_minutes
        );
        assert_eq!(
            l.manual_departures[0].repeat_until,
            Some(before.last_departure - four_minutes)
        );
    }

    #[test]
    fn line_ops_serialize_with_snake_case_fields() {
        let id = ObjectId::Line(uuid::Uuid::nil());
        let op = LineOp::SetLineField {
            line: id,
            field: LineField::Name("R10".to_string()),
        };
        let json = serde_json::to_value(&op).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({
                "op": "SetLineField",
                "line": id.to_string(),
                "field": {"field": "name", "value": "R10"}
            })
        );
        let create: LineOp = serde_json::from_value(serde_json::json!({"op": "CreateLine"}))
            .expect("name is optional");
        assert_eq!(create, LineOp::CreateLine { name: None });
    }
}

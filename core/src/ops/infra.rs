//! Infrastructure ops (inventory I4-I26).

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use serde::{Deserialize, Serialize};

use super::line::resolve_station;
use super::{ApplyCtx, FieldSet, ObjectId, OpError, OpOutcome, RemovedSlots};
use crate::import::create_tracks_with_count;
use crate::models::{
    BlockBoundary, EdgeSplit, Junction, Junctions, Platform, Project, RailwayGraph, Stations,
    Track, TrackDirection, Tracks,
};

/// Where a station added next to its `connect_to` station goes, relative to it.
const CONNECTED_STATION_OFFSET: (f64, f64) = (80.0, 40.0);
/// Fraction of an edge's length at which a station added on it splits it.
const STATION_SPLIT_AT: f64 = 0.5;

/// One field of a station.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum StationField {
    /// A new name, unique among stations. The station keeps its id.
    Name(String),
    PassingLoop(bool),
    /// Platform names in order, at least one. A platform whose name the
    /// station already has keeps that platform's length and arrival sides.
    Platforms(Vec<String>),
    /// Platforms in order with their lengths and arrival sides, at least
    /// one.
    PlatformDetails(Vec<Platform>),
}

/// One row of a batch station add.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BatchStation {
    pub name: String,
    /// Length in km of the track from the previous station.
    pub distance: Option<f64>,
    #[serde(default)]
    pub passing_loop: bool,
}

/// Which end of an edge a default platform applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EdgeEnd {
    /// Trains arriving at the edge's source node.
    Source,
    /// Trains arriving at the edge's target node.
    Target,
}

/// A routing rule through a junction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutingRuleSpec {
    pub from_edge: ObjectId,
    pub to_edge: ObjectId,
    pub allowed: bool,
}

/// A new distance for an edge: `{"km": 4.5}`, or `"clear"` to remove it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DistanceChange {
    Km(f64),
    Clear,
}

impl DistanceChange {
    fn km(self) -> Option<f64> {
        match self {
            Self::Km(km) => Some(km),
            Self::Clear => None,
        }
    }
}

/// Stations, junctions and edges are named `node:<index>@<generation>` and
/// `edge:<index>@<generation>`. Distances are in km.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum InfraOp {
    /// Add a station (or update the station that already has `name`). With
    /// `split_edge` it is inserted into that edge at its midpoint; otherwise
    /// it is placed at `position`, or next to `connect_to`, and joined to
    /// `connect_to` by a single bidirectional track. Empty `platforms` keeps
    /// the station's platforms (two for a new station). A new station is
    /// reported in `created`; the station is always first in `touched`.
    AddStation {
        name: String,
        #[serde(default)]
        passing_loop: bool,
        #[serde(default)]
        platforms: Vec<String>,
        position: Option<(f64, f64)>,
        connect_to: Option<ObjectId>,
        split_edge: Option<ObjectId>,
    },
    /// Add stations in a chain starting at `connect_to`, each joined to the
    /// previous one by `tracks`. The first is placed at `position` when given.
    AddStationsBatch {
        stations: Vec<BatchStation>,
        #[serde(default)]
        platforms: Vec<String>,
        tracks: Vec<Track>,
        connect_to: Option<ObjectId>,
        position: Option<(f64, f64)>,
    },
    /// Join two nodes with `tracks` tracks.
    AddTrack {
        a: ObjectId,
        b: ObjectId,
        tracks: usize,
        distance: Option<f64>,
    },
    /// Split `edge` with a junction at fraction `at` (between 0 and 1) of its
    /// length, allowing through traffic, and optionally join `connect_to` to
    /// the junction with a single bidirectional track.
    InsertJunctionOnEdge {
        edge: ObjectId,
        at: f64,
        connect_to: Option<ObjectId>,
    },
    EditStation {
        node: ObjectId,
        field: StationField,
    },
    /// The platform trains use by default when they arrive at one end of an
    /// edge; `null` lets the platform be chosen automatically.
    SetTrackDefaultPlatform {
        edge: ObjectId,
        end: EdgeEnd,
        platform: Option<usize>,
    },
    /// Delete a station. A station with exactly one track in and one out is
    /// bypassed by a new edge, and line routes follow the bypass.
    DeleteStation {
        node: ObjectId,
    },
    /// Set the tracks of an edge and/or its distance. Omit a field to keep
    /// it.
    EditTrack {
        edge: ObjectId,
        tracks: Option<Vec<Track>>,
        distance: Option<DistanceChange>,
    },
    /// Delete an edge. Lines are rerouted around it where possible.
    DeleteTrack {
        edge: ObjectId,
    },
    /// Rename a junction (an empty name clears it) and/or replace its
    /// routing rules.
    EditJunction {
        node: ObjectId,
        name: Option<String>,
        routing_rules: Option<Vec<RoutingRuleSpec>>,
    },
    DeleteJunction {
        node: ObjectId,
    },
    /// Add a platform to each station.
    AddPlatformToNodes {
        nodes: Vec<ObjectId>,
    },
    /// Remove the last platform of each station that has more than one.
    RemovePlatformFromNodes {
        nodes: Vec<ObjectId>,
    },
    /// Add a track to every edge between two of the nodes.
    AddTrackBetween {
        nodes: Vec<ObjectId>,
    },
    /// Remove a track from every edge between two of the nodes, keeping one.
    RemoveTrackBetween {
        nodes: Vec<ObjectId>,
    },
    /// Delete the nodes as `DeleteStation` does, one after another.
    DeleteNodes {
        nodes: Vec<ObjectId>,
    },
}

impl InfraOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "AddStation",
        "AddStationsBatch",
        "AddTrack",
        "InsertJunctionOnEdge",
        "EditStation",
        "SetTrackDefaultPlatform",
        "DeleteStation",
        "EditTrack",
        "DeleteTrack",
        "EditJunction",
        "DeleteJunction",
        "AddPlatformToNodes",
        "RemovePlatformFromNodes",
        "AddTrackBetween",
        "RemoveTrackBetween",
        "DeleteNodes",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::AddStation { .. } => "AddStation",
            Self::AddStationsBatch { .. } => "AddStationsBatch",
            Self::AddTrack { .. } => "AddTrack",
            Self::InsertJunctionOnEdge { .. } => "InsertJunctionOnEdge",
            Self::EditStation { .. } => "EditStation",
            Self::SetTrackDefaultPlatform { .. } => "SetTrackDefaultPlatform",
            Self::DeleteStation { .. } => "DeleteStation",
            Self::EditTrack { .. } => "EditTrack",
            Self::DeleteTrack { .. } => "DeleteTrack",
            Self::EditJunction { .. } => "EditJunction",
            Self::DeleteJunction { .. } => "DeleteJunction",
            Self::AddPlatformToNodes { .. } => "AddPlatformToNodes",
            Self::RemovePlatformFromNodes { .. } => "RemovePlatformFromNodes",
            Self::AddTrackBetween { .. } => "AddTrackBetween",
            Self::RemoveTrackBetween { .. } => "RemoveTrackBetween",
            Self::DeleteNodes { .. } => "DeleteNodes",
        }
    }
}

/// Apply one infrastructure op.
///
/// # Errors
/// `NotFound`, `StaleId` or `InvalidArgument` for bad ids and values.
pub(super) fn apply(
    project: &mut Project,
    op: &InfraOp,
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    match op {
        InfraOp::AddStation {
            name,
            passing_loop,
            platforms,
            position,
            connect_to,
            split_edge,
        } => {
            let placement = Placement {
                position: *position,
                connect_to: resolve_optional_node(project, ctx, connect_to.as_ref())?,
                split_edge: split_edge
                    .as_ref()
                    .map(|id| ctx.resolve_edge(project, id))
                    .transpose()?,
            };
            add_station(project, ctx, name, *passing_loop, platforms, &placement)
        }
        InfraOp::AddStationsBatch {
            stations,
            platforms,
            tracks,
            connect_to,
            position,
        } => {
            let connect_to = resolve_optional_node(project, ctx, connect_to.as_ref())?;
            add_stations_batch(
                project, ctx, stations, platforms, tracks, connect_to, *position,
            )
        }
        InfraOp::AddTrack {
            a,
            b,
            tracks,
            distance,
        } => add_track(project, ctx, (a, b), *tracks, *distance),
        InfraOp::InsertJunctionOnEdge {
            edge,
            at,
            connect_to,
        } => insert_junction(project, ctx, edge, *at, connect_to.as_ref()),
        InfraOp::EditStation { node, field } => edit_station(project, ctx, node, field),
        InfraOp::SetTrackDefaultPlatform {
            edge,
            end,
            platform,
        } => set_track_default_platform(project, ctx, edge, *end, *platform),
        InfraOp::DeleteStation { node } => {
            let index = resolve_station(project, ctx, node)?;
            let removed = delete_node(project, index);
            Ok(OpOutcome {
                removed,
                ..graph_and_lines_changed(vec![*node])
            })
        }
        InfraOp::EditTrack {
            edge,
            tracks,
            distance,
        } => edit_track(project, ctx, edge, tracks.as_deref(), *distance),
        InfraOp::DeleteTrack { edge } => delete_track(project, ctx, edge),
        InfraOp::EditJunction {
            node,
            name,
            routing_rules,
        } => edit_junction(
            project,
            ctx,
            node,
            name.as_deref(),
            routing_rules.as_deref(),
        ),
        InfraOp::DeleteJunction { node } => delete_junction(project, ctx, node),
        InfraOp::AddPlatformToNodes { nodes } => {
            change_platforms(project, ctx, nodes, add_numbered_platform)
        }
        InfraOp::RemovePlatformFromNodes { nodes } => {
            change_platforms(project, ctx, nodes, remove_last_platform)
        }
        InfraOp::AddTrackBetween { nodes } => change_tracks_between(project, ctx, nodes, 1),
        InfraOp::RemoveTrackBetween { nodes } => change_tracks_between(project, ctx, nodes, -1),
        InfraOp::DeleteNodes { nodes } => delete_nodes(project, ctx, nodes),
    }
}

/// Where a single added station goes.
struct Placement {
    position: Option<(f64, f64)>,
    connect_to: Option<NodeIndex>,
    split_edge: Option<EdgeIndex>,
}

fn graph_changed(touched: Vec<ObjectId>) -> OpOutcome {
    OpOutcome {
        touched,
        ..OpOutcome::changed(FieldSet::GRAPH)
    }
}

fn graph_and_lines_changed(touched: Vec<ObjectId>) -> OpOutcome {
    OpOutcome {
        touched,
        ..OpOutcome::changed(FieldSet::GRAPH | FieldSet::LINES)
    }
}

fn single_track() -> Vec<Track> {
    vec![Track {
        direction: TrackDirection::Bidirectional,
    }]
}

/// Platforms named `names`, each keeping the length and arrival sides of
/// the first platform in `current` with its name that no earlier name took.
fn platforms_keeping_details(current: &[Platform], names: &[String]) -> Vec<Platform> {
    let mut taken = vec![false; current.len()];
    names
        .iter()
        .map(|name| {
            let kept = current
                .iter()
                .enumerate()
                .position(|(i, platform)| !taken[i] && platform.name == *name);
            let Some(i) = kept else {
                return Platform {
                    name: name.clone(),
                    length_m: None,
                    arrive_from: Vec::new(),
                };
            };
            taken[i] = true;
            current[i].clone()
        })
        .collect()
}

fn resolve_optional_node(
    project: &Project,
    ctx: &ApplyCtx,
    id: Option<&ObjectId>,
) -> Result<Option<NodeIndex>, OpError> {
    id.map(|id| ctx.resolve_node(project, id)).transpose()
}

fn resolve_nodes(
    project: &Project,
    ctx: &ApplyCtx,
    ids: &[ObjectId],
) -> Result<Vec<NodeIndex>, OpError> {
    if ids.is_empty() {
        return Err(OpError::InvalidArgument("nodes is empty".to_string()));
    }
    ids.iter().map(|id| ctx.resolve_node(project, id)).collect()
}

fn resolve_junction(
    project: &Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
) -> Result<NodeIndex, OpError> {
    let index = ctx.resolve_node(project, id)?;
    if !project.graph.is_junction(index) {
        return Err(OpError::InvalidArgument(format!("{id} is not a junction")));
    }
    Ok(index)
}

fn check_name(name: &str) -> Result<(), OpError> {
    if name.is_empty() {
        return Err(OpError::InvalidArgument(
            "name must not be empty".to_string(),
        ));
    }
    Ok(())
}

fn check_position(position: Option<(f64, f64)>) -> Result<(), OpError> {
    match position {
        Some((x, y)) if !x.is_finite() || !y.is_finite() => Err(OpError::InvalidArgument(format!(
            "position must be finite, got ({x}, {y})"
        ))),
        _ => Ok(()),
    }
}

fn check_distance(distance: Option<f64>) -> Result<(), OpError> {
    match distance {
        Some(km) if !km.is_finite() || km < 0.0 => Err(OpError::InvalidArgument(format!(
            "distance must be a non-negative number, got {km}"
        ))),
        _ => Ok(()),
    }
}

/// Set a station's loop flag and, when given, its platforms.
fn set_station_details(
    graph: &mut RailwayGraph,
    node: NodeIndex,
    passing_loop: bool,
    platforms: &[String],
) {
    let Some(station) = graph
        .graph
        .node_weight_mut(node)
        .and_then(|node| node.as_station_mut())
    else {
        return;
    };
    station.passing_loop = passing_loop;
    if !platforms.is_empty() {
        station.platforms = platforms_keeping_details(&station.platforms, platforms);
    }
}

/// The station named `name`, added when no station has that name. Returns
/// whether it was added.
fn add_or_get_station(graph: &mut RailwayGraph, name: &str) -> (NodeIndex, bool) {
    let existed = graph.get_station_index(name).is_some();
    (graph.add_or_get_station(name.to_string()), !existed)
}

/// Position of `node` offset from `anchor`'s position, if it has one.
fn place_next_to(graph: &mut RailwayGraph, node: NodeIndex, anchor: NodeIndex) {
    if let Some((x, y)) = graph.get_station_position(anchor) {
        graph.set_station_position(
            node,
            (
                x + CONNECTED_STATION_OFFSET.0,
                y + CONNECTED_STATION_OFFSET.1,
            ),
        );
    }
}

fn add_station(
    project: &mut Project,
    ctx: &ApplyCtx,
    name: &str,
    passing_loop: bool,
    platforms: &[String],
    placement: &Placement,
) -> Result<OpOutcome, OpError> {
    check_name(name)?;
    check_position(placement.position)?;
    let (node, added) = add_or_get_station(&mut project.graph, name);
    if placement.connect_to == Some(node) && placement.split_edge.is_none() {
        return Err(OpError::InvalidArgument(format!(
            "{name} cannot be connected to itself"
        )));
    }
    set_station_details(&mut project.graph, node, passing_loop, platforms);
    let station_id = ctx.generations.node_id(node);
    let created = if added { vec![station_id] } else { Vec::new() };
    let mut touched = vec![station_id];

    if let Some(edge) = placement.split_edge {
        let graph = &mut project.graph;
        if let Some((from, to)) = graph.get_track_endpoints(edge) {
            let from_pos = graph.get_station_position(from).unwrap_or((0.0, 0.0));
            let to_pos = graph.get_station_position(to).unwrap_or((0.0, 0.0));
            let midpoint = ((from_pos.0 + to_pos.0) / 2.0, (from_pos.1 + to_pos.1) / 2.0);
            graph.set_station_position(node, midpoint);
        }
        let (first, second) = split_edge_with_node(project, edge, node, STATION_SPLIT_AT, false);
        touched.extend([
            ctx.generations.edge_id(first),
            ctx.generations.edge_id(second),
        ]);
        return Ok(OpOutcome {
            created,
            ..graph_and_lines_changed(touched)
        });
    }

    let graph = &mut project.graph;
    match (placement.position, placement.connect_to) {
        (Some(position), _) => graph.set_station_position(node, position),
        (None, Some(anchor)) => place_next_to(graph, node, anchor),
        (None, None) => {}
    }
    if let Some(anchor) = placement.connect_to {
        let edge = graph.add_track(anchor, node, single_track(), None);
        touched.push(ctx.generations.edge_id(edge));
    }
    Ok(OpOutcome {
        created,
        ..graph_changed(touched)
    })
}

fn add_stations_batch(
    project: &mut Project,
    ctx: &ApplyCtx,
    stations: &[BatchStation],
    platforms: &[String],
    tracks: &[Track],
    connect_to: Option<NodeIndex>,
    position: Option<(f64, f64)>,
) -> Result<OpOutcome, OpError> {
    if stations.is_empty() {
        return Err(OpError::InvalidArgument("stations is empty".to_string()));
    }
    if tracks.is_empty() {
        return Err(OpError::InvalidArgument("tracks is empty".to_string()));
    }
    check_position(position)?;
    for station in stations {
        check_name(&station.name)?;
        check_distance(station.distance)?;
    }

    let graph = &mut project.graph;
    let mut touched = Vec::new();
    let mut created = Vec::new();
    let mut previous = connect_to;
    for (row, station) in stations.iter().enumerate() {
        let (node, added) = add_or_get_station(graph, &station.name);
        if added {
            created.push(ctx.generations.node_id(node));
        }
        set_station_details(graph, node, station.passing_loop, platforms);
        match (position, previous) {
            (Some(first), _) if row == 0 => graph.set_station_position(node, first),
            (_, Some(anchor)) => place_next_to(graph, node, anchor),
            (_, None) => graph.set_station_position(node, (0.0, 0.0)),
        }
        touched.push(ctx.generations.node_id(node));
        if let Some(anchor) = previous {
            let edge = graph.add_track(anchor, node, tracks.to_vec(), station.distance);
            touched.push(ctx.generations.edge_id(edge));
        }
        previous = Some(node);
    }
    Ok(OpOutcome {
        created,
        ..graph_changed(touched)
    })
}

fn add_track(
    project: &mut Project,
    ctx: &ApplyCtx,
    (a, b): (&ObjectId, &ObjectId),
    tracks: usize,
    distance: Option<f64>,
) -> Result<OpOutcome, OpError> {
    let from = ctx.resolve_node(project, a)?;
    let to = ctx.resolve_node(project, b)?;
    if from == to {
        return Err(OpError::InvalidArgument(format!(
            "{a} cannot be joined to itself"
        )));
    }
    if tracks == 0 {
        return Err(OpError::InvalidArgument(
            "tracks must be at least 1".to_string(),
        ));
    }
    check_distance(distance)?;
    let handedness = project.settings.track_handedness;
    let edge = project.graph.add_track(
        from,
        to,
        create_tracks_with_count(tracks, handedness),
        distance,
    );
    let id = ctx.generations.edge_id(edge);
    Ok(OpOutcome {
        created: vec![id],
        ..graph_changed(vec![id])
    })
}

/// Split `edge` into two edges through `node`, the first from the old source
/// to `node` with fraction `at` of the distance and the second from `node` to
/// the old target with the rest; each keeps the track bearing at its old
/// end. Junctions get rules allowing through traffic, and every line that
/// used `edge` runs over both new edges.
pub(crate) fn split_edge_with_node(
    project: &mut Project,
    edge: EdgeIndex,
    node: NodeIndex,
    at: f64,
    allow_through_traffic: bool,
) -> (EdgeIndex, EdgeIndex) {
    let graph = &mut project.graph;
    let Some((from, to)) = graph.graph.edge_endpoints(edge) else {
        return (edge, edge);
    };
    let Some(segment) = graph.graph.edge_weight(edge) else {
        return (edge, edge);
    };
    let tracks = segment.tracks.clone();
    let distance = segment.distance;
    let bearings = (segment.source_bearing_deg, segment.target_bearing_deg);
    let split_km = distance.map(|km| km * at);
    let (blocks_before, mut blocks_after): (Vec<BlockBoundary>, Vec<BlockBoundary>) = segment
        .blocks
        .iter()
        .cloned()
        .partition(|block| split_km.is_none_or(|km| block.at_km < km));
    for block in &mut blocks_after {
        block.at_km -= split_km.unwrap_or(0.0);
    }
    let track_count = tracks.len();
    let platform_count = graph
        .graph
        .node_weight(node)
        .and_then(|node| node.as_station())
        .map_or(1, |station| station.platforms.len());

    graph.graph.remove_edge(edge);
    let first = graph.add_track(from, node, tracks.clone(), split_km);
    let second = graph.add_track(node, to, tracks, distance.map(|km| km * (1.0 - at)));
    for (half, blocks) in [(first, blocks_before), (second, blocks_after)] {
        if let Some(segment) = graph.graph.edge_weight_mut(half) {
            segment.blocks = blocks;
        }
    }
    if let Some(segment) = graph.graph.edge_weight_mut(first) {
        segment.source_bearing_deg = bearings.0;
    }
    if let Some(segment) = graph.graph.edge_weight_mut(second) {
        segment.target_bearing_deg = bearings.1;
    }

    if allow_through_traffic {
        if let Some(junction) = graph.get_junction_mut(node) {
            junction.set_routing_rule(first, second, true);
            junction.set_routing_rule(second, first, true);
        }
    }

    let split = EdgeSplit {
        old_edge: edge.index(),
        first: first.index(),
        second: second.index(),
        fraction: at,
        track_count,
        platform_count,
        handedness: project.settings.track_handedness,
    };
    for line in &mut project.lines {
        line.replace_split_edge(&split, &project.graph);
    }
    (first, second)
}

fn insert_junction(
    project: &mut Project,
    ctx: &ApplyCtx,
    edge_id: &ObjectId,
    at: f64,
    connect_to: Option<&ObjectId>,
) -> Result<OpOutcome, OpError> {
    let edge = ctx.resolve_edge(project, edge_id)?;
    if !(at > 0.0 && at < 1.0) {
        return Err(OpError::InvalidArgument(format!(
            "at must be between 0 and 1, got {at}"
        )));
    }
    let connect_to = resolve_optional_node(project, ctx, connect_to)?;
    let graph = &mut project.graph;
    let position = graph.graph.edge_endpoints(edge).and_then(|(from, to)| {
        let (fx, fy) = graph.graph.node_weight(from)?.position()?;
        let (tx, ty) = graph.graph.node_weight(to)?.position()?;
        Some((fx + (tx - fx) * at, fy + (ty - fy) * at))
    });
    let junction = graph.add_junction(Junction {
        name: None,
        position,
        routing_rules: vec![],
        label_position: None,
        external_id: None,
        grade_separated: false,
    });
    let (first, second) = split_edge_with_node(project, edge, junction, at, true);
    let junction_id = ctx.generations.node_id(junction);
    let mut touched = vec![
        junction_id,
        ctx.generations.edge_id(first),
        ctx.generations.edge_id(second),
    ];
    if let Some(anchor) = connect_to {
        let edge = project
            .graph
            .add_track(anchor, junction, single_track(), None);
        touched.push(ctx.generations.edge_id(edge));
    }
    Ok(OpOutcome {
        created: vec![junction_id],
        ..graph_and_lines_changed(touched)
    })
}

fn edit_station(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
    field: &StationField,
) -> Result<OpOutcome, OpError> {
    let node = resolve_station(project, ctx, id)?;
    let graph = &mut project.graph;
    let mut outcome = graph_changed(vec![*id]);
    match field {
        StationField::Name(name) => {
            check_name(name)?;
            if graph
                .get_station_index(name)
                .is_some_and(|other| other != node)
            {
                return Err(OpError::InvalidArgument(format!(
                    "a station named {name} already exists"
                )));
            }
            rename_station(graph, node, name);
            outcome.renamed.push((node, name.clone()));
        }
        StationField::PassingLoop(passing_loop) => {
            if let Some(station) = graph.graph[node].as_station_mut() {
                station.passing_loop = *passing_loop;
            }
        }
        StationField::Platforms(names) => {
            check_platform_count(names.len())?;
            if let Some(station) = graph.graph[node].as_station_mut() {
                station.platforms = platforms_keeping_details(&station.platforms, names);
            }
        }
        StationField::PlatformDetails(platforms) => {
            check_platform_count(platforms.len())?;
            if let Some(station) = graph.graph[node].as_station_mut() {
                station.platforms.clone_from(platforms);
            }
        }
    }
    Ok(outcome)
}

fn check_platform_count(count: usize) -> Result<(), OpError> {
    if count == 0 {
        return Err(OpError::InvalidArgument(
            "a station needs at least one platform".to_string(),
        ));
    }
    Ok(())
}

/// Rename a station and keep the name index pointing at it.
fn rename_station(graph: &mut RailwayGraph, node: NodeIndex, name: &str) {
    let Some(station) = graph.graph[node].as_station_mut() else {
        return;
    };
    let old_name = std::mem::replace(&mut station.name, name.to_string());
    graph.station_name_to_index.remove(&old_name);
    graph.station_name_to_index.insert(name.to_string(), node);
}

fn set_track_default_platform(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
    end: EdgeEnd,
    platform: Option<usize>,
) -> Result<OpOutcome, OpError> {
    let edge = ctx.resolve_edge(project, id)?;
    let graph = &mut project.graph;
    let Some((source, target)) = graph.graph.edge_endpoints(edge) else {
        return Err(OpError::NotFound(id.to_string()));
    };
    let node = match end {
        EdgeEnd::Source => source,
        EdgeEnd::Target => target,
    };
    let platform_count = graph.graph[node]
        .as_station()
        .map(|station| station.platforms.len());
    if let (Some(index), Some(count)) = (platform, platform_count) {
        if index >= count {
            return Err(OpError::InvalidArgument(format!(
                "platform {index} is out of range: the station has {count} platforms"
            )));
        }
    }
    let segment = &mut graph.graph[edge];
    match end {
        EdgeEnd::Source => segment.default_platform_source = platform,
        EdgeEnd::Target => segment.default_platform_target = platform,
    }
    Ok(graph_changed(vec![*id]))
}

/// Delete a node with a bypass where it has one track in and one out, and
/// move line routes onto the bypass. Returns the node's slot and the slots
/// of the edges removed with it.
fn delete_node(project: &mut Project, node: NodeIndex) -> RemovedSlots {
    let (removed_edges, bypass) = project.graph.delete_station(node);
    for line in &mut project.lines {
        line.update_route_after_deletion(&removed_edges, &bypass);
    }
    RemovedSlots {
        nodes: vec![node.index()],
        edges: removed_edges,
    }
}

fn delete_junction(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
) -> Result<OpOutcome, OpError> {
    let node = resolve_junction(project, ctx, id)?;
    let (removed_edges, bypass) = project.graph.delete_junction(node);
    for line in &mut project.lines {
        line.update_route_after_deletion(&removed_edges, &bypass);
    }
    Ok(OpOutcome {
        removed: RemovedSlots {
            nodes: vec![node.index()],
            edges: removed_edges,
        },
        ..graph_and_lines_changed(vec![*id])
    })
}

fn delete_nodes(
    project: &mut Project,
    ctx: &ApplyCtx,
    ids: &[ObjectId],
) -> Result<OpOutcome, OpError> {
    let nodes = resolve_nodes(project, ctx, ids)?;
    let mut removed = RemovedSlots::default();
    for node in nodes {
        if project.graph.graph.contains_node(node) {
            removed.extend(delete_node(project, node));
        }
    }
    Ok(OpOutcome {
        removed,
        ..graph_and_lines_changed(ids.to_vec())
    })
}

/// Give an edge new tracks and fix line track indices that no longer fit.
fn set_edge_tracks(project: &mut Project, edge: EdgeIndex, tracks: Vec<Track>) {
    let count = tracks.len();
    project.graph.graph[edge].tracks = tracks;
    for line in &mut project.lines {
        line.fix_track_indices_after_change(edge.index(), count, &project.graph);
    }
}

fn edit_track(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
    tracks: Option<&[Track]>,
    distance: Option<DistanceChange>,
) -> Result<OpOutcome, OpError> {
    let edge = ctx.resolve_edge(project, id)?;
    if tracks.is_some_and(<[Track]>::is_empty) {
        return Err(OpError::InvalidArgument(
            "an edge needs at least one track".to_string(),
        ));
    }
    if let Some(distance) = distance.map(DistanceChange::km) {
        check_distance(distance)?;
        project.graph.graph[edge].distance = distance;
    }
    let Some(tracks) = tracks else {
        return Ok(graph_changed(vec![*id]));
    };
    set_edge_tracks(project, edge, tracks.to_vec());
    Ok(graph_and_lines_changed(vec![*id]))
}

fn delete_track(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
) -> Result<OpOutcome, OpError> {
    let edge = ctx.resolve_edge(project, id)?;
    let edge_index = edge.index();
    if let Some((from, to)) = project.graph.get_track_endpoints(edge) {
        for line in &mut project.lines {
            line.reroute_deleted_edge(edge_index, from, to, &project.graph);
        }
    }
    project.graph.graph.remove_edge(edge);
    for line in &mut project.lines {
        line.forward_route
            .retain(|segment| segment.edge_index != edge_index);
        line.return_route
            .retain(|segment| segment.edge_index != edge_index);
    }
    Ok(OpOutcome {
        removed: RemovedSlots {
            nodes: Vec::new(),
            edges: vec![edge_index],
        },
        ..graph_and_lines_changed(vec![*id])
    })
}

fn edit_junction(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
    name: Option<&str>,
    routing_rules: Option<&[RoutingRuleSpec]>,
) -> Result<OpOutcome, OpError> {
    let node = resolve_junction(project, ctx, id)?;
    let rules = routing_rules
        .map(|specs| {
            specs
                .iter()
                .map(|spec| {
                    Ok((
                        ctx.resolve_edge(project, &spec.from_edge)?,
                        ctx.resolve_edge(project, &spec.to_edge)?,
                        spec.allowed,
                    ))
                })
                .collect::<Result<Vec<_>, OpError>>()
        })
        .transpose()?;
    let Some(junction) = project.graph.get_junction_mut(node) else {
        return Err(OpError::NotFound(id.to_string()));
    };
    if let Some(name) = name {
        junction.name = (!name.is_empty()).then(|| name.to_string());
    }
    if let Some(rules) = rules {
        junction.routing_rules.clear();
        for (from, to, allowed) in rules {
            junction.set_routing_rule(from, to, allowed);
        }
    }
    Ok(graph_changed(vec![*id]))
}

fn add_numbered_platform(platforms: &mut Vec<Platform>) {
    let name = (platforms.len() + 1).to_string();
    platforms.push(Platform {
        name,
        length_m: None,
        arrive_from: Vec::new(),
    });
}

fn remove_last_platform(platforms: &mut Vec<Platform>) {
    if platforms.len() > 1 {
        platforms.pop();
    }
}

/// Change the platforms of each station among `ids`; junctions are skipped.
fn change_platforms(
    project: &mut Project,
    ctx: &ApplyCtx,
    ids: &[ObjectId],
    change: fn(&mut Vec<Platform>),
) -> Result<OpOutcome, OpError> {
    let nodes = resolve_nodes(project, ctx, ids)?;
    for node in nodes {
        if let Some(station) = project.graph.graph[node].as_station_mut() {
            change(&mut station.platforms);
        }
    }
    Ok(graph_changed(ids.to_vec()))
}

/// Add `delta` tracks to every edge, in either direction, between two of
/// `ids`. An edge keeps at least one track.
fn change_tracks_between(
    project: &mut Project,
    ctx: &ApplyCtx,
    ids: &[ObjectId],
    delta: isize,
) -> Result<OpOutcome, OpError> {
    let nodes = resolve_nodes(project, ctx, ids)?;
    if nodes.len() < 2 {
        return Err(OpError::InvalidArgument(
            "nodes needs at least two nodes".to_string(),
        ));
    }
    let handedness = project.settings.track_handedness;
    let mut touched = Vec::new();
    for (i, &a) in nodes.iter().enumerate() {
        for &b in &nodes[i + 1..] {
            for (from, to) in [(a, b), (b, a)] {
                let Some(edge) = project.graph.graph.find_edge(from, to) else {
                    continue;
                };
                let count = project.graph.graph[edge].tracks.len();
                let new_count = count.saturating_add_signed(delta);
                if new_count == 0 || new_count == count {
                    continue;
                }
                set_edge_tracks(
                    project,
                    edge,
                    create_tracks_with_count(new_count, handedness),
                );
                touched.push(ctx.generations.edge_id(edge));
            }
        }
    }
    Ok(graph_and_lines_changed(touched))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Line, Node};
    use crate::ops::line::tests::{fixture, node};
    use crate::ops::IdGenerations;

    /// Build the op before borrowing the project mutably, so ops can name
    /// nodes read from it.
    macro_rules! run {
        ($project:expr, $op:expr $(,)?) => {{
            let op = $op;
            run_op($project, op)
        }};
    }

    fn run_op(project: &mut Project, op: &InfraOp) -> Result<OpOutcome, OpError> {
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

    fn edge_between(project: &Project, a: &str, b: &str) -> EdgeIndex {
        let a = project.graph.get_station_index(a).expect("a");
        let b = project.graph.get_station_index(b).expect("b");
        project
            .graph
            .graph
            .find_edge(a, b)
            .or_else(|| project.graph.graph.find_edge(b, a))
            .expect("edge")
    }

    fn edge_id(project: &Project, a: &str, b: &str) -> ObjectId {
        IdGenerations::default().edge_id(edge_between(project, a, b))
    }

    fn station<'a>(project: &'a Project, name: &str) -> &'a crate::models::StationNode {
        let index = project.graph.get_station_index(name).expect("station");
        project.graph.graph[index]
            .as_station()
            .expect("is a station")
    }

    fn r10(project: &Project) -> &Line {
        &project.lines[0]
    }

    fn route_edges(line: &Line) -> Vec<usize> {
        line.forward_route.iter().map(|s| s.edge_index).collect()
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// Voss with three platforms of known length, the second reached from
    /// Bergen only.
    fn voss_with_platform_details(project: &mut Project) -> Vec<Platform> {
        let voss = project.graph.get_station_index("Voss").expect("voss");
        let platforms: Vec<Platform> = [(250.0, false), (310.0, true), (180.0, false)]
            .into_iter()
            .enumerate()
            .map(|(i, (length_m, from_bergen))| Platform {
                name: (i + 1).to_string(),
                length_m: Some(length_m),
                arrive_from: if from_bergen {
                    vec!["0x1a2b".to_string()]
                } else {
                    Vec::new()
                },
            })
            .collect();
        if let Some(station) = project.graph.graph[voss].as_station_mut() {
            station.platforms.clone_from(&platforms);
        }
        platforms
    }

    #[test]
    fn editing_platforms_keeps_the_details_of_the_platforms_kept() {
        let mut project = fixture();
        let platforms = voss_with_platform_details(&mut project);
        // By name: platforms 1 and 3 stay, 2 goes, 4 is new.
        run!(
            &mut project,
            &InfraOp::EditStation {
                node: node(&project, "Voss"),
                field: StationField::Platforms(names(&["1", "3", "4"])),
            },
        )
        .expect("platforms edited");
        let kept = &station(&project, "Voss").platforms;
        assert_eq!(kept[0], platforms[0]);
        assert_eq!(kept[1], platforms[2]);
        assert_eq!((kept[2].name.as_str(), kept[2].length_m), ("4", None));

        // As the station editor sends them: removing the middle platform
        // renumbers the third, which keeps its own length.
        let mut project = fixture();
        let platforms = voss_with_platform_details(&mut project);
        let edited = vec![
            platforms[0].clone(),
            Platform {
                name: "2".to_string(),
                ..platforms[2].clone()
            },
        ];
        run!(
            &mut project,
            &InfraOp::EditStation {
                node: node(&project, "Voss"),
                field: StationField::PlatformDetails(edited.clone()),
            },
        )
        .expect("platforms edited");
        assert_eq!(station(&project, "Voss").platforms, edited);
        assert!(run!(
            &mut project,
            &InfraOp::EditStation {
                node: node(&project, "Voss"),
                field: StationField::PlatformDetails(Vec::new()),
            },
        )
        .is_err());
    }

    #[test]
    fn add_station_next_to_connect_to_with_a_track() {
        let mut project = fixture();
        let voss = project.graph.get_station_index("Voss").expect("voss");
        project.graph.set_station_position(voss, (300.0, 90.0));
        let outcome = run!(
            &mut project,
            &InfraOp::AddStation {
                name: "Dale".to_string(),
                passing_loop: true,
                platforms: names(&["1", "2", "3"]),
                position: None,
                connect_to: Some(node(&project, "Voss")),
                split_edge: None,
            },
        )
        .expect("add");
        let dale = project.graph.get_station_index("Dale").expect("dale");
        assert_eq!(project.graph.graph[dale].position(), Some((380.0, 130.0)));
        assert!(station(&project, "Dale").passing_loop);
        assert_eq!(station(&project, "Dale").platforms.len(), 3);
        assert!(project.graph.graph.find_edge(voss, dale).is_some());
        assert_eq!(outcome.changed, FieldSet::GRAPH);
        assert_eq!(outcome.touched.len(), 2);
    }

    #[test]
    fn add_station_at_a_position_keeps_default_platforms() {
        let mut project = fixture();
        run!(
            &mut project,
            &InfraOp::AddStation {
                name: "Dale".to_string(),
                passing_loop: false,
                platforms: Vec::new(),
                position: Some((60.0, 30.0)),
                connect_to: None,
                split_edge: None,
            },
        )
        .expect("add");
        let dale = project.graph.get_station_index("Dale").expect("dale");
        assert_eq!(project.graph.graph[dale].position(), Some((60.0, 30.0)));
        assert_eq!(station(&project, "Dale").platforms.len(), 2);
        assert_eq!(project.graph.graph.edges(dale).count(), 0);
    }

    #[test]
    fn add_station_on_an_edge_splits_it_and_reroutes_lines() {
        let mut project = fixture();
        let bergen = project.graph.get_station_index("Bergen").expect("bergen");
        let arna = project.graph.get_station_index("Arna").expect("arna");
        project.graph.set_station_position(bergen, (0.0, 0.0));
        project.graph.set_station_position(arna, (120.0, 60.0));
        let split = edge_id(&project, "Bergen", "Arna");
        run!(
            &mut project,
            &InfraOp::AddStation {
                name: "Fløen".to_string(),
                passing_loop: false,
                platforms: names(&["1"]),
                position: Some((999.0, 999.0)),
                connect_to: Some(node(&project, "Voss")),
                split_edge: Some(split),
            },
        )
        .expect("add");
        let floen = project.graph.get_station_index("Fløen").expect("fløen");
        assert_eq!(project.graph.graph[floen].position(), Some((60.0, 30.0)));
        let first = edge_between(&project, "Bergen", "Fløen");
        let second = edge_between(&project, "Fløen", "Arna");
        assert_eq!(project.graph.graph[first].distance, Some(4.0));
        assert_eq!(project.graph.graph[second].distance, Some(4.0));
        let edges = route_edges(r10(&project));
        assert_eq!(&edges[..2], &[first.index(), second.index()]);
        // connect_to is ignored on a split, and a station gets no routing rules.
        let voss = project.graph.get_station_index("Voss").expect("voss");
        assert!(project.graph.graph.find_edge(voss, floen).is_none());
    }

    #[test]
    fn add_station_rejects_empty_names_and_self_connections() {
        let mut project = fixture();
        let add = |name: &str, connect_to| InfraOp::AddStation {
            name: name.to_string(),
            passing_loop: false,
            platforms: Vec::new(),
            position: None,
            connect_to,
            split_edge: None,
        };
        assert!(matches!(
            run!(&mut project, &add("", None)),
            Err(OpError::InvalidArgument(_))
        ));
        let voss = node(&project, "Voss");
        assert!(matches!(
            run!(&mut project, &add("Voss", Some(voss))),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn batch_adds_a_chain_from_connect_to() {
        let mut project = fixture();
        let myrdal = project.graph.get_station_index("Myrdal").expect("myrdal");
        project.graph.set_station_position(myrdal, (0.0, 0.0));
        let double = vec![
            Track {
                direction: TrackDirection::Forward,
            },
            Track {
                direction: TrackDirection::Backward,
            },
        ];
        let outcome = run!(
            &mut project,
            &InfraOp::AddStationsBatch {
                stations: vec![
                    BatchStation {
                        name: "Vatnahalsen".to_string(),
                        distance: Some(2.5),
                        passing_loop: false,
                    },
                    BatchStation {
                        name: "Reinunga".to_string(),
                        distance: Some(3.0),
                        passing_loop: true,
                    },
                ],
                platforms: names(&["1"]),
                tracks: double,
                connect_to: Some(node(&project, "Myrdal")),
                position: Some((600.0, 300.0)),
            },
        )
        .expect("batch");
        let first = project
            .graph
            .get_station_index("Vatnahalsen")
            .expect("first");
        let second = project.graph.get_station_index("Reinunga").expect("second");
        assert_eq!(project.graph.graph[first].position(), Some((600.0, 300.0)));
        assert_eq!(project.graph.graph[second].position(), Some((680.0, 340.0)));
        let to_first = project.graph.graph.find_edge(myrdal, first).expect("edge");
        assert_eq!(project.graph.graph[to_first].tracks.len(), 2);
        assert_eq!(project.graph.graph[to_first].distance, Some(2.5));
        assert!(station(&project, "Reinunga").passing_loop);
        let touched_nodes: Vec<&ObjectId> = outcome
            .touched
            .iter()
            .filter(|id| matches!(id, ObjectId::Node(..)))
            .collect();
        assert_eq!(touched_nodes.len(), 2);
    }

    #[test]
    fn add_track_joins_two_nodes_with_handed_tracks() {
        let mut project = fixture();
        let outcome = run!(
            &mut project,
            &InfraOp::AddTrack {
                a: node(&project, "Bergen"),
                b: node(&project, "Myrdal"),
                tracks: 2,
                distance: Some(100.0),
            },
        )
        .expect("add track");
        let edge = edge_between(&project, "Bergen", "Myrdal");
        assert_eq!(project.graph.graph[edge].tracks.len(), 2);
        assert_eq!(outcome.created.len(), 1);
        let same = node(&project, "Bergen");
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::AddTrack {
                    a: same,
                    b: same,
                    tracks: 1,
                    distance: None
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn insert_junction_splits_with_through_rules_and_connects() {
        let mut project = fixture();
        let arna = project.graph.get_station_index("Arna").expect("arna");
        let voss = project.graph.get_station_index("Voss").expect("voss");
        project.graph.set_station_position(arna, (0.0, 0.0));
        project.graph.set_station_position(voss, (100.0, 0.0));
        let outcome = run!(
            &mut project,
            &InfraOp::InsertJunctionOnEdge {
                edge: edge_id(&project, "Arna", "Voss"),
                at: 0.25,
                connect_to: Some(node(&project, "Myrdal")),
            },
        )
        .expect("insert");
        let ObjectId::Node(index, _) = outcome.created[0] else {
            panic!("junction id");
        };
        let junction_index = NodeIndex::new(index as usize);
        let junction = project
            .graph
            .get_junction(junction_index)
            .expect("junction");
        assert_eq!(junction.position, Some((25.0, 0.0)));
        assert_eq!(junction.routing_rules.len(), 2);
        let first = project
            .graph
            .graph
            .find_edge(arna, junction_index)
            .expect("first");
        assert_eq!(project.graph.graph[first].distance, Some(15.0));
        assert_eq!(project.graph.graph[first].tracks.len(), 2);
        let myrdal = project.graph.get_station_index("Myrdal").expect("myrdal");
        assert!(project
            .graph
            .graph
            .find_edge(myrdal, junction_index)
            .is_some());
        assert_eq!(route_edges(r10(&project)).len(), 3);
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::InsertJunctionOnEdge {
                    edge: edge_id(&project, "Bergen", "Arna"),
                    at: 1.0,
                    connect_to: None
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn insert_junction_keeps_the_track_bearings_at_the_old_ends() {
        let mut project = fixture();
        let arna_voss = edge_between(&project, "Arna", "Voss");
        let (arna, voss) = project.graph.graph.edge_endpoints(arna_voss).expect("ends");
        let segment = &mut project.graph.graph[arna_voss];
        segment.source_bearing_deg = Some(80.0);
        segment.target_bearing_deg = Some(290.0);
        let outcome = run!(
            &mut project,
            &InfraOp::InsertJunctionOnEdge {
                edge: edge_id(&project, "Arna", "Voss"),
                at: 0.5,
                connect_to: None,
            },
        )
        .expect("insert");
        let ObjectId::Node(index, _) = outcome.created[0] else {
            panic!("junction id");
        };
        let junction = NodeIndex::new(index as usize);
        let graph = &project.graph.graph;
        let near = &graph[graph.find_edge(arna, junction).expect("first half")];
        let far = &graph[graph.find_edge(junction, voss).expect("second half")];
        assert_eq!((near.source_bearing_deg, near.target_bearing_deg), (Some(80.0), None));
        assert_eq!((far.source_bearing_deg, far.target_bearing_deg), (None, Some(290.0)));
    }

    #[test]
    fn insert_junction_splits_run_times_by_its_fraction_both_ways() {
        let mut project = fixture();
        let (arna, voss) = (
            project.graph.get_station_index("Arna").expect("arna"),
            project.graph.get_station_index("Voss").expect("voss"),
        );
        let arna_voss = edge_between(&project, "Arna", "Voss").index();
        let line = &mut project.lines[0];
        line.sync_routes = false;
        line.return_route.clear();
        assert!(line.create_route_between_stations(
            voss,
            project.graph.get_station_index("Bergen").expect("bergen"),
            &project.graph,
            crate::models::RouteDirection::Return,
            project.settings.track_handedness,
        ));
        let run_time = chrono::Duration::minutes(40);
        for segment in line.forward_route.iter_mut().chain(&mut line.return_route) {
            if segment.edge_index == arna_voss {
                segment.duration = Some(run_time);
            }
        }
        let outcome = run!(
            &mut project,
            &InfraOp::InsertJunctionOnEdge {
                edge: edge_id(&project, "Arna", "Voss"),
                at: 0.25,
                connect_to: None,
            },
        )
        .expect("insert");
        let ObjectId::Node(index, _) = outcome.created[0] else {
            panic!("junction id");
        };
        let junction = NodeIndex::new(index as usize);
        let graph = &project.graph.graph;
        let near = graph.find_edge(arna, junction).expect("Arna half").index();
        let far = graph.find_edge(junction, voss).expect("Voss half").index();
        let duration = |route: &[crate::models::RouteSegment], edge: usize| {
            route
                .iter()
                .find(|segment| segment.edge_index == edge)
                .and_then(|segment| segment.duration)
        };
        let line = r10(&project);
        for route in [&line.forward_route, &line.return_route] {
            assert_eq!(duration(route, near), Some(chrono::Duration::minutes(10)));
            assert_eq!(duration(route, far), Some(chrono::Duration::minutes(30)));
        }
    }

    #[test]
    fn edit_station_renames_and_keeps_the_name_index() {
        let mut project = fixture();
        let arna = project.graph.get_station_index("Arna").expect("arna");
        let outcome = run!(
            &mut project,
            &InfraOp::EditStation {
                node: node(&project, "Arna"),
                field: StationField::Name("Arna stasjon".to_string()),
            },
        )
        .expect("rename");
        assert_eq!(project.graph.get_station_index("Arna stasjon"), Some(arna));
        assert_eq!(project.graph.get_station_index("Arna"), None);
        assert_eq!(outcome.renamed, vec![(arna, "Arna stasjon".to_string())]);
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::EditStation {
                    node: node(&project, "Arna stasjon"),
                    field: StationField::Name("Voss".to_string()),
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn edit_station_sets_loop_and_platforms() {
        let mut project = fixture();
        let id = node(&project, "Voss");
        run!(
            &mut project,
            &InfraOp::EditStation {
                node: id,
                field: StationField::PassingLoop(true),
            },
        )
        .expect("loop");
        run!(
            &mut project,
            &InfraOp::EditStation {
                node: id,
                field: StationField::Platforms(names(&["A", "B", "C"])),
            },
        )
        .expect("platforms");
        let voss = station(&project, "Voss");
        assert!(voss.passing_loop);
        assert_eq!(voss.platforms.len(), 3);
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::EditStation {
                    node: id,
                    field: StationField::Platforms(Vec::new()),
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn set_track_default_platform_sets_and_clears_one_end() {
        let mut project = fixture();
        let edge = edge_id(&project, "Arna", "Voss");
        let index = edge_between(&project, "Arna", "Voss");
        let set = |platform| InfraOp::SetTrackDefaultPlatform {
            edge,
            end: EdgeEnd::Target,
            platform,
        };
        run!(&mut project, &set(Some(1))).expect("set");
        assert_eq!(project.graph.graph[index].default_platform_target, Some(1));
        assert_eq!(project.graph.graph[index].default_platform_source, None);
        run!(&mut project, &set(None)).expect("clear");
        assert_eq!(project.graph.graph[index].default_platform_target, None);
        assert!(matches!(
            run!(&mut project, &set(Some(9))),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn delete_station_bypasses_and_reroutes_lines() {
        let mut project = fixture();
        let outcome = run!(
            &mut project,
            &InfraOp::DeleteStation {
                node: node(&project, "Arna"),
            },
        )
        .expect("delete");
        assert_eq!(project.graph.get_station_index("Arna"), None);
        let bypass = edge_between(&project, "Bergen", "Voss");
        assert_eq!(project.graph.graph[bypass].distance, Some(68.0));
        assert_eq!(route_edges(r10(&project)), vec![bypass.index()]);
        assert_eq!(outcome.changed, FieldSet::GRAPH | FieldSet::LINES);
    }

    #[test]
    fn delete_station_rejects_junctions_and_stale_ids() {
        let mut project = fixture();
        let junction = project.graph.add_junction(Junction {
            name: None,
            position: None,
            routing_rules: vec![],
            label_position: None,
            external_id: None,
            grade_separated: false,
        });
        let junction_id = IdGenerations::default().node_id(junction);
        assert!(matches!(
            run!(&mut project, &InfraOp::DeleteStation { node: junction_id }),
            Err(OpError::InvalidArgument(_))
        ));
        let ObjectId::Node(index, generation) = node(&project, "Arna") else {
            panic!("node id");
        };
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::DeleteStation {
                    node: ObjectId::Node(index, generation + 1)
                }
            ),
            Err(OpError::StaleId(_))
        ));
    }

    #[test]
    fn edit_track_sets_tracks_and_distance_and_fixes_lines() {
        let mut project = fixture();
        let id = edge_id(&project, "Arna", "Voss");
        let index = edge_between(&project, "Arna", "Voss");
        project.lines[0].forward_route[1].track_index = 1;
        run!(
            &mut project,
            &InfraOp::EditTrack {
                edge: id,
                tracks: Some(single_track()),
                distance: None,
            },
        )
        .expect("tracks");
        assert_eq!(project.graph.graph[index].tracks.len(), 1);
        assert_eq!(project.graph.graph[index].distance, Some(60.0));
        assert_eq!(project.lines[0].forward_route[1].track_index, 0);
        run!(
            &mut project,
            &InfraOp::EditTrack {
                edge: id,
                tracks: None,
                distance: Some(DistanceChange::Clear),
            },
        )
        .expect("clear distance");
        assert_eq!(project.graph.graph[index].distance, None);
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::EditTrack {
                    edge: id,
                    tracks: Some(Vec::new()),
                    distance: None
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn edit_track_distance_serializes_as_km_or_clear() {
        let set: InfraOp = serde_json::from_value(serde_json::json!(
            {"op": "EditTrack", "edge": "edge:1@0", "distance": {"km": 4.5}}
        ))
        .expect("set");
        let clear: InfraOp = serde_json::from_value(serde_json::json!(
            {"op": "EditTrack", "edge": "edge:1@0", "distance": "clear"}
        ))
        .expect("clear");
        let keep: InfraOp =
            serde_json::from_value(serde_json::json!({"op": "EditTrack", "edge": "edge:1@0"}))
                .expect("keep");
        let distance = |op: &InfraOp| match op {
            InfraOp::EditTrack { distance, .. } => *distance,
            _ => panic!("EditTrack"),
        };
        assert_eq!(distance(&set), Some(DistanceChange::Km(4.5)));
        assert_eq!(distance(&clear), Some(DistanceChange::Clear));
        assert_eq!(distance(&keep), None);
    }

    #[test]
    fn delete_track_reroutes_or_drops_segments() {
        let mut project = fixture();
        run!(
            &mut project,
            &InfraOp::DeleteTrack {
                edge: edge_id(&project, "Arna", "Voss"),
            },
        )
        .expect("delete");
        let arna = project.graph.get_station_index("Arna").expect("arna");
        let voss = project.graph.get_station_index("Voss").expect("voss");
        assert!(project.graph.graph.find_edge(arna, voss).is_none());
        assert_eq!(r10(&project).forward_route.len(), 1);
    }

    #[test]
    fn edit_junction_renames_and_replaces_rules() {
        let mut project = fixture();
        let created = run!(
            &mut project,
            &InfraOp::InsertJunctionOnEdge {
                edge: edge_id(&project, "Arna", "Voss"),
                at: 0.5,
                connect_to: None,
            },
        )
        .expect("insert")
        .created[0];
        let ObjectId::Node(index, _) = created else {
            panic!("junction id");
        };
        let junction = NodeIndex::new(index as usize);
        let edges: Vec<ObjectId> = project
            .graph
            .get_station_edges(junction)
            .into_iter()
            .map(|e| IdGenerations::default().edge_id(EdgeIndex::new(e)))
            .collect();
        run!(
            &mut project,
            &InfraOp::EditJunction {
                node: created,
                name: Some("Voss vest".to_string()),
                routing_rules: Some(vec![RoutingRuleSpec {
                    from_edge: edges[0],
                    to_edge: edges[1],
                    allowed: false,
                }]),
            },
        )
        .expect("edit");
        let edited = project.graph.get_junction(junction).expect("junction");
        assert_eq!(edited.name.as_deref(), Some("Voss vest"));
        assert_eq!(edited.routing_rules.len(), 1);
        assert!(!edited.routing_rules[0].allowed);
        run!(
            &mut project,
            &InfraOp::EditJunction {
                node: created,
                name: Some(String::new()),
                routing_rules: None,
            },
        )
        .expect("clear name");
        let edited = project.graph.get_junction(junction).expect("junction");
        assert_eq!(edited.name, None);
        assert_eq!(edited.routing_rules.len(), 1);
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::EditJunction {
                    node: node(&project, "Voss"),
                    name: None,
                    routing_rules: None
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn delete_junction_bypasses_it() {
        let mut project = fixture();
        let created = run!(
            &mut project,
            &InfraOp::InsertJunctionOnEdge {
                edge: edge_id(&project, "Arna", "Voss"),
                at: 0.5,
                connect_to: None,
            },
        )
        .expect("insert")
        .created[0];
        run!(&mut project, &InfraOp::DeleteJunction { node: created }).expect("delete");
        let bypass = edge_between(&project, "Arna", "Voss");
        assert_eq!(project.graph.graph[bypass].distance, Some(60.0));
        assert_eq!(route_edges(r10(&project)).len(), 2);
        assert!(project
            .graph
            .graph
            .node_weights()
            .all(|node| matches!(node, Node::Station(_))));
    }

    #[test]
    fn platform_bulk_ops_add_and_remove_keeping_one() {
        let mut project = fixture();
        let nodes = vec![node(&project, "Bergen"), node(&project, "Arna")];
        run!(
            &mut project,
            &InfraOp::AddPlatformToNodes {
                nodes: nodes.clone(),
            },
        )
        .expect("add");
        assert_eq!(station(&project, "Bergen").platforms.len(), 3);
        assert_eq!(station(&project, "Bergen").platforms[2].name, "3");
        for _ in 0..4 {
            run!(
                &mut project,
                &InfraOp::RemovePlatformFromNodes {
                    nodes: nodes.clone(),
                },
            )
            .expect("remove");
        }
        assert_eq!(station(&project, "Arna").platforms.len(), 1);
        assert!(matches!(
            run!(
                &mut project,
                &InfraOp::AddPlatformToNodes { nodes: Vec::new() }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn track_bulk_ops_change_edges_between_selected_nodes() {
        let mut project = fixture();
        let nodes = vec![
            node(&project, "Bergen"),
            node(&project, "Arna"),
            node(&project, "Voss"),
        ];
        run!(
            &mut project,
            &InfraOp::AddTrackBetween {
                nodes: nodes.clone(),
            },
        )
        .expect("add");
        let bergen_arna = edge_between(&project, "Bergen", "Arna");
        let arna_voss = edge_between(&project, "Arna", "Voss");
        let voss_myrdal = edge_between(&project, "Voss", "Myrdal");
        assert_eq!(project.graph.graph[bergen_arna].tracks.len(), 2);
        assert_eq!(project.graph.graph[arna_voss].tracks.len(), 3);
        assert_eq!(project.graph.graph[voss_myrdal].tracks.len(), 1);
        for _ in 0..3 {
            run!(
                &mut project,
                &InfraOp::RemoveTrackBetween {
                    nodes: nodes.clone(),
                },
            )
            .expect("remove");
        }
        assert_eq!(project.graph.graph[arna_voss].tracks.len(), 1);
        assert_eq!(project.graph.graph[bergen_arna].tracks.len(), 1);
    }

    #[test]
    fn delete_nodes_deletes_each_with_bypass() {
        let mut project = fixture();
        run!(
            &mut project,
            &InfraOp::DeleteNodes {
                nodes: vec![node(&project, "Arna"), node(&project, "Voss")],
            },
        )
        .expect("delete");
        assert_eq!(project.graph.graph.node_count(), 2);
        let bypass = edge_between(&project, "Bergen", "Myrdal");
        assert_eq!(project.graph.graph[bypass].distance, Some(98.0));
        assert_eq!(project.graph.get_station_index("Voss"), None);
    }
}

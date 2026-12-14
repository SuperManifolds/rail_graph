//! NIMBY Rails path blocks. A train passing a path signal needs every track
//! segment of the signal's block, up to the next path signal facing it or
//! the next block balise. Another train holds a segment from the moment it
//! passed its own signal whose block covers the segment (the last of its
//! signals before the segment's middle), or else from when it enters the
//! segment, until its tail has left it, so the train waits at
//! the signal until every segment is free. A train running ahead on the path
//! holds it until it has left it. Two trains hold each other up only on
//! segments with the same NIMBY id.

use std::collections::{HashMap, HashSet};

use chrono::{Duration, NaiveDateTime};
use petgraph::stable_graph::NodeIndex;

use super::segment::scale;
use super::types::{
    Conflict, ConflictType, PathAnchor, ResolvedPathBlock, ResolvedPathSegment, ResolvedPaths,
    ResolvedStand,
};
use super::{ConflictContext, ConflictResults};
use crate::constants::BASE_MIDNIGHT;
use crate::import::nimby::METERS_PER_KM;
use crate::import::nimby_sidecar::{route_legs, route_start, station_id, RouteLeg};
use crate::models::{Line, RailwayGraph, RouteSegment, StopPosition, StopSegments};
use crate::train_journey::TrainJourney;

/// Holds that start this long after a train reaches its signal are not
/// counted, and waits this long or longer are not reported.
const HORIZON_S: i64 = 3600;

/// A line's path blocks and segments placed on its routes, and what could
/// not be placed.
pub(crate) struct PlacedPaths {
    pub(crate) paths: ResolvedPaths,
    /// Positions in the line's `path_segments` of the segments on neither
    /// route.
    pub(crate) unplaced_segments: Vec<usize>,
    /// Positions in the line's `path_blocks` of the blocks with a segment
    /// range that are left out: their signal is on neither route, or none
    /// of their segments is on its route.
    pub(crate) dropped_blocks: Vec<usize>,
    /// Positions in the line's `stop_segments` of the entries with a
    /// segment range inside its path segments whose stop is on neither
    /// route.
    pub(crate) unplaced_stands: Vec<usize>,
}

/// One route of a line, with its legs between stops.
struct Route<'a> {
    forward: bool,
    segments: &'a [RouteSegment],
    legs: Vec<RouteLeg>,
}

/// Where a path segment lies on a route: the route segments and anchors of
/// its enter and exit.
#[derive(Debug, Clone, Copy)]
struct Placement {
    forward: bool,
    exit_at: usize,
    enter: PathAnchor,
    exit: PathAnchor,
}

/// `line`'s path segments and path blocks placed on its routes, with the
/// segment ids numbered by `number`. A block is kept when its signal is on
/// a route, with those of its segments that are on the same route; segments
/// near stops with alternative platforms are left out of what it waits for.
pub(crate) fn place_paths(
    line: &Line,
    graph: &RailwayGraph,
    number: &mut impl FnMut(&str) -> usize,
) -> PlacedPaths {
    let routes: Vec<Route> = [(true, &line.forward_route), (false, &line.return_route)]
        .into_iter()
        .map(|(forward, segments)| Route {
            forward,
            segments,
            legs: route_legs(segments, graph, route_start(line, forward, graph)),
        })
        .collect();
    let placements: Vec<Vec<Placement>> = line
        .path_segments
        .iter()
        .map(|segment| place_segment(&segment.enter, &segment.exit, &routes, graph))
        .collect();
    let unplaced_segments = placements
        .iter()
        .enumerate()
        .filter(|(_, placed)| placed.is_empty())
        .map(|(position, _)| position)
        .collect();
    let mut segments = Vec::new();
    let mut resolved_at = vec![Vec::new(); placements.len()];
    for ((segment, placed), at) in line
        .path_segments
        .iter()
        .zip(&placements)
        .zip(&mut resolved_at)
    {
        for placement in placed {
            at.push(segments.len());
            segments.push(ResolvedPathSegment {
                id: number(&segment.id),
                forward: placement.forward,
                enter: placement.enter,
                exit: placement.exit,
                alt: segment.alt,
            });
        }
    }
    let mut blocks = Vec::new();
    let mut dropped_blocks = Vec::new();
    for (position, block) in line.path_blocks.iter().enumerate() {
        let Some(range) = block.segment_range(placements.len()) else {
            continue;
        };
        let Some((route, enter_at, enter)) = routes.iter().find_map(|route| {
            anchor(&block.enter, &route.legs, graph).map(|(at, a)| (route, at, a))
        }) else {
            dropped_blocks.push(position);
            continue;
        };
        let on_route: Vec<(usize, Placement)> = range
            .flat_map(|i| {
                placements[i]
                    .iter()
                    .zip(&resolved_at[i])
                    .map(|(&placement, &at)| (at, placement))
            })
            .filter(|(_, placement)| placement.forward == route.forward)
            .collect();
        let Some(last_at) = on_route
            .iter()
            .map(|(_, placement)| placement.exit_at)
            .max()
        else {
            dropped_blocks.push(position);
            continue;
        };
        let covers: Vec<usize> = on_route.iter().map(|&(at, _)| at).collect();
        blocks.push(ResolvedPathBlock {
            signal: block.signal.clone(),
            forward: route.forward,
            enter,
            edges: route.segments[enter_at..=last_at.max(enter_at)]
                .iter()
                .map(|segment| segment.edge_index)
                .collect(),
            segments: covers,
        });
    }
    let mut stands = Vec::new();
    let mut unplaced_stands = Vec::new();
    for (position, stand) in line.stop_segments.iter().enumerate() {
        let (first, last) = stand.segments;
        if first > last || last >= placements.len() {
            continue;
        }
        let Some((forward, at)) = stop_anchor(stand, line, &routes, graph) else {
            unplaced_stands.push(position);
            continue;
        };
        let segments = (first..=last)
            .flat_map(|i| placements[i].iter().zip(&resolved_at[i]))
            .filter(|(placement, _)| placement.forward == forward)
            .map(|(_, &at)| at)
            .collect();
        stands.push(ResolvedStand {
            forward,
            at,
            segments,
        });
    }
    PlacedPaths {
        paths: ResolvedPaths {
            segments,
            blocks,
            stands,
        },
        unplaced_segments,
        dropped_blocks,
        unplaced_stands,
    }
}

/// Where `stand`'s stop is on `line`'s routes: the route's direction and
/// the stop as the end of the route segment arriving there, or as the start
/// of the route when it is the route's first stop. A stop listed again
/// right after an earlier one at the same station (where a train stands
/// before it turns) is the earlier one's. `None` when no route stops there
/// at the stop's station.
fn stop_anchor(
    stand: &StopSegments,
    line: &Line,
    routes: &[Route],
    graph: &RailwayGraph,
) -> Option<(bool, PathAnchor)> {
    let at_station = |node: NodeIndex| station_id(graph, node) == Some(stand.station.as_str());
    routes.iter().find_map(|route| {
        let baseline = line.external_baseline.as_ref();
        let start = if route.forward {
            baseline.map(|b| b.forward_start_stop)
        } else {
            baseline.and_then(|b| b.return_start_stop)
        };
        if start == Some(stand.stop) {
            let from = route.legs.first()?.from;
            let edge = route.segments.first()?.edge_index;
            return at_station(from).then_some((
                route.forward,
                PathAnchor {
                    from_node: from.index(),
                    edge,
                    fraction: 0.0,
                },
            ));
        }
        let k = route
            .segments
            .iter()
            .position(|segment| segment.external_stop_idx == Some(stand.stop))
            .or_else(|| {
                route
                    .segments
                    .iter()
                    .enumerate()
                    .filter_map(|(k, segment)| Some((segment.external_stop_idx?, k)))
                    .filter(|&(stop, _)| stop < stand.stop)
                    .max()
                    .map(|(_, k)| k)
            })?;
        let step = route.legs.iter().flat_map(|leg| &leg.steps).find(|step| step.segment == k)?;
        let (source, target) = graph.graph.edge_endpoints(step.edge)?;
        let (from, to) = if step.backward { (target, source) } else { (source, target) };
        at_station(to).then_some((
            route.forward,
            PathAnchor {
                from_node: from.index(),
                edge: step.edge.index(),
                fraction: 1.0,
            },
        ))
    })
}

/// Where the stretch from `enter` to `exit` lies: on the first route that
/// holds both with `exit` not before `enter`, else, for a stretch a train
/// uses to turn at a terminus, on both routes up to and from the terminus.
fn place_segment(
    enter: &StopPosition,
    exit: &StopPosition,
    routes: &[Route],
    graph: &RailwayGraph,
) -> Vec<Placement> {
    if let Some(placed) = routes
        .iter()
        .find_map(|route| place_on(enter, exit, route, graph))
    {
        return vec![placed];
    }
    routes
        .iter()
        .find_map(|route| place_through_terminus(enter, exit, route, routes, graph))
        .unwrap_or_default()
}

/// Where the stretch from `enter` to `exit` lies on `route`, when both are
/// on it with `exit` not before `enter`.
fn place_on(
    enter: &StopPosition,
    exit: &StopPosition,
    route: &Route,
    graph: &RailwayGraph,
) -> Option<Placement> {
    let (enter_at, enter) = anchor(enter, &route.legs, graph)?;
    let (exit_at, exit) = anchor(exit, &route.legs, graph)?;
    ((exit_at, exit.fraction) >= (enter_at, enter.fraction)).then_some(Placement {
        forward: route.forward,
        exit_at,
        enter,
        exit,
    })
}

/// A stretch from the last stop pair of `arriving` into the first stop pair
/// of the line's other route: track a train holds while it turns at the
/// terminus. It is placed on `arriving` up to its end and on the other
/// route from its start, so the train holds it from arriving until it has
/// left again.
fn place_through_terminus(
    enter: &StopPosition,
    exit: &StopPosition,
    arriving: &Route,
    routes: &[Route],
    graph: &RailwayGraph,
) -> Option<Vec<Placement>> {
    let on = |position: &StopPosition, leg: &RouteLeg| {
        station_id(graph, leg.from) == Some(position.from.as_str())
            && station_id(graph, leg.to) == Some(position.to.as_str())
    };
    if !arriving.legs.last().is_some_and(|last| on(enter, last)) {
        return None;
    }
    let leaving = routes.iter().find(|other| {
        other.forward != arriving.forward && other.legs.first().is_some_and(|first| on(exit, first))
    })?;
    let end = StopPosition {
        km: f64::INFINITY,
        ..enter.clone()
    };
    let start = StopPosition {
        km: 0.0,
        ..exit.clone()
    };
    Some(
        [
            place_on(enter, &end, arriving, graph),
            place_on(&start, exit, leaving, graph),
        ]
        .into_iter()
        .flatten()
        .collect(),
    )
}

/// Where `position` lies on a route with `legs`: the route segment holding
/// it and the anchor on that segment. A `km` past the stop pair's end goes
/// to its last segment at fraction 1.
fn anchor(
    position: &StopPosition,
    legs: &[RouteLeg],
    graph: &RailwayGraph,
) -> Option<(usize, PathAnchor)> {
    let leg = legs.iter().find(|leg| {
        station_id(graph, leg.from) == Some(position.from.as_str())
            && station_id(graph, leg.to) == Some(position.to.as_str())
    })?;
    let last = leg.steps.len().checked_sub(1)?;
    let step = leg.starts_km[1..]
        .iter()
        .position(|&end| position.km < end)
        .map_or(last, |step| step.min(last));
    let (start, end) = (leg.starts_km[step], leg.starts_km[step + 1]);
    let fraction = if end > start {
        ((position.km - start) / (end - start)).clamp(0.0, 1.0)
    } else if position.km > start {
        1.0
    } else {
        0.0
    };
    let step = &leg.steps[step];
    let (source, target) = graph.graph.edge_endpoints(step.edge)?;
    let from_node = if step.backward { target } else { source };
    Some((
        step.segment,
        PathAnchor {
            from_node: from_node.index(),
            edge: step.edge.index(),
            fraction,
        },
    ))
}

/// The (line, edge) pairs inside the context's path blocks that have a
/// segment to wait for.
pub(super) fn path_edges(
    path_blocks: &HashMap<uuid::Uuid, ResolvedPaths>,
) -> HashSet<(uuid::Uuid, usize)> {
    path_blocks
        .iter()
        .flat_map(|(&line, paths)| {
            paths
                .blocks
                .iter()
                .filter(|block| block.segments.iter().any(|&s| !paths.segments[s].alt))
                .flat_map(move |block| block.edges.iter().map(move |&edge| (line, edge)))
        })
        .collect()
}

/// Drop the block conflicts from `first` on that lie on an edge inside a
/// path block of either train's line: the path block check judges that
/// track. Trains following each other there are checked on the open track
/// they share as they are found.
pub(super) fn drop_covered(
    path_edges: &HashSet<(uuid::Uuid, usize)>,
    results: &mut ConflictResults,
    first: usize,
) {
    let covered = |conflict: &Conflict| {
        conflict.conflict_type == ConflictType::BlockViolation
            && conflict.edge_index.is_some_and(|edge| {
                path_edges.contains(&(conflict.line1_id, edge))
                    || path_edges.contains(&(conflict.line2_id, edge))
            })
    };
    let first = first.min(results.conflicts.len());
    if !results.conflicts[first..].iter().any(covered) {
        return;
    }
    results.peak = results.peak();
    let mut rest = results.conflicts.split_off(first);
    rest.retain(|conflict| !covered(conflict));
    results.conflicts.append(&mut rest);
}

/// A path block one journey runs through, or the track it stands on at a
/// stop that no block of its covers.
struct JourneyBlock {
    /// The journey's segment holding the signal, and the signal's fraction
    /// of it in the direction of travel; for a stand, where the train
    /// reaches the track.
    first: usize,
    enter: f64,
    /// When the train passes the signal, or reaches the stand's track.
    when: NaiveDateTime,
    /// The ids of the block's segments the journey reaches.
    needs: Vec<usize>,
    /// For a stand, the station node: only trains standing on the track
    /// there hold it up, as on open track past a block balise trains follow
    /// each other freely.
    stand_at: Option<usize>,
}

/// A train's hold on a track segment.
#[derive(Debug, Clone, Copy)]
struct Hold {
    start: NaiveDateTime,
    release: NaiveDateTime,
    journey: usize,
}

/// Holds of trains standing at a stop, by station node index and segment
/// id: from arriving there until the tail has left the stop.
type StandHolds = HashMap<(usize, usize), Vec<Hold>>;

/// The segments a journey runs: one fewer than its stops.
fn legs(journey: &TrainJourney) -> usize {
    journey
        .segments
        .len()
        .min(journey.station_times.len().saturating_sub(1))
}

/// When the journey's head is `fraction` of the way along segment `k`, in
/// its direction of travel, moving on from a stop at its start.
fn time_at(journey: &TrainJourney, k: usize, fraction: f64) -> NaiveDateTime {
    let depart = journey.station_times[k].2;
    let run = (journey.station_times[k + 1].1 - depart)
        .to_std()
        .unwrap_or_default();
    depart + scale(run, fraction)
}

/// When the journey's head reaches `fraction` of segment `k`: at a stop at
/// its start, when the train arrives there.
fn reach_at(journey: &TrainJourney, k: usize, fraction: f64) -> NaiveDateTime {
    if fraction <= 0.0 {
        journey.station_times[k].1
    } else {
        time_at(journey, k, fraction)
    }
}

/// Distance in km from the journey's start to the start of each of its
/// segments, then to its end. Edges without a known length count as 0.
fn distances(journey: &TrainJourney, ctx: &ConflictContext) -> Vec<f64> {
    let lengths = &ctx.serializable_ctx.edge_lengths_km;
    std::iter::once(0.0)
        .chain(
            journey.segments[..legs(journey)]
                .iter()
                .scan(0.0, |km, segment| {
                    *km += lengths.get(&segment.edge_index).copied().unwrap_or(0.0);
                    Some(*km)
                }),
        )
        .collect()
}

/// When the journey's tail leaves the point `fraction` along segment `k`:
/// when its head is `length_km` further on, after any stop in between. A
/// point the train still stands on at its last stop it leaves on departing
/// from there, or, for track near a stop with alternative platforms
/// (`alt`), on arriving: a train standing out a layover keeps only the
/// other track under it.
fn tail_clear(
    journey: &TrainJourney,
    km: &[f64],
    (k, fraction): (usize, f64),
    length_km: f64,
    alt: bool,
) -> NaiveDateTime {
    let tail = position_km(km, k, fraction) + length_km;
    match (k..legs(journey)).find(|&j| km[j + 1] > tail) {
        Some(j) => time_at(journey, j, (tail - km[j]) / (km[j + 1] - km[j])),
        None => journey
            .station_times
            .last()
            .map_or_else(|| time_at(journey, k, fraction), |stop| if alt { stop.1 } else { stop.2 }),
    }
}

/// When the journey takes track from `fraction` of segment `k` on: when
/// its head reaches it, from arriving at a stop at its start. Track from its
/// first stop that is near a stop with alternative platforms (`alt`) it
/// takes on departing: a train standing out a layover keeps only the other
/// track under it.
fn enter_at_time(journey: &TrainJourney, (k, fraction): (usize, f64), alt: bool) -> NaiveDateTime {
    if alt && k == 0 && fraction <= 0.0 {
        time_at(journey, k, fraction)
    } else {
        reach_at(journey, k, fraction)
    }
}

/// The track a journey stands on at its stops.
enum Standing {
    /// By station time index, the positions in the line's resolved segments
    /// of the track the train stands on at that stop, from the line's
    /// `stop_segments`.
    Listed(Vec<Vec<usize>>),
    /// The line lists none: the train stands on the track within its length
    /// behind its front.
    ByLength,
}

impl Standing {
    /// `journey`'s stands from its line's `paths`.
    fn of(journey: &TrainJourney, paths: &ResolvedPaths) -> Self {
        if paths.stands.is_empty() {
            return Self::ByLength;
        }
        let mut at = vec![Vec::new(); journey.station_times.len()];
        for stand in paths.stands.iter().filter(|stand| stand.forward == journey.is_forward) {
            let Some(k) = find_anchor(journey, &stand.at, 0) else {
                continue;
            };
            let stop = if stand.at.fraction >= 1.0 { k + 1 } else { k };
            if let Some(listed) = at.get_mut(stop) {
                listed.extend(&stand.segments);
            }
        }
        Self::Listed(at)
    }

    /// When the journey takes segment `s` from `fraction` of journey
    /// segment `k` on.
    fn enter(&self, journey: &TrainJourney, (k, fraction): (usize, f64), s: usize, alt: bool) -> NaiveDateTime {
        match self {
            Self::ByLength => enter_at_time(journey, (k, fraction), alt),
            Self::Listed(at) if fraction <= 0.0 && !at[k].contains(&s) => time_at(journey, k, fraction),
            Self::Listed(_) => reach_at(journey, k, fraction),
        }
    }

    /// The track the journey stands on at each stop after its first that
    /// no signal of its reserves, as a block entered where its head reaches
    /// that track: past a block balise the train still can't run onto track
    /// another train stands on, though it follows a running one freely.
    /// Track near a stop with alternative platforms (`alt`) it never waits
    /// for.
    fn unsignalled_stands(
        &self,
        journey: &TrainJourney,
        paths: &ResolvedPaths,
        runs: &[Option<SegmentRun>],
        reserved_by_signal: &[bool],
    ) -> Vec<JourneyBlock> {
        let Self::Listed(at) = self else {
            return Vec::new();
        };
        at.iter()
            .enumerate()
            .skip(1)
            .filter_map(|(stop, listed)| {
                // Track the train reaches on its way into this stop, or at it.
                let into_stop = |run: &&SegmentRun| {
                    let (k, fraction) = run.at;
                    k + 1 == stop || (k == stop && fraction <= 0.0)
                };
                let open: Vec<(usize, &SegmentRun)> = listed
                    .iter()
                    .filter(|&&s| !reserved_by_signal[s] && !paths.segments[s].alt)
                    .filter_map(|&s| runs[s].as_ref().filter(into_stop).map(|run| (paths.segments[s].id, run)))
                    .collect();
                let first = open.iter().map(|(_, run)| run).min_by_key(|run| run.enter)?;
                Some(JourneyBlock {
                    first: first.at.0,
                    enter: first.at.1,
                    when: first.enter,
                    needs: open.iter().map(|&(id, _)| id).collect(),
                    stand_at: Some(journey.station_times[stop].0.index()),
                })
            })
            .collect()
    }

    /// The journey's holds on the track it stands on at each stop its line
    /// lists, by station node and segment id: from arriving there until its
    /// tail has left the stop, or until it leaves its last stop.
    fn stand_holds(
        &self,
        index: usize,
        journey: &TrainJourney,
        paths: &ResolvedPaths,
        (km, length_km): (&[f64], f64),
    ) -> Vec<((usize, usize), Hold)> {
        let Self::Listed(at) = self else {
            return Vec::new();
        };
        let last = legs(journey);
        at.iter()
            .enumerate()
            .take(last + 1)
            .flat_map(|(stop, listed)| {
                let (node, arrive, leave) = journey.station_times[stop];
                let release = if stop < last {
                    leave.max(tail_clear(journey, km, (stop, 0.0), length_km, false))
                } else {
                    leave
                };
                listed.iter().map(move |&s| {
                    let hold = Hold { start: arrive, release, journey: index };
                    ((node.index(), paths.segments[s].id), hold)
                })
            })
            .collect()
    }

    /// When the journey lets go of segment `s`, which ends `fraction` along
    /// journey segment `k`.
    fn release(
        &self,
        journey: &TrainJourney,
        km: &[f64],
        (k, fraction): (usize, f64),
        (length_km, s, alt): (f64, usize, bool),
    ) -> NaiveDateTime {
        match self {
            Self::ByLength => tail_clear(journey, km, (k, fraction), length_km, alt),
            Self::Listed(at) => stand_clear(journey, km, (k, fraction), length_km, |stop| {
                at[stop].contains(&s)
            }),
        }
    }
}

/// When the journey's tail leaves the point `fraction` along segment `k`,
/// for a line that lists the track its trains stand on: when its head is
/// `length_km` further on, unless the train stands at a stop before that
/// without the point under it (`stands_on` false), when it lets go on
/// arriving there. Past its last stop, on leaving that stop.
fn stand_clear(
    journey: &TrainJourney,
    km: &[f64],
    (k, fraction): (usize, f64),
    length_km: f64,
    stands_on: impl Fn(usize) -> bool,
) -> NaiveDateTime {
    let tail = position_km(km, k, fraction) + length_km;
    let last = legs(journey);
    let left_behind = (k + 1..=last)
        .take_while(|&stop| km[stop] < tail)
        .find(|&stop| {
            let (_, arrive, leave) = journey.station_times[stop];
            leave > arrive && !stands_on(stop)
        });
    if let Some(stop) = left_behind {
        return journey.station_times[stop].1;
    }
    match (k..last).find(|&j| km[j + 1] > tail) {
        Some(j) => time_at(journey, j, (tail - km[j]) / (km[j + 1] - km[j])),
        None => journey
            .station_times
            .get(last)
            .map_or_else(|| time_at(journey, k, fraction), |stop| stop.2),
    }
}

/// The first segment from `from` that runs the anchor's edge from its node.
pub(super) fn find_anchor(journey: &TrainJourney, anchor: &PathAnchor, from: usize) -> Option<usize> {
    (from..legs(journey)).find(|&k| {
        journey.segments[k].edge_index == anchor.edge
            && journey.station_times[k].0.index() == anchor.from_node
    })
}

/// Where a journey runs a path segment.
#[derive(Debug, Clone, Copy)]
struct SegmentRun {
    /// The journey segment the head enters it on, and where on it.
    at: (usize, f64),
    /// When the head enters it.
    enter: NaiveDateTime,
    /// When the tail has left it.
    release: NaiveDateTime,
    /// Distance in km from the journey's start to its middle.
    middle_km: f64,
}

/// Distance in km from the journey's start to `fraction` of segment `k`.
fn position_km(km: &[f64], k: usize, fraction: f64) -> f64 {
    km[k] + fraction * (km[k + 1] - km[k])
}

/// Where the journey runs a path segment, and the journey segment it
/// enters it on, when it runs the whole path segment from `from` on.
fn run_through(
    journey: &TrainJourney,
    (s, segment): (usize, &ResolvedPathSegment),
    from: usize,
    (km, length_km): (&[f64], f64),
    standing: &Standing,
) -> Option<(usize, SegmentRun)> {
    let enter_at = find_anchor(journey, &segment.enter, from)?;
    let exit_at = find_anchor(journey, &segment.exit, enter_at)
        .filter(|&k| k > enter_at || segment.exit.fraction >= segment.enter.fraction)
        .or_else(|| find_anchor(journey, &segment.exit, enter_at + 1))?;
    let middle_km = (position_km(km, enter_at, segment.enter.fraction)
        + position_km(km, exit_at, segment.exit.fraction))
        / 2.0;
    Some((
        enter_at,
        SegmentRun {
            at: (enter_at, segment.enter.fraction),
            enter: standing.enter(journey, (enter_at, segment.enter.fraction), s, segment.alt),
            release: standing.release(
                journey,
                km,
                (exit_at, segment.exit.fraction),
                (length_km, s, segment.alt),
            ),
            middle_km,
        },
    ))
}

/// Whether `other` is the train that turns into `journey`: of the same
/// line, it ends at `journey`'s first station no later than `journey`
/// leaves there.
fn turns_into(other: &TrainJourney, journey: &TrainJourney) -> bool {
    let (Some(end), Some(start)) = (other.station_times.last(), journey.station_times.first())
    else {
        return false;
    };
    other.line_id == journey.line_id && end.0 == start.0 && end.1 <= start.2
}

/// Path blocks of the journeys of one detection run, and every hold on
/// their segments.
pub(super) struct PathBlocks {
    /// By journey index.
    blocks: Vec<Vec<JourneyBlock>>,
    /// Holds on each segment id, by start.
    holds: Vec<Vec<Hold>>,
    /// The longest hold on each segment id.
    longest: Vec<Duration>,
    stand_holds: StandHolds,
}

impl PathBlocks {
    /// The path blocks `journeys` run through and the holds on their
    /// segments, or `None` when no journey runs through one.
    pub(super) fn new(journeys: &[TrainJourney], ctx: &ConflictContext) -> Option<Self> {
        let path_blocks = &ctx.serializable_ctx.path_blocks;
        let ids = path_blocks
            .values()
            .flat_map(|paths| paths.segments.iter().map(|segment| segment.id + 1))
            .max()
            .unwrap_or(0);
        let mut holds = vec![Vec::new(); ids];
        let mut stand_holds = StandHolds::new();
        let blocks: Vec<Vec<JourneyBlock>> = journeys
            .iter()
            .enumerate()
            .map(|(index, journey)| {
                let Some(paths) = path_blocks.get(&journey.line_id) else {
                    return Vec::new();
                };
                place_journey(index, journey, paths, ctx, (&mut holds, &mut stand_holds))
            })
            .collect();
        if blocks.iter().all(Vec::is_empty) {
            return None;
        }
        for list in &mut holds {
            list.sort_by_key(|hold| hold.start);
        }
        let longest = holds
            .iter()
            .map(|list| {
                list.iter()
                    .map(|hold| hold.release - hold.start)
                    .max()
                    .unwrap_or_else(Duration::zero)
            })
            .collect();
        Some(Self {
            blocks,
            holds,
            longest,
            stand_holds,
        })
    }

    /// Report every train that waits at a path signal, journey by journey
    /// in `order`, until the conflict cap.
    pub(super) fn check(
        &self,
        journeys: &[TrainJourney],
        order: impl Iterator<Item = usize>,
        ctx: &ConflictContext,
        results: &mut ConflictResults,
    ) {
        for index in order {
            for block in &self.blocks[index] {
                if ctx.is_full(results) {
                    return;
                }
                if let Some(conflict) = self.wait(journeys, index, block, ctx) {
                    results.conflicts.push(conflict);
                }
            }
        }
    }

    /// The holds on segment `id` that start before `until` and could last
    /// past `from`.
    fn near(&self, id: usize, from: NaiveDateTime, until: NaiveDateTime) -> &[Hold] {
        let list = &self.holds[id];
        let earliest = from - self.longest[id];
        let low = list.partition_point(|hold| hold.start < earliest);
        let high = list.partition_point(|hold| hold.start < until);
        &list[low..high.max(low)]
    }

    /// The holds on segment `id` that start before `until` and could last
    /// past `from`: of trains standing on it at station node `stand_at`
    /// when given, else of every train.
    fn holds_on(&self, id: usize, stand_at: Option<usize>, from: NaiveDateTime, until: NaiveDateTime) -> &[Hold] {
        let Some(node) = stand_at else {
            return self.near(id, from, until);
        };
        self.stand_holds.get(&(node, id)).map_or(&[], Vec::as_slice)
    }

    /// How long the journey at `index` waits at `block`'s signal, as a
    /// conflict with the train holding it last.
    fn wait(
        &self,
        journeys: &[TrainJourney],
        index: usize,
        block: &JourneyBlock,
        ctx: &ConflictContext,
    ) -> Option<Conflict> {
        let journey = &journeys[index];
        let when = block.when;
        if when < BASE_MIDNIGHT {
            return None;
        }
        let horizon = when + Duration::seconds(HORIZON_S);
        let candidates: Vec<Hold> = block
            .needs
            .iter()
            .flat_map(|&id| self.holds_on(id, block.stand_at, when, horizon))
            .filter(|hold| {
                hold.release > when
                    && hold.journey != index
                    && !turns_into(&journeys[hold.journey], journey)
            })
            .copied()
            .collect();
        let (until, blocker) = chain(&candidates, when)?;
        let wait = until - when;
        let shortest = Duration::seconds(ctx.serializable_ctx.minimum_path_wait_secs);
        if wait <= Duration::zero() || wait < shortest || wait >= Duration::seconds(HORIZON_S) {
            return None;
        }
        let from = ctx.index.display(journey.station_times[block.first].0)?;
        let to = ctx
            .index
            .display(journey.station_times[block.first + 1].0)?;
        let position = if from <= to {
            block.enter
        } else {
            1.0 - block.enter
        };
        Some(Conflict {
            position,
            station1_idx: from.min(to),
            station2_idx: from.max(to),
            segment1_times: Some((when, until)),
            segment2_times: Some((blocker.start, blocker.release)),
            edge_index: Some(journey.segments[block.first].edge_index),
            timing_uncertain: journey
                .timing_inherited
                .get(block.first)
                .copied()
                .unwrap_or(false),
            overlap_s: wait.num_seconds(),
            ..Conflict::between(
                ConflictType::PathBlocked,
                when,
                journey,
                &journeys[blocker.journey],
            )
        })
    }
}

/// The path blocks the journey at `index` runs through, with its holds on
/// the segments it runs added to `holds`: from passing the last of its
/// signals before the segment's middle, when that signal's block covers the
/// segment, else from entering it, until its tail has left it.
fn place_journey(
    index: usize,
    journey: &TrainJourney,
    paths: &ResolvedPaths,
    ctx: &ConflictContext,
    (holds, stand_holds): (&mut [Vec<Hold>], &mut StandHolds),
) -> Vec<JourneyBlock> {
    let km = distances(journey, ctx);
    let length_km = ctx
        .serializable_ctx
        .train_lengths_m
        .get(&journey.line_id)
        .map_or(0.0, |length_m| length_m / METERS_PER_KM);
    let standing = Standing::of(journey, paths);
    let mut from = 0;
    let runs: Vec<Option<SegmentRun>> = paths
        .segments
        .iter()
        .enumerate()
        .map(|(s, segment)| {
            if segment.forward != journey.is_forward {
                return None;
            }
            let (enter_at, run) = run_through(journey, (s, segment), from, (&km, length_km), &standing)?;
            from = enter_at;
            Some(run)
        })
        .collect();
    // Each signal the journey passes: where, when, and its block.
    let signals: Vec<(f64, NaiveDateTime, usize, &ResolvedPathBlock)> = paths
        .blocks
        .iter()
        .filter(|block| block.forward == journey.is_forward)
        .filter_map(|block| {
            let first = find_anchor(journey, &block.enter, 0)?;
            let when = time_at(journey, first, block.enter.fraction);
            Some((position_km(&km, first, block.enter.fraction), when, first, block))
        })
        .collect();
    let mut reserved_by_signal = vec![false; runs.len()];
    for (s, (segment, run)) in paths.segments.iter().zip(&runs).enumerate() {
        let Some(run) = run else {
            continue;
        };
        let reserved = signals
            .iter()
            .filter(|signal| signal.0 <= run.middle_km)
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .filter(|signal| signal.3.segments.contains(&s))
            .map(|signal| signal.1);
        reserved_by_signal[s] = reserved.is_some();
        holds[segment.id].push(Hold {
            start: reserved.map_or(run.enter, |when| when.min(run.enter)),
            release: run.release,
            journey: index,
        });
    }
    for (key, hold) in standing.stand_holds(index, journey, paths, (&km, length_km)) {
        stand_holds.entry(key).or_default().push(hold);
    }
    let stands = standing.unsignalled_stands(journey, paths, &runs, &reserved_by_signal);
    signals
        .iter()
        .filter_map(|&(_, when, first, block)| {
            let needs: Vec<usize> = block
                .segments
                .iter()
                .filter(|&&s| runs[s].is_some() && !paths.segments[s].alt)
                .map(|&s| paths.segments[s].id)
                .collect();
            (!needs.is_empty()).then_some(JourneyBlock {
                first,
                enter: block.enter.fraction,
                when,
                needs,
                stand_at: None,
            })
        })
        .chain(stands)
        .collect()
}

/// When a train reaching its signal at `when` can go on, and the hold it
/// waits for last: the holds taken before `when` block it, and so does every
/// later hold of a train already blocking it, as a train running ahead on
/// the path holds it until it has left it. `None` when nothing blocks it.
fn chain(candidates: &[Hold], when: NaiveDateTime) -> Option<(NaiveDateTime, Hold)> {
    let mut until = when;
    let mut by: HashSet<usize> = HashSet::new();
    let mut last = None;
    loop {
        let hit: Vec<&Hold> = candidates
            .iter()
            .filter(|hold| {
                hold.start <= until
                    && until < hold.release
                    && (hold.start < when || by.contains(&hold.journey))
            })
            .collect();
        let Some(&&latest) = hit.iter().max_by_key(|hold| hold.release) else {
            break;
        };
        until = latest.release;
        last = Some(latest);
        by.extend(hit.iter().map(|hold| hold.journey));
    }
    last.map(|latest| (until, latest))
}

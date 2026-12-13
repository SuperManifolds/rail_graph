//! NIMBY Rails path blocks. A train passing a path signal needs the track up
//! to the next path signal facing it, or the next block balise, with the
//! station platforms between. A piece of that track is taken from the moment
//! another train passed the signal whose path covers it until that train's
//! tail has left it, so the train waits at the signal until every piece is
//! free. A train running ahead on the path holds it until it has left it.

use std::collections::{HashMap, HashSet};

use chrono::{Duration, NaiveDateTime};
use petgraph::stable_graph::NodeIndex;

use super::platform::{platform_stops, PlatformOccupancy};
use super::segment::scale;
use super::types::{Conflict, ConflictType, PathAnchor, ResolvedPathBlock};
use super::{ConflictContext, ConflictResults};
use crate::constants::BASE_MIDNIGHT;
use crate::import::nimby::METERS_PER_KM;
use crate::import::nimby_sidecar::{route_legs, station_id, RouteLeg};
use crate::models::{Line, RailwayGraph, RouteSegment, StopPosition};
use crate::train_journey::TrainJourney;

/// Holds that start this long after a train reaches its signal are not
/// counted, and waits this long or longer are not reported.
const HORIZON_S: i64 = 3600;

/// Each of `line`'s path blocks placed on its routes, or `None` for a block
/// whose enter or exit is on neither route, or whose exit comes before its
/// enter.
pub(crate) fn resolve_path_blocks(
    line: &Line,
    graph: &RailwayGraph,
) -> Vec<Option<ResolvedPathBlock>> {
    let routes: Vec<(bool, &[RouteSegment], Vec<RouteLeg>)> = [
        (true, line.forward_route.as_slice()),
        (false, line.return_route.as_slice()),
    ]
    .into_iter()
    .map(|(forward, route)| (forward, route, route_legs(route, graph)))
    .collect();
    line.path_blocks
        .iter()
        .map(|block| {
            routes.iter().find_map(|(forward, route, legs)| {
                let (enter_at, enter) = anchor(&block.enter, legs, graph)?;
                let (exit_at, exit) = anchor(&block.exit, legs, graph)?;
                if (exit_at, exit.fraction) < (enter_at, enter.fraction) {
                    return None;
                }
                Some(ResolvedPathBlock {
                    signal: block.signal.clone(),
                    forward: *forward,
                    enter,
                    exit,
                    edges: route[enter_at..=exit_at]
                        .iter()
                        .map(|segment| segment.edge_index)
                        .collect(),
                })
            })
        })
        .collect()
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

/// The (line, edge) pairs inside the context's path blocks.
pub(super) fn path_edges(
    path_blocks: &HashMap<uuid::Uuid, Vec<ResolvedPathBlock>>,
) -> HashSet<(uuid::Uuid, usize)> {
    path_blocks
        .iter()
        .flat_map(|(&line, blocks)| {
            blocks
                .iter()
                .flat_map(move |block| block.edges.iter().map(move |&edge| (line, edge)))
        })
        .collect()
}

/// Drop the headway and block conflicts from `first` on that lie on an edge
/// inside a path block of either train's line: the path block check judges
/// that track.
pub(super) fn drop_covered(
    path_edges: &HashSet<(uuid::Uuid, usize)>,
    results: &mut ConflictResults,
    first: usize,
) {
    let covered = |conflict: &Conflict| {
        matches!(
            conflict.conflict_type,
            ConflictType::Headway | ConflictType::BlockViolation
        ) && conflict.edge_index.is_some_and(|edge| {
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

/// Part of one track of an edge a path block needs, from `start` to `end`
/// as fractions of the edge from `from_node`.
#[derive(Debug, Clone, Copy)]
struct Stretch {
    from_node: NodeIndex,
    start: f64,
    end: f64,
}

/// The stretches of track and the platforms path blocks need, numbered.
#[derive(Default)]
struct Resources {
    /// Stretches and their numbers by (edge, track).
    stretches: HashMap<(usize, usize), Vec<(Stretch, usize)>>,
    /// Numbers by (station display index, platform).
    platforms: HashMap<(usize, usize), usize>,
    /// The station display index and platform of each number, `None` for
    /// a stretch.
    platform_of: Vec<Option<(usize, usize)>>,
}

impl Resources {
    fn stretch(&mut self, edge: usize, track: usize, stretch: Stretch) -> usize {
        let next = self.platform_of.len();
        let list = self.stretches.entry((edge, track)).or_default();
        let known = list.iter().find(|(known, _)| {
            known.from_node == stretch.from_node
                && known.start == stretch.start
                && known.end == stretch.end
        });
        if let Some(&(_, number)) = known {
            return number;
        }
        list.push((stretch, next));
        self.platform_of.push(None);
        next
    }

    fn platform(&mut self, station: usize, platform: usize) -> usize {
        let next = self.platform_of.len();
        let number = *self.platforms.entry((station, platform)).or_insert(next);
        if number == next {
            self.platform_of.push(Some((station, platform)));
        }
        number
    }
}

/// What a train needs from a path block.
enum Need {
    /// A stretch of track, by number.
    Track(usize),
    /// A platform at a station, by the numbers of the platforms the train
    /// may use there.
    Stop(Vec<usize>),
}

/// A path block one journey runs through.
struct JourneyBlock {
    /// The journey's segments holding the enter and exit anchors.
    first: usize,
    last: usize,
    /// The anchors' fractions of those segments, in the direction of travel.
    enter: f64,
    exit: f64,
    /// When the train passes the signal.
    when: NaiveDateTime,
    needs: Vec<Need>,
}

impl JourneyBlock {
    /// The fractions of segment `k` the block covers, when it covers any.
    fn covers(&self, k: usize) -> Option<(f64, f64)> {
        if k < self.first || k > self.last {
            return None;
        }
        let start = if k == self.first { self.enter } else { 0.0 };
        let end = if k == self.last { self.exit } else { 1.0 };
        (start < end).then_some((start, end))
    }

    /// Whether the journey's stop `stop` lies strictly inside the block.
    fn passes_stop(&self, stop: usize) -> bool {
        self.first < stop && stop <= self.last
    }
}

/// A train's hold on a stretch of track or a platform.
#[derive(Debug, Clone, Copy)]
struct Hold {
    start: NaiveDateTime,
    release: NaiveDateTime,
    journey: usize,
}

/// A hold that can make a train wait at its signal, and what it holds.
#[derive(Debug, Clone, Copy)]
struct Candidate {
    hold: Hold,
    resource: usize,
}

/// The segments a journey runs: one fewer than its stops.
fn legs(journey: &TrainJourney) -> usize {
    journey
        .segments
        .len()
        .min(journey.station_times.len().saturating_sub(1))
}

/// When the journey's head is `fraction` of the way along segment `k`, in
/// its direction of travel.
fn time_at(journey: &TrainJourney, k: usize, fraction: f64) -> NaiveDateTime {
    let depart = journey.station_times[k].2;
    let run = (journey.station_times[k + 1].1 - depart)
        .to_std()
        .unwrap_or_default();
    depart + scale(run, fraction)
}

/// How long after its head the train's tail passes a point of segment `k`:
/// its length over its average speed there, or nothing when the length or
/// the edge's length is unknown.
fn tail_time(
    journey: &TrainJourney,
    k: usize,
    length_m: Option<f64>,
    ctx: &ConflictContext,
) -> Duration {
    let edge_km = ctx
        .serializable_ctx
        .edge_lengths_km
        .get(&journey.segments[k].edge_index);
    let (Some(length_m), Some(&edge_km)) = (length_m, edge_km) else {
        return Duration::zero();
    };
    let run = (journey.station_times[k + 1].1 - journey.station_times[k].2)
        .to_std()
        .unwrap_or_default();
    scale(run, length_m / (edge_km * METERS_PER_KM))
}

/// The first segment from `from` that runs the anchor's edge from its node.
fn find_anchor(journey: &TrainJourney, anchor: &PathAnchor, from: usize) -> Option<usize> {
    (from..legs(journey)).find(|&k| {
        journey.segments[k].edge_index == anchor.edge
            && journey.station_times[k].0.index() == anchor.from_node
    })
}

/// The journey's segments holding `block`'s enter and exit, when it runs
/// through the whole block.
fn find_block(journey: &TrainJourney, block: &ResolvedPathBlock) -> Option<(usize, usize)> {
    let first = find_anchor(journey, &block.enter, 0)?;
    let same = find_anchor(journey, &block.exit, first)?;
    let last = if same > first || block.exit.fraction >= block.enter.fraction {
        same
    } else {
        find_anchor(journey, &block.exit, first + 1)?
    };
    Some((first, last))
}

/// The path blocks of `journey`'s line it runs through, with what each needs
/// numbered in `resources`.
fn journey_blocks(
    journey: &TrainJourney,
    blocks: Option<&Vec<ResolvedPathBlock>>,
    ctx: &ConflictContext,
    resources: &mut Resources,
) -> Vec<JourneyBlock> {
    blocks
        .into_iter()
        .flatten()
        .filter(|block| block.forward == journey.is_forward)
        .filter_map(|block| {
            let (first, last) = find_block(journey, block)?;
            let mut placed = JourneyBlock {
                first,
                last,
                enter: block.enter.fraction,
                exit: block.exit.fraction,
                when: time_at(journey, first, block.enter.fraction),
                needs: Vec::new(),
            };
            placed.needs = needs(journey, &placed, ctx, resources);
            Some(placed)
        })
        .collect()
}

/// The stretches of track from the block's enter to its exit, and a
/// platform at every station strictly between.
fn needs(
    journey: &TrainJourney,
    block: &JourneyBlock,
    ctx: &ConflictContext,
    resources: &mut Resources,
) -> Vec<Need> {
    let mut needs = Vec::new();
    for k in block.first..=block.last {
        if let Some((start, end)) = block.covers(k) {
            let segment = &journey.segments[k];
            let stretch = Stretch {
                from_node: journey.station_times[k].0,
                start,
                end,
            };
            needs.push(Need::Track(resources.stretch(
                segment.edge_index,
                segment.track_index,
                stretch,
            )));
        }
        let stop = k + 1;
        if !block.passes_stop(stop) {
            continue;
        }
        let node = journey.station_times[stop].0;
        let Some(station) = ctx
            .index
            .display(node)
            .filter(|_| !ctx.index.is_junction(node))
        else {
            continue;
        };
        let arrival = &journey.segments[k];
        let mut platforms: Vec<usize> = std::iter::once(arrival.destination_platform)
            .chain(arrival.alternative_platforms.destination.iter().copied())
            .collect();
        platforms.dedup();
        let numbers = platforms
            .into_iter()
            .map(|platform| resources.platform(station, platform))
            .collect();
        needs.push(Need::Stop(numbers));
    }
    needs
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

/// Path blocks of the journeys of one detection run, and every hold on what
/// they need.
pub(super) struct PathBlocks {
    /// By journey index.
    blocks: Vec<Vec<JourneyBlock>>,
    /// The station display index and platform of each resource, `None`
    /// for a stretch of track.
    platform_of: Vec<Option<(usize, usize)>>,
    /// Holds on each resource, by start.
    holds: Vec<Vec<Hold>>,
    /// The longest hold on each resource.
    longest: Vec<Duration>,
}

impl PathBlocks {
    /// The path blocks `journeys` run through and the holds on what they
    /// need, or `None` when no journey runs through one. `occupancies`
    /// gives each journey's platform stops by journey index, with the
    /// platforms they take.
    pub(super) fn new<'a>(
        journeys: &[TrainJourney],
        occupancies: impl Fn(usize) -> &'a [PlatformOccupancy],
        ctx: &ConflictContext,
    ) -> Option<Self> {
        let path_blocks = &ctx.serializable_ctx.path_blocks;
        let mut resources = Resources::default();
        let blocks: Vec<Vec<JourneyBlock>> = journeys
            .iter()
            .map(|journey| {
                journey_blocks(
                    journey,
                    path_blocks.get(&journey.line_id),
                    ctx,
                    &mut resources,
                )
            })
            .collect();
        if blocks.iter().all(Vec::is_empty) {
            return None;
        }
        let mut holds = vec![Vec::new(); resources.platform_of.len()];
        for (index, journey) in journeys.iter().enumerate() {
            let own = &blocks[index];
            track_holds(index, journey, own, &resources, ctx, &mut holds);
            platform_holds(
                index,
                journey,
                own,
                occupancies(index),
                &resources,
                ctx,
                &mut holds,
            );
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
            platform_of: resources.platform_of,
            holds,
            longest,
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

    /// The holds on `resource` that start before `until` and could last
    /// past `from`.
    fn near(&self, resource: usize, from: NaiveDateTime, until: NaiveDateTime) -> &[Hold] {
        let list = &self.holds[resource];
        let earliest = from - self.longest[resource];
        let low = list.partition_point(|hold| hold.start < earliest);
        let high = list.partition_point(|hold| hold.start < until);
        &list[low..high.max(low)]
    }

    /// The holds by other trains on what `need` asks for that are released
    /// after `when` and start within the horizon. A stop with alternative
    /// platforms is held only while every one is held at `when`; the
    /// group's hold then runs from the latest start to the earliest
    /// release, by the train that releases first.
    fn candidates(
        &self,
        need: &Need,
        when: NaiveDateTime,
        other: &impl Fn(usize) -> bool,
    ) -> Vec<Candidate> {
        let horizon = when + Duration::seconds(HORIZON_S);
        let held = |resource: usize| {
            self.near(resource, when, horizon)
                .iter()
                .filter(move |hold| hold.release > when && other(hold.journey))
                .map(move |&hold| Candidate { hold, resource })
        };
        match need {
            Need::Stop(platforms) if platforms.len() > 1 => {
                let taken: Option<Vec<Candidate>> = platforms
                    .iter()
                    .map(|&platform| {
                        held(platform)
                            .filter(|candidate| candidate.hold.start <= when)
                            .max_by_key(|candidate| candidate.hold.release)
                    })
                    .collect();
                taken
                    .and_then(|taken| {
                        let start = taken.iter().map(|c| c.hold.start).max()?;
                        let first_free = taken.into_iter().min_by_key(|c| c.hold.release)?;
                        Some(Candidate {
                            hold: Hold {
                                start,
                                ..first_free.hold
                            },
                            ..first_free
                        })
                    })
                    .into_iter()
                    .collect()
            }
            Need::Stop(platforms) => platforms
                .iter()
                .flat_map(|&platform| held(platform))
                .collect(),
            Need::Track(stretch) => held(*stretch).collect(),
        }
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
        let other = |j: usize| j != index && !turns_into(&journeys[j], journey);
        let candidates: Vec<Candidate> = block
            .needs
            .iter()
            .flat_map(|need| self.candidates(need, when, &other))
            .collect();
        let (until, blocker) = chain(&candidates, when)?;
        let wait = until - when;
        if wait <= Duration::zero() || wait >= Duration::seconds(HORIZON_S) {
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
        // A wait for a platform is at the platform's station.
        let platform = self.platform_of[blocker.resource];
        let (station1_idx, station2_idx) =
            platform.map_or((from.min(to), from.max(to)), |(station, _)| (station, station));
        Some(Conflict {
            position,
            station1_idx,
            station2_idx,
            segment1_times: Some((when, until)),
            segment2_times: Some((blocker.hold.start, blocker.hold.release)),
            platform_idx: platform.map(|(_, platform)| platform),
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
                &journeys[blocker.hold.journey],
            )
        })
    }
}

/// When a train reaching its signal at `when` can go on, and the hold it
/// waits for last: the holds taken before `when` block it, and so does every
/// later hold of a train already blocking it, as a train running ahead on
/// the path holds it until it has left it. `None` when nothing blocks it.
fn chain(candidates: &[Candidate], when: NaiveDateTime) -> Option<(NaiveDateTime, Candidate)> {
    let mut until = when;
    let mut by: HashSet<usize> = HashSet::new();
    let mut last = None;
    loop {
        let hit: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| {
                c.hold.start <= until
                    && until < c.hold.release
                    && (c.hold.start < when || by.contains(&c.hold.journey))
            })
            .collect();
        let Some(&&latest) = hit.iter().max_by_key(|c| c.hold.release) else {
            break;
        };
        until = latest.hold.release;
        last = Some(latest);
        by.extend(hit.iter().map(|c| c.hold.journey));
    }
    last.map(|latest| (until, latest))
}

/// Every train's holds on the stretches of track path blocks need: from
/// its head entering the stretch, or from passing its own signal when one
/// of its own path blocks covers part of the stretch, until its tail leaves.
fn track_holds(
    index: usize,
    journey: &TrainJourney,
    own: &[JourneyBlock],
    resources: &Resources,
    ctx: &ConflictContext,
    holds: &mut [Vec<Hold>],
) {
    let length_m = ctx
        .serializable_ctx
        .train_lengths_m
        .get(&journey.line_id)
        .copied();
    for k in 0..legs(journey) {
        let segment = &journey.segments[k];
        let Some(stretches) = resources
            .stretches
            .get(&(segment.edge_index, segment.track_index))
        else {
            continue;
        };
        let tail = tail_time(journey, k, length_m, ctx);
        let from = journey.station_times[k].0;
        for &(stretch, number) in stretches {
            let (head_in, head_out) = if from == stretch.from_node {
                (stretch.start, stretch.end)
            } else {
                (1.0 - stretch.end, 1.0 - stretch.start)
            };
            let reserved = own
                .iter()
                .filter(|block| {
                    block
                        .covers(k)
                        .is_some_and(|(start, end)| start.max(head_in) < end.min(head_out))
                })
                .map(|block| block.when)
                .min();
            let arrive = time_at(journey, k, head_in);
            holds[number].push(Hold {
                start: reserved.map_or(arrive, |when| when.min(arrive)),
                release: time_at(journey, k, head_out) + tail,
                journey: index,
            });
        }
    }
}

/// Every train's holds on the platforms path blocks need: from its
/// arrival, or from passing its own signal when one of its own path blocks
/// runs through the station, until its tail has left the platform.
fn platform_holds(
    index: usize,
    journey: &TrainJourney,
    own: &[JourneyBlock],
    occupancies: &[PlatformOccupancy],
    resources: &Resources,
    ctx: &ConflictContext,
    holds: &mut [Vec<Hold>],
) {
    let length_m = ctx
        .serializable_ctx
        .train_lengths_m
        .get(&journey.line_id)
        .copied();
    for ((stop, _), occupancy) in platform_stops(journey, ctx).zip(occupancies) {
        let key = (occupancy.station_idx, occupancy.platform_idx);
        let Some(&number) = resources.platforms.get(&key) else {
            continue;
        };
        let reserved = own
            .iter()
            .filter(|block| block.passes_stop(stop))
            .map(|block| block.when)
            .min();
        let (_, arrive, leave) = journey.station_times[stop];
        let release = if stop < legs(journey) {
            leave + tail_time(journey, stop, length_m, ctx)
        } else {
            leave
        };
        holds[number].push(Hold {
            start: reserved.map_or(arrive, |when| when.min(arrive)),
            release,
            journey: index,
        });
    }
}

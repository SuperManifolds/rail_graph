//! Platform occupancy and conflict detection.

use super::{meet, overlap_secs, ConflictContext, ConflictResults};
use crate::constants::BASE_MIDNIGHT;
use crate::train_journey::TrainJourney;
use crate::conflict::types::{Conflict, ConflictType};
use chrono::NaiveDateTime;
use std::collections::{HashMap, HashSet};

#[cfg(not(target_arch = "wasm32"))]
use super::timing;

pub(super) struct PlatformOccupancy {
    pub station_idx: usize,
    pub platform_idx: usize,
    pub time_start: NaiveDateTime,
    pub time_end: NaiveDateTime,
    pub timing_uncertain: bool,
    pub arrival_edge_index: Option<usize>,
    pub departure_edge_index: Option<usize>,
    // Actual arrival/departure without buffer (for visualization)
    pub actual_arrival: NaiveDateTime,
    pub actual_departure: NaiveDateTime,
    /// Platforms the train may use instead of `platform_idx` when it is taken.
    pub alternatives: Vec<usize>,
}

/// The stops of `journey` at a platform, in order: each one's position in
/// `station_times` and its station's display index. Junctions and nodes
/// without a display index have no platform.
pub(super) fn platform_stops<'a>(
    journey: &'a TrainJourney,
    ctx: &'a ConflictContext,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    journey
        .station_times
        .iter()
        .enumerate()
        .filter_map(|(i, (node_idx, _, _))| {
            let station_idx = ctx.index.display(*node_idx)?;
            // Junctions don't have platforms
            (!ctx.index.is_junction(*node_idx)).then_some((i, station_idx))
        })
}

/// Extract all platform occupancies from a journey
pub(super) fn extract_platform_occupancies(
    journey: &TrainJourney,
    ctx: &ConflictContext,
) -> Vec<PlatformOccupancy> {
    let mut occupancies = Vec::new();
    let buffer = ctx.minimum_separation;

    for (i, station_idx) in platform_stops(journey, ctx) {
        let (_, arrival_time, departure_time) = &journey.station_times[i];

        // Determine which platform this journey uses at this station
        // A train can only occupy ONE platform at a time during a stop
        // Priority: use arrival platform (where train stops), or departure platform if no arrival
        let (platform_idx, arrival_edge_index, alternatives) = if i > 0 && i - 1 < journey.segments.len() {
            // Not the first station: use the destination platform of the previous segment (arrival platform)
            // and capture the edge index the train arrived on
            let segment = &journey.segments[i - 1];
            (segment.destination_platform, Some(segment.edge_index), &segment.alternative_platforms.destination)
        } else if i < journey.segments.len() {
            // First station: use the origin platform of the current segment (departure platform)
            // No arrival edge since this is the origin
            let segment = &journey.segments[i];
            (segment.origin_platform, None, &segment.alternative_platforms.origin)
        } else {
            // Single station (no segments) - use platform 0, no arrival edge
            (0, None, &Vec::new())
        };

        let departure_edge_index = journey.segments.get(i).map(|s| s.edge_index);

        // Determine if this is the first or last station in the journey
        let is_first_station = i == 0;
        let is_last_station = i == journey.station_times.len() - 1;

        // Apply buffer only when NOT at journey start/end
        // - First station (journey start): no buffer before arrival
        // - Last station (journey end): no buffer after departure
        // - Middle stations: buffer on both sides
        let time_start = if is_first_station {
            *arrival_time
        } else {
            *arrival_time - buffer
        };

        let time_end = if is_last_station {
            *departure_time
        } else {
            *departure_time + buffer
        };

        occupancies.push(PlatformOccupancy {
            station_idx,
            platform_idx,
            time_start,
            time_end,
            timing_uncertain: journey.timing_inherited.get(i).copied().unwrap_or(false),
            arrival_edge_index,
            departure_edge_index,
            actual_arrival: *arrival_time,
            actual_departure: *departure_time,
            alternatives: alternatives.clone(),
        });
    }

    occupancies
}

/// Moves each stop at a station where some train has alternative platforms
/// to the first of its platform and alternatives that no train before it
/// holds, as NIMBY Rails dispatches them. Stops are taken in order of
/// arrival across all journeys. A stop whose platforms are all held keeps
/// its own, where the platform check reports it.
pub(super) fn assign_alternative_platforms(occupancies: &mut [Vec<PlatformOccupancy>]) {
    let stations: HashSet<usize> = occupancies
        .iter()
        .flatten()
        .filter(|occ| !occ.alternatives.is_empty())
        .map(|occ| occ.station_idx)
        .collect();
    if stations.is_empty() {
        return;
    }
    let mut stops: Vec<(usize, NaiveDateTime, usize, usize)> = occupancies
        .iter()
        .enumerate()
        .flat_map(|(journey, list)| {
            list.iter()
                .enumerate()
                .filter(|(_, occ)| stations.contains(&occ.station_idx))
                .map(move |(stop, occ)| (occ.station_idx, occ.time_start, journey, stop))
        })
        .collect();
    stops.sort_unstable();
    let mut held_until: HashMap<(usize, usize), NaiveDateTime> = HashMap::new();
    for (station, start, journey, stop) in stops {
        let occ = &mut occupancies[journey][stop];
        let free = |platform: &usize| {
            held_until
                .get(&(station, *platform))
                .is_none_or(|&end| end <= start)
        };
        let platform = std::iter::once(occ.platform_idx)
            .chain(occ.alternatives.iter().copied())
            .find(free)
            .unwrap_or(occ.platform_idx);
        occ.platform_idx = platform;
        let end = held_until.entry((station, platform)).or_insert(occ.time_end);
        *end = (*end).max(occ.time_end);
    }
}

/// Check for platform conflicts using pre-cached occupancies
pub(super) fn check_platform_conflicts_cached(
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    results: &mut ConflictResults,
    occupancies1: &[PlatformOccupancy],
    occupancies2: &[PlatformOccupancy],
    ctx: &ConflictContext,
) {
    #[cfg(not(target_arch = "wasm32"))]
    let compare_start = std::time::Instant::now();

    for occ1 in occupancies1 {
        for occ2 in occupancies2 {
            if occ1.station_idx != occ2.station_idx {
                continue;
            }

            if arrives_where_other_leaves(occ1, occ2) {
                check_dwell_meet(journey1, journey2, occ1, occ2, ctx, results);
                if ctx.is_full(results) {
                    return;
                }
            }

            if occ1.platform_idx != occ2.platform_idx {
                continue;
            }

            // Check if time ranges overlap
            if occ1.time_start < occ2.time_end && occ2.time_start < occ1.time_end {
                // Platform conflict detected
                let conflict_time = occ1.time_start.max(occ2.time_start);

                // Skip conflicts that occur before the week start (day -1 Sunday)
                if conflict_time < BASE_MIDNIGHT {
                    continue;
                }

                // If setting is enabled, skip conflicts where trains arrived from the same direction
                let same_direction = matches!((occ1.arrival_edge_index, occ2.arrival_edge_index), (Some(e1), Some(e2)) if e1 == e2);
                if ctx.ignore_same_direction_platform_conflicts && same_direction {
                    continue;
                }

                let timing_uncertain = occ1.timing_uncertain || occ2.timing_uncertain;

                results.conflicts.push(Conflict {
                    time: conflict_time,
                    position: 0.0, // Platform conflicts occur at a station, not between stations
                    station1_idx: occ1.station_idx,
                    station2_idx: occ1.station_idx,
                    journey1_id: journey1.train_number.clone(),
                    journey2_id: journey2.train_number.clone(),
                    conflict_type: ConflictType::PlatformViolation,
                    segment1_times: Some((occ1.time_start, occ1.time_end)),
                    segment2_times: Some((occ2.time_start, occ2.time_end)),
                    platform_idx: Some(occ1.platform_idx),
                    edge_index: None, // Platform conflicts don't involve edges
                    timing_uncertain,
                    actual1_times: Some((occ1.actual_arrival, occ1.actual_departure)),
                    actual2_times: Some((occ2.actual_arrival, occ2.actual_departure)),
                    line1_id: journey1.line_id,
                    line2_id: journey2.line_id,
                    forward1: journey1.is_forward,
                    forward2: journey2.is_forward,
                    overlap_s: overlap_secs(
                        (occ1.time_start, occ1.time_end),
                        (occ2.time_start, occ2.time_end),
                    ),
                });

                if ctx.is_full(results) {
                    return;
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    timing::add_duration(&timing::PLATFORM_COMPARE_TIME, compare_start.elapsed());
}

/// Whether one train arrives on the section the other leaves on.
fn arrives_where_other_leaves(occ1: &PlatformOccupancy, occ2: &PlatformOccupancy) -> bool {
    let meets = |arrival: Option<usize>, departure: Option<usize>| arrival.is_some() && arrival == departure;
    meets(occ1.arrival_edge_index, occ2.departure_edge_index)
        || meets(occ2.arrival_edge_index, occ1.departure_edge_index)
}

/// Two trains standing at one station at the same time, where one arrived on
/// the single-track section the other leaves on: they meet there. The meet
/// is checked like a crossing on single track.
fn check_dwell_meet(
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    occ1: &PlatformOccupancy,
    occ2: &PlatformOccupancy,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
) {
    let actual1 = (occ1.actual_arrival, occ1.actual_departure);
    let actual2 = (occ2.actual_arrival, occ2.actual_departure);
    if !(actual1.0 < actual2.1 && actual2.0 < actual1.1) {
        return;
    }
    let single_track_meet = |arrival: Option<usize>, departure: Option<usize>| {
        matches!((arrival, departure), (Some(a), Some(d)) if a == d && super::segment::is_single_track_bidirectional(ctx, a))
    };
    let meets = single_track_meet(occ1.arrival_edge_index, occ2.departure_edge_index)
        || single_track_meet(occ2.arrival_edge_index, occ1.departure_edge_index);
    if !meets {
        return;
    }
    let time = actual1.0.max(actual2.0);
    if time < BASE_MIDNIGHT {
        return;
    }
    let Some(problem) = meet::problem(
        ctx,
        occ1.station_idx,
        meet::MeetTrain { line: journey1.line_id, platform: occ1.platform_idx, alternatives: &[] },
        meet::MeetTrain { line: journey2.line_id, platform: occ2.platform_idx, alternatives: &[] },
        [
            occ1.arrival_edge_index,
            occ1.departure_edge_index,
            occ2.arrival_edge_index,
            occ2.departure_edge_index,
        ]
        .into_iter()
        .flatten(),
    ) else {
        return;
    };
    results.conflicts.push(Conflict {
        station1_idx: occ1.station_idx,
        station2_idx: occ1.station_idx,
        platform_idx: problem.platform(),
        timing_uncertain: occ1.timing_uncertain || occ2.timing_uncertain,
        actual1_times: Some(actual1),
        actual2_times: Some(actual2),
        overlap_s: overlap_secs(actual1, actual2),
        ..Conflict::between(ConflictType::InvalidMeet, time, journey1, journey2)
    });
}

/// Stops of one journey at platforms shorter than its train, when both
/// lengths are known and the context checks platform lengths. A stop is a
/// station where the train waits, or where its journey starts or ends.
pub(super) fn too_short_conflicts(
    journey: &TrainJourney,
    occupancies: &[PlatformOccupancy],
    ctx: &ConflictContext,
) -> Vec<Conflict> {
    if !ctx.serializable_ctx.check_platform_length {
        return Vec::new();
    }
    let Some(&train_length_m) = ctx.serializable_ctx.train_lengths_m.get(&journey.line_id) else {
        return Vec::new();
    };
    let last = occupancies.len().saturating_sub(1);
    occupancies
        .iter()
        .enumerate()
        .filter(|(i, occ)| *i == 0 || *i == last || occ.actual_departure > occ.actual_arrival)
        .map(|(_, occ)| occ)
        .filter(|occ| occ.actual_arrival >= BASE_MIDNIGHT)
        .filter(|occ| {
            ctx.index
                .station(occ.station_idx)
                .and_then(|station| station.platform_length_m(occ.platform_idx))
                .is_some_and(|platform_length_m| train_length_m > platform_length_m)
        })
        .map(|occ| Conflict {
            station1_idx: occ.station_idx,
            station2_idx: occ.station_idx,
            platform_idx: Some(occ.platform_idx),
            timing_uncertain: occ.timing_uncertain,
            actual1_times: Some((occ.actual_arrival, occ.actual_departure)),
            ..Conflict::between(ConflictType::PlatformTooShort, occ.actual_arrival, journey, journey)
        })
        .collect()
}

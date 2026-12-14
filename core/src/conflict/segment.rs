//! Segment conflict detection for track-based conflicts.

use super::{geometry, meet, overlap_secs, shared_track, ConflictContext, ConflictResults, JourneySegment};
use crate::conflict::types::{Conflict, ConflictType, StationCrossing};
use crate::constants::BASE_MIDNIGHT;
use crate::train_journey::TrainJourney;
use chrono::NaiveDateTime;

#[cfg(not(target_arch = "wasm32"))]
use super::timing;

/// Segment with pre-computed spatial bounds and edge info for faster checking
#[derive(Debug, Clone, Copy)]
pub(super) struct CachedSegment {
    pub segment: JourneySegment,
    pub idx_min: usize,
    pub idx_max: usize,
    pub edge_index: usize,
    pub track_index: usize,
    pub segment_idx: usize, // Index in journey.segments array for timing checks
}

/// Build a list of journey segments with resolved station indices and pre-computed bounds
pub(super) fn build_segment_list_with_bounds(journey: &TrainJourney, ctx: &ConflictContext) -> Vec<CachedSegment> {
    let mut segments = Vec::new();
    let mut prev: Option<(NaiveDateTime, usize)> = None;
    let mut segment_idx = 0;

    for (node_idx, arrival_time, departure_time) in &journey.station_times {
        let Some(station_idx) = ctx.index.display(*node_idx) else {
            continue;
        };

        if let Some((prev_departure_time, prev_idx)) = prev {
            // Get edge and track info from the journey segment
            let (edge_index, track_index) = if segment_idx < journey.segments.len() {
                let seg_info = &journey.segments[segment_idx];
                (seg_info.edge_index, seg_info.track_index)
            } else {
                (0, 0) // Fallback, should not happen in valid data
            };

            let segment = JourneySegment {
                time_start: prev_departure_time,
                time_end: *arrival_time,
                idx_start: prev_idx,
                idx_end: station_idx,
            };
            segments.push(CachedSegment {
                segment,
                idx_min: prev_idx.min(station_idx),
                idx_max: prev_idx.max(station_idx),
                edge_index,
                track_index,
                segment_idx,
            });
            segment_idx += 1;
        }
        prev = Some((*departure_time, station_idx));
    }

    segments
}

#[allow(clippy::similar_names)]
pub(super) fn check_segments_for_pair_cached(
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    segments1: &[CachedSegment],
    segments2: &[CachedSegment],
) {
    // Check all segment pairs using binary search to find overlapping ranges
    for cached1 in segments1 {
        let seg1 = &cached1.segment;

        // Binary search to find first segment in segments2 that could overlap with seg1
        // We're looking for the first segment where segment2.time_end >= seg1.time_start
        let start_idx = segments2.partition_point(|cached2| cached2.segment.time_end < seg1.time_start);

        // Iterate only through segments that could possibly overlap
        for cached2 in &segments2[start_idx..] {
            let seg2 = &cached2.segment;

            // If seg1 ends before seg2 starts, no more overlaps possible
            if seg1.time_end < seg2.time_start {
                break;
            }

            // Skip segments that are entirely before the week start (day -1 Sunday)
            // Only process conflicts that could occur during the current week
            if seg1.time_end < BASE_MIDNIGHT && seg2.time_end < BASE_MIDNIGHT {
                continue;
            }

            // Quick spatial overlap check before calling expensive function
            // This filters out ~50% of segment pairs that don't spatially overlap
            if cached1.idx_max <= cached2.idx_min || cached2.idx_max <= cached1.idx_min {
                continue;
            }

            // Early edge/track filtering - most segments are on different edges
            // Check if they're on the same edge OR reverse edges
            let same_edge = cached1.edge_index == cached2.edge_index;
            let reverse_edges = are_reverse_bidirectional_edges(
                ctx,
                cached1.edge_index,
                cached2.edge_index,
                cached1.track_index,
                cached2.track_index,
                (seg1.idx_start, seg1.idx_end),
                (seg2.idx_start, seg2.idx_end),
            );

            if !same_edge && !reverse_edges {
                continue; // Different edges, no conflict possible
            }

            // If same edge, must be same track
            if same_edge && cached1.track_index != cached2.track_index {
                continue; // Different tracks on same edge, no conflict
            }

            check_segment_pair(cached1, cached2, journey1, journey2, ctx, results);

            if ctx.is_full(results) {
                return;
            }
        }
    }
}

/// A segment on an edge the headway rule applies to, with what the follower
/// check compares without reading the segment.
#[derive(Debug, Clone, Copy)]
pub(super) struct HeadwaySegment {
    /// Position in the journey's segment list.
    pub position: usize,
    /// The edge and travel direction, as [`headway_key`] numbers them.
    pub key: usize,
    pub track: usize,
    /// When the train enters and leaves the segment, in milliseconds.
    pub occupation: (i64, i64),
    /// The occupation widened by the headway on both sides, in milliseconds.
    pub window: (i64, i64),
    /// Whether the train leaves the segment before the week starts.
    pub before_week: bool,
}

/// A time as milliseconds, for cheap comparisons.
fn millis(time: NaiveDateTime) -> i64 {
    time.and_utc().timestamp_millis()
}

/// The segments of `segments` on edges the headway rule applies to (not
/// single-track bidirectional), in time order; none when the headway
/// reaches nowhere (see `headway_reach`).
pub(super) fn headway_segments(
    segments: &[CachedSegment],
    ctx: &ConflictContext,
) -> Vec<HeadwaySegment> {
    let reach = ctx.headway_reach.num_milliseconds();
    if reach == 0 {
        return Vec::new();
    }
    segments
        .iter()
        .enumerate()
        .filter(|(_, cached)| !is_single_track_bidirectional(ctx, cached.edge_index))
        .map(|(position, cached)| {
            let (start, end) = (millis(cached.segment.time_start), millis(cached.segment.time_end));
            HeadwaySegment {
                position,
                key: headway_key(cached),
                track: cached.track_index,
                occupation: (start, end),
                window: (start - reach, end + reach),
                before_week: cached.segment.time_end < BASE_MIDNIGHT,
            }
        })
        .collect()
}

/// A number for a segment's edge and travel direction, at most
/// [`headway_key_bound`] of the edge.
pub(super) fn headway_key(cached: &CachedSegment) -> usize {
    cached.edge_index * 2 + usize::from(cached.segment.idx_start < cached.segment.idx_end)
}

/// The largest [`headway_key`] a segment on `edge` can have.
pub(super) fn headway_key_bound(edge: usize) -> usize {
    edge * 2 + 1
}

/// One journey's segments and its headway segments among them.
pub(super) type JourneySegments<'a> = (&'a [CachedSegment], &'a [HeadwaySegment]);

/// Same-direction followers on one track of an edge the headway rule
/// applies to whose occupations do not overlap in time but come within the
/// headway of each other. Pairs that overlap in time are checked by
/// [`check_segments_for_pair_cached`]. Both lists are in time order, so one
/// pass over each finds every pair.
pub(super) fn check_followers_apart(
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    (segments1, headway1): JourneySegments,
    (segments2, headway2): JourneySegments,
) {
    let mut start = 0;
    for follower1 in headway1 {
        let (window_start, window_end) = follower1.window;
        while headway2
            .get(start)
            .is_some_and(|follower2| follower2.occupation.1 < window_start)
        {
            start += 1;
        }
        for follower2 in &headway2[start..] {
            if window_end < follower2.occupation.0 {
                break;
            }
            if !follows_apart(follower1, follower2) {
                continue;
            }
            let cached1 = &segments1[follower1.position];
            let cached2 = &segments2[follower2.position];
            check_headway(cached1, cached2, journey1, journey2, ctx, results);
            if ctx.is_full(results) {
                return;
            }
        }
    }
}

/// Whether two segments run the same way on one track of one edge without
/// overlapping in time, in the current week.
fn follows_apart(follower1: &HeadwaySegment, follower2: &HeadwaySegment) -> bool {
    let ((start1, end1), (start2, end2)) = (follower1.occupation, follower2.occupation);
    follower1.key == follower2.key
        && follower1.track == follower2.track
        && !(start1 <= end2 && start2 <= end1)
        && !(follower1.before_week && follower2.before_week)
}

/// Check if timing is uncertain for a segment using direct indexing (O(1))
/// For a segment at index `seg_idx`, the destination station is at `station_times[seg_idx + 1]`
fn has_inherited_timing_at_segment(journey: &TrainJourney, seg_idx: usize) -> bool {
    // The destination station of segment[seg_idx] is at station_times[seg_idx + 1]
    journey.timing_inherited.get(seg_idx + 1).copied().unwrap_or(false)
}

/// Whether two segments run the same way between their stations.
fn same_direction(segment1: &JourneySegment, segment2: &JourneySegment) -> bool {
    (segment1.idx_start < segment1.idx_end && segment2.idx_start < segment2.idx_end)
        || (segment1.idx_start > segment1.idx_end && segment2.idx_start > segment2.idx_end)
}

/// Whether one of two trains running the same way on a segment passes the
/// other on it: it enters after the other and leaves before it.
fn passes(segment1: &JourneySegment, segment2: &JourneySegment) -> bool {
    let entry = segment1.time_start.cmp(&segment2.time_start);
    let exit = segment1.time_end.cmp(&segment2.time_end);
    entry.is_ne() && exit.is_ne() && entry != exit
}

/// Where the time-distance lines of two segments cross, if they do.
fn intersect(segment1: &JourneySegment, segment2: &JourneySegment) -> Option<geometry::Intersection> {
    geometry::calculate_intersection(
        segment1.time_start,
        segment1.time_end,
        segment1.idx_start,
        segment1.idx_end,
        segment2.time_start,
        segment2.time_end,
        segment2.idx_start,
        segment2.idx_end,
    )
}

fn check_segment_pair(
    cached1: &CachedSegment,
    cached2: &CachedSegment,
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::atomic::Ordering;
        timing::SEGMENT_PAIR_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    let segment1 = &cached1.segment;
    let segment2 = &cached2.segment;

    let same_direction = same_direction(segment1, segment2);

    // One train passing another on track both run on can't happen anywhere
    // on the section, near a station or not, single track or double. The
    // train passed comes first, the one passing it second. A pass off that
    // track leaves the two following each other on it.
    if same_direction && passes(segment1, segment2) {
        let Some(intersection) = shared_track::pass((cached1, journey1), (cached2, journey2), ctx) else {
            check_close_following(cached1, cached2, journey1, journey2, ctx, results);
            return;
        };
        let (passed, passing) = if segment1.time_start < segment2.time_start {
            ((cached1, journey1), (cached2, journey2))
        } else {
            ((cached2, journey2), (cached1, journey1))
        };
        push_section_conflict(ConflictType::Overtaking, &intersection, (passed.0, passing.0), (passed.1, passing.1), results);
        return;
    }

    let is_single_track = is_single_track_bidirectional(ctx, cached1.edge_index);

    // For same-direction on single-track, check block occupancy (block violation)
    if same_direction && is_single_track {
        check_single_track_follow(cached1, cached2, journey1, journey2, ctx, results);
        return;
    }

    // For all other cases, calculate geometric intersection
    #[cfg(not(target_arch = "wasm32"))]
    let intersection_start = std::time::Instant::now();

    let Some(intersection) = intersect(segment1, segment2) else {
        if same_direction {
            check_headway(cached1, cached2, journey1, journey2, ctx, results);
        }
        return;
    };

    #[cfg(not(target_arch = "wasm32"))]
    timing::add_duration(&timing::INTERSECTION_TIME, intersection_start.elapsed());

    // Check if crossing happens very close to a station
    let station_times = [
        segment1.time_start,
        segment1.time_end,
        segment2.time_start,
        segment2.time_end,
    ];
    if geometry::is_near_station(&intersection, &station_times, ctx.station_margin) {
        // This is a successful station crossing - add it to the list (if in current week)
        // Skip crossings that occur before the week start (day -1 Sunday)
        if intersection.time >= BASE_MIDNIGHT {
            let times_with_idx = [
                (segment1.time_start, segment1.idx_start),
                (segment1.time_end, segment1.idx_end),
                (segment2.time_start, segment2.idx_start),
                (segment2.time_end, segment2.idx_end),
            ];
            let station_idx = geometry::find_nearest_station(&intersection, &times_with_idx, segment1.idx_start);
            results.station_crossings.push(StationCrossing {
                time: intersection.time,
                station_idx,
                journey1_id: journey1.train_number.clone(),
                journey2_id: journey2.train_number.clone(),
            });
            if is_single_track {
                let meet = Meet { station_idx, time: intersection.time };
                check_crossing_meet(cached1, cached2, journey1, journey2, meet, ctx, results);
            }
        }
        if same_direction {
            check_headway(cached1, cached2, journey1, journey2, ctx, results);
        }

        return;
    }

    // Determine conflict type based on track type
    let conflict_type = if is_single_track {
        ConflictType::BlockViolation
    } else if same_direction {
        ConflictType::Overtaking
    } else {
        ConflictType::HeadOn
    };
    push_section_conflict(conflict_type, &intersection, (cached1, cached2), (journey1, journey2), results);
}

/// Report two trains meeting on a section where their time-distance lines
/// cross, unless that is before the week starts (day -1 Sunday).
fn push_section_conflict(
    conflict_type: ConflictType,
    intersection: &geometry::Intersection,
    (cached1, cached2): (&CachedSegment, &CachedSegment),
    (journey1, journey2): (&TrainJourney, &TrainJourney),
    results: &mut ConflictResults,
) {
    if intersection.time < BASE_MIDNIGHT {
        return;
    }
    // Store segment timing for all conflict types (BlockViolation, HeadOn, Overtaking).
    // This enables block visualization when hovering over any conflict, showing
    // the time ranges when each train occupied the conflicting track segment.
    let times1 = (cached1.segment.time_start, cached1.segment.time_end);
    let times2 = (cached2.segment.time_start, cached2.segment.time_end);
    results.conflicts.push(Conflict {
        position: intersection.position,
        station1_idx: cached1.idx_min,
        station2_idx: cached1.idx_max,
        segment1_times: Some(times1),
        segment2_times: Some(times2),
        edge_index: Some(cached1.edge_index),
        timing_uncertain: pair_timing_uncertain(cached1, cached2, journey1, journey2),
        overlap_s: overlap_secs(times1, times2),
        ..Conflict::between(conflict_type, intersection.time, journey1, journey2)
    });
}

fn pair_timing_uncertain(
    cached1: &CachedSegment,
    cached2: &CachedSegment,
    journey1: &TrainJourney,
    journey2: &TrainJourney,
) -> bool {
    has_inherited_timing_at_segment(journey1, cached1.segment_idx)
        || has_inherited_timing_at_segment(journey2, cached2.segment_idx)
}

/// Where two same-direction trains first hold one block of an edge at once.
struct SharedBlock {
    /// When the second train enters the first block both hold.
    time: NaiveDateTime,
    /// Where that block starts, as a fraction of the edge from where the
    /// trains enter it.
    entry_fraction: f64,
    /// The longest time both hold any one block, in seconds.
    overlap_s: i64,
}

/// The block ends a train meets on its segment's edge and track, when the
/// edge has blocks that way.
fn block_fractions<'a>(ctx: &'a ConflictContext, cached: &CachedSegment) -> Option<&'a [f64]> {
    ctx.index
        .blocks(cached.edge_index)?
        .fractions(cached.track_index, cached.segment.idx_start)
}

/// A segment's duration scaled by a fraction between 0 and 1.
pub(super) fn scale(duration: std::time::Duration, fraction: f64) -> chrono::Duration {
    chrono::Duration::from_std(duration.mul_f64(fraction)).unwrap_or_else(|_| chrono::Duration::zero())
}

/// When a train holds each block of its segment, entering and leaving each
/// at its average speed over the segment.
fn sub_block_times(segment: &JourneySegment, fractions: &[f64]) -> Vec<(NaiveDateTime, NaiveDateTime)> {
    let duration = (segment.time_end - segment.time_start).to_std().unwrap_or_default();
    let bounds: Vec<NaiveDateTime> = std::iter::once(segment.time_start)
        .chain(fractions.iter().map(|&f| segment.time_start + scale(duration, f)))
        .chain(std::iter::once(segment.time_end))
        .collect();
    bounds.windows(2).map(|pair| (pair[0], pair[1])).collect()
}

/// The first block two same-direction trains on one track hold at once.
/// Edges without blocks are one block.
fn shared_block(cached1: &CachedSegment, cached2: &CachedSegment, ctx: &ConflictContext) -> Option<SharedBlock> {
    let (segment1, segment2) = (&cached1.segment, &cached2.segment);
    let Some(fractions) = block_fractions(ctx, cached1) else {
        let times1 = (segment1.time_start, segment1.time_end);
        let times2 = (segment2.time_start, segment2.time_end);
        let overlaps = times1.0 < times2.1 && times2.0 < times1.1;
        return overlaps.then(|| SharedBlock {
            time: times1.0.max(times2.0),
            entry_fraction: 0.0,
            overlap_s: overlap_secs(times1, times2),
        });
    };
    let starts = std::iter::once(0.0).chain(fractions.iter().copied());
    let blocks1 = sub_block_times(segment1, fractions);
    let blocks2 = sub_block_times(segment2, fractions);
    let shared: Vec<_> = starts
        .zip(blocks1.iter().zip(&blocks2))
        .filter(|(_, (a, b))| a.0 < b.1 && b.0 < a.1)
        .collect();
    let (entry_fraction, (a, b)) = shared.first()?;
    Some(SharedBlock {
        time: a.0.max(b.0),
        entry_fraction: *entry_fraction,
        overlap_s: shared
            .iter()
            .map(|(_, (a, b))| overlap_secs(**a, **b))
            .max()
            .unwrap_or(0),
    })
}

/// Two trains in the same direction on single track: a block violation
/// when they hold one block at once.
fn check_single_track_follow(
    cached1: &CachedSegment,
    cached2: &CachedSegment,
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
) {
    if ctx.on_path_edge(journey1.line_id, journey2.line_id, cached1.edge_index) {
        check_close_following(cached1, cached2, journey1, journey2, ctx, results);
        return;
    }
    let (segment1, segment2) = (&cached1.segment, &cached2.segment);
    let Some(shared) = shared_block(cached1, cached2, ctx) else {
        return;
    };
    // Two trains on same single-track block at same time, same direction = block violation
    // Conflict occurs when the trailing train enters while leading train is still in block
    let conflict_time = shared.time;

    // Skip conflicts that occur before the week start (day -1 Sunday)
    if conflict_time < BASE_MIDNIGHT {
        return;
    }

    // Calculate where the leading train is when the trailing train enters
    let (leading_start, leading_end) = if segment1.time_start < segment2.time_start {
        (segment1.time_start, segment1.time_end)
    } else {
        (segment2.time_start, segment2.time_end)
    };

    // Calculate progress of leading train at conflict time
    // Break down durations to avoid precision loss in i64 to f64 conversion
    let duration = leading_end - leading_start;
    let elapsed = conflict_time - leading_start;

    let mut position = if duration.num_milliseconds() > 0 {
        // Use floating point division on Duration to avoid precision loss
        // Casts truncate for very large durations, but are correct for typical journey segments
        #[allow(clippy::cast_possible_truncation)]
        let elapsed_secs = f64::from(elapsed.num_seconds() as i32);
        #[allow(clippy::cast_possible_truncation)]
        let elapsed_subsec_ms = f64::from((elapsed.num_milliseconds() % 1000) as i32);
        #[allow(clippy::cast_possible_truncation)]
        let duration_secs = f64::from(duration.num_seconds() as i32);
        #[allow(clippy::cast_possible_truncation)]
        let duration_subsec_ms = f64::from((duration.num_milliseconds() % 1000) as i32);

        let elapsed_total = elapsed_secs + elapsed_subsec_ms / 1000.0;
        let duration_total = duration_secs + duration_subsec_ms / 1000.0;

        (elapsed_total / duration_total).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // If traveling backward (from higher to lower index), invert position
    // because rendering expects position relative to seg1_min -> seg1_max
    let traveling_backward = segment1.idx_start > segment1.idx_end;
    if traveling_backward {
        position = 1.0 - position;
    }

    results.conflicts.push(Conflict {
        position,
        station1_idx: cached1.idx_min,
        station2_idx: cached1.idx_max,
        segment1_times: Some((segment1.time_start, segment1.time_end)),
        segment2_times: Some((segment2.time_start, segment2.time_end)),
        edge_index: Some(cached1.edge_index),
        timing_uncertain: pair_timing_uncertain(cached1, cached2, journey1, journey2),
        overlap_s: shared.overlap_s,
        ..Conflict::between(ConflictType::BlockViolation, conflict_time, journey1, journey2)
    });
}

/// Where two trains following on one track are too close: the time, the
/// place as a fraction of the edge from where they enter, and the seconds
/// short of the headway.
fn headway_shortfall(
    cached1: &CachedSegment,
    cached2: &CachedSegment,
    ctx: &ConflictContext,
) -> Option<(NaiveDateTime, f64, i64)> {
    if block_fractions(ctx, cached1).is_some() {
        let shared = shared_block(cached1, cached2, ctx)?;
        return Some((shared.time, shared.entry_fraction, shared.overlap_s));
    }
    let (segment1, segment2) = (&cached1.segment, &cached2.segment);
    let headway = ctx.minimum_headway;
    let entry_gap = (segment1.time_start - segment2.time_start).abs();
    if entry_gap < headway {
        let time = segment1.time_start.max(segment2.time_start);
        return Some((time, 0.0, (headway - entry_gap).num_seconds()));
    }
    let exit_gap = (segment1.time_end - segment2.time_end).abs();
    (exit_gap < headway).then(|| {
        let time = segment1.time_end.max(segment2.time_end);
        (time, 1.0, (headway - exit_gap).num_seconds())
    })
}

/// Two trains in the same direction on one track of an edge that is not
/// single track: a headway conflict when they enter or leave closer than
/// the minimum headway, or, on an edge with blocks, hold one block at once.
fn check_headway(
    cached1: &CachedSegment,
    cached2: &CachedSegment,
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
) {
    if ctx.on_path_edge(journey1.line_id, journey2.line_id, cached1.edge_index) {
        check_close_following(cached1, cached2, journey1, journey2, ctx, results);
        return;
    }
    let Some((time, entry_fraction, overlap_s)) = headway_shortfall(cached1, cached2, ctx) else {
        return;
    };
    // Positions run from the lower station index to the higher one
    let position = if cached1.segment.idx_start < cached1.segment.idx_end {
        entry_fraction
    } else {
        1.0 - entry_fraction
    };
    push_headway((cached1, cached2), (journey1, journey2), (time, position, overlap_s), results);
}

/// Two trains in the same direction on an edge inside a path block of
/// either's line: the path block check judges signalled track, so only
/// the open track both run on is checked against the minimum headway.
fn check_close_following(
    cached1: &CachedSegment,
    cached2: &CachedSegment,
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
) {
    let Some((at, short_s)) =
        shared_track::close_following((cached1, journey1), (cached2, journey2), ctx, ctx.minimum_headway)
    else {
        return;
    };
    push_headway((cached1, cached2), (journey1, journey2), (at.time, at.position, short_s), results);
}

/// Report a headway conflict at `time` and `position` (from the edge's
/// lower station index), `overlap_s` short of the headway, unless that is
/// before the week starts.
fn push_headway(
    (cached1, cached2): (&CachedSegment, &CachedSegment),
    (journey1, journey2): (&TrainJourney, &TrainJourney),
    (time, position, overlap_s): (NaiveDateTime, f64, i64),
    results: &mut ConflictResults,
) {
    if time < BASE_MIDNIGHT {
        return;
    }
    let (segment1, segment2) = (&cached1.segment, &cached2.segment);
    results.conflicts.push(Conflict {
        position,
        station1_idx: cached1.idx_min,
        station2_idx: cached1.idx_max,
        segment1_times: Some((segment1.time_start, segment1.time_end)),
        segment2_times: Some((segment2.time_start, segment2.time_end)),
        edge_index: Some(cached1.edge_index),
        timing_uncertain: pair_timing_uncertain(cached1, cached2, journey1, journey2),
        overlap_s,
        ..Conflict::between(ConflictType::Headway, time, journey1, journey2)
    });
}

/// A crossing of two trains at a station.
#[derive(Debug, Clone, Copy)]
struct Meet {
    station_idx: usize,
    time: NaiveDateTime,
}

/// A train of `journey` at one end of its segment, at the platform it uses
/// there with that platform's alternatives.
fn meet_train<'a>(journey: &'a TrainJourney, cached: &CachedSegment, station_idx: usize) -> meet::MeetTrain<'a> {
    let at_end = cached.segment.idx_end == station_idx;
    let (platform, alternatives) = journey.segments.get(cached.segment_idx).map_or((0, &[][..]), |segment| {
        if at_end {
            (segment.destination_platform, &segment.alternative_platforms.destination[..])
        } else {
            (segment.origin_platform, &segment.alternative_platforms.origin[..])
        }
    });
    meet::MeetTrain { line: journey.line_id, platform, alternatives }
}

/// The edges a train uses at the station at one end of its segment: the
/// segment's own edge and the edge of the journey's segment on the other
/// side of that station, if any.
fn edges_at(journey: &TrainJourney, cached: &CachedSegment, station_idx: usize) -> [Option<usize>; 2] {
    let neighbour = if cached.segment.idx_end == station_idx {
        cached.segment_idx.checked_add(1)
    } else {
        cached.segment_idx.checked_sub(1)
    };
    let other = neighbour
        .and_then(|segment_idx| journey.segments.get(segment_idx))
        .map(|segment| segment.edge_index);
    [Some(cached.edge_index), other]
}

/// Two trains crossing at a station on single track: an invalid meet when
/// the station cannot hold both of them.
fn check_crossing_meet(
    cached1: &CachedSegment,
    cached2: &CachedSegment,
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    meet: Meet,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
) {
    let Some(problem) = meet::problem(
        ctx,
        meet.station_idx,
        meet_train(journey1, cached1, meet.station_idx),
        meet_train(journey2, cached2, meet.station_idx),
        edges_at(journey1, cached1, meet.station_idx)
            .into_iter()
            .chain(edges_at(journey2, cached2, meet.station_idx))
            .flatten(),
    ) else {
        return;
    };
    let times1 = (cached1.segment.time_start, cached1.segment.time_end);
    let times2 = (cached2.segment.time_start, cached2.segment.time_end);
    results.conflicts.push(Conflict {
        station1_idx: meet.station_idx,
        station2_idx: meet.station_idx,
        segment1_times: Some(times1),
        segment2_times: Some(times2),
        platform_idx: problem.platform(),
        timing_uncertain: pair_timing_uncertain(cached1, cached2, journey1, journey2),
        overlap_s: overlap_secs(times1, times2),
        ..Conflict::between(ConflictType::InvalidMeet, meet.time, journey1, journey2)
    });
}

/// Check if two edges are reverse edges connecting the same stations with bidirectional tracks
fn are_reverse_bidirectional_edges(
    ctx: &ConflictContext,
    edge1_index: usize,
    edge2_index: usize,
    track1_index: usize,
    track2_index: usize,
    seg1: (usize, usize),
    seg2: (usize, usize),
) -> bool {
    let (seg1_start, seg1_end) = seg1;
    let (seg2_start, seg2_end) = seg2;

    // Check if the segments connect the same stations in reverse order
    // seg1 goes from seg1_start to seg1_end
    // seg2 goes from seg2_start to seg2_end
    // They're reverse if seg1_start == seg2_end AND seg1_end == seg2_start
    let connects_reverse = seg1_start == seg2_end && seg1_end == seg2_start;

    if !connects_reverse {
        return false;
    }

    // Both must be using the same track index
    if track1_index != track2_index {
        return false;
    }

    // For reverse edges to conflict, they must be on tracks that allow bidirectional travel
    // This only applies to single-track bidirectional sections, not double-track sections

    // Check if both tracks are bidirectional (single-track case)
    ctx.index.is_bidirectional(edge1_index, track1_index)
        && ctx.index.is_bidirectional(edge2_index, track2_index)
}

/// Check if an edge has only 1 bidirectional track (single-track section)
pub(super) fn is_single_track_bidirectional(ctx: &ConflictContext, edge_index: usize) -> bool {
    ctx.index.is_single_track(edge_index)
}

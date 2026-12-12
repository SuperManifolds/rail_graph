mod geometry;
mod group;
pub(crate) mod junction;
mod meet;
mod platform;
mod segment;
mod types;

pub use group::{ConflictGroup, ConflictGroups};
pub use types::{
    BlockCuts, Conflict, ConflictType, EdgeBlocks, JunctionBranch, SerializableConflictContext,
    StationCrossing, StationInfo, DEFAULT_MAX_CONFLICTS,
};
use junction::JunctionPassage;
use platform::PlatformOccupancy;
use segment::CachedSegment;

use crate::train_journey::TrainJourney;
use chrono::NaiveDateTime;
use std::collections::HashMap;

// Conflict detection constants
#[cfg(test)]
const STATION_MARGIN: chrono::Duration = chrono::Duration::seconds(30);
#[cfg(test)]
const PLATFORM_BUFFER: chrono::Duration = chrono::Duration::seconds(30);

/// Bitmap for fast set intersection checks of stations, or of the (edge,
/// direction) pairs a journey's headway segments use.
/// Dynamically sized based on max station index.
/// Intersection check is O(words) bitwise ops vs `HashSet`'s O(min(n,m)) iteration.
#[derive(Clone)]
struct StationBitmap {
    words: Vec<u64>,
}

impl StationBitmap {
    fn new(max_station_idx: usize) -> Self {
        let num_words = (max_station_idx / 64) + 1;
        Self {
            words: vec![0; num_words],
        }
    }

    #[inline]
    fn insert(&mut self, station_idx: usize) {
        let word = station_idx / 64;
        let bit = station_idx % 64;
        if word < self.words.len() {
            self.words[word] |= 1 << bit;
        }
    }

    /// Returns true if the two bitmaps share at least one station
    #[inline]
    fn intersects(&self, other: &Self) -> bool {
        let len = self.words.len().min(other.words.len());
        for i in 0..len {
            if self.words[i] & other.words[i] != 0 {
                return true;
            }
        }
        false
    }
}

struct ConflictResults {
    conflicts: Vec<Conflict>,
    station_crossings: Vec<StationCrossing>,
}

/// Seconds two time ranges overlap, or 0 when they don't.
fn overlap_secs(
    a: (NaiveDateTime, NaiveDateTime),
    b: (NaiveDateTime, NaiveDateTime),
) -> i64 {
    (a.1.min(b.1) - a.0.max(b.0)).num_seconds().max(0)
}

#[derive(Debug, Clone, Copy)]
struct JourneySegment {
    time_start: NaiveDateTime,
    time_end: NaiveDateTime,
    idx_start: usize,
    idx_end: usize,
}

struct ConflictContext<'a> {
    station_indices: HashMap<petgraph::stable_graph::NodeIndex, usize>,
    serializable_ctx: &'a SerializableConflictContext,
    station_margin: chrono::Duration,
    minimum_separation: chrono::Duration,
    ignore_same_direction_platform_conflicts: bool,
    minimum_headway: chrono::Duration,
    /// See [`headway_reach`].
    headway_reach: chrono::Duration,
    junction_clearance: chrono::Duration,
    max_conflicts: usize,
}

impl<'a> ConflictContext<'a> {
    /// The detector's view of `serializable_ctx`, stopping after
    /// `max_conflicts` conflicts.
    fn new(serializable_ctx: &'a SerializableConflictContext, max_conflicts: usize) -> Self {
        Self {
            station_indices: serializable_ctx
                .station_indices
                .iter()
                .map(|(&k, &v)| (petgraph::stable_graph::NodeIndex::new(k), v))
                .collect(),
            serializable_ctx,
            station_margin: chrono::Duration::seconds(serializable_ctx.station_margin_secs),
            minimum_separation: chrono::Duration::seconds(serializable_ctx.minimum_separation_secs),
            ignore_same_direction_platform_conflicts: serializable_ctx
                .ignore_same_direction_platform_conflicts,
            minimum_headway: chrono::Duration::seconds(serializable_ctx.minimum_headway_secs),
            headway_reach: headway_reach(serializable_ctx),
            junction_clearance: chrono::Duration::seconds(serializable_ctx.junction_clearance_secs),
            max_conflicts,
        }
    }

    fn is_full(&self, results: &ConflictResults) -> bool {
        results.conflicts.len() >= self.max_conflicts
    }
}

/// How far apart in time two occupations of one track can be and still
/// break the headway: the minimum headway, or nothing when it is negative
/// or no edge has a track the headway rule applies to.
fn headway_reach(ctx: &SerializableConflictContext) -> chrono::Duration {
    let applies = ctx
        .edge_info
        .values()
        .any(|&(single_bidirectional, _)| !single_bidirectional);
    if applies {
        chrono::Duration::seconds(ctx.minimum_headway_secs.max(0))
    } else {
        chrono::Duration::zero()
    }
}

mod timing {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    pub static PLATFORM_TIME: AtomicU64 = AtomicU64::new(0);
    pub static PLATFORM_EXTRACT_TIME: AtomicU64 = AtomicU64::new(0);
    pub static PLATFORM_COMPARE_TIME: AtomicU64 = AtomicU64::new(0);
    pub static SEGMENT_TIME: AtomicU64 = AtomicU64::new(0);
    pub static SEGMENT_PAIR_CALLS: AtomicU64 = AtomicU64::new(0);
    pub static LOOKUP_TIME: AtomicU64 = AtomicU64::new(0);
    pub static INTERSECTION_TIME: AtomicU64 = AtomicU64::new(0);

    #[inline]
    #[allow(clippy::cast_possible_truncation)]
    pub fn add_duration(counter: &AtomicU64, duration: Duration) {
        counter.fetch_add(duration.as_nanos() as u64, Ordering::Relaxed);
    }
}

#[must_use]
pub fn detect_line_conflicts(
    train_journeys: &[TrainJourney],
    serializable_ctx: &SerializableConflictContext,
) -> (Vec<Conflict>, Vec<StationCrossing>) {
    let total_start = std::time::Instant::now();

    let mut results = ConflictResults {
        conflicts: Vec::new(),
        station_crossings: Vec::new(),
    };

    // Convert serializable station_indices back to NodeIndex keys for internal use
    let setup_start = std::time::Instant::now();

    let ctx = ConflictContext::new(serializable_ctx, serializable_ctx.max_conflicts);

    {
        let setup_time = setup_start.elapsed();
        log::debug!("Setup time: {setup_time:?}");
    }

    detect_conflicts_sweep_line(train_journeys, &ctx, &mut results, |_| {});

    {
        use std::sync::atomic::Ordering;

        let total_time = total_start.elapsed();
        log::debug!("Total detection time: {total_time:?}");
        log::debug!("Found {} conflicts, {} crossings from {} journeys", results.conflicts.len(), results.station_crossings.len(), train_journeys.len());

        // Print detailed timing breakdown
        log::debug!("=== Detailed Timing Breakdown ===");

        let platform_ns = timing::PLATFORM_TIME.load(Ordering::Relaxed);
        let segment_ns = timing::SEGMENT_TIME.load(Ordering::Relaxed);
        let segment_pair_calls = timing::SEGMENT_PAIR_CALLS.load(Ordering::Relaxed);
        let lookup_ns = timing::LOOKUP_TIME.load(Ordering::Relaxed);
        let intersection_ns = timing::INTERSECTION_TIME.load(Ordering::Relaxed);

        let platform_extract_ns = timing::PLATFORM_EXTRACT_TIME.load(Ordering::Relaxed);
        let platform_compare_ns = timing::PLATFORM_COMPARE_TIME.load(Ordering::Relaxed);

        #[allow(clippy::cast_precision_loss)]
        {
            log::debug!("Platform checks:     {:>10.3}ms", platform_ns as f64 / 1_000_000.0);
            log::debug!("  Extract occupancy: {:>10.3}ms", platform_extract_ns as f64 / 1_000_000.0);
            log::debug!("  Compare occupancy: {:>10.3}ms", platform_compare_ns as f64 / 1_000_000.0);
            log::debug!("Segment checks:      {:>10.3}ms", segment_ns as f64 / 1_000_000.0);
            log::debug!("  Segment pairs:     {segment_pair_calls:>10} calls");
            log::debug!("  HashMap lookups:   {:>10.3}ms", lookup_ns as f64 / 1_000_000.0);
            log::debug!("  Intersections:     {:>10.3}ms", intersection_ns as f64 / 1_000_000.0);
        }
        log::debug!("=================================");
    }

    (results.conflicts, results.station_crossings)
}

/// Detect every conflict between `train_journeys`, with no cap, and hand
/// each to `sink` once its journey pair has been checked. Nothing is kept,
/// so counting or grouping a whole week of a large network needs no memory
/// per conflict. Station crossings are dropped; `max_conflicts` of the
/// context does not apply.
pub fn detect_line_conflicts_into(
    train_journeys: &[TrainJourney],
    serializable_ctx: &SerializableConflictContext,
    mut sink: impl FnMut(Conflict),
) {
    let ctx = ConflictContext::new(serializable_ctx, usize::MAX);
    let mut results = ConflictResults {
        conflicts: Vec::new(),
        station_crossings: Vec::new(),
    };
    let mut flush = |results: &mut ConflictResults| {
        results.conflicts.drain(..).for_each(&mut sink);
        results.station_crossings.clear();
    };
    detect_conflicts_sweep_line(train_journeys, &ctx, &mut results, &mut flush);
    flush(&mut results);
}

/// Sweep-line algorithm for detecting conflicts in large datasets.
/// `pair_done` runs on the results after each journey's own conflicts and
/// after each journey pair, when no later check changes what is there.
#[inline]
#[allow(clippy::too_many_lines)]
fn detect_conflicts_sweep_line(
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    mut pair_done: impl FnMut(&mut ConflictResults),
) {
    // Sweep-line algorithm: sort journeys by start time, only compare overlapping ones
    // This gives us O(n * m) where m is the average number of overlapping journeys (much smaller than n)

    log::debug!("Using sweep-line algorithm ({} journeys)", train_journeys.len());

    let sort_start = std::time::Instant::now();

    // Create sorted index array with (start_time, end_time, index)
    let mut journey_times: Vec<(NaiveDateTime, NaiveDateTime, usize)> = train_journeys
        .iter()
        .enumerate()
        .filter_map(|(idx, journey)| {
            if let (Some((_, start, _)), Some((_, _, end))) =
                (journey.station_times.first(), journey.station_times.last()) {
                Some((*start, *end, idx))
            } else {
                None
            }
        })
        .collect();

    // Sort by start time
    journey_times.sort_by_key(|(start, _, _)| *start);

    {
        let sort_time = sort_start.elapsed();
        log::debug!("Sort time: {sort_time:?}");
    }

    let mut comparisons = 0;

    let comparison_start = std::time::Instant::now();

    // Pre-build all segment lookup maps and platform occupancies once
    let cache_start = std::time::Instant::now();

    // Get max station index for bitmap sizing
    let max_station_idx = ctx.station_indices.len();

    // Build platform occupancies and station bitmaps for each journey
    let platform_data: Vec<_> = train_journeys
        .iter()
        .map(|journey| {
            let occupancies = platform::extract_platform_occupancies(journey, ctx);
            // Build bitmap of stations for fast intersection check
            let mut stations = StationBitmap::new(max_station_idx);
            for occ in &occupancies {
                stations.insert(occ.station_idx);
            }
            (occupancies, stations)
        })
        .collect();
    let platform_occupancies: Vec<_> = platform_data.iter().map(|(occs, _)| occs).collect();
    let station_bitmaps: Vec<_> = platform_data.iter().map(|(_, bm)| bm).collect();

    // Stops at platforms shorter than the train, one list per journey
    let mut too_short: Vec<Vec<Conflict>> = train_journeys
        .iter()
        .zip(&platform_occupancies)
        .map(|(journey, occupancies)| platform::too_short_conflicts(journey, occupancies, ctx))
        .collect();

    // Passages through flat junctions, in travel order, one list per journey
    let junction_passages: Vec<Vec<JunctionPassage>> = train_journeys
        .iter()
        .map(|journey| junction::extract_passages(journey, ctx))
        .collect();

    let max_headway_key = ctx
        .serializable_ctx
        .edge_info
        .keys()
        .max()
        .map_or(0, |&edge| segment::headway_key_bound(edge));

    // Pre-build segment lists with resolved indices and pre-computed bounds for all journeys
    // Also build station pair sets for quick edge-sharing checks
    let segment_data: Vec<_> = train_journeys
        .iter()
        .map(|journey| {
            let segments = segment::build_segment_list_with_bounds(journey, ctx);
            // Build set of station pairs (as sorted tuples) for fast intersection check
            let station_pairs: std::collections::HashSet<(usize, usize)> = segments
                .iter()
                .map(|seg| {
                    let a = seg.segment.idx_start;
                    let b = seg.segment.idx_end;
                    (a.min(b), a.max(b))
                })
                .collect();
            let headway = segment::headway_segments(&segments, ctx);
            // The (edge, direction) pairs of those, for a fast check of
            // whether two journeys can follow each other anywhere
            let mut headway_keys = StationBitmap::new(max_headway_key);
            for follower in &headway {
                headway_keys.insert(segment::headway_key(&segments[follower.position]));
            }
            (segments, station_pairs, (headway, headway_keys))
        })
        .collect();
    let segment_lists: Vec<_> = segment_data.iter().map(|(segs, _, _)| segs).collect();
    let station_pair_sets: Vec<_> = segment_data.iter().map(|(_, pairs, _)| pairs).collect();
    let headway_lists: Vec<_> = segment_data.iter().map(|(_, _, (headway, _))| headway).collect();
    let headway_key_sets: Vec<_> = segment_data.iter().map(|(_, _, (_, keys))| keys).collect();

    {
        let cache_time = cache_start.elapsed();
        log::debug!("Segment map & platform cache build time: {cache_time:?}");
    }

    let headway_reach = ctx.headway_reach;

    // For each journey, only compare with journeys that could overlap in time
    for i in 0..journey_times.len() {
        if ctx.is_full(results) {
            break;
        }

        let (start_i, end_i, idx_i) = journey_times[i];
        let reach_end_i = end_i + headway_reach;
        let room = ctx.max_conflicts - results.conflicts.len();
        let mut own = std::mem::take(&mut too_short[idx_i]);
        own.truncate(room);
        results.conflicts.append(&mut own);
        pair_done(results);
        if ctx.is_full(results) {
            break;
        }
        let journey_i = &train_journeys[idx_i];
        let plat_occ_i = &platform_occupancies[idx_i];
        let seg_list_i = segment_lists[idx_i];
        let station_pairs_i = station_pair_sets[idx_i];
        let stations_i = &station_bitmaps[idx_i];

        let followers_i = (seg_list_i.as_slice(), headway_lists[idx_i].as_slice());
        let headway_keys_i = headway_key_sets[idx_i];

        // Only check journeys that start before journey_i ends, or within the
        // headway after it, where a follower can still break the headway
        for (start_j, end_j, idx_j) in journey_times.iter().skip(i + 1) {

            // If journey j starts past that, no later journey can conflict
            if *start_j >= reach_end_i {
                break;
            }

            // Additional check: if journey i starts after journey j ends, skip
            if start_i >= *end_j {
                continue;
            }

            let journey_j = &train_journeys[*idx_j];
            let followers_j = (segment_lists[*idx_j].as_slice(), headway_lists[*idx_j].as_slice());

            let can_follow = headway_keys_i.intersects(headway_key_sets[*idx_j]);
            if *start_j >= end_i {
                // The journeys never run at once: only a follower within
                // the headway can conflict.
                if can_follow {
                    segment::check_followers_apart(
                        journey_i, journey_j, ctx, results, followers_i, followers_j,
                    );
                    pair_done(results);
                }
                if ctx.is_full(results) {
                    break;
                }
                continue;
            }

            let stations_j = &station_bitmaps[*idx_j];
            let station_pairs_j = station_pair_sets[*idx_j];

            // Early skip: if no shared stations AND no shared station pairs, no conflicts possible
            let shares_stations = stations_i.intersects(stations_j);
            let shares_station_pairs = !station_pairs_i.is_disjoint(station_pairs_j);

            if !shares_stations && !shares_station_pairs {
                continue;
            }

            comparisons += 1;

            let plat_occ_j = &platform_occupancies[*idx_j];
            let seg_list_j = segment_lists[*idx_j];
            check_journey_pair_with_all_cached(
                journey_i, journey_j, ctx, results,
                plat_occ_i, plat_occ_j, seg_list_i, seg_list_j,
                (&junction_passages[idx_i], &junction_passages[*idx_j]),
                shares_stations, shares_station_pairs,
            );
            if can_follow && !ctx.is_full(results) {
                segment::check_followers_apart(
                    journey_i, journey_j, ctx, results, followers_i, followers_j,
                );
            }
            pair_done(results);

            if ctx.is_full(results) {
                break;
            }
        }
    }

    {
        let comparison_time = comparison_start.elapsed();
        log::debug!("Comparison loop time: {comparison_time:?}");
        let n = train_journeys.len();
        let naive_comparisons = n.saturating_mul(n.saturating_sub(1)) / 2;
        log::debug!("Made {comparisons} comparisons (vs {naive_comparisons} for naive O(n²))");
    }
}

#[allow(clippy::too_many_arguments)]
fn check_journey_pair_with_all_cached(
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    plat_occ1: &[PlatformOccupancy],
    plat_occ2: &[PlatformOccupancy],
    seg_list1: &[CachedSegment],
    seg_list2: &[CachedSegment],
    passages: (&[JunctionPassage], &[JunctionPassage]),
    shares_stations: bool,
    shares_station_pairs: bool,
) {
    let first_of_pair = results.conflicts.len();

    // Check for platform conflicts only if journeys share stations
    if shares_stations {
        let platform_start = std::time::Instant::now();

        platform::check_platform_conflicts_cached(journey1, journey2, results, plat_occ1, plat_occ2, ctx);

        timing::add_duration(&timing::PLATFORM_TIME, platform_start.elapsed());
        drop_platform_violations_at_meets(&mut results.conflicts, first_of_pair);
    }

    // Skip segment comparison if journeys share no station pairs
    if !shares_station_pairs || ctx.is_full(results) {
        return;
    }

    segment::check_segments_for_pair_cached(journey1, journey2, ctx, results, seg_list1, seg_list2);
    drop_platform_violations_at_meets(&mut results.conflicts, first_of_pair);
    if ctx.is_full(results) {
        return;
    }

    // Conflicting junction movements always share the section on one side
    // of the junction, so they share a station pair.
    junction::check_junction_conflicts(journey1, journey2, ctx, results, passages.0, passages.1);
}

/// A meet where both trains stand at one platform is reported once, as an
/// invalid meet: drop the platform violations, among one pair's conflicts
/// from `first`, at the station and platform of an invalid meet whose time
/// falls in their occupation.
fn drop_platform_violations_at_meets(conflicts: &mut Vec<Conflict>, first: usize) {
    let meets: Vec<(usize, Option<usize>, NaiveDateTime)> = conflicts[first..]
        .iter()
        .filter(|c| c.conflict_type == ConflictType::InvalidMeet)
        .map(|c| (c.station1_idx, c.platform_idx, c.time))
        .collect();
    if meets.is_empty() {
        return;
    }
    let at_meet = |c: &Conflict| {
        let (Some(times1), Some(times2)) = (c.segment1_times, c.segment2_times) else {
            return false;
        };
        let (start, end) = (times1.0.min(times2.0), times1.1.max(times2.1));
        meets.iter().any(|&(station, platform, time)| {
            station == c.station1_idx
                && platform.is_none_or(|p| c.platform_idx == Some(p))
                && (start..=end).contains(&time)
        })
    };
    let mut pair = conflicts.split_off(first);
    pair.retain(|c| c.conflict_type != ConflictType::PlatformViolation || !at_meet(c));
    conflicts.append(&mut pair);
}

#[cfg(test)]
mod rule_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::BASE_DATE;
    use crate::models::{RailwayGraph, Stations, Tracks, Track, TrackDirection};
    use crate::train_journey::JourneySegment;

    const TEST_COLOR: &str = "#FF0000";
    const TEST_THICKNESS: f64 = 2.0;

    #[test]
    fn test_conflict_type_name() {
        let conflict = Conflict {
            time: BASE_DATE.and_hms_opt(12, 0, 0).expect("valid time"),
            position: 0.5,
            station1_idx: 0,
            station2_idx: 1,
            journey1_id: "J1".to_string(),
            journey2_id: "J2".to_string(),
            conflict_type: ConflictType::HeadOn,
            segment1_times: None,
            segment2_times: None,
            platform_idx: None,
            edge_index: Some(0),
            timing_uncertain: false,
            actual1_times: None,
            actual2_times: None,
            line1_id: uuid::Uuid::nil(),
            line2_id: uuid::Uuid::nil(),
            forward1: true,
            forward2: false,
            overlap_s: 0,
        };

        assert_eq!(conflict.type_name(), "Head-on Conflict");
    }

    #[test]
    fn test_conflict_format_message_head_on() {
        let mut graph = RailwayGraph::new();
        graph.add_or_get_station("Station 1".to_string());
        graph.add_or_get_station("Station 2".to_string());

        let conflict = Conflict {
            time: BASE_DATE.and_hms_opt(12, 0, 0).expect("valid time"),
            position: 0.5,
            station1_idx: 0,
            station2_idx: 1,
            journey1_id: "Train A".to_string(),
            journey2_id: "Train B".to_string(),
            conflict_type: ConflictType::HeadOn,
            segment1_times: None,
            segment2_times: None,
            platform_idx: None,
            edge_index: Some(0),
            timing_uncertain: false,
            actual1_times: None,
            actual2_times: None,
            line1_id: uuid::Uuid::nil(),
            line2_id: uuid::Uuid::nil(),
            forward1: true,
            forward2: false,
            overlap_s: 0,
        };

        let message = conflict.format_message("Station 1", "Station 2");
        assert_eq!(message, "Train A conflicts with Train B between Station 1 and Station 2");
    }

    #[test]
    fn test_conflict_format_message_platform() {
        let mut graph = RailwayGraph::new();
        let station_idx = graph.add_or_get_station("Central Station".to_string());

        // Add platforms to the station
        if let Some(station_node) = graph.graph.node_weight_mut(station_idx) {
            if let Some(station) = station_node.as_station_mut() {
                station.platforms = vec![
                    crate::models::Platform { name: "1".to_string(), length_m: None, arrive_from: Vec::new() },
                    crate::models::Platform { name: "2".to_string(), length_m: None, arrive_from: Vec::new() },
                ];
            }
        }

        let conflict = Conflict {
            time: BASE_DATE.and_hms_opt(12, 0, 0).expect("valid time"),
            position: 0.0,
            station1_idx: 0,
            station2_idx: 0,
            journey1_id: "Train A".to_string(),
            journey2_id: "Train B".to_string(),
            conflict_type: ConflictType::PlatformViolation,
            segment1_times: None,
            segment2_times: None,
            platform_idx: Some(1),
            edge_index: None,
            timing_uncertain: false,
            actual1_times: None,
            actual2_times: None,
            line1_id: uuid::Uuid::nil(),
            line2_id: uuid::Uuid::nil(),
            forward1: true,
            forward2: false,
            overlap_s: 0,
        };

        let message = conflict.format_message("Central Station", "Central Station");
        assert_eq!(message, "Train A conflicts with Train B at Central Station Platform ?");
    }

    #[test]
    fn test_conflict_format_message_overtaking() {
        let mut graph = RailwayGraph::new();
        graph.add_or_get_station("A".to_string());
        graph.add_or_get_station("B".to_string());

        let conflict = Conflict {
            time: BASE_DATE.and_hms_opt(12, 0, 0).expect("valid time"),
            position: 0.5,
            station1_idx: 0,
            station2_idx: 1,
            journey1_id: "Slow".to_string(),
            journey2_id: "Fast".to_string(),
            conflict_type: ConflictType::Overtaking,
            segment1_times: None,
            segment2_times: None,
            platform_idx: None,
            edge_index: Some(0),
            timing_uncertain: false,
            actual1_times: None,
            actual2_times: None,
            line1_id: uuid::Uuid::nil(),
            line2_id: uuid::Uuid::nil(),
            forward1: true,
            forward2: false,
            overlap_s: 0,
        };

        let message = conflict.format_message("A", "B");
        assert_eq!(message, "Fast overtakes Slow between A and B");
    }

    #[test]
    fn test_detect_line_conflicts_empty() {
        let graph = RailwayGraph::new();
        let journeys = vec![];

        let station_indices = HashMap::new();
        let ctx = SerializableConflictContext::from_graph(&graph, station_indices, STATION_MARGIN, PLATFORM_BUFFER, false);
        let (conflicts, crossings) = detect_line_conflicts(&journeys, &ctx);

        assert_eq!(conflicts.len(), 0);
        assert_eq!(crossings.len(), 0);
    }

    #[test]
    fn test_detect_line_conflicts_single_journey() {
        let mut graph = RailwayGraph::new();
        let idx1 = graph.add_or_get_station("A".to_string());
        let idx2 = graph.add_or_get_station("B".to_string());
        let edge = graph.add_track(idx1, idx2, vec![Track { direction: TrackDirection::Bidirectional }], None);

        let line_id = uuid::Uuid::new_v4();
        let journey = TrainJourney {
            id: uuid::Uuid::new_v4(),
            line_id,
            train_number: "Line 1 0001".to_string(),
            departure_time: BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"),
            station_times: vec![
                (idx1, BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"), BASE_DATE.and_hms_opt(8, 1, 0).expect("valid time")),
                (idx2, BASE_DATE.and_hms_opt(8, 10, 0).expect("valid time"), BASE_DATE.and_hms_opt(8, 11, 0).expect("valid time")),
            ],
            segments: vec![JourneySegment {
                edge_index: edge.index(),
                track_index: 0,
                origin_platform: 0,
                destination_platform: 0,
            }],
            color: TEST_COLOR.to_string(),
            thickness: TEST_THICKNESS,
            route_start_node: Some(idx1),
            route_end_node: Some(idx2),
            timing_inherited: vec![false, false], // Test journey with explicit timing
            is_forward: true,
        };

        let station_indices = graph.graph.node_indices()
            .enumerate()
            .map(|(idx, node_idx)| (node_idx, idx))
            .collect();
        let ctx = SerializableConflictContext::from_graph(&graph, station_indices, STATION_MARGIN, PLATFORM_BUFFER, false);
        let (conflicts, _) = detect_line_conflicts(&[journey], &ctx);
        assert_eq!(conflicts.len(), 0);
    }

    #[test]
    fn test_is_single_track_bidirectional() {
        let mut graph = RailwayGraph::new();
        let idx1 = graph.add_or_get_station("A".to_string());
        let idx2 = graph.add_or_get_station("B".to_string());

        // Single bidirectional track
        let edge1 = graph.add_track(idx1, idx2, vec![Track { direction: TrackDirection::Bidirectional }], None);

        // Double track
        let edge2 = graph.add_track(idx1, idx2, vec![
            Track { direction: TrackDirection::Forward },
            Track { direction: TrackDirection::Backward },
        ], None);

        let serializable_ctx = SerializableConflictContext::from_graph(&graph, HashMap::new(), STATION_MARGIN, PLATFORM_BUFFER, false);
        let ctx = ConflictContext {
            station_indices: HashMap::new(),
            serializable_ctx: &serializable_ctx,
            station_margin: STATION_MARGIN,
            minimum_separation: PLATFORM_BUFFER,
            ignore_same_direction_platform_conflicts: false,
            minimum_headway: chrono::Duration::seconds(crate::models::DEFAULT_MINIMUM_HEADWAY_S),
            headway_reach: headway_reach(&serializable_ctx),
            junction_clearance: chrono::Duration::seconds(crate::models::DEFAULT_JUNCTION_CLEARANCE_S),
            max_conflicts: DEFAULT_MAX_CONFLICTS,
        };

        assert!(segment::is_single_track_bidirectional(&ctx, edge1.index()));
        assert!(!segment::is_single_track_bidirectional(&ctx, edge2.index()));
    }

    #[test]
    fn test_station_crossing_equality() {
        let crossing1 = StationCrossing {
            time: BASE_DATE.and_hms_opt(12, 0, 0).expect("valid time"),
            station_idx: 1,
            journey1_id: "J1".to_string(),
            journey2_id: "J2".to_string(),
        };

        let crossing2 = StationCrossing {
            time: BASE_DATE.and_hms_opt(12, 0, 0).expect("valid time"),
            station_idx: 1,
            journey1_id: "J1".to_string(),
            journey2_id: "J2".to_string(),
        };

        assert_eq!(crossing1, crossing2);
    }

    #[test]
    fn test_conflict_type_equality() {
        assert_eq!(ConflictType::HeadOn, ConflictType::HeadOn);
        assert_eq!(ConflictType::Overtaking, ConflictType::Overtaking);
        assert_eq!(ConflictType::BlockViolation, ConflictType::BlockViolation);
        assert_eq!(ConflictType::PlatformViolation, ConflictType::PlatformViolation);
        assert_ne!(ConflictType::HeadOn, ConflictType::Overtaking);
    }

    #[test]
    fn test_calculate_intersection_parallel_lines() {
        let t1_start = BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time");
        let t1_end = BASE_DATE.and_hms_opt(8, 10, 0).expect("valid time");
        let t2_start = BASE_DATE.and_hms_opt(8, 5, 0).expect("valid time");
        let t2_end = BASE_DATE.and_hms_opt(8, 15, 0).expect("valid time");

        // Both going from station 0 to 1 (parallel)
        let intersection = geometry::calculate_intersection(
            t1_start, t1_end, 0, 1,
            t2_start, t2_end, 0, 1,
        );

        assert!(intersection.is_none());
    }

    #[test]
    fn test_calculate_intersection_no_overlap() {
        let t1_start = BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time");
        let t1_end = BASE_DATE.and_hms_opt(8, 10, 0).expect("valid time");
        let t2_start = BASE_DATE.and_hms_opt(8, 20, 0).expect("valid time");
        let t2_end = BASE_DATE.and_hms_opt(8, 30, 0).expect("valid time");

        // Different times, should not intersect
        let intersection = geometry::calculate_intersection(
            t1_start, t1_end, 0, 1,
            t2_start, t2_end, 1, 0,
        );

        assert!(intersection.is_none());
    }
}

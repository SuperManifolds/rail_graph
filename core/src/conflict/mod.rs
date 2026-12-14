mod geometry;
mod group;
mod index;
pub(crate) mod junction;
mod meet;
#[cfg(not(target_arch = "wasm32"))]
mod parallel;
mod path_block;
mod platform;
mod segment;
mod shared_track;
mod types;

pub use group::{ConflictGroup, ConflictGroups};
pub(crate) use path_block::place_paths;
pub use types::{
    BlockCuts, Conflict, ConflictType, EdgeBlocks, JunctionBranch, PathAnchor, ResolvedPathBlock,
    ResolvedPathSegment, ResolvedPaths, ResolvedStand, SerializableConflictContext, StationCrossing, StationInfo,
    DEFAULT_MAX_CONFLICTS,
};
use index::RunIndex;
use junction::JunctionPassage;
use path_block::PathBlocks;
use platform::PlatformOccupancy;
use segment::{CachedSegment, HeadwaySegment};

use crate::train_journey::TrainJourney;
use chrono::NaiveDateTime;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

// Conflict detection constants
#[cfg(test)]
const STATION_MARGIN: chrono::Duration = chrono::Duration::seconds(30);
#[cfg(test)]
const PLATFORM_BUFFER: chrono::Duration = chrono::Duration::seconds(30);

/// Bitmap for fast set intersection checks of stations, of the station
/// pairs a journey's segments run between, or of the (edge, direction)
/// pairs its headway segments use.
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

#[derive(Default)]
struct ConflictResults {
    conflicts: Vec<Conflict>,
    station_crossings: Vec<StationCrossing>,
    /// The most conflicts held before an invalid meet's platform
    /// violations, or headway and block conflicts inside path blocks, were
    /// dropped, the only steps that remove conflicts.
    peak: usize,
}

impl ConflictResults {
    /// The most conflicts these results have held at once.
    fn peak(&self) -> usize {
        self.peak.max(self.conflicts.len())
    }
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
    index: RunIndex<'a>,
    serializable_ctx: &'a SerializableConflictContext,
    station_margin: chrono::Duration,
    minimum_separation: chrono::Duration,
    ignore_same_direction_platform_conflicts: bool,
    minimum_headway: chrono::Duration,
    /// See [`headway_reach`].
    headway_reach: chrono::Duration,
    junction_clearance: chrono::Duration,
    max_conflicts: usize,
    /// The (line, edge) pairs inside a path block of the line that has a
    /// segment to wait for.
    path_edges: HashSet<(uuid::Uuid, usize)>,
    /// The lines that list the track their trains stand on at stops.
    stand_lines: HashSet<uuid::Uuid>,
}

impl<'a> ConflictContext<'a> {
    /// The detector's view of `serializable_ctx`, stopping after
    /// `max_conflicts` conflicts.
    fn new(serializable_ctx: &'a SerializableConflictContext, max_conflicts: usize) -> Self {
        Self {
            index: RunIndex::new(serializable_ctx),
            serializable_ctx,
            station_margin: chrono::Duration::seconds(serializable_ctx.station_margin_secs),
            minimum_separation: chrono::Duration::seconds(serializable_ctx.minimum_separation_secs),
            ignore_same_direction_platform_conflicts: serializable_ctx
                .ignore_same_direction_platform_conflicts,
            minimum_headway: chrono::Duration::seconds(serializable_ctx.minimum_headway_secs),
            headway_reach: headway_reach(serializable_ctx),
            junction_clearance: chrono::Duration::seconds(serializable_ctx.junction_clearance_secs),
            max_conflicts,
            path_edges: path_block::path_edges(&serializable_ctx.path_blocks),
            stand_lines: serializable_ctx
                .path_blocks
                .iter()
                .filter(|(_, paths)| !paths.stands.is_empty())
                .map(|(&line, _)| line)
                .collect(),
        }
    }

    /// Whether both lines list the track their trains stand on at stops:
    /// the path block check judges their trains at stations.
    fn both_stand(&self, line1: uuid::Uuid, line2: uuid::Uuid) -> bool {
        self.stand_lines.contains(&line1) && self.stand_lines.contains(&line2)
    }

    /// Whether a train of `line` arrives over and leaves by edges inside its
    /// line's path blocks.
    fn inside_path_blocks(&self, line: uuid::Uuid, (from, to): (usize, usize)) -> bool {
        self.path_edges.contains(&(line, from)) && self.path_edges.contains(&(line, to))
    }

    /// Whether `edge` is inside a path block of either line.
    fn on_path_edge(&self, line1: uuid::Uuid, line2: uuid::Uuid, edge: usize) -> bool {
        self.path_edges.contains(&(line1, edge)) || self.path_edges.contains(&(line2, edge))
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

    let mut results = ConflictResults::default();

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
    let mut results = ConflictResults::default();
    let mut flush = |results: &mut ConflictResults| {
        results.conflicts.drain(..).for_each(&mut sink);
        results.station_crossings.clear();
    };
    detect_conflicts_sweep_line(train_journeys, &ctx, &mut results, &mut flush);
    flush(&mut results);
}

/// What the sweep reads about one journey, built once per detection run.
struct JourneyFacts {
    occupancies: Vec<PlatformOccupancy>,
    /// The stations of `occupancies`.
    stations: StationBitmap,
    /// Stops at platforms shorter than the train.
    too_short: Vec<Conflict>,
    /// Passages through flat junctions, in travel order.
    passages: Vec<JunctionPassage>,
    /// Segments with resolved indices and bounds.
    segments: Vec<CachedSegment>,
    /// The station pairs of `segments`, as [`station_pair_numbers`] numbers
    /// them, for a fast check of whether two journeys share a section.
    station_pairs: StationBitmap,
    headway: Vec<HeadwaySegment>,
    /// The (edge, direction) pairs of `headway`, for a fast check of
    /// whether two journeys can follow each other anywhere.
    headway_keys: StationBitmap,
}

/// The journeys in sweep order and what the sweep reads about each.
struct SweepCache {
    /// Start, end and index of every journey with stops, by start time.
    order: Vec<(NaiveDateTime, NaiveDateTime, usize)>,
    /// By journey index.
    facts: Vec<JourneyFacts>,
}

/// The stations a segment runs between, lower index first.
fn station_pair(cached: &CachedSegment) -> (usize, usize) {
    let (a, b) = (cached.segment.idx_start, cached.segment.idx_end);
    (a.min(b), a.max(b))
}

/// The station pairs of each journey's segments as small numbers, one per
/// distinct pair, and how many distinct pairs there are.
fn station_pair_numbers(segment_lists: &[Vec<CachedSegment>]) -> (Vec<Vec<usize>>, usize) {
    let mut numbers: HashMap<(usize, usize), usize> = HashMap::new();
    let per_journey = segment_lists
        .iter()
        .map(|segments| {
            segments
                .iter()
                .map(|cached| {
                    let next = numbers.len();
                    *numbers.entry(station_pair(cached)).or_insert(next)
                })
                .collect()
        })
        .collect();
    (per_journey, numbers.len())
}

/// A bitmap sized for `bound` holding `items`.
fn bitmap(bound: usize, items: impl IntoIterator<Item = usize>) -> StationBitmap {
    let mut bitmap = StationBitmap::new(bound);
    items.into_iter().for_each(|item| bitmap.insert(item));
    bitmap
}

impl SweepCache {
    fn new(train_journeys: &[TrainJourney], ctx: &ConflictContext) -> Self {
        let mut order: Vec<(NaiveDateTime, NaiveDateTime, usize)> = train_journeys
            .iter()
            .enumerate()
            .filter_map(|(idx, journey)| {
                let (_, start, _) = journey.station_times.first()?;
                let (_, _, end) = journey.station_times.last()?;
                Some((*start, *end, idx))
            })
            .collect();
        order.sort_by_key(|(start, _, _)| *start);

        let max_station_idx = ctx.serializable_ctx.station_indices.len();
        let max_headway_key = ctx
            .serializable_ctx
            .edge_info
            .keys()
            .max()
            .map_or(0, |&edge| segment::headway_key_bound(edge));
        let segment_lists: Vec<Vec<CachedSegment>> = train_journeys
            .iter()
            .map(|journey| segment::build_segment_list_with_bounds(journey, ctx))
            .collect();
        let (pair_numbers, pair_count) = station_pair_numbers(&segment_lists);

        let mut occupancy_lists: Vec<Vec<PlatformOccupancy>> = train_journeys
            .iter()
            .map(|journey| platform::extract_platform_occupancies(journey, ctx))
            .collect();
        platform::assign_alternative_platforms(&mut occupancy_lists);

        let facts = train_journeys
            .iter()
            .zip(segment_lists)
            .zip(pair_numbers)
            .zip(occupancy_lists)
            .map(|(((journey, segments), pairs), occupancies)| {
                let headway = segment::headway_segments(&segments, ctx);
                JourneyFacts {
                    stations: bitmap(max_station_idx, occupancies.iter().map(|occ| occ.station_idx)),
                    too_short: platform::too_short_conflicts(journey, &occupancies, ctx),
                    passages: junction::extract_passages(journey, ctx),
                    station_pairs: bitmap(pair_count, pairs),
                    headway_keys: bitmap(
                        max_headway_key,
                        headway.iter().map(|follower| segment::headway_key(&segments[follower.position])),
                    ),
                    occupancies,
                    segments,
                    headway,
                }
            })
            .collect();
        Self { order, facts }
    }
}

/// Sweep-line algorithm for detecting conflicts in large datasets, then the
/// path block check over all journeys when the context has path blocks
/// placed on a route.
/// `pair_done` runs on the results after each journey's own conflicts and
/// after each journey pair, or after each piece of the sweep checked on
/// another thread, and after the path block check, when no later check
/// changes what is there.
fn detect_conflicts_sweep_line(
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    mut pair_done: impl FnMut(&mut ConflictResults),
) {
    // Sweep-line algorithm: sort journeys by start time, only compare overlapping ones
    // This gives us O(n * m) where m is the average number of overlapping journeys (much smaller than n)

    log::debug!("Using sweep-line algorithm ({} journeys)", train_journeys.len());

    // Pre-build all segment lookup maps and platform occupancies once
    let cache_start = std::time::Instant::now();
    let cache = SweepCache::new(train_journeys, ctx);
    {
        let cache_time = cache_start.elapsed();
        log::debug!("Sort, segment map & platform cache build time: {cache_time:?}");
    }

    let comparison_start = std::time::Instant::now();
    let comparisons = if ctx.serializable_ctx.path_blocks.is_empty() {
        sweep(&cache, train_journeys, ctx, results, &mut pair_done)
    } else {
        sweep_with_path_blocks(&cache, train_journeys, ctx, results, &mut pair_done)
    };

    {
        let comparison_time = comparison_start.elapsed();
        log::debug!("Comparison loop time: {comparison_time:?}");
        let n = train_journeys.len();
        let naive_comparisons = n.saturating_mul(n.saturating_sub(1)) / 2;
        log::debug!("Made {comparisons} comparisons (vs {naive_comparisons} for naive O(n²))");
    }
}

/// The whole sweep with the headway and block conflicts inside path blocks
/// dropped, then the path block check. Returns the journey pairs compared.
fn sweep_with_path_blocks(
    cache: &SweepCache,
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    pair_done: &mut impl FnMut(&mut ConflictResults),
) -> usize {
    let mut checked = 0;
    let mut done = |results: &mut ConflictResults| {
        path_block::drop_covered(&ctx.path_edges, results, checked);
        pair_done(results);
        checked = results.conflicts.len();
    };
    let comparisons = sweep(cache, train_journeys, ctx, results, &mut done);
    check_path_blocks(cache, train_journeys, ctx, results, &mut done);
    comparisons
}

/// Report the trains that wait at a path signal, unless the cap is reached.
fn check_path_blocks(
    cache: &SweepCache,
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    pair_done: &mut impl FnMut(&mut ConflictResults),
) {
    if ctx.is_full(results) {
        return;
    }
    let Some(blocks) = PathBlocks::new(train_journeys, ctx) else {
        return;
    };
    let order = cache.order.iter().map(|&(_, _, journey)| journey);
    blocks.check(train_journeys, order, ctx, results);
    pair_done(results);
}

/// The whole sweep, one journey after another. Returns the journey pairs
/// compared.
#[cfg(target_arch = "wasm32")]
fn sweep(
    cache: &SweepCache,
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    pair_done: &mut impl FnMut(&mut ConflictResults),
) -> usize {
    let positions = 0..cache.order.len();
    sweep_range(cache, train_journeys, ctx, positions, results, pair_done)
}

/// The whole sweep, on every core for a large run. Returns the journey
/// pairs compared.
#[cfg(not(target_arch = "wasm32"))]
fn sweep(
    cache: &SweepCache,
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    pair_done: &mut impl FnMut(&mut ConflictResults),
) -> usize {
    let threads = parallel::threads_for(cache.order.len());
    sweep_on_threads(threads, cache, train_journeys, ctx, results, pair_done)
}

/// The whole sweep on `threads` threads, with the results of one thread:
/// the sweep order is cut into pieces, each checked into results of its
/// own and appended in order. A piece checked on its own finds what the
/// one-thread run finds there as long as the conflicts before it plus the
/// most it holds stay under the cap; from the first piece that may reach
/// the cap the sweep runs on one thread.
#[cfg(not(target_arch = "wasm32"))]
fn sweep_on_threads(
    threads: usize,
    cache: &SweepCache,
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    pair_done: &mut impl FnMut(&mut ConflictResults),
) -> usize {
    let count = cache.order.len();
    if threads <= 1 {
        return sweep_range(cache, train_journeys, ctx, 0..count, results, pair_done);
    }
    let piece_len = count.div_ceil(threads * parallel::PIECES_PER_THREAD).max(1);
    let piece_range = |piece: usize| piece * piece_len..((piece + 1) * piece_len).min(count);
    let mut comparisons = 0;
    let mut rest_from = None;
    parallel::in_order(
        count.div_ceil(piece_len),
        threads,
        |piece| {
            let mut own = ConflictResults::default();
            let positions = piece_range(piece);
            let compared = sweep_range(cache, train_journeys, ctx, positions, &mut own, &mut |_| {});
            (piece, own, compared)
        },
        |(piece, mut own, compared)| {
            if results.conflicts.len().saturating_add(own.peak()) >= ctx.max_conflicts {
                rest_from = Some(piece_range(piece).start);
                return std::ops::ControlFlow::Break(());
            }
            results.conflicts.append(&mut own.conflicts);
            results.station_crossings.append(&mut own.station_crossings);
            pair_done(results);
            comparisons += compared;
            std::ops::ControlFlow::Continue(())
        },
    );
    if let Some(start) = rest_from {
        comparisons += sweep_range(cache, train_journeys, ctx, start..count, results, pair_done);
    }
    comparisons
}

/// Check the journeys at `positions` of the sweep order against the later
/// journeys they can conflict with, stopping at the cap. Returns the
/// journey pairs compared.
fn sweep_range(
    cache: &SweepCache,
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    positions: Range<usize>,
    results: &mut ConflictResults,
    pair_done: &mut impl FnMut(&mut ConflictResults),
) -> usize {
    let mut comparisons = 0;
    for i in positions {
        if ctx.is_full(results) {
            break;
        }
        let room = ctx.max_conflicts - results.conflicts.len();
        let own = &cache.facts[cache.order[i].2].too_short;
        results.conflicts.extend(own.iter().take(room).cloned());
        pair_done(results);
        if ctx.is_full(results) {
            break;
        }
        comparisons += check_later_journeys(cache, train_journeys, ctx, i, results, pair_done);
    }
    comparisons
}

/// Check the journey at position `i` of the sweep order against every later
/// journey that starts before it ends, or within the headway after it,
/// where a follower can still break the headway. Returns the journey pairs
/// compared.
fn check_later_journeys(
    cache: &SweepCache,
    train_journeys: &[TrainJourney],
    ctx: &ConflictContext,
    i: usize,
    results: &mut ConflictResults,
    pair_done: &mut impl FnMut(&mut ConflictResults),
) -> usize {
    let (start_i, end_i, idx_i) = cache.order[i];
    let reach_end_i = end_i + ctx.headway_reach;
    let journey_i = &train_journeys[idx_i];
    let facts_i = &cache.facts[idx_i];
    let followers_i = (facts_i.segments.as_slice(), facts_i.headway.as_slice());
    let mut comparisons = 0;

    for &(start_j, end_j, idx_j) in &cache.order[i + 1..] {
        // If journey j starts past that, no later journey can conflict
        if start_j >= reach_end_i {
            break;
        }

        // Additional check: if journey i starts after journey j ends, skip
        if start_i >= end_j {
            continue;
        }

        let journey_j = &train_journeys[idx_j];
        let facts_j = &cache.facts[idx_j];
        let followers_j = (facts_j.segments.as_slice(), facts_j.headway.as_slice());

        let can_follow = facts_i.headway_keys.intersects(&facts_j.headway_keys);
        if start_j >= end_i {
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

        // Early skip: if no shared stations AND no shared station pairs, no conflicts possible
        let shares_stations = facts_i.stations.intersects(&facts_j.stations);
        let shares_station_pairs = facts_i.station_pairs.intersects(&facts_j.station_pairs);

        if !shares_stations && !shares_station_pairs {
            continue;
        }

        comparisons += 1;

        check_journey_pair_with_all_cached(
            journey_i, journey_j, ctx, results,
            &facts_i.occupancies, &facts_j.occupancies, &facts_i.segments, &facts_j.segments,
            (&facts_i.passages, &facts_j.passages),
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
    comparisons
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

    // Check for platform conflicts only if journeys share stations, and
    // leave trains of lines that list where they stand to the path blocks.
    if shares_stations && !ctx.both_stand(journey1.line_id, journey2.line_id) {
        let platform_start = std::time::Instant::now();

        platform::check_platform_conflicts_cached(journey1, journey2, results, plat_occ1, plat_occ2, ctx);

        timing::add_duration(&timing::PLATFORM_TIME, platform_start.elapsed());
        drop_platform_violations_at_meets(results, first_of_pair);
    }

    // Skip segment comparison if journeys share no station pairs
    if !shares_station_pairs || ctx.is_full(results) {
        return;
    }

    segment::check_segments_for_pair_cached(journey1, journey2, ctx, results, seg_list1, seg_list2);
    drop_platform_violations_at_meets(results, first_of_pair);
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
fn drop_platform_violations_at_meets(results: &mut ConflictResults, first: usize) {
    results.peak = results.peak();
    let conflicts = &mut results.conflicts;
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
    use std::collections::HashMap;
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
                alternative_platforms: crate::models::AlternativePlatforms::default(),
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
        let ctx = ConflictContext::new(&serializable_ctx, DEFAULT_MAX_CONFLICTS);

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

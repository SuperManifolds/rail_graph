//! Two trains on track both of them run on. Where the sidecar places the
//! lines' NIMBY track segments, two trains on one edge share only the
//! stretch where their segment ids are the same: a fast train that gets
//! past a slow one before their tracks join, as when the slow one starts
//! from its own platform track, passes nothing, and two trains that part
//! before the end of the edge follow each other only up to there. A train
//! starting from a stand takes time to speed up, so it is placed along the
//! edge by that rather than at an even speed.

use chrono::{Duration, NaiveDateTime};

use super::geometry::Intersection;
use super::path_block::find_anchor;
use super::segment::CachedSegment;
use super::ConflictContext;
use crate::import::nimby::METERS_PER_KM;
use crate::train_journey::TrainJourney;

/// How fast a train speeds up from a stand, in m/s²: a NIMBY regional train
/// leaving Alvangen reaches 49 km/h after 15 s.
const STAND_ACCELERATION_M_S2: f64 = 0.9;

/// Gaps between two trains that differ by less than this, in seconds, are
/// the same: neither train gains on the other.
const SAME_GAP_S: f64 = 0.5;

/// Halvings of the shared stretch that place a pass to well under a metre.
const PASS_SEARCH_STEPS: u32 = 40;

/// Where one of two trains running the same way over one edge, one
/// entering after the other and leaving before it, passes the other on
/// track both run on: the time, and the position from the edge's lower
/// station index. `None` when the pass is off their shared track, or they
/// share none of the edge.
pub(super) fn pass(
    (cached1, journey1): (&CachedSegment, &TrainJourney),
    (cached2, journey2): (&CachedSegment, &TrainJourney),
    ctx: &ConflictContext,
) -> Option<Intersection> {
    let pieces = shared_pieces((cached1, journey1), (cached2, journey2), ctx);
    let (join, leave) = match &pieces {
        Shared::Unknown => (0.0, 1.0),
        Shared::Pieces(pieces) => extent(pieces.iter())?,
    };
    let runs = Runs::of((cached1, journey1), (cached2, journey2), ctx);
    let ahead = |fraction: f64| runs.ahead(fraction);
    let (at_join, at_leave) = (ahead(join), ahead(leave));
    if at_join == 0.0 || at_leave == 0.0 || (at_join < 0.0) == (at_leave < 0.0) {
        return None;
    }
    let (mut low, mut high) = (join, leave);
    for _ in 0..PASS_SEARCH_STEPS {
        let middle = (low + high) / 2.0;
        if (ahead(middle) < 0.0) == (at_join < 0.0) {
            low = middle;
        } else {
            high = middle;
        }
    }
    let fraction = (low + high) / 2.0;
    Some(Intersection {
        time: runs.first.time_at(fraction),
        position: display_position(cached1, fraction),
    })
}

/// Where two trains running the same way over one edge are too close on the
/// open track both run on: the shared stretch where the follower's track
/// segments are in no signal block that waits for them, judged where it
/// ends, when the follower ends less than `headway` behind and has not
/// fallen back along it. A follower that falls back after joining its
/// track, as a train starting from a stand does, is held only where the
/// tracks join, which the junction's signal judges. The time is
/// when the second train gets there, the position from the edge's lower
/// station index, and the seconds short of the headway. `None` when the
/// lines' segments on the edge are unknown or shared nowhere off signalled
/// track.
pub(super) fn close_following(
    (cached1, journey1): (&CachedSegment, &TrainJourney),
    (cached2, journey2): (&CachedSegment, &TrainJourney),
    ctx: &ConflictContext,
    headway: Duration,
) -> Option<(Intersection, i64)> {
    let Shared::Pieces(pieces) = shared_pieces((cached1, journey1), (cached2, journey2), ctx) else {
        return None;
    };
    let runs = Runs::of((cached1, journey1), (cached2, journey2), ctx);
    let (join, _) = extent(pieces.iter())?;
    // The follower reaches the shared track second.
    let second_follows = runs.ahead(join) > 0.0;
    let open = pieces
        .iter()
        .filter(|piece| !if second_follows { piece.signalled2 } else { piece.signalled1 });
    let (start, fraction) = extent(open)?;
    let headway_s = headway.to_std().unwrap_or_default().as_secs_f64();
    let gap = runs.ahead(fraction).abs();
    let falls_back = gap > runs.ahead(start).abs() + SAME_GAP_S;
    if gap >= headway_s || falls_back {
        return None;
    }
    let later = if runs.ahead(fraction) > 0.0 { &runs.second } else { &runs.first };
    let gap = Duration::from_std(std::time::Duration::from_secs_f64(gap)).unwrap_or_else(|_| Duration::zero());
    let short_s = (headway - gap).num_seconds();
    Some((
        Intersection {
            time: later.time_at(fraction),
            position: display_position(cached1, fraction),
        },
        short_s,
    ))
}

/// A fraction of the edge from where the trains enter it, as a position
/// from its lower station index.
fn display_position(cached: &CachedSegment, fraction: f64) -> f64 {
    if cached.segment.idx_start < cached.segment.idx_end {
        fraction
    } else {
        1.0 - fraction
    }
}

/// Two trains over one edge, on one clock.
struct Runs {
    first: Run,
    second: Run,
    /// Seconds from the first train entering the edge to the second.
    entry_gap: f64,
}

impl Runs {
    fn of(
        (cached1, journey1): (&CachedSegment, &TrainJourney),
        (cached2, journey2): (&CachedSegment, &TrainJourney),
        ctx: &ConflictContext,
    ) -> Self {
        let length_m = ctx
            .serializable_ctx
            .edge_lengths_km
            .get(&cached1.edge_index)
            .map(|km| km * METERS_PER_KM);
        let first = Run::of(cached1, journey1, length_m);
        let second = Run::of(cached2, journey2, length_m);
        let entry_gap = seconds_between(first.start, second.start);
        Self { first, second, entry_gap }
    }

    /// Seconds the first train reaches `fraction` of the edge before the
    /// second.
    fn ahead(&self, fraction: f64) -> f64 {
        self.second.seconds_at(fraction) + self.entry_gap - self.first.seconds_at(fraction)
    }
}

/// What two trains share of an edge.
enum Shared {
    /// Either line has no track segments placed on the edge.
    Unknown,
    /// Where their track segments have the same id, possibly nowhere.
    Pieces(Vec<SharedPiece>),
}

/// A stretch of the edge where two trains run on the same track segment,
/// as fractions from where they enter it, and whether a signal block of
/// each train's line that waits for that segment reserves it.
#[derive(Debug, Clone, Copy)]
struct SharedPiece {
    start: f64,
    end: f64,
    signalled1: bool,
    signalled2: bool,
}

/// From the start of the first to the end of the last of `pieces`.
fn extent<'a>(pieces: impl Iterator<Item = &'a SharedPiece>) -> Option<(f64, f64)> {
    pieces
        .map(|piece| (piece.start, piece.end))
        .reduce(|(start, end), (from, to)| (start.min(from), end.max(to)))
}

/// Where on the edge two trains run on the same track segments.
fn shared_pieces(
    (cached1, journey1): (&CachedSegment, &TrainJourney),
    (cached2, journey2): (&CachedSegment, &TrainJourney),
    ctx: &ConflictContext,
) -> Shared {
    let track1 = track_on(journey1, cached1.segment_idx, ctx);
    let track2 = track_on(journey2, cached2.segment_idx, ctx);
    if track1.is_empty() || track2.is_empty() {
        return Shared::Unknown;
    }
    Shared::Pieces(
        track1
            .iter()
            .flat_map(|one| {
                track2
                    .iter()
                    .filter(move |two| two.id == one.id && one.start.max(two.start) < one.end.min(two.end))
                    .map(move |two| SharedPiece {
                        start: one.start.max(two.start),
                        end: one.end.min(two.end),
                        signalled1: one.signalled,
                        signalled2: two.signalled,
                    })
            })
            .collect(),
    )
}

/// A track segment a journey runs on one of its segments: its id, the
/// fractions of the edge where it starts and ends in the direction of
/// travel, and whether a signal block of the line that waits for it
/// reserves it.
#[derive(Debug, Clone, Copy)]
struct TrackPiece {
    id: usize,
    start: f64,
    end: f64,
    signalled: bool,
}

/// The track segments a journey runs on its segment `k`.
fn track_on(journey: &TrainJourney, k: usize, ctx: &ConflictContext) -> Vec<TrackPiece> {
    let Some(paths) = ctx.serializable_ctx.path_blocks.get(&journey.line_id) else {
        return Vec::new();
    };
    let signalled = |position: usize| {
        !paths.segments[position].alt
            && paths
                .blocks
                .iter()
                .any(|block| block.forward == journey.is_forward && block.segments.contains(&position))
    };
    let mut from = 0;
    paths
        .segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.forward == journey.is_forward)
        .filter_map(|(position, segment)| {
            let enter_at = find_anchor(journey, &segment.enter, from)?;
            let exit_at = find_anchor(journey, &segment.exit, enter_at)?;
            from = enter_at;
            let on = enter_at <= k && k <= exit_at;
            on.then(|| TrackPiece {
                id: segment.id,
                start: if enter_at == k { segment.enter.fraction } else { 0.0 },
                end: if exit_at == k { segment.exit.fraction } else { 1.0 },
                signalled: signalled(position),
            })
        })
        .collect()
}

/// How a train runs over one edge: from a stand it speeds up, then keeps
/// the speed that fits the booked time over the edge's length. A stop at
/// the end is in that time: the train slows down for it mostly where the
/// track to its platform has left the track other trains run on.
struct Run {
    start: NaiveDateTime,
    seconds: f64,
    /// The edge's length in metres and the steady speed in m/s, for a train
    /// that speeds up from a stand. `None` at an even speed: the train
    /// runs through, the length is unknown, or it can't make the booked
    /// time at the acceleration.
    profile: Option<(f64, f64)>,
}

impl Run {
    fn of(cached: &CachedSegment, journey: &TrainJourney, length_m: Option<f64>) -> Self {
        let segment = &cached.segment;
        let seconds = (segment.time_end - segment.time_start)
            .to_std()
            .unwrap_or_default()
            .as_secs_f64();
        let profile = length_m
            .filter(|&length| length > 0.0 && starts_from_stand(journey, cached.segment_idx))
            .and_then(|length| {
                let a = STAND_ACCELERATION_M_S2;
                let room = seconds * seconds - 2.0 * length / a;
                (room >= 0.0).then(|| (length, a * (seconds - room.sqrt())))
            });
        Self {
            start: segment.time_start,
            seconds,
            profile,
        }
    }

    /// Seconds from entering the edge to reaching `fraction` of it.
    fn seconds_at(&self, fraction: f64) -> f64 {
        let Some((length, speed)) = self.profile else {
            return self.seconds * fraction;
        };
        let a = STAND_ACCELERATION_M_S2;
        let ramp_m = speed * speed / (2.0 * a);
        let at_m = fraction * length;
        if at_m < ramp_m {
            return (2.0 * at_m / a).sqrt();
        }
        speed / a + (at_m - ramp_m) / speed
    }

    fn time_at(&self, fraction: f64) -> NaiveDateTime {
        let seconds = std::time::Duration::from_secs_f64(self.seconds_at(fraction).max(0.0));
        self.start + Duration::from_std(seconds).unwrap_or_else(|_| Duration::zero())
    }
}

/// Whether the journey stands at its station `i` before running on from
/// it: its first, or one it waits at.
fn starts_from_stand(journey: &TrainJourney, i: usize) -> bool {
    i == 0
        || journey
            .station_times
            .get(i)
            .is_some_and(|&(_, arrival, departure)| arrival < departure)
}

/// Seconds from `from` to `to`, negative when `to` comes first.
fn seconds_between(from: NaiveDateTime, to: NaiveDateTime) -> f64 {
    match (to - from).to_std() {
        Ok(gap) => gap.as_secs_f64(),
        Err(_) => -(from - to).to_std().unwrap_or_default().as_secs_f64(),
    }
}

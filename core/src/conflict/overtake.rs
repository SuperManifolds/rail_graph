//! Overtaking: one train passing another on track both of them run on.
//! Where the sidecar places the lines' NIMBY track segments, two trains on
//! one edge share only the stretch where their segment ids are the same, so
//! a fast train that gets past a slow one before their tracks join, as when
//! the slow one starts from its own platform track, passes nothing. A train
//! starting from a stand, or stopping at the end of the edge, takes time to
//! speed up and slow down, so it is placed along the edge by that rather
//! than at an even speed.

use chrono::{Duration, NaiveDateTime};

use super::geometry::Intersection;
use super::path_block::find_anchor;
use super::segment::CachedSegment;
use super::ConflictContext;
use crate::import::nimby::METERS_PER_KM;
use crate::train_journey::TrainJourney;

/// How fast a train speeds up from a stand and slows down to one, in m/s²:
/// a NIMBY regional train leaving Alvangen reaches 49 km/h after 15 s.
const STAND_ACCELERATION_M_S2: f64 = 0.9;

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
    let (join, leave) = shared_stretch((cached1, journey1), (cached2, journey2), ctx)?;
    let length_m = ctx
        .serializable_ctx
        .edge_lengths_km
        .get(&cached1.edge_index)
        .map(|km| km * METERS_PER_KM);
    let run1 = Run::of(cached1, journey1, length_m);
    let run2 = Run::of(cached2, journey2, length_m);
    let entry_gap = seconds_between(run1.start, run2.start);
    // Seconds train 1 reaches a place before train 2.
    let ahead = |fraction: f64| run2.seconds_at(fraction) + entry_gap - run1.seconds_at(fraction);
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
    let forward = cached1.segment.idx_start < cached1.segment.idx_end;
    Some(Intersection {
        time: run1.time_at(fraction),
        position: if forward { fraction } else { 1.0 - fraction },
    })
}

/// The stretch of the edge two trains both run on, as fractions from where
/// they enter it: from the first to the last place where their lines' track
/// segments have the same id. The whole edge when either line has no
/// segments placed on it; `None` when both have and they share none.
fn shared_stretch(
    (cached1, journey1): (&CachedSegment, &TrainJourney),
    (cached2, journey2): (&CachedSegment, &TrainJourney),
    ctx: &ConflictContext,
) -> Option<(f64, f64)> {
    let track1 = track_on(journey1, cached1.segment_idx, ctx);
    let track2 = track_on(journey2, cached2.segment_idx, ctx);
    if track1.is_empty() || track2.is_empty() {
        return Some((0.0, 1.0));
    }
    track1
        .iter()
        .flat_map(|&(id, start1, end1)| {
            track2
                .iter()
                .filter(move |&&(other, start2, end2)| {
                    other == id && start1.max(start2) < end1.min(end2)
                })
                .map(move |&(_, start2, end2)| (start1.max(start2), end1.min(end2)))
        })
        .reduce(|(join, leave), (start, end)| (join.min(start), leave.max(end)))
}

/// The track segments a journey runs on its segment `k`, by id, with the
/// fractions of the edge where each starts and ends in its direction.
fn track_on(journey: &TrainJourney, k: usize, ctx: &ConflictContext) -> Vec<(usize, f64, f64)> {
    let Some(paths) = ctx.serializable_ctx.path_blocks.get(&journey.line_id) else {
        return Vec::new();
    };
    let mut from = 0;
    paths
        .segments
        .iter()
        .filter(|segment| segment.forward == journey.is_forward)
        .filter_map(|segment| {
            let enter_at = find_anchor(journey, &segment.enter, from)?;
            let exit_at = find_anchor(journey, &segment.exit, enter_at)?;
            from = enter_at;
            let on = enter_at <= k && k <= exit_at;
            on.then(|| {
                let start = if enter_at == k {
                    segment.enter.fraction
                } else {
                    0.0
                };
                let end = if exit_at == k {
                    segment.exit.fraction
                } else {
                    1.0
                };
                (segment.id, start, end)
            })
        })
        .collect()
}

/// How a train runs over one edge: from a stand it speeds up, to a stop at
/// the end it slows down, and in between it keeps the speed that fits the
/// booked time over the edge's length.
struct Run {
    start: NaiveDateTime,
    seconds: f64,
    /// The edge's length in metres, the steady speed in m/s, and whether
    /// the train speeds up from a stand and slows down to a stop. `None`
    /// at an even speed: the length is unknown, the train neither starts
    /// nor stops, or it can't make the booked time at the acceleration.
    profile: Option<(f64, f64, bool, bool)>,
}

impl Run {
    fn of(cached: &CachedSegment, journey: &TrainJourney, length_m: Option<f64>) -> Self {
        let segment = &cached.segment;
        let seconds = (segment.time_end - segment.time_start)
            .to_std()
            .unwrap_or_default()
            .as_secs_f64();
        let k = cached.segment_idx;
        let (starts, stops) = (stands_at(journey, k), stands_at(journey, k + 1));
        let ramps = f64::from(u8::from(starts) + u8::from(stops));
        let profile = length_m
            .filter(|&length| length > 0.0 && ramps > 0.0)
            .and_then(|length| {
                let a = STAND_ACCELERATION_M_S2;
                let room = seconds * seconds - 2.0 * ramps * length / a;
                (room >= 0.0).then(|| (length, a * (seconds - room.sqrt()) / ramps, starts, stops))
            });
        Self {
            start: segment.time_start,
            seconds,
            profile,
        }
    }

    /// Seconds from entering the edge to reaching `fraction` of it.
    fn seconds_at(&self, fraction: f64) -> f64 {
        let Some((length, speed, starts, stops)) = self.profile else {
            return self.seconds * fraction;
        };
        let a = STAND_ACCELERATION_M_S2;
        let ramp_m = speed * speed / (2.0 * a);
        let at_m = fraction * length;
        if starts && at_m < ramp_m {
            return (2.0 * at_m / a).sqrt();
        }
        if stops && length - at_m < ramp_m {
            return self.seconds - (2.0 * (length - at_m) / a).sqrt();
        }
        let (ramp_s, ramp_m) = if starts {
            (speed / a, ramp_m)
        } else {
            (0.0, 0.0)
        };
        ramp_s + (at_m - ramp_m) / speed
    }

    fn time_at(&self, fraction: f64) -> NaiveDateTime {
        let seconds = std::time::Duration::from_secs_f64(self.seconds_at(fraction).max(0.0));
        self.start + Duration::from_std(seconds).unwrap_or_else(|_| Duration::zero())
    }
}

/// Whether the journey stands at its station `i`: its first or last, or
/// one it waits at.
fn stands_at(journey: &TrainJourney, i: usize) -> bool {
    i == 0
        || i + 1 >= journey.station_times.len()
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

use crate::models::{Line, RailwayGraph, ScheduleMode, TrackDirection, Tracks, DaysOfWeek};
use crate::constants::BASE_DATE;
use crate::import::nimby::{SECONDS_PER_DAY, SECONDS_PER_WEEK};
use chrono::{Duration, NaiveDateTime, Timelike, Weekday};
use std::collections::HashMap;

/// Most journeys per line, direction and day: one a minute.
const MAX_JOURNEYS_PER_LINE: usize = 1440;
/// The longest stand at a terminus that a journey is extended over.
const MAX_TURNAROUND_HOURS: i64 = 3;

/// Generate a train number from a format string
/// Supports: {line} for line ID, {seq:04} for sequence number with padding
fn generate_train_number(format: &str, line_id: &str, sequence: usize) -> String {
    format
        .replace("{line}", line_id)
        .replace("{seq:04}", &format!("{sequence:04}"))
        .replace("{seq:03}", &format!("{sequence:03}"))
        .replace("{seq:02}", &format!("{sequence:02}"))
        .replace("{seq}", &sequence.to_string())
}

/// Convert `chrono::Weekday` to our `DaysOfWeek` bitflag
fn weekday_to_days_of_week(weekday: Weekday) -> DaysOfWeek {
    match weekday {
        Weekday::Mon => DaysOfWeek::MONDAY,
        Weekday::Tue => DaysOfWeek::TUESDAY,
        Weekday::Wed => DaysOfWeek::WEDNESDAY,
        Weekday::Thu => DaysOfWeek::THURSDAY,
        Weekday::Fri => DaysOfWeek::FRIDAY,
        Weekday::Sat => DaysOfWeek::SATURDAY,
        Weekday::Sun => DaysOfWeek::SUNDAY,
    }
}

/// Convert a `NaiveDateTime` to a specific date while preserving time components
fn time_on_date(datetime: NaiveDateTime, date: chrono::NaiveDate) -> Option<NaiveDateTime> {
    date.and_hms_opt(datetime.hour(), datetime.minute(), datetime.second())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct JourneySegment {
    pub edge_index: usize,
    pub track_index: usize,
    pub origin_platform: usize,
    pub destination_platform: usize,
    #[serde(default)]
    pub alternative_platforms: crate::models::AlternativePlatforms,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TrainJourney {
    pub id: uuid::Uuid,
    pub line_id: uuid::Uuid,
    pub train_number: String,
    pub departure_time: NaiveDateTime,
    pub station_times: Vec<(petgraph::stable_graph::NodeIndex, NaiveDateTime, NaiveDateTime)>, // (station_node, arrival_time, departure_time)
    pub segments: Vec<JourneySegment>, // Track and platform info for each segment
    pub color: String,
    pub thickness: f64,
    pub route_start_node: Option<petgraph::stable_graph::NodeIndex>, // First node of the complete route
    pub route_end_node: Option<petgraph::stable_graph::NodeIndex>, // Last node of the complete route
    pub timing_inherited: Vec<bool>, // Whether each station time was calculated via duration inheritance (true) or explicit (false)
    pub is_forward: bool, // True for forward journeys, false for return journeys
}

/// For the journeys of imported NIMBY runs, the journey the same train
/// runs next on the line. A NIMBY run is a part of a train's shift, and
/// often covers both directions of its line: the train runs the run's
/// halves in turn, then the shift's next run (`run_index + 1`), which may be
/// on another line.
struct ShiftContinuations {
    /// For each journey of a known run, what the train does next.
    next: HashMap<uuid::Uuid, Continuation>,
}

/// What the train of a journey of a known NIMBY run does after it.
#[derive(Debug, Clone, Copy)]
enum Continuation {
    /// It runs this journey of the line next.
    Runs(uuid::Uuid),
    /// It goes elsewhere: another line, a depot, or nothing that day.
    Elsewhere,
}

/// One half of a NIMBY run: its direction, its departure in NIMBY week
/// seconds, and whether the train stays at the stop it ends at for what it
/// runs next, rather than moving off, for example to a depot.
#[derive(Debug, Clone, Copy)]
struct RunHalf {
    forward: bool,
    departure: i64,
    stays: bool,
}

/// A NIMBY run and the halves it runs.
type RunHalves<'a> = (&'a crate::models::ExternalRunRef, Vec<RunHalf>);

/// Journeys by line, direction and departure in seconds from the generated
/// week's Monday.
type JourneysAt = HashMap<(uuid::Uuid, bool, i64), uuid::Uuid>;

/// One occurrence of a NIMBY run among the generated journeys: its first
/// half leaves `at` seconds from the generated week's Monday.
struct RunAt {
    line: uuid::Uuid,
    at: i64,
    first: RunHalf,
}

impl RunAt {
    /// The journey of `half` of this run, or of a later run of the shift
    /// when `wrap` (which starts after this one, within a week).
    fn journey(&self, half: &RunHalf, wrap: bool, journey_at: &JourneysAt) -> Option<uuid::Uuid> {
        let offset = half.departure - self.first.departure;
        let offset = if wrap { offset.rem_euclid(SECONDS_PER_WEEK) } else { offset };
        journey_at.get(&(self.line, half.forward, self.at + offset)).copied()
    }

    /// For each of `halves` that has a journey here, what its train does
    /// next: the run's next half, then the shift's `following` run.
    fn links(
        &self,
        halves: &[RunHalf],
        following: Option<&RunHalf>,
        journey_at: &JourneysAt,
    ) -> Vec<(uuid::Uuid, Continuation)> {
        let following = following.and_then(|half| self.journey(half, true, journey_at));
        let afters = halves.iter().skip(1).map(Some).chain([None]);
        halves
            .iter()
            .zip(afters)
            .filter_map(|(half, after)| {
                let then = after
                    .map_or(following, |after| self.journey(after, false, journey_at))
                    .filter(|_| half.stays);
                Some((
                    self.journey(half, false, journey_at)?,
                    then.map_or(Continuation::Elsewhere, Continuation::Runs),
                ))
            })
            .collect()
    }
}

impl ShiftContinuations {
    /// The continuations among `journeys` of `lines`' runs. `week_start_s`
    /// is where the generated day starts in the NIMBY week.
    fn new(journeys: &HashMap<uuid::Uuid, TrainJourney>, lines: &[Line], week_start_s: i64) -> Self {
        let mut next = HashMap::new();
        let runs_of_lines: HashMap<uuid::Uuid, Vec<RunHalves<'_>>> =
            lines.iter().filter_map(|line| Some((line.id, run_halves(line)?))).collect();
        if runs_of_lines.is_empty() {
            return Self { next };
        }
        let base = BASE_DATE.and_hms_opt(0, 0, 0).expect("valid midnight");
        // Seconds from the generated week's Monday, without wrapping, so a
        // run on the Sunday before and the same run on this Sunday differ.
        let timeline_s = |time: NaiveDateTime| week_start_s + (time - base).num_seconds();
        let journey_at: JourneysAt = journeys
            .iter()
            .filter(|(_, journey)| runs_of_lines.contains_key(&journey.line_id))
            .map(|(&id, journey)| ((journey.line_id, journey.is_forward, timeline_s(journey.departure_time)), id))
            .collect();
        for (&line_id, runs) in &runs_of_lines {
            let by_shift: HashMap<(&str, usize), &[RunHalf]> = runs
                .iter()
                .map(|(run, halves)| ((run.shift_id.as_str(), run.run_index), halves.as_slice()))
                .collect();
            for (run, halves) in runs {
                let following = by_shift
                    .get(&(run.shift_id.as_str(), run.run_index + 1))
                    .and_then(|halves| halves.first());
                let Some(first) = halves.first() else {
                    continue;
                };
                // The generated days reach from the Sunday before the week
                // to the Monday after it, so the run can be there a week
                // early or late.
                let start = first.departure.rem_euclid(SECONDS_PER_WEEK);
                for at in [start - SECONDS_PER_WEEK, start, start + SECONDS_PER_WEEK] {
                    let run_at = RunAt { line: line_id, at, first: *first };
                    next.extend(run_at.links(halves, following, &journey_at));
                }
            }
        }
        Self { next }
    }

    /// What the train of `journey` does next, when the journey's run is
    /// known.
    fn next(&self, journey: uuid::Uuid) -> Option<Continuation> {
        self.next.get(&journey).copied()
    }
}

/// Each NIMBY run of `line` with the halves it runs: from where it enters
/// the line to the line's turn, then on from the turn to where it leaves.
/// `None` when the line was imported without the stops its runs enter and
/// leave at, or without its stop times.
fn run_halves(line: &Line) -> Option<Vec<RunHalves<'_>>> {
    let baseline = line.external_baseline.as_ref()?;
    let template = &line.external_template;
    let leaves = |stop: usize| template.get(stop).map(|&(_, departure)| departure);
    // The train stays put from stop `from` to stop `to` when it runs no time
    // between any two of them: they are one stop listed again.
    let stays = |from: usize, to: usize| {
        (from..to).all(|k| matches!((template.get(k), template.get(k + 1)), (Some(a), Some(b)) if b.0 == a.1))
    };
    let route_end = |route: &[crate::models::RouteSegment]| route.last().and_then(|segment| segment.external_stop_idx);
    let (forward_end, return_end) = (route_end(&line.forward_route), route_end(&line.return_route));
    line.external_departures
        .iter()
        .map(|(departure, run)| {
            let (enter, exit) = (run.enter_stop_idx?, run.exit_stop_idx?);
            // The stop a half ends at: the route's end, or where the run
            // leaves the line before it.
            let end = |route_end: Option<usize>| route_end.map_or(exit, |end| end.min(exit));
            let halves = match baseline.return_start_stop {
                Some(turn) if enter >= turn => {
                    vec![RunHalf { forward: false, departure: *departure, stays: stays(end(return_end), exit) }]
                }
                Some(turn) if exit > turn => vec![
                    RunHalf { forward: true, departure: *departure, stays: stays(end(forward_end), turn) },
                    RunHalf {
                        forward: false,
                        departure: departure - leaves(enter)? + leaves(turn)?,
                        stays: stays(end(return_end), exit),
                    },
                ],
                _ => vec![RunHalf { forward: true, departure: *departure, stays: stays(end(forward_end), exit) }],
            };
            Some((run, halves))
        })
        .collect()
}

impl TrainJourney {
    /// One train per direction of `line`'s auto schedule, from its first
    /// departures, on a Monday: forward first, then return.
    #[must_use]
    pub fn reference_journeys(line: &Line, graph: &RailwayGraph) -> [Option<TrainJourney>; 2] {
        let mut probe = line.clone();
        probe.schedule_mode = ScheduleMode::Auto;
        probe.manual_departures.clear();
        probe.days_of_week = DaysOfWeek::all();
        probe.last_departure = probe.first_departure;
        probe.return_last_departure = probe.return_first_departure;
        probe.forward_turnaround = false;
        probe.return_turnaround = false;
        let mut out = [None, None];
        for journey in
            Self::generate_journeys(std::slice::from_ref(&probe), graph, Some(Weekday::Mon))
                .into_values()
        {
            let slot = usize::from(!journey.is_forward);
            out[slot] = Some(journey);
        }
        out
    }

    /// Process segments without duration (fallback for missing durations)
    #[allow(clippy::too_many_arguments)]
    fn process_segments_without_duration(
        segments_without_duration: &[usize],
        route: &[crate::models::RouteSegment],
        route_nodes: &[Option<petgraph::stable_graph::NodeIndex>],
        graph: &RailwayGraph,
        departure_time: NaiveDateTime,
        cumulative_time: &mut Duration,
        station_times: &mut Vec<(petgraph::stable_graph::NodeIndex, NaiveDateTime, NaiveDateTime)>,
        segments: &mut Vec<JourneySegment>,
        timing_inherited: &mut Vec<bool>,
    ) {
        for &seg_idx in segments_without_duration {
            let seg = &route[seg_idx];
            let arrival_time = departure_time + *cumulative_time;

            // Only add wait time if the destination node is not a junction
            let is_junction = route_nodes.get(seg_idx + 1)
                .and_then(|&node_idx| node_idx)
                .and_then(|node_idx| graph.graph.node_weight(node_idx))
                .is_some_and(|node| node.as_junction().is_some());

            if !is_junction {
                *cumulative_time += seg.wait_time;
            }
            let departure_from_station = departure_time + *cumulative_time;

            if let Some(node_idx) = route_nodes[seg_idx + 1] {
                station_times.push((node_idx, arrival_time, departure_from_station));

                // Segments without duration are fallback/inherited timing
                timing_inherited.push(true);

                segments.push(JourneySegment {
                    edge_index: seg.edge_index,
                    track_index: seg.track_index,
                    origin_platform: seg.origin_platform,
                    destination_platform: seg.destination_platform,
                    alternative_platforms: seg.alternative_platforms.clone(),
                });
            }
        }
    }

    /// Find how many consecutive segments have no duration starting from index+1
    fn count_segments_without_duration(route: &[crate::models::RouteSegment], start_index: usize) -> Vec<usize> {
        let mut segments_to_cover = vec![start_index];
        let mut j = start_index + 1;
        while j < route.len() && route[j].duration.is_none() {
            segments_to_cover.push(j);
            j += 1;
        }
        segments_to_cover
    }

    fn count_segments_from_duration_list(durations: &[Option<Duration>], start_index: usize) -> Vec<usize> {
        let mut segments_to_cover = vec![start_index];
        let mut j = start_index + 1;
        while j < durations.len() && durations[j].is_none() {
            segments_to_cover.push(j);
            j += 1;
        }
        segments_to_cover
    }

    /// Build return route duration map from forward route, mirroring inheritance pattern
    fn build_synced_return_durations(
        forward_route: &[crate::models::RouteSegment],
        return_route_len: usize,
    ) -> Vec<Option<Duration>> {
        // If routes have mismatched lengths, fall back to empty durations
        if forward_route.len() != return_route_len {
            log::warn!(
                "Forward route has {} segments but return route has {} - durations may not sync correctly",
                forward_route.len(), return_route_len
            );
            return vec![None; return_route_len];
        }

        let mut durations = vec![None; return_route_len];

        // Walk forward route to find segments with durations and their spans
        let mut i = 0;
        while i < forward_route.len() {
            if let Some(duration) = forward_route[i].duration {
                // Count how many segments this duration covers in forward route
                let forward_span = Self::count_segments_without_duration(forward_route, i);
                let span_len = forward_span.len();

                // Mirror this span to return route
                // Forward segment i covering span_len segments maps to:
                // Return segment starting at (len - i - span_len)
                let return_start = return_route_len.saturating_sub(i + span_len);
                if return_start < durations.len() {
                    durations[return_start] = Some(duration);
                }

                i += span_len;
            } else {
                i += 1;
            }
        }

        durations
    }

    /// Process segments with duration inheritance and add station times/segments
    #[allow(clippy::too_many_arguments)]
    fn process_segments_with_duration(
        segments_since_duration: &[usize],
        duration: Duration,
        route: &[crate::models::RouteSegment],
        route_nodes: &[Option<petgraph::stable_graph::NodeIndex>],
        graph: &RailwayGraph,
        departure_time: NaiveDateTime,
        cumulative_time: &mut Duration,
        station_times: &mut Vec<(petgraph::stable_graph::NodeIndex, NaiveDateTime, NaiveDateTime)>,
        segments: &mut Vec<JourneySegment>,
        timing_inherited: &mut Vec<bool>,
    ) {
        let segments_to_cover = segments_since_duration.len();
        let duration_per_segment = if segments_to_cover > 0 {
            duration / i32::try_from(segments_to_cover).unwrap_or(1)
        } else {
            duration
        };

        for (idx, &seg_idx) in segments_since_duration.iter().enumerate() {
            let seg = &route[seg_idx];
            *cumulative_time += duration_per_segment;
            let arrival_time = departure_time + *cumulative_time;

            // Only add wait time if the destination node is not a junction
            let is_junction = route_nodes.get(seg_idx + 1)
                .and_then(|&node_idx| node_idx)
                .and_then(|node_idx| graph.graph.node_weight(node_idx))
                .is_some_and(|node| node.as_junction().is_some());

            if !is_junction {
                *cumulative_time += seg.wait_time;
            }
            let departure_from_station = departure_time + *cumulative_time;

            if let Some(node_idx) = route_nodes[seg_idx + 1] {
                station_times.push((node_idx, arrival_time, departure_from_station));

                // First segment has explicit timing, subsequent segments have inherited timing
                let is_inherited = idx > 0;
                timing_inherited.push(is_inherited);

                segments.push(JourneySegment {
                    edge_index: seg.edge_index,
                    track_index: seg.track_index,
                    origin_platform: seg.origin_platform,
                    destination_platform: seg.destination_platform,
                    alternative_platforms: seg.alternative_platforms.clone(),
                });
            }
        }
    }

    /// Generate train journeys for all lines throughout the day
    ///
    /// # Arguments
    /// * `lines` - The lines to generate journeys for
    /// * `graph` - The railway graph
    /// * `selected_day` - Optional day of week filter. If provided, only generates journeys for lines operating on that day
    ///
    /// # Panics
    /// Panics if `BASE_DATE` cannot be converted to a valid datetime at midnight (00:00:00)
    #[must_use]
    pub fn generate_journeys(lines: &[Line], graph: &RailwayGraph, selected_day: Option<Weekday>) -> HashMap<uuid::Uuid, TrainJourney> {
        let mut journeys = HashMap::new();

        // Determine which days to simulate
        let days_to_simulate: Vec<(Weekday, i64)> = if let Some(day) = selected_day {
            // Only simulate the selected day
            vec![(day, 0)]
        } else {
            // Simulate Sunday from previous week (day -1) to catch late Sunday trains
            // that extend into Monday, then the full week (days 0-6)
            vec![
                (Weekday::Sun, -1), // Previous week's Sunday for wraparound conflicts
                (Weekday::Mon, 0),
                (Weekday::Tue, 1),
                (Weekday::Wed, 2),
                (Weekday::Thu, 3),
                (Weekday::Fri, 4),
                (Weekday::Sat, 5),
                (Weekday::Sun, 6),
            ]
        };

        for (weekday, day_offset) in days_to_simulate {
            let day_filter = weekday_to_days_of_week(weekday);
            let current_date = BASE_DATE + Duration::days(day_offset);

            for line in lines {
                if line.forward_route.is_empty() && line.return_route.is_empty() {
                    continue;
                }

                // Filter by day of week
                if !line.days_of_week.contains(day_filter) {
                    continue;
                }

                match line.schedule_mode {
                    ScheduleMode::Auto => {
                        // Generate auto-scheduled forward journeys
                        Self::generate_forward_journeys(&mut journeys, line, graph, current_date);

                        // Generate auto-scheduled return journeys
                        Self::generate_return_journeys(&mut journeys, line, graph, current_date);

                        // Also generate any manual departures (for special services)
                        Self::generate_manual_journeys(&mut journeys, line, graph, current_date, day_filter);
                    }
                    ScheduleMode::Manual => {
                        // Generate journeys from manual departures only
                        Self::generate_manual_journeys(&mut journeys, line, graph, current_date, day_filter);
                    }
                }
            }
        }

        // Filter out journeys from day -1 (previous Sunday) that don't extend into the current week
        // Keep only journeys that have at least one station time >= Monday 00:00:00
        if selected_day.is_none() {
            let week_start = BASE_DATE.and_hms_opt(0, 0, 0).expect("Valid datetime");
            journeys.retain(|_, journey| {
                // Check if any station time (arrival or departure) is within the current week
                journey.station_times.iter().any(|(_, arrival, departure)| {
                    *arrival >= week_start || *departure >= week_start
                })
            });
        }

        // Apply turnaround logic: extend departure times for journeys with turnaround enabled
        let week_start_s = selected_day.map_or(0, |day| i64::from(day.num_days_from_monday()) * SECONDS_PER_DAY);
        Self::apply_turnaround_extensions(&mut journeys, lines, week_start_s);

        journeys
    }

    /// Extend the last stop's departure of each journey of a line with
    /// turnaround on to when the train leaves that terminus again. A
    /// journey of a known NIMBY run waits for the same train's next part of
    /// its shift on the line (see [`ShiftContinuations`]), and keeps its
    /// booked stand when the train goes elsewhere. Any other journey waits
    /// for the line's first opposite-direction journey from the same
    /// station and platform. Never more than [`MAX_TURNAROUND_HOURS`].
    /// `week_start_s` is where the generated day starts in the NIMBY week.
    fn apply_turnaround_extensions(
        journeys: &mut HashMap<uuid::Uuid, TrainJourney>,
        lines: &[Line],
        week_start_s: i64,
    ) {
        type DepartureLookupKey = (uuid::Uuid, petgraph::stable_graph::NodeIndex, usize, bool);
        type DepartureLookupValue = Vec<(uuid::Uuid, NaiveDateTime)>;

        // Build a map of line_id -> line for quick lookup
        let line_map: HashMap<uuid::Uuid, &Line> = lines.iter().map(|l| (l.id, l)).collect();
        let shifts = ShiftContinuations::new(journeys, lines, week_start_s);
        let max_turnaround_wait = Duration::hours(MAX_TURNAROUND_HOURS);

        // Build lookup: (line_id, first_station, first_platform, is_forward) -> sorted list of arrival times
        // We store arrival times because services may have wait times at their first station
        let mut departure_lookup: HashMap<DepartureLookupKey, DepartureLookupValue> = HashMap::new();

        for (journey_id, journey) in journeys.iter() {
            if let Some((first_station, first_arrival, ..)) = journey.station_times.first() {
                let first_platform = if journey.segments.is_empty() {
                    0
                } else {
                    journey.segments[0].origin_platform
                };

                let key = (journey.line_id, *first_station, first_platform, journey.is_forward);
                // Store arrival times - we need this to account for wait times at first station
                departure_lookup.entry(key).or_default().push((*journey_id, *first_arrival));
            }
        }

        // Sort all arrival time lists for efficient lookup
        for times in departure_lookup.values_mut() {
            times.sort_by_key(|(_, time)| *time);
        }

        // Now extend journeys with turnaround enabled
        let mut extensions: Vec<(uuid::Uuid, NaiveDateTime)> = Vec::new();

        for (journey_id, journey) in journeys.iter() {
            // Check if this line has turnaround enabled for this direction
            let Some(line) = line_map.get(&journey.line_id) else { continue; };
            let turnaround_enabled = if journey.is_forward {
                line.forward_turnaround
            } else {
                line.return_turnaround
            };

            if !turnaround_enabled {
                continue;
            }

            // Get last station info
            let Some((last_station, last_arrival, ..)) = journey.station_times.last() else { continue; };
            let within_turnaround = |next_arrival: NaiveDateTime| {
                next_arrival >= *last_arrival && next_arrival - *last_arrival <= max_turnaround_wait
            };

            // The same train's next run, when the journey's run is known.
            if let Some(next) = shifts.next(*journey_id) {
                let runs = match next {
                    Continuation::Runs(next) => Some(next),
                    Continuation::Elsewhere => None,
                };
                let leaves = runs
                    .and_then(|next| journeys.get(&next))
                    .and_then(|next| next.station_times.first())
                    .filter(|(station, arrival, _)| station == last_station && within_turnaround(*arrival));
                if let Some((_, next_arrival, _)) = leaves {
                    extensions.push((*journey_id, *next_arrival));
                }
                continue;
            }

            let last_platform = if journey.segments.len() >= 2 {
                journey.segments[journey.segments.len() - 1].destination_platform
            } else if journey.segments.is_empty() {
                0
            } else {
                journey.segments[0].destination_platform
            };

            // Look for opposite-direction journeys from this station/platform
            let lookup_key = (journey.line_id, *last_station, last_platform, !journey.is_forward);
            if let Some(opposite_arrivals) = departure_lookup.get(&lookup_key) {
                // Find the first arrival at or after this journey's arrival (accounts for wait time at first station)
                // But limit to reasonable turnaround times (3 hours max to avoid overnight waits)
                if let Some((_, next_arrival)) = opposite_arrivals.iter()
                    .find(|(_, arr_time)| within_turnaround(*arr_time)) {
                    // Extend this journey's departure time to match opposite service's arrival
                    extensions.push((*journey_id, *next_arrival));
                }
            }
        }

        // Apply extensions
        for (journey_id, new_departure) in extensions {
            if let Some(journey) = journeys.get_mut(&journey_id) {
                if let Some(last_time) = journey.station_times.last_mut() {
                    last_time.2 = new_departure; // Update departure time
                }
            }
        }
    }

    /// The node a route starts at: the end of its first edge not shared
    /// with the second. A one-section route starts where its track allows
    /// travel from, else at `start_hint` when that is one of its ends, else
    /// at the edge's source.
    fn determine_start_node(
        first_segment: &crate::models::RouteSegment,
        second_segment: Option<&crate::models::RouteSegment>,
        graph: &RailwayGraph,
        start_hint: Option<petgraph::stable_graph::NodeIndex>,
    ) -> Option<petgraph::stable_graph::NodeIndex> {
        let first_edge_idx = petgraph::graph::EdgeIndex::new(first_segment.edge_index);
        let (from1, to1) = graph.get_track_endpoints(first_edge_idx)?;

        let Some(second_seg) = second_segment else {
            let direction = graph
                .graph
                .edge_weight(first_edge_idx)
                .and_then(|segment| segment.tracks.get(first_segment.track_index))
                .map(|track| track.direction);
            return Some(match direction {
                Some(TrackDirection::Forward) => from1,
                Some(TrackDirection::Backward) => to1,
                _ => start_hint
                    .filter(|&hint| hint == from1 || hint == to1)
                    .unwrap_or(from1),
            });
        };

        let second_edge_idx = petgraph::graph::EdgeIndex::new(second_seg.edge_index);
        let Some((from2, to2)) = graph.get_track_endpoints(second_edge_idx) else {
            return Some(from1);
        };

        // Start from the endpoint NOT shared with the second edge
        if from1 == from2 || from1 == to2 {
            Some(to1)
        } else {
            Some(from1)
        }
    }

    /// The nodes `line`'s forward or return route visits, in order. A
    /// one-section route starts where the line's other route ends.
    pub(crate) fn line_route_nodes(
        line: &Line,
        forward: bool,
        graph: &RailwayGraph,
    ) -> Vec<Option<petgraph::stable_graph::NodeIndex>> {
        let route = if forward {
            &line.forward_route
        } else {
            &line.return_route
        };
        let start_hint = if route.len() == 1 {
            Self::other_route_end(line, forward, graph)
        } else {
            None
        };
        Self::build_route_nodes(route, graph, start_hint)
    }

    /// Where the route opposite to the `forward` one ends: for the return
    /// route, the forward route's end; for the forward route, the return
    /// route's end when that route has two or more sections and so fixes
    /// its own direction.
    fn other_route_end(
        line: &Line,
        forward: bool,
        graph: &RailwayGraph,
    ) -> Option<petgraph::stable_graph::NodeIndex> {
        let nodes = if !forward {
            Self::line_route_nodes(line, true, graph)
        } else if line.return_route.len() >= 2 {
            Self::build_route_nodes(&line.return_route, graph, None)
        } else {
            return None;
        };
        nodes.last().copied().flatten()
    }

    fn build_route_nodes(
        route: &[crate::models::RouteSegment],
        graph: &RailwayGraph,
        start_hint: Option<petgraph::stable_graph::NodeIndex>,
    ) -> Vec<Option<petgraph::stable_graph::NodeIndex>> {
        let mut route_nodes: Vec<Option<petgraph::stable_graph::NodeIndex>> = Vec::with_capacity(route.len() + 1);

        // Determine the starting node
        if let Some(first_segment) = route.first() {
            let start_node =
                Self::determine_start_node(first_segment, route.get(1), graph, start_hint);
            route_nodes.push(start_node);
        }

        // Build remaining nodes by following connections
        for segment in route {
            let edge_idx = petgraph::graph::EdgeIndex::new(segment.edge_index);
            let Some(endpoints) = graph.get_track_endpoints(edge_idx) else {
                route_nodes.push(None);
                continue;
            };

            let Some(Some(prev_node)) = route_nodes.last() else {
                route_nodes.push(Some(endpoints.1));
                continue;
            };

            let next_node = if endpoints.0 == *prev_node {
                endpoints.1
            } else {
                endpoints.0
            };
            route_nodes.push(Some(next_node));
        }

        route_nodes
    }

    fn generate_forward_journeys(
        journeys: &mut HashMap<uuid::Uuid, TrainJourney>,
        line: &Line,
        graph: &RailwayGraph,
        current_date: chrono::NaiveDate,
    ) {
        // Safety limit: maximum total iterations to prevent infinite loops
        const MAX_ITERATIONS: usize = 10000;

        if line.forward_route.is_empty() {
            return;
        }

        // Convert the line's first_departure time to the current date
        let Some(mut departure_time) = time_on_date(line.first_departure, current_date) else {
            return;
        };

        // Pre-compute route node indices
        let route_nodes = Self::line_route_nodes(line, true, graph);

        let mut journey_count = 0;
        let line_id = line.id;
        let line_name = line.code.clone();
        let color = line.color.clone();
        let thickness = line.thickness;

        // Detect if last departure should roll over to next day
        let last_departure_needs_rollover = line.last_departure.time() < line.first_departure.time();

        // Guard against zero frequency which would cause infinite loop
        if line.frequency.num_milliseconds() == 0 {
            return;
        }

        // Safety limit: maximum total iterations to prevent infinite loops
        let mut total_iterations = 0;

        while journey_count < MAX_JOURNEYS_PER_LINE {
            total_iterations += 1;
            if total_iterations > MAX_ITERATIONS {
                log::warn!(
                    "Forward journey generation for line '{}' exceeded {} iterations, stopping",
                    line.code, MAX_ITERATIONS
                );
                break;
            }

            let mut station_times = Vec::with_capacity(route_nodes.len());
            let mut segments = Vec::with_capacity(line.forward_route.len());
            let mut timing_inherited = Vec::with_capacity(route_nodes.len());

            // Apply first stop wait time to the first station
            let first_wait_time = line.first_stop_wait_time;
            // cumulative_time tracks time elapsed since departure from first station
            // It starts at 0, not first_wait_time (first_wait_time only affects first station arrival)
            let mut cumulative_time = Duration::zero();

            // Add first node (station or junction) with wait time
            // Wait time is retroactive: arrival = departure - wait_time
            if let Some(node_idx) = route_nodes[0] {
                station_times.push((node_idx, departure_time - first_wait_time, departure_time));
                // First station has explicit timing (from first_departure)
                timing_inherited.push(false);
            }

            // Walk the route, handling duration inheritance
            // When a segment has a duration, it covers all segments until the next duration
            let mut i = 0;
            while i < line.forward_route.len() {
                if let Some(duration) = line.forward_route[i].duration {
                    let segments_to_cover = Self::count_segments_without_duration(&line.forward_route, i);
                    let next_index = segments_to_cover.last().copied().unwrap_or(i) + 1;

                    Self::process_segments_with_duration(
                        &segments_to_cover,
                        duration,
                        &line.forward_route,
                        &route_nodes,
                        graph,
                        departure_time,
                        &mut cumulative_time,
                        &mut station_times,
                        &mut segments,
                        &mut timing_inherited,
                    );

                    i = next_index;
                } else {
                    // Segment without duration and no previous duration - use fallback
                    Self::process_segments_without_duration(
                        &[i],
                        &line.forward_route,
                        &route_nodes,
                        graph,
                        departure_time,
                        &mut cumulative_time,
                        &mut station_times,
                        &mut segments,
                        &mut timing_inherited,
                    );
                    i += 1;
                }
            }

            if station_times.len() >= 2 {
                // Validate journey integrity
                if segments.len() != station_times.len() - 1 {
                    log::error!(
                        "Journey construction error for line '{}': {} segments but {} stations (expected {})",
                        line_name, segments.len(), station_times.len(), station_times.len() - 1
                    );
                    // Skip this invalid journey
                    departure_time += line.frequency;
                    continue;
                }

                let id = uuid::Uuid::new_v4();
                // Use odd numbers for forward journeys (1, 3, 5, 7, ...)
                let train_number = generate_train_number(&line.auto_train_number_format, &line_name, (journey_count * 2) + 1);
                let route_start_node = station_times.first().map(|(node_idx, _, _)| *node_idx);
                let route_end_node = station_times.last().map(|(node_idx, _, _)| *node_idx);
                journeys.insert(id, TrainJourney {
                    id,
                    line_id,
                    train_number,
                    departure_time,
                    station_times,
                    segments,
                    color: color.clone(),
                    thickness,
                    route_start_node,
                    route_end_node,
                    timing_inherited,
                    is_forward: true,
                });
                journey_count += 1;
            }

            departure_time += line.frequency;

            // Check if next departure would be after the last departure time
            let Some(mut last_departure_on_date) = time_on_date(line.last_departure, current_date) else {
                break;
            };
            // If last departure is before first departure, it means next day
            if last_departure_needs_rollover {
                last_departure_on_date += chrono::Duration::days(1);
            }
            if departure_time > last_departure_on_date {
                break;
            }
        }
    }

    fn generate_manual_journeys(
        journeys: &mut HashMap<uuid::Uuid, TrainJourney>,
        line: &Line,
        graph: &RailwayGraph,
        current_date: chrono::NaiveDate,
        day_filter: DaysOfWeek,
    ) {
        let mut sequence = 1;

        // Determine end of day
        let Some(end_of_day) = current_date.and_hms_opt(23, 59, 59) else {
            return;
        };

        for manual_dep in &line.manual_departures {
            // Filter by day of week
            if !manual_dep.days_of_week.contains(day_filter) {
                continue;
            }

            // Convert the manual departure time to the current date
            let Some(initial_departure_time) = time_on_date(manual_dep.time, current_date) else {
                continue;
            };

            let from_idx = manual_dep.from_station;
            let to_idx = manual_dep.to_station;

            // Check if this is a repeating departure
            // A repeat interval that isn't positive never advances, so it counts as no repeat
            if let Some(repeat_interval) = manual_dep
                .repeat_interval
                .filter(|interval| *interval > Duration::zero())
            {
                // Determine when to stop repeating
                let repeat_until = if let Some(until_time) = manual_dep.repeat_until {
                    time_on_date(until_time, current_date).unwrap_or(end_of_day)
                } else {
                    end_of_day
                };

                // Generate multiple journeys at the repeat interval
                let mut current_departure = initial_departure_time;

                while current_departure <= repeat_until {
                    Self::try_generate_manual_journey(
                        journeys,
                        line,
                        graph,
                        current_departure,
                        from_idx,
                        to_idx,
                        manual_dep.train_number.as_ref(),
                        &mut sequence,
                    );

                    // Move to next departure time
                    current_departure += repeat_interval;
                }
            } else {
                // Single departure (no repeat)
                Self::try_generate_manual_journey(
                    journeys,
                    line,
                    graph,
                    initial_departure_time,
                    from_idx,
                    to_idx,
                    manual_dep.train_number.as_ref(),
                    &mut sequence,
                );
            }
        }
    }

    /// Try to generate a single manual journey on either forward or return route
    /// Returns true if a journey was successfully generated
    fn try_generate_manual_journey(
        journeys: &mut HashMap<uuid::Uuid, TrainJourney>,
        line: &Line,
        graph: &RailwayGraph,
        departure_time: NaiveDateTime,
        from_idx: petgraph::graph::NodeIndex,
        to_idx: petgraph::graph::NodeIndex,
        custom_train_number: Option<&String>,
        sequence: &mut usize,
    ) -> bool {
        // Use custom train number if provided, otherwise generate one
        let train_number = custom_train_number.cloned()
            .unwrap_or_else(|| generate_train_number(&line.auto_train_number_format, &line.code, *sequence));

        // Try forward route first
        if let Some(journey) = Self::generate_manual_journey_for_route(
            &line.forward_route,
            line,
            graph,
            departure_time,
            from_idx,
            to_idx,
            &train_number,
            true, // is_forward
        ) {
            journeys.insert(journey.id, journey);
            *sequence += 1;
            return true;
        }

        // Try return route if forward didn't work
        if let Some(journey) = Self::generate_manual_journey_for_route(
            &line.return_route,
            line,
            graph,
            departure_time,
            from_idx,
            to_idx,
            &train_number,
            false, // is_forward
        ) {
            journeys.insert(journey.id, journey);
            *sequence += 1;
            return true;
        }

        false
    }

    fn generate_manual_journey_for_route(
        route: &[crate::models::RouteSegment],
        line: &Line,
        graph: &RailwayGraph,
        departure_time: NaiveDateTime,
        from_idx: petgraph::graph::NodeIndex,
        to_idx: petgraph::graph::NodeIndex,
        train_number: &str,
        is_forward: bool,
    ) -> Option<TrainJourney> {
        // Use the same route node building logic as auto-generated journeys
        let route_nodes_opt = Self::line_route_nodes(line, is_forward, graph);

        // Find positions of from and to stations in the ORIGINAL route_nodes array
        // (before filtering out None values), so indices align with route segments
        let from_pos = route_nodes_opt.iter().position(|&n| n == Some(from_idx))?;
        let to_pos = route_nodes_opt.iter().position(|&n| n == Some(to_idx))?;

        // Check if this is a valid path (from before to in this route)
        if from_pos >= to_pos {
            return None;
        }

        // Build station times for this journey segment
        let mut station_times = Vec::new();
        let mut segments = Vec::new();
        let mut timing_inherited = Vec::new();

        // Add first node (station or junction) with wait time
        // Wait time is retroactive: arrival = departure - wait_time
        let first_wait = if is_forward { line.first_stop_wait_time } else { line.return_first_stop_wait_time };
        station_times.push((from_idx, departure_time - first_wait, departure_time));
        // First station has explicit timing (from departure_time)
        timing_inherited.push(false);

        // cumulative_time tracks time elapsed since departure from first station
        // It starts at 0, not first_wait (first_wait only affects first station arrival)
        let mut cumulative_time = Duration::zero();

        let mut i = from_pos;
        while i < to_pos {
            if let Some(duration) = route[i].duration {
                // Find all segments until the next duration (or end of route segment)
                let mut segments_to_cover = vec![i];
                let mut j = i + 1;
                while j < to_pos && route[j].duration.is_none() {
                    segments_to_cover.push(j);
                    j += 1;
                }

                Self::process_segments_with_duration(
                    &segments_to_cover,
                    duration,
                    route,
                    &route_nodes_opt,
                    graph,
                    departure_time,
                    &mut cumulative_time,
                    &mut station_times,
                    &mut segments,
                    &mut timing_inherited,
                );

                i = j;
            } else {
                Self::process_segments_without_duration(
                    &[i],
                    route,
                    &route_nodes_opt,
                    graph,
                    departure_time,
                    &mut cumulative_time,
                    &mut station_times,
                    &mut segments,
                    &mut timing_inherited,
                );
                i += 1;
            }
        }

        if station_times.len() >= 2 {
            let route_start_node = station_times.first().map(|(node_idx, _, _)| *node_idx);
            let route_end_node = station_times.last().map(|(node_idx, _, _)| *node_idx);
            Some(TrainJourney {
                id: uuid::Uuid::new_v4(),
                line_id: line.id,
                train_number: train_number.to_string(),
                departure_time,
                station_times,
                segments,
                color: line.color.clone(),
                thickness: line.thickness,
                route_start_node,
                route_end_node,
                timing_inherited,
                is_forward,
            })
        } else {
            None
        }
    }

    fn generate_return_journeys(
        journeys: &mut HashMap<uuid::Uuid, TrainJourney>,
        line: &Line,
        graph: &RailwayGraph,
        current_date: chrono::NaiveDate,
    ) {
        // Safety limit: maximum total iterations to prevent infinite loops
        const MAX_ITERATIONS: usize = 10000;

        if line.return_route.is_empty() {
            return;
        }

        // Convert the line's return_first_departure time to the current date
        let Some(mut return_departure_time) = time_on_date(line.return_first_departure, current_date) else {
            return;
        };

        // Pre-compute route node indices
        let route_nodes = Self::line_route_nodes(line, false, graph);


        let mut return_journey_count = 0;
        let line_id = line.id;
        let line_name = line.code.clone();
        let color = line.color.clone();
        let thickness = line.thickness;

        // Detect if last departure should roll over to next day
        let return_last_departure_needs_rollover = line.return_last_departure.time() < line.return_first_departure.time();

        // Guard against zero frequency which would cause infinite loop
        if line.frequency.num_milliseconds() == 0 {
            return;
        }

        // Safety limit: maximum total iterations to prevent infinite loops
        let mut total_iterations = 0;

        while return_journey_count < MAX_JOURNEYS_PER_LINE {
            total_iterations += 1;
            if total_iterations > MAX_ITERATIONS {
                log::warn!(
                    "Return journey generation for line '{}' exceeded {} iterations, stopping",
                    line.code, MAX_ITERATIONS
                );
                break;
            }

            let mut station_times = Vec::with_capacity(route_nodes.len());
            let mut segments = Vec::with_capacity(line.return_route.len());
            let mut timing_inherited = Vec::with_capacity(route_nodes.len());

            // Apply first stop wait time to the first station
            let first_wait_time = line.return_first_stop_wait_time;
            // cumulative_time tracks time elapsed since departure from first station
            // It starts at 0, not first_wait_time (first_wait_time only affects first station arrival)
            let mut cumulative_time = Duration::zero();

            // Add first node (station or junction) with wait time
            // Wait time is retroactive: arrival = departure - wait_time
            if let Some(node_idx) = route_nodes[0] {
                station_times.push((node_idx, return_departure_time - first_wait_time, return_departure_time));
                // First station has explicit timing (from return_first_departure)
                timing_inherited.push(false);
            }

            // Build duration lookup from forward route if sync is enabled
            // This mirrors the forward route's duration inheritance pattern in reverse
            let return_durations: Vec<Option<Duration>> = if line.sync_routes {
                Self::build_synced_return_durations(&line.forward_route, line.return_route.len())
            } else {
                // Use return route's own durations
                line.return_route.iter().map(|seg| seg.duration).collect()
            };

            // Walk the return route, handling duration inheritance
            let mut i = 0;
            while i < line.return_route.len() {
                if let Some(duration) = return_durations.get(i).and_then(|d| *d) {
                    // Count segments covered by this duration (including segments without duration that follow)
                    let segments_to_cover = Self::count_segments_from_duration_list(&return_durations, i);
                    let next_index = segments_to_cover.last().copied().unwrap_or(i) + 1;

                    Self::process_segments_with_duration(
                        &segments_to_cover,
                        duration,
                        &line.return_route,
                        &route_nodes,
                        graph,
                        return_departure_time,
                        &mut cumulative_time,
                        &mut station_times,
                        &mut segments,
                        &mut timing_inherited,
                    );

                    i = next_index;
                } else {
                    Self::process_segments_without_duration(
                        &[i],
                        &line.return_route,
                        &route_nodes,
                        graph,
                        return_departure_time,
                        &mut cumulative_time,
                        &mut station_times,
                        &mut segments,
                        &mut timing_inherited,
                    );
                    i += 1;
                }
            }

            if station_times.len() >= 2 {
                // Validate journey integrity
                if segments.len() != station_times.len() - 1 {
                    log::error!(
                        "Journey construction error for line '{}' (return): {} segments but {} stations (expected {})",
                        line_name, segments.len(), station_times.len(), station_times.len() - 1
                    );
                    // Skip this invalid journey
                    return_departure_time += line.frequency;
                    continue;
                }

                let id = uuid::Uuid::new_v4();
                // Use even numbers for return journeys (2, 4, 6, 8, ...)
                let train_number = generate_train_number(&line.auto_train_number_format, &line_name, (return_journey_count + 1) * 2);
                let route_start_node = station_times.first().map(|(node_idx, _, _)| *node_idx);
                let route_end_node = station_times.last().map(|(node_idx, _, _)| *node_idx);
                journeys.insert(id, TrainJourney {
                    id,
                    line_id,
                    train_number,
                    departure_time: return_departure_time,
                    station_times,
                    segments,
                    color: color.clone(),
                    thickness,
                    route_start_node,
                    route_end_node,
                    timing_inherited,
                    is_forward: false,
                });
                return_journey_count += 1;
            }

            return_departure_time += line.frequency;

            // Check if next departure would be after the last departure time
            let Some(mut last_departure_on_date) = time_on_date(line.return_last_departure, current_date) else {
                break;
            };
            // If last departure is before first departure, it means next day
            if return_last_departure_needs_rollover {
                last_departure_on_date += chrono::Duration::days(1);
            }
            if return_departure_time > last_departure_on_date {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{RouteSegment, RailwayGraph, Line, ScheduleMode, Track, TrackDirection, Stations, Tracks};

    const TEST_COLOR: &str = "#FF0000";
    const TEST_THICKNESS: f64 = 2.0;

    fn create_test_graph() -> RailwayGraph {
        let mut graph = RailwayGraph::new();
        let idx1 = graph.add_or_get_station("Station A".to_string());
        let idx2 = graph.add_or_get_station("Station B".to_string());
        let idx3 = graph.add_or_get_station("Station C".to_string());

        graph.add_track(idx1, idx2, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(idx2, idx3, vec![Track { direction: TrackDirection::Bidirectional }], None);

        graph
    }

    fn create_test_line(graph: &RailwayGraph) -> Line {
        let idx1 = graph.get_station_index("Station A").expect("Station A exists");
        let idx2 = graph.get_station_index("Station B").expect("Station B exists");
        let idx3 = graph.get_station_index("Station C").expect("Station C exists");

        let edge1 = graph.graph.find_edge(idx1, idx2).expect("edge exists");
        let edge2 = graph.graph.find_edge(idx2, idx3).expect("edge exists");

        Line {
            id: uuid::Uuid::new_v4(),
            name: "Test Line".to_string(),
            color: TEST_COLOR.to_string(),
            thickness: TEST_THICKNESS,
            visible: true,
            forward_route: vec![
                RouteSegment {
                    edge_index: edge1.index(),
                    track_index: 0,
                    origin_platform: 0,
                    destination_platform: 0,
                    duration: Some(Duration::minutes(10)),
                    wait_time: Duration::seconds(30),
                    external_stop_idx: None,
                    alternative_platforms: crate::models::AlternativePlatforms::default(),
                },
                RouteSegment {
                    edge_index: edge2.index(),
                    track_index: 0,
                    origin_platform: 0,
                    destination_platform: 0,
                    duration: Some(Duration::minutes(15)),
                    wait_time: Duration::seconds(30),
                    external_stop_idx: None,
                    alternative_platforms: crate::models::AlternativePlatforms::default(),
                },
            ],
            return_route: vec![],
            first_departure: BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"),
            return_first_departure: BASE_DATE.and_hms_opt(8, 30, 0).expect("valid time"),
            frequency: Duration::hours(1),
            schedule_mode: ScheduleMode::Auto,
            days_of_week: crate::models::DaysOfWeek::ALL_DAYS,
            manual_departures: vec![],
            sync_routes: true,
            auto_train_number_format: "{line} {seq:04}".to_string(),
            last_departure: BASE_DATE.and_hms_opt(22, 0, 0).expect("valid time"),
            return_last_departure: BASE_DATE.and_hms_opt(22, 0, 0).expect("valid time"),
            default_wait_time: Duration::seconds(30),
            first_stop_wait_time: Duration::zero(),
            return_first_stop_wait_time: Duration::zero(),
            sort_index: None,
            sync_departure_offsets: false,
            folder_id: None,
            code: String::new(),
            style: crate::models::LineStyle::default(),
            forward_turnaround: false,
            return_turnaround: false,
            external_id: None,
            external_departures: Vec::new(),
            train_length_m: None,
            min_turnaround_s: None,
            fleet_in_save: None,
            external_template: Vec::new(),
            external_baseline: None,
            path_blocks: Vec::new(),
            path_segments: Vec::new(),
            stop_segments: Vec::new(),
        }
    }

    #[test]
    fn a_one_section_return_route_runs_back_the_way_the_forward_route_came() {
        let graph = create_test_graph();
        let a = graph
            .get_station_index("Station A")
            .expect("Station A exists");
        let b = graph
            .get_station_index("Station B")
            .expect("Station B exists");
        let mut line = create_test_line(&graph);
        line.forward_route.truncate(1);
        line.return_route = line.forward_route.clone();

        let ends = |journeys: &HashMap<uuid::Uuid, TrainJourney>, forward: bool| {
            let journey = journeys
                .values()
                .find(|journey| journey.is_forward == forward)
                .expect("a journey that way");
            let first = journey.station_times.first().map(|stop| stop.0);
            let last = journey.station_times.last().map(|stop| stop.0);
            (first, last)
        };
        let journeys = TrainJourney::generate_journeys(&[line.clone()], &graph, None);
        assert_eq!(ends(&journeys, true), (Some(a), Some(b)));
        assert_eq!(ends(&journeys, false), (Some(b), Some(a)));

        // The forward route starts where a two-section return route ends.
        let mut back = create_test_line(&graph);
        back.forward_route.truncate(1);
        let c = graph
            .get_station_index("Station C")
            .expect("Station C exists");
        let reversed: Vec<_> = create_test_line(&graph)
            .forward_route
            .into_iter()
            .rev()
            .collect();
        back.return_route = reversed;
        let journeys = TrainJourney::generate_journeys(&[back], &graph, None);
        assert_eq!(ends(&journeys, false), (Some(c), Some(a)));
        assert_eq!(ends(&journeys, true), (Some(a), Some(b)));

        // On a one-way track the track decides.
        let mut one_way = graph.clone();
        let edge = petgraph::stable_graph::EdgeIndex::new(line.forward_route[0].edge_index);
        one_way.graph[edge].tracks = vec![Track {
            direction: TrackDirection::Backward,
        }];
        let journeys = TrainJourney::generate_journeys(&[line], &one_way, None);
        assert_eq!(ends(&journeys, true), (Some(b), Some(a)));
    }

    #[test]
    fn test_journey_segment_creation() {
        let segment = JourneySegment {
            edge_index: 0,
            track_index: 1,
            origin_platform: 2,
            destination_platform: 3,
            alternative_platforms: crate::models::AlternativePlatforms::default(),
        };

        assert_eq!(segment.edge_index, 0);
        assert_eq!(segment.track_index, 1);
        assert_eq!(segment.origin_platform, 2);
        assert_eq!(segment.destination_platform, 3);
    }

    #[test]
    fn test_generate_journeys_empty_lines() {
        let graph = RailwayGraph::new();
        let lines = vec![];

        let journeys = TrainJourney::generate_journeys(&lines, &graph, None);

        assert_eq!(journeys.len(), 0);
    }

    #[test]
    fn test_generate_journeys_line_with_no_route() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);
        line.forward_route = vec![];
        line.return_route = vec![];

        let journeys = TrainJourney::generate_journeys(&[line], &graph, None);

        assert_eq!(journeys.len(), 0);
    }

    #[test]
    fn test_generate_forward_journeys() {
        let graph = create_test_graph();
        let line = create_test_line(&graph);
        let line_id = line.id;

        let journeys = TrainJourney::generate_journeys(&[line], &graph, None);

        assert!(!journeys.is_empty());

        let first_journey = journeys.values().next().expect("has journey");
        assert_eq!(first_journey.line_id, line_id);
        assert_eq!(first_journey.color, TEST_COLOR);
        assert_eq!(first_journey.thickness, TEST_THICKNESS);
        assert_eq!(first_journey.station_times.len(), 3);
        assert_eq!(first_journey.segments.len(), 2);

        // Verify stations by looking up their names
        let idx1 = graph.get_station_index("Station A").expect("Station A exists");
        let idx2 = graph.get_station_index("Station B").expect("Station B exists");
        let idx3 = graph.get_station_index("Station C").expect("Station C exists");
        assert_eq!(first_journey.station_times[0].0, idx1);
        assert_eq!(first_journey.station_times[1].0, idx2);
        assert_eq!(first_journey.station_times[2].0, idx3);
    }

    #[test]
    fn test_generate_journeys_respects_frequency() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);
        line.frequency = Duration::hours(2);

        // Test with a single day filter to check frequency within one day
        let journeys = TrainJourney::generate_journeys(&[line], &graph, Some(Weekday::Mon));

        let mut departure_times: Vec<_> = journeys.values()
            .map(|j| j.departure_time)
            .collect();
        departure_times.sort();

        // Check that journeys are spaced by 2 hours within the same day
        for i in 1..departure_times.len() {
            let diff = departure_times[i] - departure_times[i - 1];
            assert_eq!(diff, Duration::hours(2));
        }
    }

    #[test]
    fn test_generate_journeys_stops_at_last_departure() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);
        line.first_departure = BASE_DATE.and_hms_opt(20, 0, 0).expect("valid time");
        line.return_first_departure = BASE_DATE.and_hms_opt(20, 0, 0).expect("valid time");
        line.last_departure = BASE_DATE.and_hms_opt(21, 0, 0).expect("valid time");
        line.return_last_departure = BASE_DATE.and_hms_opt(21, 0, 0).expect("valid time");
        line.frequency = Duration::minutes(30);

        let journeys = TrainJourney::generate_journeys(&[line], &graph, Some(Weekday::Mon));

        // Should only generate journeys up to and including last_departure (21:00)
        // With 20:00 start, 30 min frequency, and 21:00 end: expect 20:00, 20:30, 21:00
        assert!(!journeys.is_empty());

        for journey in journeys.values() {
            assert!(journey.departure_time <= BASE_DATE.and_hms_opt(21, 0, 0).expect("valid time"),
                "Journey departed at {:?}, which is after 21:00", journey.departure_time);
        }
    }

    #[test]
    fn test_generate_journeys_respects_max_journeys() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);
        line.first_departure = BASE_DATE.and_hms_opt(0, 0, 0).expect("valid time");
        line.frequency = Duration::minutes(1); // Very frequent

        let journeys = TrainJourney::generate_journeys(&[line], &graph, None);

        // With 7 days, we should have at most MAX_JOURNEYS_PER_LINE per day
        assert!(journeys.len() <= MAX_JOURNEYS_PER_LINE * 7);
    }

    #[test]
    fn test_generate_return_journeys() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);

        let idx1 = graph.get_station_index("Station A").expect("Station A exists");
        let idx2 = graph.get_station_index("Station B").expect("Station B exists");
        let idx3 = graph.get_station_index("Station C").expect("Station C exists");

        // For return journey, generate_return_journeys looks at:
        // - Starting station: destination of first edge (line 269)
        // - Next stations: source of each edge (line 283)
        // Bidirectional tracks create edges in both directions
        // Find C→B edge (if it exists) or use B→C and handle accordingly
        let edge_c_b = graph.graph.find_edge(idx3, idx2);
        let edge_b_a = graph.graph.find_edge(idx2, idx1);

        // If bidirectional edges exist, use them
        if let (Some(e1), Some(e2)) = (edge_c_b, edge_b_a) {
            line.return_route = vec![
                RouteSegment {
                    edge_index: e1.index(),
                    track_index: 0,
                    origin_platform: 1,
                    destination_platform: 1,
                    duration: Some(Duration::minutes(15)),
                    wait_time: Duration::seconds(30),
                    external_stop_idx: None,
                    alternative_platforms: crate::models::AlternativePlatforms::default(),
                },
                RouteSegment {
                    edge_index: e2.index(),
                    track_index: 0,
                    origin_platform: 1,
                    destination_platform: 1,
                    duration: Some(Duration::minutes(10)),
                    wait_time: Duration::seconds(30),
                    external_stop_idx: None,
                    alternative_platforms: crate::models::AlternativePlatforms::default(),
                },
            ];

            let journeys = TrainJourney::generate_journeys(&[line], &graph, None);

            // Should have both forward and return journeys
            let return_journeys: Vec<_> = journeys.values()
                .filter(|j| j.departure_time >= BASE_DATE.and_hms_opt(8, 30, 0).expect("valid time"))
                .collect();

            assert!(!return_journeys.is_empty());

            let first_return = return_journeys[0];
            assert_eq!(first_return.station_times[0].0, idx3);
            assert_eq!(first_return.station_times.last().expect("has stations").0, idx1);
        }
    }

    #[test]
    fn test_journey_timing_calculation() {
        let graph = create_test_graph();
        let line = create_test_line(&graph);

        let journeys = TrainJourney::generate_journeys(&[line], &graph, None);

        // Find a forward journey starting at 8:00
        let journey = journeys.values()
            .find(|j| j.departure_time == BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"))
            .expect("has 8:00 journey");

        let start_time = BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time");

        // First station: immediate departure
        assert_eq!(journey.station_times[0].1, start_time); // arrival
        assert_eq!(journey.station_times[0].2, start_time); // departure

        // Second station: 10 minutes travel + 30 seconds wait
        let expected_arrival_b = start_time + Duration::minutes(10);
        let expected_departure_b = expected_arrival_b + Duration::seconds(30);
        assert_eq!(journey.station_times[1].1, expected_arrival_b);
        assert_eq!(journey.station_times[1].2, expected_departure_b);

        // Third station: previous + 15 minutes travel
        let expected_arrival_c = expected_departure_b + Duration::minutes(15);
        let expected_departure_c = expected_arrival_c + Duration::seconds(30);
        assert_eq!(journey.station_times[2].1, expected_arrival_c);
        assert_eq!(journey.station_times[2].2, expected_departure_c);
    }

    #[test]
    fn test_weekday_to_days_of_week_conversion() {
        assert_eq!(weekday_to_days_of_week(Weekday::Mon), DaysOfWeek::MONDAY);
        assert_eq!(weekday_to_days_of_week(Weekday::Tue), DaysOfWeek::TUESDAY);
        assert_eq!(weekday_to_days_of_week(Weekday::Wed), DaysOfWeek::WEDNESDAY);
        assert_eq!(weekday_to_days_of_week(Weekday::Thu), DaysOfWeek::THURSDAY);
        assert_eq!(weekday_to_days_of_week(Weekday::Fri), DaysOfWeek::FRIDAY);
        assert_eq!(weekday_to_days_of_week(Weekday::Sat), DaysOfWeek::SATURDAY);
        assert_eq!(weekday_to_days_of_week(Weekday::Sun), DaysOfWeek::SUNDAY);
    }

    #[test]
    fn test_generate_journeys_filters_by_day() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);

        // Line only operates on weekdays
        line.days_of_week = DaysOfWeek::WEEKDAYS;

        // Generate for Monday - should have journeys
        let monday_journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Mon));
        assert!(!monday_journeys.is_empty());

        // Generate for Saturday - should have no journeys
        let saturday_journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Sat));
        assert!(saturday_journeys.is_empty());
    }

    #[test]
    fn test_generate_journeys_seven_days() {
        let graph = create_test_graph();
        let line = create_test_line(&graph);

        // Generate for all 7 days
        let all_journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, None);

        // Generate for a single day
        let single_day_journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Mon));

        // Should have approximately 7x more journeys when generating for all days
        // (approximately because of daily cutoff times)
        assert!(all_journeys.len() >= single_day_journeys.len() * 6);
        assert!(all_journeys.len() <= single_day_journeys.len() * 8);
    }

    #[test]
    fn test_manual_departure_respects_days_of_week() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);

        let idx1 = graph.get_station_index("Station A").expect("Station A exists");
        let idx2 = graph.get_station_index("Station B").expect("Station B exists");

        line.schedule_mode = ScheduleMode::Manual;
        line.manual_departures = vec![
            crate::models::ManualDeparture {
                id: uuid::Uuid::new_v4(),
                time: BASE_DATE.and_hms_opt(10, 0, 0).expect("valid time"),
                from_station: idx1,
                to_station: idx2,
                days_of_week: DaysOfWeek::MONDAY | DaysOfWeek::WEDNESDAY | DaysOfWeek::FRIDAY,
                train_number: None,
                repeat_interval: None,
                repeat_until: None,
                external_ref: None,
            },
        ];

        // Generate for Monday - should have the departure
        let monday_journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Mon));
        assert_eq!(monday_journeys.len(), 1);

        // Generate for Tuesday - should not have the departure
        let tuesday_journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Tue));
        assert_eq!(tuesday_journeys.len(), 0);
    }

    #[test]
    fn test_manual_departure_with_zero_repeat_interval_runs_once() {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);
        let idx1 = graph.get_station_index("Station A").expect("Station A exists");
        let idx2 = graph.get_station_index("Station B").expect("Station B exists");

        line.schedule_mode = ScheduleMode::Manual;
        line.manual_departures = vec![crate::models::ManualDeparture {
            id: uuid::Uuid::new_v4(),
            time: BASE_DATE.and_hms_opt(10, 0, 0).expect("valid time"),
            from_station: idx1,
            to_station: idx2,
            days_of_week: DaysOfWeek::MONDAY,
            train_number: None,
            repeat_interval: Some(Duration::zero()),
            repeat_until: None,
            external_ref: None,
        }];

        let journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Mon));
        assert_eq!(journeys.len(), 1);
    }

    /// A forward journey and the first opposite journey from its last station,
    /// with the return's first departure set so its first arrival is `offset`
    /// after the forward journey's last arrival.
    fn turnaround_pair(offset: Duration) -> (NaiveDateTime, NaiveDateTime) {
        let graph = create_test_graph();
        let mut line = create_test_line(&graph);
        line.return_route = line
            .forward_route
            .iter()
            .rev()
            .cloned()
            .collect();
        line.return_first_stop_wait_time = Duration::seconds(60);
        line.last_departure = line.first_departure;
        let first_forward = |journeys: &HashMap<uuid::Uuid, TrainJourney>| {
            journeys
                .values()
                .filter(|j| j.is_forward)
                .min_by_key(|j| j.departure_time)
                .and_then(|j| j.station_times.last().copied())
                .expect("forward journey")
        };
        let first_return_arrival = |journeys: &HashMap<uuid::Uuid, TrainJourney>| {
            journeys
                .values()
                .filter(|j| !j.is_forward)
                .min_by_key(|j| j.departure_time)
                .and_then(|j| j.station_times.first().map(|t| t.1))
                .expect("return journey")
        };
        let journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Mon));
        let (_, last_arrival, _) = first_forward(&journeys);
        let shift = last_arrival + offset - first_return_arrival(&journeys);
        line.return_first_departure += shift;
        line.return_last_departure += shift;
        line.forward_turnaround = true;

        let journeys = TrainJourney::generate_journeys(std::slice::from_ref(&line), &graph, Some(Weekday::Mon));
        let (_, arrival, departure) = first_forward(&journeys);
        assert_eq!(first_return_arrival(&journeys), arrival + offset);
        (arrival, departure)
    }

    #[test]
    fn test_turnaround_extends_to_the_next_opposite_service() {
        let (arrival, departure) = turnaround_pair(Duration::minutes(5));
        assert_eq!(departure, arrival + Duration::minutes(5));
    }

    #[test]
    fn test_turnaround_takes_an_opposite_service_arriving_at_the_same_time() {
        let (arrival, departure) = turnaround_pair(Duration::zero());
        assert_eq!(departure, arrival);
    }

    #[test]
    fn test_journey_skips_junctions() {
        use crate::models::{Junction, Junctions};

        let mut graph = RailwayGraph::new();

        // Create network: Station A -> Junction -> Station B
        let idx_a = graph.add_or_get_station("Station A".to_string());
        let junction = Junction {
            name: Some("Junction 1".to_string()),
            position: Some((50.0, 50.0)),
            routing_rules: vec![],
            label_position: None,
            external_id: None,
            grade_separated: false,
        };
        let idx_junction = graph.add_junction(junction);
        let idx_b = graph.add_or_get_station("Station B".to_string());

        let edge1 = graph.add_track(idx_a, idx_junction, vec![Track { direction: TrackDirection::Bidirectional }], None);
        let edge2 = graph.add_track(idx_junction, idx_b, vec![Track { direction: TrackDirection::Bidirectional }], None);

        let line = Line {
            id: uuid::Uuid::new_v4(),
            name: "Test Line with Junction".to_string(),
            color: TEST_COLOR.to_string(),
            thickness: TEST_THICKNESS,
            visible: true,
            forward_route: vec![
                RouteSegment {
                    edge_index: edge1.index(),
                    track_index: 0,
                    origin_platform: 0,
                    destination_platform: 0,
                    duration: Some(Duration::minutes(5)),
                    wait_time: Duration::seconds(0), // No wait at junction,
                    external_stop_idx: None,
                    alternative_platforms: crate::models::AlternativePlatforms::default(),
                },
                RouteSegment {
                    edge_index: edge2.index(),
                    track_index: 0,
                    origin_platform: 0,
                    destination_platform: 0,
                    duration: Some(Duration::minutes(5)),
                    wait_time: Duration::seconds(30),
                    external_stop_idx: None,
                    alternative_platforms: crate::models::AlternativePlatforms::default(),
                },
            ],
            return_route: vec![],
            first_departure: BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"),
            return_first_departure: BASE_DATE.and_hms_opt(8, 30, 0).expect("valid time"),
            frequency: Duration::hours(1),
            schedule_mode: ScheduleMode::Auto,
            days_of_week: crate::models::DaysOfWeek::ALL_DAYS,
            manual_departures: vec![],
            sync_routes: true,
            auto_train_number_format: "{line} {seq:04}".to_string(),
            last_departure: BASE_DATE.and_hms_opt(22, 0, 0).expect("valid time"),
            return_last_departure: BASE_DATE.and_hms_opt(22, 0, 0).expect("valid time"),
            default_wait_time: Duration::seconds(30),
            first_stop_wait_time: Duration::zero(),
            return_first_stop_wait_time: Duration::zero(),
            sort_index: None,
            sync_departure_offsets: false,
            folder_id: None,
            code: String::new(),
            style: crate::models::LineStyle::default(),
            forward_turnaround: false,
            return_turnaround: false,
            external_id: None,
            external_departures: Vec::new(),
            train_length_m: None,
            min_turnaround_s: None,
            fleet_in_save: None,
            external_template: Vec::new(),
            external_baseline: None,
            path_blocks: Vec::new(),
            path_segments: Vec::new(),
            stop_segments: Vec::new(),
        };

        let journeys = TrainJourney::generate_journeys(&[line], &graph, None);

        assert!(!journeys.is_empty());

        // Find the 8:00 departure specifically
        let journey = journeys.values()
            .find(|j| j.departure_time == BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"))
            .expect("has 8:00 journey");

        // Journey should have 3 nodes (A, junction, and B)
        assert_eq!(journey.station_times.len(), 3);
        assert_eq!(journey.station_times[0].0, idx_a);
        assert_eq!(journey.station_times[1].0, idx_junction);
        assert_eq!(journey.station_times[2].0, idx_b);

        // But it should still have 2 segments (A->Junction, Junction->B)
        assert_eq!(journey.segments.len(), 2);

        // Timing should account for travel through junction without stop
        // Travel: 5 min to junction + 0 wait + 5 min to B = 10 min total
        // Then 30 sec wait at B
        let start_time = BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time");

        // Check junction arrival (5 min from start)
        let expected_arrival_junction = start_time + Duration::minutes(5);
        assert_eq!(journey.station_times[1].1, expected_arrival_junction);
        assert_eq!(journey.station_times[1].2, expected_arrival_junction); // No wait at junction

        // Check Station B arrival (10 min from start)
        let expected_arrival_b = start_time + Duration::minutes(10);
        let expected_departure_b = expected_arrival_b + Duration::seconds(30);
        assert_eq!(journey.station_times[2].1, expected_arrival_b);
        assert_eq!(journey.station_times[2].2, expected_departure_b);
    }

    #[test]
    fn test_sync_routes_with_gaps() {
        // Create a graph with 6 stations: A -> B -> C -> D -> E -> F
        let mut graph = RailwayGraph::new();
        let station_a = graph.add_or_get_station("Station A".to_string());
        let station_b = graph.add_or_get_station("Station B".to_string());
        let station_c = graph.add_or_get_station("Station C".to_string());
        let station_d = graph.add_or_get_station("Station D".to_string());
        let station_e = graph.add_or_get_station("Station E".to_string());
        let station_f = graph.add_or_get_station("Station F".to_string());

        graph.add_track(station_a, station_b, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(station_b, station_c, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(station_c, station_d, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(station_d, station_e, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(station_e, station_f, vec![Track { direction: TrackDirection::Bidirectional }], None);

        let edge_ab = graph.graph.find_edge(station_a, station_b).expect("edge exists");
        let edge_bc = graph.graph.find_edge(station_b, station_c).expect("edge exists");
        let edge_cd = graph.graph.find_edge(station_c, station_d).expect("edge exists");
        let edge_de = graph.graph.find_edge(station_d, station_e).expect("edge exists");
        let edge_ef = graph.graph.find_edge(station_e, station_f).expect("edge exists");

        // Each segment waits 30 s; `None` is a gap in the travel times.
        let gap_segment = |edge: petgraph::stable_graph::EdgeIndex, duration: Option<Duration>| RouteSegment {
            edge_index: edge.index(),
            track_index: 0,
            origin_platform: 0,
            destination_platform: 0,
            duration,
            wait_time: Duration::seconds(30),
            external_stop_idx: None,
            alternative_platforms: crate::models::AlternativePlatforms::default(),
        };

        // Create a line with gaps in travel times
        // Forward: A->B (12 min covering A->B, B->C, C->D), D->E (None), E->F (8 min covering E->F)
        let mut line = Line {
            id: uuid::Uuid::new_v4(),
            name: "Test Line with Gaps".to_string(),
            color: TEST_COLOR.to_string(),
            thickness: TEST_THICKNESS,
            visible: true,
            forward_route: vec![
                gap_segment(edge_ab, Some(Duration::minutes(12))), // Covers segments 0, 1, 2
                gap_segment(edge_bc, None), // Gap
                gap_segment(edge_cd, None), // Gap
                gap_segment(edge_de, Some(Duration::minutes(6))), // Covers segments 3, 4
                gap_segment(edge_ef, None), // Gap
            ],
            return_route: vec![],
            first_departure: BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"),
            return_first_departure: BASE_DATE.and_hms_opt(9, 0, 0).expect("valid time"),
            frequency: Duration::hours(2),
            schedule_mode: ScheduleMode::Auto,
            days_of_week: crate::models::DaysOfWeek::ALL_DAYS,
            manual_departures: vec![],
            sync_routes: true,
            auto_train_number_format: "{line} {seq:04}".to_string(),
            last_departure: BASE_DATE.and_hms_opt(10, 0, 0).expect("valid time"),
            return_last_departure: BASE_DATE.and_hms_opt(11, 0, 0).expect("valid time"),
            default_wait_time: Duration::seconds(30),
            first_stop_wait_time: Duration::zero(),
            return_first_stop_wait_time: Duration::zero(),
            sort_index: None,
            sync_departure_offsets: false,
            folder_id: None,
            code: String::new(),
            style: crate::models::LineStyle::default(),
            forward_turnaround: false,
            return_turnaround: false,
            external_id: None,
            external_departures: Vec::new(),
            train_length_m: None,
            min_turnaround_s: None,
            fleet_in_save: None,
            external_template: Vec::new(),
            external_baseline: None,
            path_blocks: Vec::new(),
            path_segments: Vec::new(),
            stop_segments: Vec::new(),
        };

        // Apply sync to create return route
        line.apply_route_sync_if_enabled();

        // Test the synced return durations helper function
        let return_durations = TrainJourney::build_synced_return_durations(&line.forward_route, line.return_route.len());

        println!("Forward route durations:");
        for (i, seg) in line.forward_route.iter().enumerate() {
            println!("  Segment {i}: {:?}", seg.duration);
        }

        println!("\nComputed return durations:");
        for (i, dur) in return_durations.iter().enumerate() {
            println!("  Segment {i}: {dur:?}");
        }

        // Expected return durations:
        // Forward seg 0 (12min) covers forward 0,1,2 -> should map to return 2,3,4
        // Forward seg 3 (6min) covers forward 3,4 -> should map to return 0,1
        // So return durations should be: [Some(6min), None, Some(12min), None, None]

        assert_eq!(return_durations.len(), 5, "Return route should have 5 segments");
        assert_eq!(return_durations[0], Some(Duration::minutes(6)), "Return seg 0 should have 6min (from forward seg 3)");
        assert_eq!(return_durations[1], None, "Return seg 1 should be None");
        assert_eq!(return_durations[2], Some(Duration::minutes(12)), "Return seg 2 should have 12min (from forward seg 0)");
        assert_eq!(return_durations[3], None, "Return seg 3 should be None");
        assert_eq!(return_durations[4], None, "Return seg 4 should be None");

        // Now test actual journey generation
        let journeys = TrainJourney::generate_journeys(&[line.clone()], &graph, None);

        println!("\nGenerated {} journeys", journeys.len());

        // We should have forward and return journeys
        let forward_journeys: Vec<_> = journeys.values()
            .filter(|j| j.train_number.contains("0001"))
            .collect();
        let return_journeys: Vec<_> = journeys.values()
            .filter(|j| j.train_number.contains("0002"))
            .collect();

        println!("Forward journeys: {}", forward_journeys.len());
        println!("Return journeys: {}", return_journeys.len());

        assert!(!forward_journeys.is_empty(), "Should have forward journeys");
        assert!(!return_journeys.is_empty(), "Should have return journeys");

        // Check first forward journey timing
        let forward = forward_journeys[0];
        println!("\nForward journey stations: {}", forward.station_times.len());
        for (i, (node, arrival, departure)) in forward.station_times.iter().enumerate() {
            println!("  Stop {}: node={}, arrival={}, departure={}",
                i, node.index(), arrival.format("%H:%M:%S"), departure.format("%H:%M:%S"));
        }

        assert_eq!(forward.station_times.len(), 6, "Forward should stop at 6 stations");

        // Forward timing: Start at 08:00
        // Seg 0,1,2: 12 min total = 4 min each
        // Station A: 08:00 (depart)
        // Station B: 08:04 arrive, 08:04:30 depart
        // Station C: 08:08 arrive, 08:08:30 depart
        // Station D: 08:12 arrive, 08:12:30 depart
        // Seg 3,4: 6 min total = 3 min each
        // Station E: 08:15:30 arrive, 08:16 depart
        // Station F: 08:19 arrive

        // Check first return journey timing
        let return_j = return_journeys[0];
        println!("\nReturn journey stations: {}", return_j.station_times.len());
        println!("Return journey segments: {}", return_j.segments.len());
        for (i, (node, arrival, departure)) in return_j.station_times.iter().enumerate() {
            println!("  Stop {}: node={}, arrival={}, departure={}",
                i, node.index(), arrival.format("%H:%M:%S"), departure.format("%H:%M:%S"));
        }

        assert_eq!(return_j.station_times.len(), 6, "Return should stop at 6 stations");
        assert_eq!(return_j.segments.len(), 5, "Return should have 5 segments");

        // Return timing should mirror forward:
        // Return seg 0,1: 6 min total = 3 min each (from forward seg 3)
        // Station F: 09:00 (depart)
        // Station E: 09:03 arrive, 09:03:30 depart
        // Station D: 09:06:30 arrive, 09:07 depart
        // Return seg 2,3,4: 12 min total = 4 min each (from forward seg 0)
        // Station C: 09:11 arrive, 09:11:30 depart
        // Station B: 09:15 arrive, 09:15:30 depart
        // Station A: 09:19 arrive
    }

    #[test]
    fn test_sync_routes_with_standalone_gaps() {
        // Test case where forward has: [10min covers just 0, gap at 1, 6min covers 2-3]
        // This should map to return: [6min covers 0-1, gap at 2, 10min covers just 3]

        let mut graph = RailwayGraph::new();
        let station_a = graph.add_or_get_station("Station A".to_string());
        let station_b = graph.add_or_get_station("Station B".to_string());
        let station_c = graph.add_or_get_station("Station C".to_string());
        let station_d = graph.add_or_get_station("Station D".to_string());

        graph.add_track(station_a, station_b, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(station_b, station_c, vec![Track { direction: TrackDirection::Bidirectional }], None);
        graph.add_track(station_c, station_d, vec![Track { direction: TrackDirection::Bidirectional }], None);

        let edge_ab = graph.graph.find_edge(station_a, station_b).expect("edge exists");
        let edge_bc = graph.graph.find_edge(station_b, station_c).expect("edge exists");
        let edge_cd = graph.graph.find_edge(station_c, station_d).expect("edge exists");

        // Forward: seg 0 (10min, just covers itself), seg 1 (None, gap), seg 2 (6min, covers 2-3)
        let forward_route = vec![
            RouteSegment {
                edge_index: edge_ab.index(),
                track_index: 0,
                origin_platform: 0,
                destination_platform: 0,
                duration: Some(Duration::minutes(10)), // Only covers segment 0
                wait_time: Duration::seconds(30),
                external_stop_idx: None,
                alternative_platforms: crate::models::AlternativePlatforms::default(),
            },
            RouteSegment {
                edge_index: edge_bc.index(),
                track_index: 0,
                origin_platform: 0,
                destination_platform: 0,
                duration: None, // Standalone gap - not covered by anything
                wait_time: Duration::seconds(30),
                external_stop_idx: None,
                alternative_platforms: crate::models::AlternativePlatforms::default(),
            },
            RouteSegment {
                edge_index: edge_cd.index(),
                track_index: 0,
                origin_platform: 0,
                destination_platform: 0,
                duration: Some(Duration::minutes(6)), // Covers segments 2-3 (but there's only seg 2, so just itself)
                wait_time: Duration::seconds(30),
                external_stop_idx: None,
                alternative_platforms: crate::models::AlternativePlatforms::default(),
            },
        ];

        println!("Forward route durations:");
        for (i, seg) in forward_route.iter().enumerate() {
            println!("  Segment {i}: {:?}", seg.duration);
        }

        // Build return durations
        let return_durations = TrainJourney::build_synced_return_durations(&forward_route, 3);

        println!("\nComputed return durations:");
        for (i, dur) in return_durations.iter().enumerate() {
            println!("  Segment {i}: {dur:?}");
        }

        // Expected mapping with inheritance:
        // Forward: [A->B: 10min covering [0,1], B->C: None (inherited), C->D: 6min covering [2]]
        // Return:  [D->C: 6min covering [0], C->B: 10min covering [1,2], B->A: None (inherited)]

        println!("\nExpected return durations: [Some(6min), Some(10min), None]");

        assert_eq!(return_durations.len(), 3);
        assert_eq!(return_durations[0], Some(Duration::minutes(6)), "Return seg 0 should be 6min");
        assert_eq!(return_durations[1], Some(Duration::minutes(10)), "Return seg 1 should be 10min");
        assert_eq!(return_durations[2], None, "Return seg 2 should be None (inherited from seg 1)");

        // Now test that actual journeys are generated and valid
        let mut line = Line {
            id: uuid::Uuid::new_v4(),
            name: "Standalone Gap Test".to_string(),
            color: TEST_COLOR.to_string(),
            thickness: TEST_THICKNESS,
            visible: true,
            forward_route,
            return_route: vec![],
            first_departure: BASE_DATE.and_hms_opt(8, 0, 0).expect("valid time"),
            return_first_departure: BASE_DATE.and_hms_opt(9, 0, 0).expect("valid time"),
            frequency: Duration::hours(1),
            schedule_mode: ScheduleMode::Auto,
            days_of_week: crate::models::DaysOfWeek::ALL_DAYS,
            manual_departures: vec![],
            sync_routes: true,
            auto_train_number_format: "{line} {seq:04}".to_string(),
            last_departure: BASE_DATE.and_hms_opt(10, 0, 0).expect("valid time"),
            return_last_departure: BASE_DATE.and_hms_opt(11, 0, 0).expect("valid time"),
            default_wait_time: Duration::seconds(30),
            first_stop_wait_time: Duration::zero(),
            return_first_stop_wait_time: Duration::zero(),
            sort_index: None,
            sync_departure_offsets: false,
            folder_id: None,
            code: String::new(),
            style: crate::models::LineStyle::default(),
            forward_turnaround: false,
            return_turnaround: false,
            external_id: None,
            external_departures: Vec::new(),
            train_length_m: None,
            min_turnaround_s: None,
            fleet_in_save: None,
            external_template: Vec::new(),
            external_baseline: None,
            path_blocks: Vec::new(),
            path_segments: Vec::new(),
            stop_segments: Vec::new(),
        };

        line.apply_route_sync_if_enabled();

        let journeys = TrainJourney::generate_journeys(&[line], &graph, None);

        println!("\nGenerated {} total journeys", journeys.len());

        let forward_journeys: Vec<_> = journeys.values()
            .filter(|j| j.departure_time.time() == chrono::NaiveTime::from_hms_opt(8, 0, 0).expect("valid time"))
            .collect();
        let return_journeys: Vec<_> = journeys.values()
            .filter(|j| j.departure_time.time() == chrono::NaiveTime::from_hms_opt(9, 0, 0).expect("valid time"))
            .collect();

        println!("Forward journeys: {}", forward_journeys.len());
        println!("Return journeys: {}", return_journeys.len());

        assert!(!return_journeys.is_empty(), "Should have return journeys");

        let return_j = return_journeys[0];
        println!("\nReturn journey validation:");
        println!("  Stations: {}", return_j.station_times.len());
        println!("  Segments: {}", return_j.segments.len());
        println!("  Has route_start_node: {}", return_j.route_start_node.is_some());
        println!("  Has route_end_node: {}", return_j.route_end_node.is_some());

        assert_eq!(return_j.station_times.len(), 4, "Return should have 4 stations");
        assert_eq!(return_j.segments.len(), 3, "Return should have 3 segments");
        assert!(return_j.route_start_node.is_some(), "Return should have start node");
        assert!(return_j.route_end_node.is_some(), "Return should have end node");

        // Verify times are monotonically increasing
        for i in 1..return_j.station_times.len() {
            let prev_departure = return_j.station_times[i-1].2;
            let curr_arrival = return_j.station_times[i].1;
            assert!(curr_arrival >= prev_departure,
                "Station {i} arrival ({curr_arrival}) should be >= previous departure ({prev_departure})");
        }

        println!("\n✓ Return journey is valid and renderable");
    }

}

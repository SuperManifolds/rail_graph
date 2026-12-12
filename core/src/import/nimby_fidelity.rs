//! How closely an imported project runs the NIMBY Rails timetable it came
//! from: each run's stop times against the journey the project generates for
//! it, per direction, over the whole week.

use std::collections::HashMap;

use chrono::{NaiveDateTime, Weekday};

use super::nimby::{
    is_station_stop, NimbyImportData, NimbyLine, NimbyRun, MILLIS_PER_SECOND, SECONDS_PER_DAY,
    SECONDS_PER_WEEK,
};
use crate::constants::BASE_MIDNIGHT;
use crate::models::{Line, Project, RouteSegment};
use crate::train_journey::TrainJourney;

const WEEKDAYS: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];

/// A stop a journey reaches: NIMBY stop index, arrival and departure in
/// local week seconds.
type StopTime = (usize, i64, i64);

/// Journeys by line, first NIMBY stop and departure in local week seconds.
type JourneyKey = (uuid::Uuid, usize, i64);

/// The stops of the journeys that share a key, each with whether it starts
/// part way along its route.
type Journey = Vec<(Vec<StopTime>, bool)>;

/// How one direction of a run compares with the project's journey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunMismatch {
    /// No journey leaves the run's first stop at its time. `nearest_s` is
    /// the closest journey of the line from that stop, signed, when any.
    Missing { nearest_s: Option<i64> },
    /// The journey leaves on time but reaches `stop` at other times:
    /// (arrival, departure) expected and generated, in local week seconds.
    Differs {
        stop: usize,
        expected: (i64, i64),
        got: (i64, i64),
    },
    /// The journey reaches a stop the run does not cover.
    BeyondRun { stop: usize },
}

/// One direction of a line: runs checked, runs whose journey matches at
/// every stop, and each mismatch with its run.
#[derive(Debug, Clone, Default)]
pub struct DirectionCheck {
    pub checked: usize,
    pub exact: usize,
    pub mismatches: Vec<(RunId, RunMismatch)>,
}

impl DirectionCheck {
    #[must_use]
    pub fn is_exact(&self) -> bool {
        self.checked == self.exact
    }

    fn record(&mut self, run: &RunId, result: Result<(), RunMismatch>) {
        self.checked += 1;
        match result {
            Ok(()) => self.exact += 1,
            Err(mismatch) => self.mismatches.push((run.clone(), mismatch)),
        }
    }
}

/// A run: schedule name, shift name and index in the shift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunId {
    pub schedule: String,
    pub shift: String,
    pub run_index: usize,
}

/// One imported line against its NIMBY runs.
#[derive(Debug, Clone)]
pub struct LineCheck {
    pub code: String,
    pub nimby_id: String,
    pub outbound: DirectionCheck,
    pub return_: DirectionCheck,
    /// Run parts that start after their route's first stop, checked
    /// against the journey leaving the first of their stops that has one.
    pub partial: DirectionCheck,
    /// Journeys no run leaves at: first NIMBY stop and departure in local
    /// week seconds.
    pub extra_journeys: Vec<(usize, i64)>,
}

/// Check every line imported from `data` that has an import baseline: the
/// part of each run in each direction against the journey leaving the
/// part's first stop at the run's time, on every day of the week.
#[must_use]
pub fn check_lines(project: &Project, data: &NimbyImportData) -> Vec<LineCheck> {
    let mut journeys = week_journeys(project);
    let mut checks: Vec<LineCheck> = project
        .lines
        .iter()
        .filter_map(|line| check_line(line, data, &mut journeys))
        .collect();
    for check in &mut checks {
        let Some(line) = project
            .lines
            .iter()
            .find(|line| line.external_id.as_deref() == Some(check.nimby_id.as_str()))
        else {
            continue;
        };
        check.extra_journeys = journeys
            .iter()
            .filter(|((id, _, _), _)| *id == line.id)
            .flat_map(|(&(_, stop, departure), left)| left.iter().map(move |_| (stop, departure)))
            .collect();
        check.extra_journeys.sort_unstable();
    }
    checks
}

fn check_line(
    line: &Line,
    data: &NimbyImportData,
    journeys: &mut HashMap<JourneyKey, Journey>,
) -> Option<LineCheck> {
    let nimby_id = line.external_id.as_deref()?;
    let baseline = line.external_baseline.as_ref()?;
    let nimby_line = data.lines.iter().find(|l| l.id == nimby_id)?;
    let mut check = LineCheck {
        code: line.code.clone(),
        nimby_id: nimby_id.to_string(),
        outbound: DirectionCheck::default(),
        return_: DirectionCheck::default(),
        partial: DirectionCheck::default(),
        extra_journeys: Vec::new(),
    };
    // Outbound runs from the forward route's first stop to the return
    // route's, and return from there on.
    let return_start = baseline.return_start_stop;
    let directions = [
        Some((
            baseline.forward_start_stop,
            return_start.unwrap_or(usize::MAX),
        )),
        return_start.map(|start| (start, usize::MAX)),
    ];
    for (run_id, run, tz) in runs_of(data, nimby_line) {
        let times = |stop: usize| run_stop_times(run, tz, stop);
        for (direction, (route_start, route_end)) in directions
            .iter()
            .enumerate()
            .filter_map(|(i, range)| Some((i, (*range)?)))
        {
            let from = run.enter_stop_idx.max(route_start);
            let to = run.exit_stop_idx.min(route_end);
            if !moves(nimby_line, data, from, to) {
                continue;
            }
            let (slot, result) = if from == route_start {
                let slot = if direction == 0 {
                    &mut check.outbound
                } else {
                    &mut check.return_
                };
                (slot, compare_run(line, from, &times, journeys))
            } else {
                let result = compare_partial_run(line, (from, to), &times, journeys);
                (&mut check.partial, result)
            };
            slot.record(&run_id, result);
        }
    }
    Some(check)
}

/// Whether the stops from `from` to `to` are at two stations or more.
fn moves(nimby_line: &NimbyLine, data: &NimbyImportData, from: usize, to: usize) -> bool {
    let mut stations = nimby_line
        .stops
        .iter()
        .take(to.saturating_add(1))
        .skip(from)
        .filter(|stop| is_station_stop(stop, data))
        .map(|stop| stop.station_id.as_str());
    stations
        .next()
        .is_some_and(|first| stations.any(|station| station != first))
}

/// A run's part that starts after its route's first stop, against the
/// journey from the first of its stops that has one leaving at the run's
/// time.
fn compare_partial_run(
    line: &Line,
    (from, to): (usize, usize),
    times: &impl Fn(usize) -> Option<(i64, i64)>,
    journeys: &mut HashMap<JourneyKey, Journey>,
) -> Result<(), RunMismatch> {
    let start = (from..to).find(|&stop| {
        times(stop).is_some_and(|(_, departure)| {
            journeys
                .get(&(line.id, stop, departure))
                .is_some_and(|left| !left.is_empty())
        })
    });
    match start {
        Some(start) => compare_run(line, start, times, journeys),
        None => Err(RunMismatch::Missing { nearest_s: None }),
    }
}

/// Every run of `nimby_line`, with its schedule's timezone offset.
fn runs_of<'a>(
    data: &'a NimbyImportData,
    nimby_line: &'a NimbyLine,
) -> impl Iterator<Item = (RunId, &'a NimbyRun, i64)> + 'a {
    data.schedules.iter().flat_map(move |schedule| {
        schedule.shifts.iter().flat_map(move |shift| {
            shift
                .runs
                .iter()
                .enumerate()
                .filter(move |(_, run)| run.line_id == nimby_line.id)
                .map(move |(run_index, run)| {
                    let id = RunId {
                        schedule: schedule.name.clone(),
                        shift: shift.name.clone(),
                        run_index,
                    };
                    (id, run, schedule.tz_delta_s)
                })
        })
    })
}

/// The run's (arrival, departure) at a NIMBY stop in local week seconds;
/// `None` for a stop outside the run. `arrival_departure` holds two
/// entries per stop from the run's enter stop on.
fn run_stop_times(run: &NimbyRun, tz_delta_s: i64, stop: usize) -> Option<(i64, i64)> {
    if stop < run.enter_stop_idx || stop > run.exit_stop_idx {
        return None;
    }
    let at = (stop - run.enter_stop_idx) * 2;
    let local = |raw: i64| raw.saturating_add(tz_delta_s).rem_euclid(SECONDS_PER_WEEK);
    Some((
        local(*run.arrival_departure.get(at)?),
        local(*run.arrival_departure.get(at + 1)?),
    ))
}

fn compare_run(
    line: &Line,
    start: usize,
    times: &impl Fn(usize) -> Option<(i64, i64)>,
    journeys: &mut HashMap<JourneyKey, Journey>,
) -> Result<(), RunMismatch> {
    let (_, departure) = times(start).ok_or(RunMismatch::BeyondRun { stop: start })?;
    let Some((stops, mid_route)) = journeys
        .get_mut(&(line.id, start, departure))
        .and_then(|left| take_within(left, times))
    else {
        return Err(RunMismatch::Missing {
            nearest_s: nearest(journeys, line.id, start, departure),
        });
    };
    let last = stops.len().saturating_sub(1);
    for (index, &(stop, arrival, departure)) in stops.iter().enumerate() {
        let Some(expected) = times(stop) else {
            return Err(RunMismatch::BeyondRun { stop });
        };
        // The last stop's departure is where the train turns, not a time
        // the run gives for this direction. A journey that starts part way
        // along its route arrives at its first stop the route's first wait
        // before it leaves, which is no time the run gives either.
        let arrival = if index == 0 && mid_route {
            expected.0
        } else {
            arrival
        };
        let got = (arrival, if index == last { expected.1 } else { departure });
        if got != expected {
            return Err(RunMismatch::Differs {
                stop,
                expected,
                got,
            });
        }
    }
    Ok(())
}

/// Take one of the journeys that share a key: the first that stops only
/// where the run does, else the last.
fn take_within(
    left: &mut Vec<(Vec<StopTime>, bool)>,
    times: &impl Fn(usize) -> Option<(i64, i64)>,
) -> Option<(Vec<StopTime>, bool)> {
    let within = left
        .iter()
        .position(|(stops, _)| stops.iter().all(|&(stop, _, _)| times(stop).is_some()));
    match within {
        Some(index) => Some(left.swap_remove(index)),
        None => left.pop(),
    }
}

/// The signed week distance to the closest journey of `line` from `start`.
fn nearest(
    journeys: &HashMap<JourneyKey, Journey>,
    line: uuid::Uuid,
    start: usize,
    departure: i64,
) -> Option<i64> {
    journeys
        .iter()
        .filter(|((id, stop, _), left)| *id == line && *stop == start && !left.is_empty())
        .map(|((_, _, time), _)| {
            let delta = (time - departure).rem_euclid(SECONDS_PER_WEEK);
            if delta > SECONDS_PER_WEEK / 2 {
                delta - SECONDS_PER_WEEK
            } else {
                delta
            }
        })
        .min_by_key(|delta| delta.abs())
}

/// Every journey the project runs in a week, with its stops, by line, first
/// NIMBY stop and departure.
fn week_journeys(project: &Project) -> HashMap<JourneyKey, Journey> {
    let lines: HashMap<uuid::Uuid, &Line> =
        project.lines.iter().map(|line| (line.id, line)).collect();
    let mut out: HashMap<JourneyKey, Journey> = HashMap::new();
    for (day, weekday) in (0_i64..).zip(WEEKDAYS) {
        let generated =
            TrainJourney::generate_journeys(&project.lines, &project.graph, Some(weekday));
        for journey in generated.values() {
            let Some(line) = lines.get(&journey.line_id) else {
                continue;
            };
            let Some((stops, mid_route)) = journey_stops(line, journey, day) else {
                continue;
            };
            let Some(&(start, _, departure)) = stops.first() else {
                continue;
            };
            out.entry((line.id, start, departure))
                .or_default()
                .push((stops, mid_route));
        }
    }
    out
}

/// The NIMBY stops a journey reaches with its times, its first stop first,
/// and whether it starts part way along its route; `None` when the journey
/// does not start at a NIMBY stop.
fn journey_stops(line: &Line, journey: &TrainJourney, day: i64) -> Option<(Vec<StopTime>, bool)> {
    let baseline = line.external_baseline.as_ref()?;
    let (route, route_start) = if journey.is_forward {
        (&line.forward_route, Some(baseline.forward_start_stop))
    } else {
        (&line.return_route, baseline.return_start_stop)
    };
    let offset = route_offset(route, journey)?;
    let first = match offset {
        0 => route_start,
        _ => route[offset - 1].external_stop_idx,
    }?;
    let stop_of_station = std::iter::once(Some(first)).chain(
        route[offset..]
            .iter()
            .map(|segment| segment.external_stop_idx),
    );
    let week = |time: NaiveDateTime| {
        let millis = (time - BASE_MIDNIGHT).num_milliseconds();
        let seconds = (millis + MILLIS_PER_SECOND / 2).div_euclid(MILLIS_PER_SECOND);
        (seconds + day * SECONDS_PER_DAY).rem_euclid(SECONDS_PER_WEEK)
    };
    let stops = stop_of_station
        .zip(&journey.station_times)
        .filter_map(|(stop, &(_, arrival, departure))| {
            stop.map(|stop| (stop, week(arrival), week(departure)))
        })
        .collect();
    Some((stops, offset > 0))
}

/// Where in `route` the journey's sections start.
fn route_offset(route: &[RouteSegment], journey: &TrainJourney) -> Option<usize> {
    let edges: Vec<usize> = journey.segments.iter().map(|s| s.edge_index).collect();
    if edges.is_empty() || edges.len() > route.len() {
        return None;
    }
    (0..=route.len() - edges.len()).find(|&offset| {
        route[offset..offset + edges.len()]
            .iter()
            .map(|segment| segment.edge_index)
            .eq(edges.iter().copied())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::nimby::{
        import_nimby_lines, NimbyImportConfig, NimbySchedule, NimbyShift, NimbyStation, NimbyStop,
    };
    use crate::models::{DaysOfWeek, ScheduleMode};

    const HOUR: i64 = 3600;
    const MINUTE: i64 = 60;
    /// The schedules' timezone: local time is an hour ahead of the run times.
    const TZ_DELTA_S: i64 = HOUR;

    /// A stop: station id, arrival and departure from the run start, and
    /// the distance from the previous stop in metres.
    type StopSpec = (&'static str, i64, i64, f64);

    fn station(id: &str, name: &str) -> (String, NimbyStation) {
        (
            id.to_string(),
            NimbyStation {
                id: id.to_string(),
                name: name.to_string(),
                lonlat: (0.0, 0.0),
            },
        )
    }

    fn line(id: &str, code: &str, stops: &[StopSpec]) -> NimbyLine {
        NimbyLine {
            id: id.to_string(),
            name: format!("{code} line"),
            code: code.to_string(),
            color: "0xff3366cc".to_string(),
            stops: stops
                .iter()
                .enumerate()
                .map(
                    |(idx, &(station_id, arrival, departure, leg_distance))| NimbyStop {
                        idx,
                        leg_distance,
                        station_id: station_id.to_string(),
                        arrival,
                        departure,
                        areas: Vec::new(),
                    },
                )
                .collect(),
        }
    }

    /// A run of `line` over stops `enter` to `exit` whose first stop is
    /// reached at local week time `local_start`.
    fn run(line: &NimbyLine, local_start: i64, (enter, exit): (usize, usize)) -> NimbyRun {
        let base = local_start - TZ_DELTA_S - line.stops[enter].arrival;
        NimbyRun {
            line_id: line.id.clone(),
            enter_stop_idx: enter,
            exit_stop_idx: exit,
            arrival_departure: line.stops[enter..=exit]
                .iter()
                .flat_map(|stop| [base + stop.arrival, base + stop.departure])
                .collect(),
        }
    }

    /// Runs over the whole line at each local time of day on each of `days`.
    fn runs(line: &NimbyLine, days: &[i64], times: &[i64]) -> Vec<NimbyRun> {
        let whole = (0, line.stops.len() - 1);
        days.iter()
            .flat_map(|day| times.iter().map(move |time| day * SECONDS_PER_DAY + time))
            .map(|start| run(line, start, whole))
            .collect()
    }

    /// One shift per run, in one schedule.
    fn export(
        stations: &[(&str, &str)],
        lines: Vec<NimbyLine>,
        runs: Vec<NimbyRun>,
    ) -> NimbyImportData {
        let shifts = runs
            .into_iter()
            .enumerate()
            .map(|(index, run)| NimbyShift {
                id: format!("0x{:x}", 0x7000 + index),
                name: format!("Shift {index}"),
                runs: vec![run],
            })
            .collect();
        NimbyImportData {
            company_name: "NSB".to_string(),
            stations: stations
                .iter()
                .map(|&(id, name)| station(id, name))
                .collect(),
            lines,
            schedules: vec![NimbySchedule {
                id: "0x6000000000001".to_string(),
                name: "Weekly".to_string(),
                shifts,
                tz_delta_s: TZ_DELTA_S,
            }],
            clock_epoch_s: None,
        }
    }

    /// Import the infrastructure, then every line, the way the backend does.
    fn import(data: &NimbyImportData) -> Project {
        let mut project = Project::empty();
        for create_infrastructure in [true, false] {
            let config = NimbyImportConfig {
                create_infrastructure,
                selected_line_ids: None,
                ..Default::default()
            };
            let lines =
                import_nimby_lines(data, &config, &mut project.graph, 0, None).expect("import");
            project.lines.extend(lines);
        }
        project
    }

    fn assert_every_run_exact(project: &Project, data: &NimbyImportData) {
        for check in check_lines(project, data) {
            for (name, direction) in [
                ("outbound", &check.outbound),
                ("return", &check.return_),
                ("partial", &check.partial),
            ] {
                assert!(
                    direction.mismatches.is_empty(),
                    "{} {name}: {:?}",
                    check.code,
                    direction.mismatches
                );
            }
            assert!(
                check.extra_journeys.is_empty(),
                "{} runs journeys the game does not: {:?}",
                check.code,
                check.extra_journeys
            );
        }
    }

    const WEEK: [i64; 7] = [0, 1, 2, 3, 4, 5, 6];
    const WEEKDAYS: [i64; 5] = [0, 1, 2, 3, 4];

    /// Bergen - Voss - Myrdal and back, stopping at Myrdal twice: the train
    /// arrives at the first stop and leaves from the second.
    fn myrdal() -> NimbyLine {
        line(
            "0x4000000780001",
            "RE40",
            &[
                ("0x1", 0, 30, 0.0),
                ("0x3", 1800, 1830, 50_000.0),
                ("0x4", 3000, 3030, 20_000.0),
                ("0x4", 3030, 3630, 0.0),
                ("0x3", 4800, 4830, 20_000.0),
                ("0x1", 6600, 6900, 50_000.0),
            ],
        )
    }

    /// Uddevalla - Molndal and back, with a depot run between two stops at
    /// Molndal.
    fn molndal() -> NimbyLine {
        line(
            "0x4000000920001",
            "VT3",
            &[
                ("0x6", 0, 30, 0.0),
                ("0x7", 1200, 1230, 30_000.0),
                ("0x8", 1400, 2000, 2_500.0),
                ("0x7", 2150, 2210, 2_500.0),
                ("0x6", 3400, 3700, 30_000.0),
            ],
        )
    }

    /// Bergen - Arna and back: Bergen, a waypoint, Arna twice, Bergen twice.
    fn bergen_arna() -> NimbyLine {
        line(
            "0x4000000190001",
            "L4",
            &[
                ("0x1", 0, 30, 0.0),
                ("0x0", 72, 72, 545.0),
                ("0x2", 324, 354, 8_648.0),
                ("0x2", 354, 900, 0.0),
                ("0x1", 1203, 1233, 9_116.0),
                ("0x1", 1233, 1800, 0.0),
            ],
        )
    }

    /// An Arna - Bergen - Voss line listed first, so the importer builds
    /// the Bergen - Arna track as Arna -> Bergen.
    fn arna_bergen() -> NimbyLine {
        line(
            "0x4000000180002",
            "AB",
            &[
                ("0x2", 0, 30, 0.0),
                ("0x1", 600, 630, 9_000.0),
                ("0x3", 2400, 2430, 50_000.0),
            ],
        )
    }

    /// Rakkestad - Ski - Spikkestad and back.
    fn rakkestad() -> NimbyLine {
        line(
            "0x40000000d0001",
            "R22",
            &[
                ("0x9", 0, 30, 0.0),
                ("0xa", 1800, 1830, 30_000.0),
                ("0xb", 3600, 5400, 30_000.0),
                ("0xa", 7200, 7230, 30_000.0),
                ("0x9", 9000, 9060, 30_000.0),
            ],
        )
    }

    /// Oslo - Halden - Malmo and back; the first stop's arrival is a minute
    /// before its departure.
    fn malmo() -> NimbyLine {
        line(
            "0x40000005e0001",
            "F2",
            &[
                ("0xc", 0, 60, 0.0),
                ("0xd", 2000, 2060, 100_000.0),
                ("0xe", 5000, 7000, 150_000.0),
                ("0xd", 9900, 9960, 150_000.0),
                ("0xc", 11900, 12000, 100_000.0),
            ],
        )
    }

    const STATIONS: [(&str, &str); 14] = [
        ("0x1", "Bergen"),
        ("0x2", "Arna"),
        ("0x3", "Voss"),
        ("0x4", "Myrdal"),
        ("0x6", "Uddevalla"),
        ("0x7", "Molndal"),
        ("0x8", "[DEP] Pilekrogen"),
        ("0x9", "Rakkestad"),
        ("0xa", "Ski"),
        ("0xb", "Spikkestad"),
        ("0xc", "Oslo S"),
        ("0xd", "Halden"),
        ("0xe", "Malmo"),
        ("0xf", "Ulriken"),
    ];

    /// Hourly at :42 from 04:42 to 23:42, and every 30 minutes in the peaks
    /// on weekdays.
    fn rakkestad_runs(line: &NimbyLine) -> Vec<NimbyRun> {
        let hourly: Vec<i64> = (4..=23).map(|h| h * HOUR + 42 * MINUTE).collect();
        let peaks: Vec<i64> = (6..=9)
            .chain(15..=19)
            .map(|h| h * HOUR + 12 * MINUTE)
            .collect();
        let mut all = runs(line, &WEEK, &hourly);
        all.extend(runs(line, &WEEKDAYS, &peaks));
        all
    }

    /// Every half hour from Bergen, a quarter hour later on Sundays.
    fn bergen_arna_runs(line: &NimbyLine) -> Vec<NimbyRun> {
        let weekday: Vec<i64> = (10..46).map(|half| half * 30 * MINUTE).collect();
        let sunday: Vec<i64> = weekday.iter().map(|t| t + 15 * MINUTE).collect();
        let mut all = runs(line, &[0, 1, 2, 3, 4, 5], &weekday);
        all.extend(runs(line, &[6], &sunday));
        all
    }

    /// Every two hours, some departures a minute later than the others.
    fn malmo_runs(line: &NimbyLine) -> Vec<NimbyRun> {
        let times = [6, 8, 10, 12, 14, 16, 18, 20].map(|h: i64| {
            let late = if matches!(h, 10 | 12 | 18 | 20) {
                MINUTE
            } else {
                0
            };
            h * HOUR + 15 * MINUTE + late
        });
        runs(line, &WEEK, &times)
    }

    fn hourly(line: &NimbyLine) -> Vec<NimbyRun> {
        let times: Vec<i64> = (6..=20).map(|h| h * HOUR).collect();
        runs(line, &WEEK, &times)
    }

    #[test]
    fn every_run_of_a_small_export_matches_its_journey() {
        let lines = [
            arna_bergen(),
            myrdal(),
            molndal(),
            bergen_arna(),
            rakkestad(),
            malmo(),
        ];
        let mut all = hourly(&lines[1]);
        all.extend(part_runs(&lines[1]));
        all.extend(hourly(&lines[2]));
        all.extend(bergen_arna_runs(&lines[3]));
        all.extend(rakkestad_runs(&lines[4]));
        all.extend(malmo_runs(&lines[5]));
        all.extend(runs(&lines[5], &WEEKDAYS, &[MALMO_REPEAT]));
        let data = export(&STATIONS, lines.to_vec(), all);
        let project = import(&data);
        assert_every_run_exact(&project, &data);
        let checked: usize = check_lines(&project, &data)
            .iter()
            .map(|c| c.outbound.checked + c.return_.checked)
            .sum();
        assert!(checked > 1000, "only {checked} run directions checked");
    }

    /// A second train on weekdays at the time of one of the Malmo runs.
    const MALMO_REPEAT: i64 = 8 * HOUR + 15 * MINUTE;

    /// Myrdal runs that cover one route whole and the other in part: one
    /// that turns back at Voss, one that starts at Voss. Both leave on
    /// their part at 22:00:30.
    fn part_runs(line: &NimbyLine) -> Vec<NimbyRun> {
        WEEK.iter()
            .flat_map(|day| {
                let start = day * SECONDS_PER_DAY;
                [
                    run(line, start + 21 * HOUR, (0, 4)),
                    run(line, start + 22 * HOUR, (1, 5)),
                ]
            })
            .collect()
    }

    #[test]
    fn runs_that_cover_a_route_in_part_keep_that_part() {
        let lines = vec![myrdal()];
        let mut all = hourly(&lines[0]);
        all.extend(part_runs(&lines[0]));
        let data = export(&STATIONS, lines, all);
        let project = import(&data);
        let graph = &project.graph;
        let name = |node: petgraph::stable_graph::NodeIndex| graph.graph[node].display_name();
        let parts: Vec<(String, String, String)> = project.lines[0]
            .manual_departures
            .iter()
            .map(|d| {
                (
                    d.time.time().to_string(),
                    name(d.from_station),
                    name(d.to_station),
                )
            })
            .collect();
        assert!(parts.contains(&(
            "22:00:30".to_string(),
            "Myrdal".to_string(),
            "Voss".to_string()
        )));
        assert!(parts.contains(&(
            "22:00:30".to_string(),
            "Voss".to_string(),
            "Myrdal".to_string()
        )));
        let partial: usize = check_lines(&project, &data)
            .iter()
            .map(|c| c.partial.checked)
            .sum();
        assert_eq!(partial, 7, "the Voss - Myrdal part of each run from Voss");
        assert_every_run_exact(&project, &data);
    }

    #[test]
    fn two_trains_at_the_same_time_stay_two_journeys() {
        let lines = vec![malmo()];
        let mut all = malmo_runs(&lines[0]);
        all.extend(runs(&lines[0], &WEEKDAYS, &[MALMO_REPEAT]));
        let data = export(&STATIONS, lines, all);
        let project = import(&data);
        let weekday_repeats = project.lines[0]
            .manual_departures
            .iter()
            .filter(|d| d.time.time().to_string() == "08:16:00")
            .filter(|d| !d.days_of_week.contains(DaysOfWeek::SATURDAY))
            .count();
        assert_eq!(weekday_repeats, 1, "one more 08:16 departure on weekdays");
        assert_every_run_exact(&project, &data);
    }

    /// Bergen - Ulriken - Arna, after an Ulriken - Bergen line that builds
    /// the Bergen - Ulriken track as Ulriken -> Bergen.
    fn bergen_ulriken_arna() -> Vec<NimbyLine> {
        vec![
            line(
                "0x4000000300001",
                "U",
                &[("0xf", 0, 30, 0.0), ("0x1", 300, 330, 4_000.0)],
            ),
            line(
                "0x4000000300002",
                "L3",
                &[
                    ("0x1", 0, 30, 0.0),
                    ("0xf", 300, 330, 4_000.0),
                    ("0x2", 700, 730, 5_000.0),
                ],
            ),
        ]
    }

    #[test]
    fn manual_departures_leave_from_the_ends_of_their_route() {
        let lines = bergen_ulriken_arna();
        let all = bergen_arna_runs(&lines[1]);
        let data = export(&STATIONS, lines, all);
        let project = import(&data);
        let graph = &project.graph;
        let line = project.lines.iter().find(|l| l.code == "L3").expect("L3");
        assert_eq!(line.schedule_mode, ScheduleMode::Manual);
        let name = |node: petgraph::stable_graph::NodeIndex| graph.graph[node].display_name();
        let ends: std::collections::BTreeSet<(String, String)> = line
            .manual_departures
            .iter()
            .map(|d| (name(d.from_station), name(d.to_station)))
            .collect();
        assert_eq!(
            ends.into_iter().collect::<Vec<_>>(),
            vec![("Bergen".to_string(), "Arna".to_string())]
        );
        assert_every_run_exact(&project, &data);
    }

    #[test]
    fn the_return_route_leaves_from_the_last_stop_at_the_turnaround() {
        let lines = vec![myrdal(), molndal()];
        let mut all = hourly(&lines[0]);
        all.extend(hourly(&lines[1]));
        let data = export(&STATIONS, lines, all);
        let project = import(&data);
        let first_return = |code: &str| {
            let line = project.lines.iter().find(|l| l.code == code).expect("line");
            let baseline = line.external_baseline.as_ref().expect("baseline");
            (
                line.return_first_departure.time().to_string(),
                baseline.return_start_stop,
            )
        };
        // 06:00 from Bergen: Myrdal at 06:50:00, leaving from its second
        // stop at 07:00:30.
        assert_eq!(first_return("RE40"), ("07:00:30".to_string(), Some(3)));
        // 06:00 from Uddevalla: Molndal after the depot run at 06:36:50.
        assert_eq!(first_return("VT3"), ("06:36:50".to_string(), Some(3)));
        assert_every_run_exact(&project, &data);
    }

    #[test]
    fn an_auto_schedule_holds_only_departures_the_game_runs() {
        let lines = vec![rakkestad()];
        let all = rakkestad_runs(&lines[0]);
        let data = export(&STATIONS, lines, all);
        let project = import(&data);
        let line = &project.lines[0];
        assert_eq!(line.schedule_mode, ScheduleMode::Auto);
        assert_eq!(line.frequency.num_seconds(), HOUR);
        assert_eq!(
            (
                line.first_departure.time().to_string(),
                line.last_departure.time().to_string()
            ),
            ("04:42:30".to_string(), "23:42:30".to_string())
        );
        let weekdays = WEEKDAYS
            .iter()
            .filter_map(|&day| usize::try_from(day).ok().and_then(DaysOfWeek::from_index))
            .fold(DaysOfWeek::empty(), |days, day| days | day);
        let manual = |days: DaysOfWeek| {
            line.manual_departures
                .iter()
                .filter(|d| d.days_of_week == days)
                .count()
        };
        // The weekday peak runs out and back, and the two returns after
        // midnight that the hourly return series from 06:12 cannot reach.
        assert_eq!(
            (
                manual(weekdays),
                manual(DaysOfWeek::ALL_DAYS),
                line.manual_departures.len()
            ),
            (18, 2, 20)
        );
        assert_every_run_exact(&project, &data);
    }

    #[test]
    fn a_bergen_arna_line_runs_each_direction_from_its_own_terminus() {
        let lines = vec![arna_bergen(), bergen_arna()];
        let all = bergen_arna_runs(&lines[1]);
        let data = export(&STATIONS, lines, all);
        let project = import(&data);
        let graph = &project.graph;
        assert!(
            graph
                .graph
                .edge_indices()
                .filter_map(|e| graph.graph.edge_endpoints(e))
                .all(|(source, target)| source != target),
            "no track runs from a station to itself"
        );
        let line = project.lines.iter().find(|l| l.code == "L4").expect("L4");
        let name = |node: petgraph::stable_graph::NodeIndex| graph.graph[node].display_name();
        let mut directions: Vec<(String, String)> = line
            .manual_departures
            .iter()
            .map(|d| (name(d.from_station), name(d.to_station)))
            .collect();
        directions.sort();
        directions.dedup();
        assert_eq!(
            directions,
            vec![
                ("Arna".to_string(), "Bergen".to_string()),
                ("Bergen".to_string(), "Arna".to_string())
            ]
        );
        let forward_leaves_bergen = line.manual_departures.iter().all(|d| {
            let minute = d.time.time().format("%M:%S").to_string();
            let from_bergen = name(d.from_station) == "Bergen";
            from_bergen == ["00:30", "30:30", "15:30", "45:30"].contains(&minute.as_str())
        });
        assert!(
            forward_leaves_bergen,
            "Bergen departures are the forward runs"
        );
        assert_every_run_exact(&project, &data);
    }
}

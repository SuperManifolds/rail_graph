//! NIMBY Rails timetable export: each imported line's stop template and run
//! departures, keyed by NIMBY ids, so a tool that drives the game can write
//! the edited timetable back into the save.
//!
//! Changes are measured against what the import made of the line
//! ([`ExternalBaseline`]):
//! - The template starts from the imported one. Each stop a route reaches
//!   moves by as much as the route's timing to it changed. Stops no route
//!   reaches (waypoints, depots) keep their place between their neighbours.
//!   The forward route's departure from its first stop stays put, so a
//!   longer first dwell starts the run earlier.
//! - One NIMBY run covers both directions, so the return half moves by how
//!   much the return schedule moved against the forward one: shifting one
//!   direction changes the dwell where the line turns.
//! - Each run's departure moves with what the import put it in: the forward
//!   or return auto schedule (by the change of its first departure) or a
//!   manual departure (by the change of its time). A run whose manual
//!   departure is gone has no departure.
//! - A NIMBY shift chains the runs one train makes, often of several lines.
//!   Lines are retimed one by one, so the export also reports shifts where a
//!   run now ends after the shift's next run starts ([`ShiftBreak`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};

use chrono::NaiveDateTime;
use serde::Serialize;

use crate::constants::BASE_MIDNIGHT;
use crate::import::nimby::SECONDS_PER_WEEK;
use crate::models::{
    ExternalBaseline, ExternalRunGroup, Line, Project, RailwayGraph, RouteSegment,
};
use crate::ops::ObjectId;
use crate::time::{round_seconds, seconds_f64};
use crate::train_journey::TrainJourney;

/// A NIMBY stop a route reaches: (stop index, arrival, departure) in seconds
/// from the route's departure.
pub type StopTiming = (usize, f64, f64);

/// Run departures by schedule id, then shift id: (run index in the shift,
/// departure).
pub type RunsBySchedule = BTreeMap<String, BTreeMap<String, Vec<(usize, Option<i64>)>>>;

/// Seconds from the base midnight to `time`.
#[must_use]
pub fn seconds_from_midnight(time: NaiveDateTime) -> i64 {
    (time - BASE_MIDNIGHT).num_seconds()
}

/// Why a line has no NIMBY export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotExportable {
    /// The line was made in Rail Graph, so it has no NIMBY line.
    NoExternalId,
    /// The line was imported before the export existed, or updated in
    /// place, so there is nothing to measure changes against.
    NoBaseline,
    /// An earlier line exports the same NIMBY line.
    Duplicate(uuid::Uuid),
    /// A route has no timing.
    RouteTiming(String),
}

impl fmt::Display for NotExportable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoExternalId => write!(f, "created in Rail Graph: no NIMBY line"),
            Self::NoBaseline => write!(
                f,
                "no import baseline (imported before the export existed, or updated in place): import the line again"
            ),
            Self::Duplicate(first) => write!(
                f,
                "{} already exports this NIMBY line",
                ObjectId::Line(*first)
            ),
            Self::RouteTiming(reason) => write!(f, "{reason}"),
        }
    }
}

/// A line's timetable in NIMBY terms.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LineTimetable {
    /// (arrival, departure) seconds from the run start, per NIMBY stop index.
    pub template: Vec<(i64, i64)>,
    /// Each imported run's departure from its first stop in local week
    /// seconds, in `Line::external_departures` order. `None` when the run's
    /// manual departure is gone.
    pub departures: Vec<Option<i64>>,
}

/// Hashes of a timetable's template and departures, to tell later whether
/// either moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint {
    pub template: u64,
    pub departures: u64,
}

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl LineTimetable {
    #[must_use]
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint {
            template: hash_of(&self.template),
            departures: hash_of(&self.departures),
        }
    }

    /// Whether the template differs from the imported one.
    #[must_use]
    pub fn template_changed(&self, line: &Line) -> bool {
        self.template != line.external_template
    }

    /// Whether any run departs other than imported.
    #[must_use]
    pub fn departures_changed(&self, line: &Line) -> bool {
        self.departures.len() != line.external_departures.len()
            || self
                .departures
                .iter()
                .zip(&line.external_departures)
                .any(|(now, (then, _))| *now != Some(*then))
    }

    /// The departures by schedule and shift.
    #[must_use]
    pub fn runs(&self, line: &Line) -> RunsBySchedule {
        let mut runs = RunsBySchedule::new();
        for ((_, run), departure) in line.external_departures.iter().zip(&self.departures) {
            runs.entry(run.schedule_id.clone())
                .or_default()
                .entry(run.shift_id.clone())
                .or_default()
                .push((run.run_index, *departure));
        }
        for list in runs.values_mut().flat_map(BTreeMap::values_mut) {
            list.sort_unstable_by_key(|&(index, _)| index);
        }
        runs
    }
}

/// The timing of `line`'s routes at the NIMBY stops they reach: forward,
/// then return. The first entry of each is the route's first stop, at
/// `forward_start` or `return_start`. A route without segments, or a return
/// route without a start stop, has no timing.
///
/// # Errors
/// When a route has no timing, for example because it names a section
/// missing from the graph.
pub fn route_timings(
    line: &Line,
    graph: &RailwayGraph,
    forward_start: usize,
    return_start: Option<usize>,
) -> Result<[Vec<StopTiming>; 2], String> {
    let [forward, back] = TrainJourney::reference_journeys(line, graph);
    Ok([
        route_timing(
            forward.as_ref(),
            &line.forward_route,
            Some(forward_start),
            "forward",
        )?,
        route_timing(back.as_ref(), &line.return_route, return_start, "return")?,
    ])
}

fn route_timing(
    journey: Option<&TrainJourney>,
    route: &[RouteSegment],
    start: Option<usize>,
    name: &str,
) -> Result<Vec<StopTiming>, String> {
    let Some(start) = start.filter(|_| !route.is_empty()) else {
        return Ok(Vec::new());
    };
    let journey = journey
        .filter(|journey| journey.station_times.len() == route.len() + 1)
        .ok_or_else(|| format!("the {name} route has no timing: a section it names is missing"))?;
    let since_departure = |time: NaiveDateTime| seconds_f64(time - journey.departure_time);
    let stops = std::iter::once(Some(start)).chain(route.iter().map(|s| s.external_stop_idx));
    Ok(stops
        .zip(&journey.station_times)
        .filter_map(|(stop, &(_, arrival, departure))| {
            stop.map(|stop| (stop, since_departure(arrival), since_departure(departure)))
        })
        .collect())
}

/// Template times of the stops a route reaches: the imported times, moved
/// by how much the route's timing to each stop changed, plus `shift`.
fn moved_stops(
    template: &[(i64, i64)],
    imported: &[StopTiming],
    current: &[StopTiming],
    shift: i64,
) -> Vec<(usize, (i64, i64))> {
    let imported: HashMap<usize, (f64, f64)> = imported
        .iter()
        .map(|&(stop, a, d)| (stop, (a, d)))
        .collect();
    current
        .iter()
        .filter_map(|&(stop, arrival, departure)| {
            let &(base_arrival, base_departure) = template.get(stop)?;
            let &(then_arrival, then_departure) = imported.get(&stop)?;
            Some((
                stop,
                (
                    base_arrival + shift + round_seconds(arrival - then_arrival),
                    base_departure + shift + round_seconds(departure - then_departure),
                ),
            ))
        })
        .collect()
}

/// Seconds the return half leaves after the forward half ends; negative
/// when it would leave before the train is there.
fn turn_gap(forward_end: (usize, (i64, i64)), return_start: (usize, (i64, i64))) -> i64 {
    let (end, (arrival, departure)) = forward_end;
    let (start, (start_arrival, start_departure)) = return_start;
    if start == end {
        start_departure - arrival
    } else {
        start_arrival - departure
    }
}

/// Seconds the return half moves: how much the return schedule moved
/// against the forward one, plus whole headways until the train is there
/// in time to leave.
fn return_shift(
    line: &Line,
    baseline: &ExternalBaseline,
    forward: &[(usize, (i64, i64))],
    back: &[(usize, (i64, i64))],
) -> i64 {
    let forward_moved = seconds_from_midnight(line.first_departure) - baseline.first_departure_s;
    let return_moved =
        seconds_from_midnight(line.return_first_departure) - baseline.return_first_departure_s;
    let shift = return_moved - forward_moved;
    let headway = line.frequency.num_seconds();
    if shift == 0 || headway <= 0 {
        return shift;
    }
    let (Some(&end), Some(&(start, (arrival, departure)))) = (forward.last(), back.first()) else {
        return shift;
    };
    let gap = turn_gap(end, (start, (arrival + shift, departure + shift)));
    if gap >= 0 {
        return shift;
    }
    shift + (headway - 1 - gap).div_euclid(headway) * headway
}

/// `numerator / denominator` rounded to the nearest whole number, for a
/// positive denominator.
fn div_round(numerator: i64, denominator: i64) -> i64 {
    (2 * numerator + denominator).div_euclid(2 * denominator)
}

/// Template times of a stop no route reaches, from its placed neighbours:
/// kept before the first, moved with the last, and spread in proportion
/// between two.
fn between(stop: usize, template: &[(i64, i64)], placed: &[(usize, (i64, i64))]) -> (i64, i64) {
    let next = placed.partition_point(|&(placed_stop, _)| placed_stop < stop);
    let base = template[stop];
    let Some(&(before, (_, from))) = next.checked_sub(1).and_then(|i| placed.get(i)) else {
        return base;
    };
    let base_from = template[before].1;
    let moved = (base.0 + from - base_from, base.1 + from - base_from);
    let Some(&(after, (to, _))) = placed.get(next) else {
        return moved;
    };
    let base_span = template[after].0 - base_from;
    if base_span <= 0 {
        return moved;
    }
    let span = to - from;
    let scale = |time: i64| from + div_round((time - base_from) * span, base_span);
    (scale(base.0), scale(base.1))
}

/// The current template: the imported one with each route's changes.
fn template(
    line: &Line,
    baseline: &ExternalBaseline,
    timings: &[Vec<StopTiming>; 2],
) -> Vec<(i64, i64)> {
    let base = &line.external_template;
    let forward = moved_stops(base, &baseline.forward_times, &timings[0], 0);
    let back = moved_stops(base, &baseline.return_times, &timings[1], 0);
    let shift = return_shift(line, baseline, &forward, &back);
    let mut placed: BTreeMap<usize, (i64, i64)> = forward.into_iter().collect();
    for (stop, (arrival, departure)) in back {
        let times = (arrival + shift, departure + shift);
        placed
            .entry(stop)
            .and_modify(|turn| turn.1 = times.1)
            .or_insert(times);
    }
    let placed: Vec<(usize, (i64, i64))> = placed.into_iter().collect();
    let mut times: Vec<(i64, i64)> = (0..base.len())
        .map(
            |stop| match placed.binary_search_by_key(&stop, |&(s, _)| s) {
                Ok(i) => placed[i].1,
                Err(_) => between(stop, base, &placed),
            },
        )
        .collect();
    rebase(&mut times, base);
    times
}

/// Move `times` so the first stop arrives when it did at import, the run
/// start. Departures from any stop keep their absolute time.
fn rebase(times: &mut [(i64, i64)], base: &[(i64, i64)]) {
    let (Some(first), Some(base_first)) = (times.first(), base.first()) else {
        return;
    };
    let offset = first.0 - base_first.0;
    for (arrival, departure) in times.iter_mut() {
        *arrival -= offset;
        *departure -= offset;
    }
}

/// Each imported run's departure now, in `Line::external_departures` order.
fn departures(line: &Line, baseline: &ExternalBaseline) -> Vec<Option<i64>> {
    let forward = seconds_from_midnight(line.first_departure) - baseline.first_departure_s;
    let back =
        seconds_from_midnight(line.return_first_departure) - baseline.return_first_departure_s;
    let now: HashMap<uuid::Uuid, i64> = line
        .manual_departures
        .iter()
        .map(|departure| (departure.id, seconds_from_midnight(departure.time)))
        .collect();
    let then: HashMap<uuid::Uuid, i64> = baseline.manual_departures.iter().copied().collect();
    let groups: HashMap<usize, ExternalRunGroup> = baseline.run_groups.iter().copied().collect();
    line.external_departures
        .iter()
        .enumerate()
        .map(|(index, (time, _))| {
            let moved = match groups.get(&index) {
                None => Some(forward),
                Some(ExternalRunGroup::Return) => Some(back),
                Some(ExternalRunGroup::Manual(id)) => now
                    .get(id)
                    .map(|&now| now - then.get(id).copied().unwrap_or(now)),
                Some(ExternalRunGroup::Unscheduled) => Some(0),
            };
            moved.map(|moved| (time + moved).rem_euclid(SECONDS_PER_WEEK))
        })
        .collect()
}

/// `line`'s timetable in NIMBY terms.
///
/// # Errors
/// When the line has no NIMBY line, no import baseline, or a route without
/// timing.
pub fn line_timetable(line: &Line, graph: &RailwayGraph) -> Result<LineTimetable, NotExportable> {
    if line.external_id.is_none() {
        return Err(NotExportable::NoExternalId);
    }
    let baseline = line
        .external_baseline
        .as_ref()
        .ok_or(NotExportable::NoBaseline)?;
    let timings = route_timings(
        line,
        graph,
        baseline.forward_start_stop,
        baseline.return_start_stop,
    )
    .map_err(NotExportable::RouteTiming)?;
    Ok(LineTimetable {
        template: template(line, baseline, &timings),
        departures: departures(line, baseline),
    })
}

/// The fingerprint of `line`'s export, when it exports.
fn line_fingerprint(line: &Line, graph: &RailwayGraph) -> Option<(uuid::Uuid, Fingerprint)> {
    line_timetable(line, graph)
        .ok()
        .map(|timetable| (line.id, timetable.fingerprint()))
}

/// The fingerprint of every line that exports, by line id.
#[must_use]
pub fn fingerprints(project: &Project) -> HashMap<uuid::Uuid, Fingerprint> {
    project
        .lines
        .iter()
        .filter_map(|line| line_fingerprint(line, &project.graph))
        .collect()
}

/// [`fingerprints`] after a change that left the graph alone and changed
/// lines from `old_lines`, whose fingerprints were `previous`: a line equal
/// to its old version keeps its old fingerprint.
#[must_use]
pub fn fingerprints_after_line_change(
    project: &Project,
    old_lines: &[Line],
    previous: &HashMap<uuid::Uuid, Fingerprint>,
) -> HashMap<uuid::Uuid, Fingerprint> {
    let old: HashMap<uuid::Uuid, &Line> = old_lines.iter().map(|line| (line.id, line)).collect();
    project
        .lines
        .iter()
        .filter_map(|line| {
            if old.get(&line.id).is_some_and(|old_line| *old_line == line) {
                return previous.get(&line.id).map(|fingerprint| (line.id, *fingerprint));
            }
            line_fingerprint(line, &project.graph)
        })
        .collect()
}

/// One NIMBY line's export.
#[derive(Debug, Clone, Serialize)]
pub struct NimbyLineExport {
    /// The Rail Graph line (`line:<uuid>`).
    pub line: String,
    pub name: String,
    /// The template or a departure differs from the reference: the import,
    /// or the earlier state the export was asked to compare with.
    pub changed: bool,
    pub template_changed: bool,
    pub departures_changed: bool,
    /// (arrival, departure) seconds from the run start, per NIMBY stop index.
    pub template: Vec<(i64, i64)>,
    /// Runs by schedule id, then shift id: (run index in the shift,
    /// departure from the run's first stop in local week seconds, or `None`
    /// when the run is gone).
    pub runs: RunsBySchedule,
}

/// A line the export leaves out, and why.
#[derive(Debug, Clone, Serialize)]
pub struct SkippedLine {
    /// The Rail Graph line (`line:<uuid>`).
    pub line: String,
    pub name: String,
    pub reason: String,
}

/// Two runs in a row of one NIMBY shift (one train) where the first now
/// arrives at its last stop after the second is due at its first stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShiftBreak {
    pub schedule_id: String,
    pub shift_id: String,
    /// The earlier run's index in the shift, and its NIMBY line id.
    pub run_index: usize,
    pub line: String,
    /// The next run's index in the shift, and its NIMBY line id.
    pub next_run_index: usize,
    pub next_line: String,
    /// Seconds from the earlier run's arrival at its last stop to the next
    /// run's arrival at its first stop; negative, since the shift is broken.
    pub gap_s: i64,
    /// The same gap as imported.
    pub imported_gap_s: i64,
}

/// The NIMBY timetable export.
#[derive(Debug, Clone, Default, Serialize)]
pub struct NimbyExport {
    /// Exported lines by NIMBY line id.
    pub lines: BTreeMap<String, NimbyLineExport>,
    /// Lines with no NIMBY export, in project order.
    pub not_exportable: Vec<SkippedLine>,
    /// Shifts that involve an exported line and that the changes broke, by
    /// schedule id, shift id and run index.
    pub broken_shifts: Vec<ShiftBreak>,
}

/// The first line of each NIMBY id, by NIMBY id.
fn owners(project: &Project) -> HashMap<&str, uuid::Uuid> {
    let mut owners = HashMap::new();
    for line in &project.lines {
        if let Some(id) = line.external_id.as_deref() {
            owners.entry(id).or_insert(line.id);
        }
    }
    owners
}

/// `line`'s NIMBY id and timetable, unless an earlier line exports that id.
fn exported<'a>(
    project: &Project,
    line: &'a Line,
    owners: &HashMap<&str, uuid::Uuid>,
) -> Result<(&'a str, LineTimetable), NotExportable> {
    let id = line
        .external_id
        .as_deref()
        .ok_or(NotExportable::NoExternalId)?;
    match owners.get(id) {
        Some(&owner) if owner != line.id => Err(NotExportable::Duplicate(owner)),
        _ => line_timetable(line, &project.graph).map(|timetable| (id, timetable)),
    }
}

fn line_export(
    line: &Line,
    timetable: &LineTimetable,
    since: Option<&HashMap<uuid::Uuid, Fingerprint>>,
) -> NimbyLineExport {
    let (template_changed, departures_changed) = match since {
        Some(since) => since.get(&line.id).map_or((true, true), |then| {
            let now = timetable.fingerprint();
            (
                now.template != then.template,
                now.departures != then.departures,
            )
        }),
        None => (
            timetable.template_changed(line),
            timetable.departures_changed(line),
        ),
    };
    NimbyLineExport {
        line: ObjectId::Line(line.id).to_string(),
        name: line.name.clone(),
        changed: template_changed || departures_changed,
        template_changed,
        departures_changed,
        template: timetable.template.clone(),
        runs: timetable.runs(line),
    }
}

/// Export `lines`, or every line when `None`. `changed` compares with the
/// import, or with `since` (fingerprints of an earlier state) when given;
/// a line `since` does not hold counts as changed. Shift continuity is
/// checked over every exportable line, since a shift mixes lines, and the
/// breaks that involve a wanted line are reported.
#[must_use]
pub fn export(
    project: &Project,
    lines: Option<&HashSet<uuid::Uuid>>,
    since: Option<&HashMap<uuid::Uuid, Fingerprint>>,
) -> NimbyExport {
    let owners = owners(project);
    let mut export = NimbyExport::default();
    let mut timetables: Vec<(&Line, &str, LineTimetable)> = Vec::new();
    for line in &project.lines {
        let wanted = lines.is_none_or(|ids| ids.contains(&line.id));
        match exported(project, line, &owners) {
            Ok((id, timetable)) => {
                if wanted {
                    export
                        .lines
                        .insert(id.to_string(), line_export(line, &timetable, since));
                }
                timetables.push((line, id, timetable));
            }
            Err(reason) if wanted => export.not_exportable.push(SkippedLine {
                line: ObjectId::Line(line.id).to_string(),
                name: line.name.clone(),
                reason: reason.to_string(),
            }),
            Err(_) => {}
        }
    }
    let wanted_ids: HashSet<&str> = timetables
        .iter()
        .filter(|(line, _, _)| lines.is_none_or(|ids| ids.contains(&line.id)))
        .map(|&(_, id, _)| id)
        .collect();
    export.broken_shifts = shift_breaks(&timetables)
        .into_iter()
        .filter(|b| {
            wanted_ids.contains(b.line.as_str()) || wanted_ids.contains(b.next_line.as_str())
        })
        .collect();
    export
}

/// A run's arrival at its first stop and at its last stop, in week seconds
/// from its departure (the end may pass the end of the week).
#[derive(Debug, Clone, Copy)]
struct RunSpan {
    start: i64,
    end: i64,
}

impl RunSpan {
    /// The span of a run that departs its enter stop at `departure`, timed
    /// by `template`. `None` for a run that wraps past the line's last stop.
    fn of(template: &[(i64, i64)], departure: i64, (enter, exit): (usize, usize)) -> Option<Self> {
        if exit < enter {
            return None;
        }
        let (enter_arrival, enter_departure) = *template.get(enter)?;
        let (exit_arrival, _) = *template.get(exit)?;
        Some(Self {
            start: departure - (enter_departure - enter_arrival),
            end: departure + (exit_arrival - enter_departure),
        })
    }

    /// Seconds from this run's end to `next`'s start, the shorter way round
    /// the week.
    fn gap_to(self, next: Self) -> i64 {
        let half_week = SECONDS_PER_WEEK / 2;
        (next.start - self.end + half_week).rem_euclid(SECONDS_PER_WEEK) - half_week
    }
}

/// One run of a shift: its NIMBY line, and its span now and as imported.
struct ShiftRun<'a> {
    index: usize,
    line: &'a str,
    now: Option<RunSpan>,
    imported: RunSpan,
}

/// The runs of each shift, by (schedule id, shift id), in run order.
fn shift_runs<'a>(
    timetables: &'a [(&'a Line, &'a str, LineTimetable)],
) -> BTreeMap<(&'a str, &'a str), Vec<ShiftRun<'a>>> {
    let mut shifts: BTreeMap<(&str, &str), Vec<ShiftRun>> = BTreeMap::new();
    for (line, id, timetable) in timetables {
        for ((imported_departure, run), departure) in
            line.external_departures.iter().zip(&timetable.departures)
        {
            let (Some(enter), Some(exit)) = (run.enter_stop_idx, run.exit_stop_idx) else {
                continue;
            };
            let Some(imported) =
                RunSpan::of(&line.external_template, *imported_departure, (enter, exit))
            else {
                continue;
            };
            let now = departure
                .and_then(|departure| RunSpan::of(&timetable.template, departure, (enter, exit)));
            shifts
                .entry((run.schedule_id.as_str(), run.shift_id.as_str()))
                .or_default()
                .push(ShiftRun {
                    index: run.run_index,
                    line: id,
                    now,
                    imported,
                });
        }
    }
    for runs in shifts.values_mut() {
        runs.sort_by_key(|run| run.index);
    }
    shifts
}

/// Consecutive runs of a shift where the first now ends after the next
/// starts, and later than it did at import (gaps the import already had are
/// the save's own).
fn shift_breaks(timetables: &[(&Line, &str, LineTimetable)]) -> Vec<ShiftBreak> {
    let mut breaks = Vec::new();
    for ((schedule_id, shift_id), runs) in shift_runs(timetables) {
        for pair in runs.windows(2) {
            let [run, next] = pair else { continue };
            if next.index != run.index + 1 {
                continue;
            }
            let (Some(now), Some(next_now)) = (run.now, next.now) else {
                continue;
            };
            let gap_s = now.gap_to(next_now);
            let imported_gap_s = run.imported.gap_to(next.imported);
            if gap_s < 0 && gap_s < imported_gap_s {
                breaks.push(ShiftBreak {
                    schedule_id: schedule_id.to_string(),
                    shift_id: shift_id.to_string(),
                    run_index: run.index,
                    line: run.line.to_string(),
                    next_run_index: next.index,
                    next_line: next.line.to_string(),
                    gap_s,
                    imported_gap_s,
                });
            }
        }
    }
    breaks
}

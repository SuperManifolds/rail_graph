//! The base pattern of each line and direction: one reference train whose
//! event times are linear in the solver's decisions.
//!
//! The effect of each dwell and supplement decision is measured by applying
//! the op it would become to a copy of the line and regenerating the
//! reference trains. The model then predicts exactly what the proposed ops
//! do, including routes kept in sync and durations shared by several
//! sections.

use chrono::{Duration, Weekday};
use petgraph::stable_graph::NodeIndex;

use super::expr::{LinExpr, Program, VarId, VarSpec};
use super::{invalid, round_seconds, seconds_f64, whole_seconds_f64, Limits, SolveError};
use crate::constants::BASE_MIDNIGHT;
use crate::models::{DaysOfWeek, Line, Project, RailwayGraph, RouteSegment, ScheduleMode};
use crate::ops::{self, ApplyCtx, IdGenerations, LineOp, ObjectId, Op, RouteDirection};
use crate::train_journey::{JourneySegment, TrainJourney};

/// Seconds added to a dwell or a duration to measure its effect.
const PROBE_S: i64 = 60;
/// Smallest event time change a probe counts as an effect, in seconds.
const EFFECT_EPSILON_S: f64 = 1e-6;
/// Objective cost of one second of extra dwell.
pub(super) const DWELL_COST: f64 = 1.0;
/// Objective cost of one second of supplement.
pub(super) const SUPPLEMENT_COST: f64 = 1.0;
/// Objective cost of one second of shift away from the current timetable.
pub(super) const SHIFT_COST: f64 = 0.1;
const DIRECTIONS: [RouteDirection; 2] = [RouteDirection::Forward, RouteDirection::Return];

/// One line and direction: a reference train repeating every `headway_s`.
#[derive(Debug, Clone)]
pub(super) struct Pattern {
    pub line: uuid::Uuid,
    pub direction: RouteDirection,
    pub headway_s: i64,
    pub fixed: bool,
    /// The line's minimum turnaround at its termini.
    pub min_turnaround_s: i64,
    /// Every node the train passes, stations and junctions, in order.
    pub nodes: Vec<NodeIndex>,
    /// `segments[i]` runs from `nodes[i]` to `nodes[i + 1]`.
    pub segments: Vec<JourneySegment>,
    /// Seconds from Monday 00:00, one per node.
    pub arrivals: Vec<LinExpr>,
    pub departures: Vec<LinExpr>,
}

impl Pattern {
    pub fn forward(&self) -> bool {
        self.direction == RouteDirection::Forward
    }

    fn add_to_events(&mut self, var: VarId, coefficients: &[(f64, f64)]) {
        for (i, &(arrival, departure)) in coefficients.iter().enumerate() {
            if arrival.abs() > EFFECT_EPSILON_S {
                self.arrivals[i].add_term(var, arrival);
            }
            if departure.abs() > EFFECT_EPSILON_S {
                self.departures[i].add_term(var, departure);
            }
        }
    }
}

/// What a decision variable turns into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    /// `ShiftLine` for one direction.
    Shift,
    /// `SetWaitTime` at a route stop, from its current wait.
    Dwell { stop: usize, current_s: i64 },
    /// `SetSegmentDuration` of a route segment, from its current duration.
    Supplement { segment: usize, current_s: i64 },
}

#[derive(Debug, Clone)]
pub(super) struct DecisionVar {
    pub var: VarId,
    pub line: uuid::Uuid,
    pub direction: RouteDirection,
    pub decision: Decision,
}

/// A train of pattern `from` ending at `node`, turning into the next train
/// of pattern `to` there. The layover is
/// `to.departures[0] + headway * link - from.arrivals[last]`.
#[derive(Debug, Clone)]
pub(super) struct Layover {
    pub from: usize,
    pub to: usize,
    pub link: VarId,
    /// The train holds its platform until it leaves again (the line turns
    /// around there on one platform).
    pub holds_platform: bool,
}

impl Layover {
    pub fn expression(&self, patterns: &[Pattern]) -> LinExpr {
        let (from, to) = (&patterns[self.from], &patterns[self.to]);
        let arrival = from.arrivals.last().cloned().unwrap_or_default();
        let mut departure = to.departures.first().cloned().unwrap_or_default();
        departure.add_term(self.link, whole_seconds_f64(to.headway_s));
        departure.minus(&arrival)
    }
}

/// Every pattern of the model, its decisions and layovers.
#[derive(Debug, Default)]
pub(super) struct Patterns {
    pub list: Vec<Pattern>,
    pub decisions: Vec<DecisionVar>,
    pub layovers: Vec<Layover>,
    pub period_s: i64,
}

/// A line's reference trains, forward and return, with their times in
/// seconds from Monday 00:00.
type ReferenceTimes = [Option<Vec<(f64, f64)>>; 2];

/// One train per direction of `line`'s auto schedule, from its first
/// departures, on a Monday.
fn reference_journeys(line: &Line, graph: &RailwayGraph) -> [Option<TrainJourney>; 2] {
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
        TrainJourney::generate_journeys(std::slice::from_ref(&probe), graph, Some(Weekday::Mon))
            .into_values()
    {
        let slot = usize::from(!journey.is_forward);
        out[slot] = Some(journey);
    }
    out
}

fn journey_times(journey: &TrainJourney) -> Vec<(f64, f64)> {
    journey
        .station_times
        .iter()
        .map(|&(_, arrival, departure)| {
            (
                seconds_f64(arrival - BASE_MIDNIGHT),
                seconds_f64(departure - BASE_MIDNIGHT),
            )
        })
        .collect()
}

pub(super) fn reference_times(line: &Line, graph: &RailwayGraph) -> ReferenceTimes {
    reference_journeys(line, graph).map(|journey| journey.as_ref().map(journey_times))
}

fn route(line: &Line, direction: RouteDirection) -> &[RouteSegment] {
    match direction {
        RouteDirection::Forward => &line.forward_route,
        RouteDirection::Return => &line.return_route,
    }
}

fn headway_s(line: &Line) -> Result<i64, SolveError> {
    if line.schedule_mode != ScheduleMode::Auto {
        return Err(invalid(format!(
            "line {} ({}) uses a manual schedule: the solver needs a periodic auto schedule",
            line.name,
            ObjectId::Line(line.id)
        )));
    }
    let headway = line.frequency.num_seconds();
    if headway <= 0 {
        return Err(invalid(format!("line {} has no frequency", line.name)));
    }
    Ok(headway)
}

/// Greatest common divisor: the period two patterns' trains meet at.
pub(super) fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a.abs()
    } else {
        gcd(b, a % b)
    }
}

fn lcm(a: i64, b: i64) -> i64 {
    a / gcd(a, b) * b
}

/// The base period: the requested one, or the least common multiple of the
/// headways. Every headway must divide it.
fn base_period(limits: &Limits, headways: &[(&Line, i64)]) -> Result<i64, SolveError> {
    let period = limits
        .period_s
        .unwrap_or_else(|| headways.iter().fold(1, |acc, &(_, h)| lcm(acc, h)));
    match headways.iter().find(|&&(_, h)| period % h != 0) {
        Some((line, h)) => Err(invalid(format!(
            "line {} runs every {h} s, which does not divide the period of {period} s",
            line.name
        ))),
        None => Ok(period),
    }
}

/// Build every pattern of the requested lines, with their decision
/// variables and layovers.
pub(super) fn build(
    project: &Project,
    limits: &Limits,
    program: &mut Program,
) -> Result<Patterns, SolveError> {
    let lines: Vec<(&Line, bool)> = limits
        .lines
        .iter()
        .filter_map(|(id, fixed)| Some((project.lines.iter().find(|l| l.id == *id)?, *fixed)))
        .collect();
    let headways: Vec<(&Line, i64)> = lines
        .iter()
        .map(|&(line, _)| headway_s(line).map(|h| (line, h)))
        .collect::<Result<_, _>>()?;
    let mut patterns = Patterns {
        period_s: base_period(limits, &headways)?,
        ..Patterns::default()
    };
    let mut work = project.clone();
    for (&(line, fixed), &(_, headway)) in lines.iter().zip(&headways) {
        let turnaround = min_turnaround_s(line, limits);
        let slots = add_line(&mut patterns, line, (headway, turnaround), fixed, &project.graph)?;
        if !fixed {
            add_decisions(&mut patterns, &mut work, line, slots, limits, program)?;
        }
        add_layovers(&mut patterns, line, slots, limits, program);
    }
    for pattern in &mut patterns.list {
        add_event_vars(pattern, program);
    }
    Ok(patterns)
}

/// Give every event of the pattern a time variable, tied to the previous
/// event by the difference of their expressions. An event's expression holds
/// every decision before it; the difference holds only the decisions
/// between the two events, which keeps the rules sparse.
fn add_event_vars(pattern: &mut Pattern, program: &mut Program) {
    let mut previous: Option<(VarId, LinExpr)> = None;
    for i in 0..pattern.nodes.len() {
        for event in [&mut pattern.arrivals[i], &mut pattern.departures[i]] {
            let (low, high) = event.range(&program.vars);
            let start = event.eval_initial(&program.vars);
            let var = program.add_var(VarSpec::continuous(low, high, start));
            let step = match &previous {
                Some((before, expression)) => event.minus(expression).plus(&LinExpr::var(*before)),
                None => event.clone(),
            };
            program.require_zero(LinExpr::var(var).minus(&step));
            previous = Some((var, std::mem::replace(event, LinExpr::var(var))));
        }
    }
}

/// Add the line's patterns; returns their indices, forward and return.
fn add_line(
    patterns: &mut Patterns,
    line: &Line,
    (headway_s, min_turnaround_s): (i64, i64),
    fixed: bool,
    graph: &RailwayGraph,
) -> Result<[Option<usize>; 2], SolveError> {
    let mut slots = [None, None];
    for (slot, (direction, journey)) in DIRECTIONS
        .into_iter()
        .zip(reference_journeys(line, graph))
        .enumerate()
    {
        let Some(journey) = journey else { continue };
        if journey.station_times.len() != route(line, direction).len() + 1 {
            return Err(invalid(format!(
                "the {direction:?} route of line {} names sections missing from the graph",
                line.name
            )));
        }
        let times = journey_times(&journey);
        patterns.list.push(Pattern {
            line: line.id,
            direction,
            headway_s,
            fixed,
            min_turnaround_s,
            nodes: journey
                .station_times
                .iter()
                .map(|&(node, _, _)| node)
                .collect(),
            segments: journey.segments,
            arrivals: times.iter().map(|&(a, _)| LinExpr::constant(a)).collect(),
            departures: times.iter().map(|&(_, d)| LinExpr::constant(d)).collect(),
        });
        slots[slot] = Some(patterns.list.len() - 1);
    }
    Ok(slots)
}

/// A route node where trains stop: the route ends, and stations with a wait.
fn is_stop(
    route: &[RouteSegment],
    graph: &RailwayGraph,
    nodes: &[NodeIndex],
    index: usize,
) -> bool {
    if index == 0 || index == route.len() {
        return true;
    }
    let is_station = graph
        .graph
        .node_weight(nodes[index])
        .is_some_and(|node| node.as_junction().is_none());
    is_station && route[index - 1].wait_time > Duration::zero()
}

/// Shift, dwell and supplement variables of one line.
fn add_decisions(
    patterns: &mut Patterns,
    work: &mut Project,
    line: &Line,
    slots: [Option<usize>; 2],
    limits: &Limits,
    program: &mut Program,
) -> Result<(), SolveError> {
    let base = reference_times(line, &work.graph);
    for ((direction, slot), times) in DIRECTIONS.into_iter().zip(slots).zip(&base) {
        let (Some(index), Some(times)) = (slot, times) else { continue };
        add_shift(patterns, index, limits, program);
        let nodes = patterns.list[index].nodes.clone();
        let route = route(line, direction).to_vec();
        let probes = Probes {
            line,
            slots,
            base: &base,
        };
        add_dwells(
            patterns,
            work,
            &probes,
            direction,
            (&route, &nodes),
            limits,
            program,
        )?;
        add_supplements(
            patterns,
            work,
            &probes,
            direction,
            (&route, &nodes, times),
            limits,
            program,
        )?;
    }
    Ok(())
}

fn add_shift(patterns: &mut Patterns, index: usize, limits: &Limits, program: &mut Program) {
    let pattern = &patterns.list[index];
    let max_shift = whole_seconds_f64(limits.max_shift_s.unwrap_or(pattern.headway_s / 2));
    let shift = program.add_var(VarSpec::integer(-max_shift, max_shift, 0.0));
    let deviation = program.add_var(VarSpec::non_negative(SHIFT_COST));
    program.require(LinExpr::var(deviation).minus(&LinExpr::var(shift)));
    program.require(LinExpr::var(deviation).plus(&LinExpr::var(shift)));
    let pattern = &mut patterns.list[index];
    let ones = vec![(1.0, 1.0); pattern.nodes.len()];
    pattern.add_to_events(shift, &ones);
    patterns.decisions.push(DecisionVar {
        var: shift,
        line: pattern.line,
        direction: pattern.direction,
        decision: Decision::Shift,
    });
}

/// What probing one line needs: the line, its pattern slots and its
/// reference times before any change.
struct Probes<'a> {
    line: &'a Line,
    slots: [Option<usize>; 2],
    base: &'a ReferenceTimes,
}

impl Probes<'_> {
    /// Apply `op` to the line in `work`, measure how each event of both
    /// directions moves per second of the probe, and restore the line.
    /// `None` when the op moves nothing.
    fn effect(&self, work: &mut Project, op: LineOp) -> Result<Option<ReferenceTimes>, SolveError> {
        let index = work
            .lines
            .iter()
            .position(|l| l.id == self.line.id)
            .ok_or_else(|| invalid(format!("line {} vanished while probing", self.line.name)))?;
        let saved = work.lines[index].clone();
        let generations = IdGenerations::default();
        let ctx = ApplyCtx {
            generations: &generations,
            files: None,
        };
        let applied = ops::apply(work, &Op::Line(op), &ctx);
        let probed = reference_times(&work.lines[index], &work.graph);
        work.lines[index] = saved;
        applied.map_err(|e| invalid(format!("probing line {}: {e}", self.line.name)))?;
        let per_second = whole_seconds_f64(PROBE_S);
        let mut moved = false;
        let mut effect: ReferenceTimes = [None, None];
        for (slot, (before, after)) in self.base.iter().zip(&probed).enumerate() {
            let (Some(before), Some(after)) = (before, after) else {
                continue;
            };
            if before.len() != after.len() {
                continue;
            }
            let deltas: Vec<(f64, f64)> = before
                .iter()
                .zip(after)
                .map(|(b, a)| ((a.0 - b.0) / per_second, (a.1 - b.1) / per_second))
                .collect();
            moved |= deltas
                .iter()
                .any(|(a, d)| a.abs() > EFFECT_EPSILON_S || d.abs() > EFFECT_EPSILON_S);
            effect[slot] = Some(deltas);
        }
        Ok(moved.then_some(effect))
    }

    /// Record `var`'s effect on the line's patterns.
    fn apply(&self, patterns: &mut Patterns, var: VarId, effect: &ReferenceTimes) {
        for (slot, deltas) in self.slots.iter().zip(effect) {
            if let (Some(index), Some(deltas)) = (slot, deltas) {
                patterns.list[*index].add_to_events(var, deltas);
            }
        }
    }
}

fn add_dwells(
    patterns: &mut Patterns,
    work: &mut Project,
    probes: &Probes,
    direction: RouteDirection,
    (route, nodes): (&[RouteSegment], &[NodeIndex]),
    limits: &Limits,
    program: &mut Program,
) -> Result<(), SolveError> {
    if limits.max_extra_dwell_s == 0 {
        return Ok(());
    }
    let interior_stops = (1..route.len()).filter(|&stop| is_stop(route, &work.graph, nodes, stop));
    for stop in interior_stops.collect::<Vec<_>>() {
        let current_s = route[stop - 1].wait_time.num_seconds();
        let op = LineOp::SetWaitTime {
            line: ObjectId::Line(probes.line.id),
            direction,
            stop,
            wait_s: current_s + PROBE_S,
        };
        let Some(effect) = probes.effect(work, op)? else {
            continue;
        };
        let max_extra = whole_seconds_f64(limits.max_extra_dwell_s);
        let var = program.add_var(VarSpec::integer(0.0, max_extra, DWELL_COST));
        probes.apply(patterns, var, &effect);
        patterns.decisions.push(DecisionVar {
            var,
            line: probes.line.id,
            direction,
            decision: Decision::Dwell { stop, current_s },
        });
    }
    Ok(())
}

/// Route segments between consecutive stops, with the leg's running time.
fn legs(
    route: &[RouteSegment],
    graph: &RailwayGraph,
    nodes: &[NodeIndex],
    times: &[(f64, f64)],
) -> Vec<(std::ops::Range<usize>, f64)> {
    let stops: Vec<usize> = (0..=route.len())
        .filter(|&i| is_stop(route, graph, nodes, i))
        .collect();
    stops
        .windows(2)
        .map(|pair| (pair[0]..pair[1], times[pair[1]].0 - times[pair[0]].1))
        .collect()
}

fn add_supplements(
    patterns: &mut Patterns,
    work: &mut Project,
    probes: &Probes,
    direction: RouteDirection,
    (route, nodes, times): (&[RouteSegment], &[NodeIndex], &[(f64, f64)]),
    limits: &Limits,
    program: &mut Program,
) -> Result<(), SolveError> {
    for (segments, leg_s) in legs(route, &work.graph, nodes, times) {
        let cap = whole_seconds_f64(round_seconds(
            (leg_s * limits.max_supplement_fraction).floor(),
        ));
        if cap < 1.0 {
            continue;
        }
        let mut leg_vars = Vec::new();
        for segment in segments {
            let Some(current) = route[segment].duration.filter(|d| *d > Duration::zero()) else {
                continue;
            };
            let current_s = current.num_seconds();
            let op = LineOp::SetSegmentDuration {
                line: ObjectId::Line(probes.line.id),
                direction,
                segment,
                duration_s: Some(current_s + PROBE_S),
            };
            let Some(effect) = probes.effect(work, op)? else {
                continue;
            };
            let var = program.add_var(VarSpec::integer(0.0, cap, SUPPLEMENT_COST));
            probes.apply(patterns, var, &effect);
            patterns.decisions.push(DecisionVar {
                var,
                line: probes.line.id,
                direction,
                decision: Decision::Supplement { segment, current_s },
            });
            leg_vars.push(var);
        }
        if leg_vars.len() > 1 {
            let total = leg_vars
                .iter()
                .fold(LinExpr::default(), |sum, &v| sum.plus(&LinExpr::var(v)));
            program.require(LinExpr::constant(cap).minus(&total));
        }
    }
    Ok(())
}

/// The minimum turnaround of `line`.
fn min_turnaround_s(line: &Line, limits: &Limits) -> i64 {
    line.min_turnaround_s.unwrap_or(limits.min_turnaround_s)
}

/// Layovers where a train of the line ends at the start of a train of the
/// line: forward to return, return to forward, or a circular route back to
/// its own start.
fn add_layovers(
    patterns: &mut Patterns,
    line: &Line,
    slots: [Option<usize>; 2],
    limits: &Limits,
    program: &mut Program,
) {
    let turns = match slots {
        [Some(f), Some(r)] => vec![
            (f, r, line.forward_turnaround),
            (r, f, line.return_turnaround),
        ],
        [Some(f), None] => vec![(f, f, false)],
        [None, Some(r)] => vec![(r, r, false)],
        [None, None] => Vec::new(),
    };
    for (from, to, turnaround) in turns {
        let (end, start) = (&patterns.list[from], &patterns.list[to]);
        if end.nodes.last() != start.nodes.first() {
            continue;
        }
        let same_platform = end.segments.last().map(|s| s.destination_platform)
            == start.segments.first().map(|s| s.origin_platform);
        add_layover(
            patterns,
            (from, to),
            turnaround && same_platform && from != to,
            min_turnaround_s(line, limits),
            program,
        );
    }
}

/// Require `min_s <= layover < min_s + headway`: the train takes the first
/// departure at least `min_s` after it arrives.
fn add_layover(
    patterns: &mut Patterns,
    (from, to): (usize, usize),
    holds_platform: bool,
    min_s: i64,
    program: &mut Program,
) {
    let headway = whole_seconds_f64(patterns.list[to].headway_s);
    let min = whole_seconds_f64(min_s);
    let link = program.add_var(VarSpec::integer(0.0, 0.0, 0.0));
    let layover = Layover {
        from,
        to,
        link,
        holds_platform,
    };
    let unlinked = layover
        .expression(&patterns.list)
        .minus(&LinExpr::var(link).scaled(headway));
    let (low, high) = unlinked.range(&program.vars);
    let start = unlinked.eval_initial(&program.vars);
    let spec = &mut program.vars[link];
    spec.lower = ((min - high) / headway).floor() - 1.0;
    spec.upper = Some(((min + headway - low) / headway).ceil() + 1.0);
    spec.initial = ((min - start) / headway).ceil();
    let expression = layover.expression(&patterns.list);
    program.require(expression.shifted(-min));
    program.require(expression.scaled(-1.0).shifted(min + headway - 1.0));
    patterns.layovers.push(layover);
}

//! Turn the solver's values into ops, fleet needs and the rules it could not
//! satisfy.

use serde::Serialize;

use super::expr::Program;
use super::model::Outcome;
use super::pattern::{Decision, Patterns};
use super::rules::{Place, RuleKind, Spacing};
use super::{round_seconds, whole_seconds_f64};
use crate::models::Project;
use crate::ops::{LineOp, ObjectId, Op};

/// Slack below this many seconds counts as none (solver tolerance).
const SLACK_TOLERANCE_S: f64 = 0.5;

/// How the solve ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SolveStatus {
    /// Every rule holds and the solver proved the proposal optimal.
    Optimal,
    /// Every rule holds; the time limit stopped the search before a proof.
    Feasible,
    /// Proven: no timetable within the bounds satisfies every rule.
    /// `unresolved` names the rules that carry slack in the least-slack
    /// timetable.
    Infeasible,
    /// The time limit stopped the search with rules still broken; a longer
    /// limit or wider bounds may resolve them.
    Unresolved,
}

/// A rule the best timetable found still breaks.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Unresolved {
    pub rule: RuleKind,
    pub place: Place,
    pub line1: uuid::Uuid,
    pub forward1: bool,
    pub line2: uuid::Uuid,
    pub forward2: bool,
    /// Seconds by which the rule is broken.
    pub slack_s: f64,
}

/// The trains a line needs for its proposed timetable.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FleetNeed {
    pub line: uuid::Uuid,
    pub headway_s: i64,
    /// One round trip including the layovers at both termini.
    pub cycle_s: i64,
    /// `ceil(cycle_s / headway_s)`.
    pub fleet: u32,
    /// Layover at each terminus, in seconds.
    pub layovers_s: Vec<i64>,
    /// False when a direction does not end where the next one starts; the
    /// cycle then counts the minimum turnaround there.
    pub closed: bool,
    /// Trains the imported NIMBY save runs on the line, when known.
    pub fleet_in_save: Option<u32>,
}

/// Size of the MIP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ModelStats {
    /// Line directions modelled.
    pub patterns: usize,
    pub variables: usize,
    pub integer_variables: usize,
    pub constraints: usize,
    /// Pairwise rules, each with its own modulo integer and slack.
    pub rules: usize,
}

/// The solver's proposal. Nothing is applied.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Proposal {
    pub status: SolveStatus,
    pub period_s: i64,
    /// Seconds of extra dwell and supplement, plus a tenth of every second
    /// of shift.
    pub objective: f64,
    pub solve_time_s: f64,
    /// Ops for `apply_ops`, as one step: the best timetable found. With
    /// status `infeasible` or `unresolved` it is the least-slack compromise,
    /// and `unresolved` lists the rules it still breaks.
    pub ops: Vec<Op>,
    pub fleet: Vec<FleetNeed>,
    /// Broken rules, most slack first. Empty when every rule holds.
    pub unresolved: Vec<Unresolved>,
    /// Seconds by which the current timetable breaks the rules, summed.
    pub current_slack_s: f64,
    /// Seconds by which the proposed timetable breaks the rules, summed.
    pub slack_s: f64,
    pub stats: ModelStats,
}

pub(super) fn build(
    project: &Project,
    (patterns, spacings): (&Patterns, &[Spacing]),
    program: &Program,
    outcome: &Outcome,
    elapsed: std::time::Duration,
) -> Proposal {
    let unresolved = unresolved(patterns, spacings, &outcome.values);
    let status = match (unresolved.is_empty(), outcome.proven) {
        (true, true) => SolveStatus::Optimal,
        (true, false) => SolveStatus::Feasible,
        (false, true) => SolveStatus::Infeasible,
        (false, false) => SolveStatus::Unresolved,
    };
    let mut is_slack = vec![false; program.vars.len()];
    for spacing in spacings {
        is_slack[spacing.slack] = true;
    }
    let objective = program
        .vars
        .iter()
        .zip(&is_slack)
        .zip(&outcome.values)
        .filter(|((_, slack), _)| !**slack)
        .map(|((spec, _), value)| spec.cost * value)
        .sum();
    Proposal {
        status,
        period_s: patterns.period_s,
        objective,
        solve_time_s: elapsed.as_secs_f64(),
        ops: ops(patterns, &outcome.values),
        fleet: fleet(project, patterns, &outcome.values),
        unresolved,
        current_slack_s: spacings.iter().map(|s| program.vars[s.slack].initial).sum(),
        slack_s: spacings.iter().map(|s| outcome.values[s.slack]).sum(),
        stats: ModelStats {
            patterns: patterns.list.len(),
            variables: program.vars.len(),
            integer_variables: program.vars.iter().filter(|v| v.integer).count(),
            constraints: program.rows.len() + program.equalities.len(),
            rules: spacings.len(),
        },
    }
}

fn unresolved(patterns: &Patterns, spacings: &[Spacing], values: &[f64]) -> Vec<Unresolved> {
    let mut broken: Vec<Unresolved> = spacings
        .iter()
        .filter(|s| values[s.slack] > SLACK_TOLERANCE_S)
        .map(|s| {
            let (first, second) = (&patterns.list[s.first], &patterns.list[s.second]);
            Unresolved {
                rule: s.kind,
                place: s.place,
                line1: first.line,
                forward1: first.forward(),
                line2: second.line,
                forward2: second.forward(),
                slack_s: values[s.slack],
            }
        })
        .collect();
    broken.sort_by(|a, b| b.slack_s.total_cmp(&a.slack_s));
    broken
}

/// Shifts first, then supplements, then dwells, each in model order.
pub(super) fn ops(patterns: &Patterns, values: &[f64]) -> Vec<Op> {
    let rank = |decision: &Decision| match decision {
        Decision::Shift => 0,
        Decision::Supplement { .. } => 1,
        Decision::Dwell { .. } => 2,
    };
    let mut decisions: Vec<_> = patterns
        .decisions
        .iter()
        .map(|d| (d, round_seconds(values[d.var])))
        .filter(|(_, amount)| *amount != 0)
        .collect();
    decisions.sort_by_key(|(d, _)| rank(&d.decision));
    decisions
        .into_iter()
        .map(|(d, amount)| {
            let line = ObjectId::Line(d.line);
            let direction = d.direction;
            Op::Line(match d.decision {
                Decision::Shift => LineOp::ShiftLine {
                    line,
                    direction: Some(direction),
                    delta_s: amount,
                },
                Decision::Dwell { stop, current_s } => LineOp::SetWaitTime {
                    line,
                    direction,
                    stop,
                    wait_s: current_s + amount,
                },
                Decision::Supplement { segment, current_s } => LineOp::SetSegmentDuration {
                    line,
                    direction,
                    segment,
                    duration_s: Some(current_s + amount),
                },
            })
        })
        .collect()
}

fn fleet(project: &Project, patterns: &Patterns, values: &[f64]) -> Vec<FleetNeed> {
    let mut lines: Vec<uuid::Uuid> = Vec::new();
    for pattern in &patterns.list {
        if !lines.contains(&pattern.line) {
            lines.push(pattern.line);
        }
    }
    lines
        .into_iter()
        .map(|line| line_fleet(project, patterns, line, values))
        .collect()
}

fn line_fleet(
    project: &Project,
    patterns: &Patterns,
    line: uuid::Uuid,
    values: &[f64],
) -> FleetNeed {
    let indices: Vec<usize> = (0..patterns.list.len())
        .filter(|&i| patterns.list[i].line == line)
        .collect();
    let first = &patterns.list[indices[0]];
    let runs: f64 = indices
        .iter()
        .map(|&i| {
            let pattern = &patterns.list[i];
            let end = pattern.arrivals.last().map_or(0.0, |a| a.eval(values));
            let start = pattern.departures.first().map_or(0.0, |d| d.eval(values));
            end - start
        })
        .sum();
    let layovers: Vec<i64> = patterns
        .layovers
        .iter()
        .filter(|l| indices.contains(&l.from))
        .map(|l| round_seconds(l.expression(&patterns.list).eval(values)))
        .collect();
    let missing = indices.len().saturating_sub(layovers.len());
    let assumed = (0..missing).map(|_| first.min_turnaround_s).sum::<i64>();
    let cycle_s = round_seconds(runs) + layovers.iter().sum::<i64>() + assumed;
    let trains = (whole_seconds_f64(cycle_s) / whole_seconds_f64(first.headway_s)).ceil();
    FleetNeed {
        line,
        headway_s: first.headway_s,
        cycle_s,
        fleet: u32::try_from(round_seconds(trains)).unwrap_or(0),
        layovers_s: layovers,
        closed: missing == 0,
        fleet_in_save: project
            .lines
            .iter()
            .find(|l| l.id == line)
            .and_then(|l| l.fleet_in_save),
    }
}

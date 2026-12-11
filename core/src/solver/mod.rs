//! Periodic timetable solver: a periodic event scheduling (PESP) MIP over the
//! base pattern of a set of lines.
//!
//! Every line runs its auto schedule every `frequency` seconds. Per line and
//! direction the solver picks a shift of the departures, extra dwell at
//! stops and running-time supplements on sections, so that the conflict
//! rules (single track, shared track, headway, blocks, platforms, junctions
//! and meets) hold between every pair of trains, and each line turns at its
//! termini in at least its minimum turnaround. Each pairwise rule gets an
//! integer that counts whole periods (`gcd` of the two headways). Every rule
//! also has a slack variable with a high cost, so a set that cannot be
//! resolved still solves and names the rules that carry slack.
//!
//! The result is a proposal: ops in the shape `apply_ops` takes, for the
//! best timetable found, with the rules it still breaks. Nothing is
//! applied.
//!
//! Limit: only the base periodic pattern is optimised. Manual departures
//! (peak extras, night thinning, irregular runs) are not, and lines in
//! manual schedule mode are refused. Validate an applied proposal with
//! conflict detection over the whole week.

mod check;
mod expr;
mod model;
mod pattern;
mod proposal;
mod rules;
#[cfg(test)]
mod tests;

use std::fmt;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::models::Project;

pub use check::pattern_conflicts;
pub use proposal::{FleetNeed, ModelStats, Proposal, SolveStatus, Unresolved};
pub use rules::{Place, RuleKind};

/// Minimum terminus turnaround for lines without their own `min_turnaround_s`.
pub const DEFAULT_MIN_TURNAROUND_S: i64 = 300;
/// Solver time limit when the request gives none.
pub const DEFAULT_TIME_LIMIT_S: f64 = 30.0;
/// Longest time limit a request may ask for.
pub const MAX_TIME_LIMIT_S: f64 = 600.0;
/// Most extra dwell per stop when the request gives no bound.
pub const DEFAULT_MAX_EXTRA_DWELL_S: i64 = 120;
/// Largest supplement per leg, in percent of its running time, when the
/// request gives no bound.
pub const DEFAULT_MAX_SUPPLEMENT_PERCENT: f64 = 10.0;
const PERCENT: f64 = 100.0;
/// Share of the time left after building the model that the search gets.
/// `HiGHS` checks its limit between steps and can run past it by a second
/// on large models.
const SEARCH_SHARE: f64 = 0.95;
/// Seconds of the time limit kept for reading the solution and building the
/// proposal.
const FINISH_MARGIN_S: f64 = 0.5;
/// Shortest search the solver gets, even when building the model used up
/// the time limit.
const MIN_SEARCH_S: f64 = 0.1;

/// How far each line and direction may be shifted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OffsetBounds {
    /// Largest shift either way, in seconds. Default: half the line's
    /// headway, which reaches every offset.
    #[serde(default)]
    pub max_shift_s: Option<i64>,
}

/// How much dwell the solver may add at a stop.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DwellBounds {
    /// Most seconds added to the current dwell of any stop. Default 120.
    #[serde(default)]
    pub max_extra_s: Option<i64>,
}

/// How much running time the solver may add between two stops.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SupplementBounds {
    /// Largest supplement per leg (stop to stop), in percent of the leg's
    /// current running time. Default 10.
    #[serde(default)]
    pub max_percent: Option<f64>,
}

/// What to solve.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SolveRequest {
    /// Lines the solver may retime.
    pub line_ids: Vec<uuid::Uuid>,
    /// Lines held as they are; their trains still constrain the others.
    pub fixed_lines: Vec<uuid::Uuid>,
    /// Base period. Every line's headway must divide it. Default: the least
    /// common multiple of the headways.
    pub period_s: Option<i64>,
    pub offset_bounds: OffsetBounds,
    pub dwell_bounds: DwellBounds,
    pub supplement_bounds: SupplementBounds,
    /// Minimum turnaround for lines without their own. Default
    /// [`DEFAULT_MIN_TURNAROUND_S`].
    pub min_turnaround_s: Option<i64>,
    /// Default [`DEFAULT_TIME_LIMIT_S`], at most [`MAX_TIME_LIMIT_S`].
    pub time_limit_s: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SolveError {
    /// The request names unknown lines, bad bounds, or lines without a
    /// periodic pattern.
    InvalidRequest(String),
    /// The MIP solver failed.
    Solver(String),
}

impl fmt::Display for SolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(message) => write!(f, "invalid request: {message}"),
            Self::Solver(message) => write!(f, "solver failed: {message}"),
        }
    }
}

impl std::error::Error for SolveError {}

fn invalid(message: impl Into<String>) -> SolveError {
    SolveError::InvalidRequest(message.into())
}

/// A request checked against the project, with defaults filled in.
#[derive(Debug, Clone)]
struct Limits {
    /// Every line in the model, with whether it is held fixed.
    lines: Vec<(uuid::Uuid, bool)>,
    period_s: Option<i64>,
    max_shift_s: Option<i64>,
    max_extra_dwell_s: i64,
    max_supplement_fraction: f64,
    min_turnaround_s: i64,
    time_limit_s: f64,
}

impl Limits {
    fn resolve(project: &Project, request: &SolveRequest) -> Result<Self, SolveError> {
        let mut lines: Vec<(uuid::Uuid, bool)> = Vec::new();
        let fixed = request.fixed_lines.iter().map(|id| (*id, true));
        for (id, is_fixed) in request.line_ids.iter().map(|id| (*id, false)).chain(fixed) {
            if !project.lines.iter().any(|line| line.id == id) {
                return Err(invalid(format!("line:{id} not found")));
            }
            match lines.iter_mut().find(|(known, _)| *known == id) {
                Some(entry) => entry.1 |= is_fixed,
                None => lines.push((id, is_fixed)),
            }
        }
        if lines.iter().all(|(_, is_fixed)| *is_fixed) {
            return Err(invalid("line_ids names no line the solver may change"));
        }
        let max_supplement_percent = request
            .supplement_bounds
            .max_percent
            .unwrap_or(DEFAULT_MAX_SUPPLEMENT_PERCENT);
        if !(0.0..=PERCENT).contains(&max_supplement_percent) {
            return Err(invalid("supplement_bounds.max_percent must be 0 to 100"));
        }
        let time_limit_s = request.time_limit_s.unwrap_or(DEFAULT_TIME_LIMIT_S);
        if !(time_limit_s > 0.0 && time_limit_s <= MAX_TIME_LIMIT_S) {
            return Err(invalid(format!(
                "time_limit_s must be above 0 and at most {MAX_TIME_LIMIT_S}"
            )));
        }
        Ok(Self {
            lines,
            period_s: positive(request.period_s, "period_s")?,
            max_shift_s: non_negative(request.offset_bounds.max_shift_s, "offset_bounds.max_shift_s")?,
            max_extra_dwell_s: non_negative(request.dwell_bounds.max_extra_s, "dwell_bounds.max_extra_s")?
                .unwrap_or(DEFAULT_MAX_EXTRA_DWELL_S),
            max_supplement_fraction: max_supplement_percent / PERCENT,
            min_turnaround_s: non_negative(request.min_turnaround_s, "min_turnaround_s")?
                .unwrap_or(DEFAULT_MIN_TURNAROUND_S),
            time_limit_s,
        })
    }
}

fn positive(value: Option<i64>, name: &str) -> Result<Option<i64>, SolveError> {
    match value {
        Some(v) if v <= 0 => Err(invalid(format!("{name} must be positive"))),
        _ => Ok(value),
    }
}

fn non_negative(value: Option<i64>, name: &str) -> Result<Option<i64>, SolveError> {
    match value {
        Some(v) if v < 0 => Err(invalid(format!("{name} must not be negative"))),
        _ => Ok(value),
    }
}

/// Solve the periodic timetable of the requested lines and propose ops.
///
/// # Errors
/// `InvalidRequest` for unknown lines, bad bounds, lines in manual schedule
/// mode or without a frequency, and headways that do not divide the period;
/// `Solver` when the MIP solver fails.
pub fn solve(project: &Project, request: &SolveRequest) -> Result<Proposal, SolveError> {
    let started = Instant::now();
    let limits = Limits::resolve(project, request)?;
    let mut program = expr::Program::default();
    let patterns = pattern::build(project, &limits, &mut program)?;
    let spacings = rules::build(project, &patterns, &mut program);
    let remaining_s = (limits.time_limit_s - started.elapsed().as_secs_f64()) * SEARCH_SHARE - FINISH_MARGIN_S;
    let outcome = model::solve(&program, remaining_s.max(MIN_SEARCH_S))?;
    Ok(proposal::build(
        project,
        (&patterns, &spacings),
        &program,
        &outcome,
        started.elapsed(),
    ))
}

/// Seconds of a duration as a float, sign kept, to the nanosecond.
fn seconds_f64(duration: chrono::Duration) -> f64 {
    let magnitude = duration.abs().to_std().map_or(0.0, |d| d.as_secs_f64());
    if duration < chrono::Duration::zero() {
        -magnitude
    } else {
        magnitude
    }
}

/// Whole seconds as a float.
fn whole_seconds_f64(seconds: i64) -> f64 {
    seconds_f64(chrono::Duration::seconds(seconds))
}

/// `value` rounded to the nearest whole second.
fn round_seconds(value: f64) -> i64 {
    let magnitude = std::time::Duration::try_from_secs_f64(value.abs() + 0.5)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    if value < 0.0 {
        -magnitude
    } else {
        magnitude
    }
}

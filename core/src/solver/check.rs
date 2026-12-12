//! The conflict context the solver models, and conflict detection over the
//! base pattern it solves, to check a proposal.

use std::collections::HashMap;

use chrono::Weekday;
use petgraph::stable_graph::NodeIndex;

use crate::conflict::{detect_line_conflicts, Conflict, SerializableConflictContext};
use crate::models::{DaysOfWeek, Line, Project};
use crate::train_journey::TrainJourney;

/// Most conflicts [`pattern_conflicts`] reports.
const PATTERN_CONFLICT_CAP: usize = 200_000;

/// The conflict context of `project` for `lines`, built the way the app's
/// conflict detection builds it, with the display index of every node.
pub(super) fn conflict_context(
    project: &Project,
    lines: &[Line],
) -> (SerializableConflictContext, HashMap<NodeIndex, usize>) {
    let station_indices: HashMap<NodeIndex, usize> = project
        .graph
        .graph
        .node_indices()
        .enumerate()
        .map(|(position, node)| (node, position))
        .collect();
    let settings = &project.settings;
    let context = SerializableConflictContext::from_graph(
        &project.graph,
        station_indices.clone(),
        settings.station_margin,
        settings.minimum_separation,
        settings.ignore_same_direction_platform_conflicts,
    )
    .with_spacing(settings.minimum_headway, settings.junction_clearance)
    .with_handedness(settings.track_handedness)
    .with_lines(lines);
    (context, station_indices)
}

/// Conflicts between the auto-schedule trains of `line_ids` on a Monday,
/// with the project's conflict settings: the base pattern the solver works
/// on. Manual departures are left out and every line runs that day.
#[must_use]
pub fn pattern_conflicts(project: &Project, line_ids: &[uuid::Uuid]) -> Vec<Conflict> {
    let lines: Vec<Line> = project
        .lines
        .iter()
        .filter(|line| line_ids.contains(&line.id))
        .map(|line| {
            let mut pattern = line.clone();
            pattern.manual_departures.clear();
            pattern.days_of_week = DaysOfWeek::all();
            pattern
        })
        .collect();
    let journeys: Vec<TrainJourney> =
        TrainJourney::generate_journeys(&lines, &project.graph, Some(Weekday::Mon))
            .into_values()
            .collect();
    let (context, _) = conflict_context(project, &lines);
    detect_line_conflicts(&journeys, &context.with_max_conflicts(PATTERN_CONFLICT_CAP)).0
}

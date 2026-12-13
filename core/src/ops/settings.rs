//! Project settings ops (inventory P2-P6, P21, P22, P24, P25, S11, S15). Automatic layout is
//! `LayoutOp::SetAutoLayoutEnabled`.

use chrono::Duration;
use serde::{Deserialize, Serialize};

use super::{FieldSet, OpError, OpOutcome};
use crate::models::{LineSortMode, Project, TrackHandedness};

/// Prefix of the coalesce key of a settings field, followed by the field.
const COALESCE_KEY_PREFIX: &str = "settings:";

/// Bounds of the default node distance, as the Settings window clamps it.
pub const MIN_NODE_DISTANCE_GRID_SQUARES: f64 = 1.0;
pub const MAX_NODE_DISTANCE_GRID_SQUARES: f64 = 20.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum SettingsOp {
    SetTrackHandedness {
        handedness: TrackHandedness,
    },
    SetLineSortMode {
        mode: LineSortMode,
    },
    /// Clamped to 1-20 grid squares.
    SetDefaultNodeDistance {
        grid_squares: f64,
    },
    SetMinimumSeparation {
        seconds: i64,
    },
    SetStationMargin {
        seconds: i64,
    },
    SetIgnoreSameDirectionPlatformConflicts {
        ignore: bool,
    },
    /// Switch to manual line order when a sidebar drag starts, even if the
    /// drop is cancelled. Not undoable.
    StartManualSort,
    /// Least time between same-direction trains entering or leaving one
    /// track of a section without blocks.
    SetMinimumHeadway {
        seconds: i64,
    },
    /// Least time between conflicting movements through a flat junction.
    SetJunctionClearance {
        seconds: i64,
    },
    /// Report stops at platforms shorter than the train.
    SetCheckPlatformLength {
        check: bool,
    },
    /// Shortest wait at a NIMBY path signal that conflict detection
    /// reports.
    SetMinimumPathWait {
        seconds: i64,
    },
}

impl SettingsOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "SetTrackHandedness",
        "SetLineSortMode",
        "SetDefaultNodeDistance",
        "SetMinimumSeparation",
        "SetStationMargin",
        "SetIgnoreSameDirectionPlatformConflicts",
        "StartManualSort",
        "SetMinimumHeadway",
        "SetJunctionClearance",
        "SetCheckPlatformLength",
        "SetMinimumPathWait",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::SetTrackHandedness { .. } => "SetTrackHandedness",
            Self::SetLineSortMode { .. } => "SetLineSortMode",
            Self::SetDefaultNodeDistance { .. } => "SetDefaultNodeDistance",
            Self::SetMinimumSeparation { .. } => "SetMinimumSeparation",
            Self::SetStationMargin { .. } => "SetStationMargin",
            Self::SetIgnoreSameDirectionPlatformConflicts { .. } => "SetIgnoreSameDirectionPlatformConflicts",
            Self::StartManualSort => "StartManualSort",
            Self::SetMinimumHeadway { .. } => "SetMinimumHeadway",
            Self::SetJunctionClearance { .. } => "SetJunctionClearance",
            Self::SetCheckPlatformLength { .. } => "SetCheckPlatformLength",
            Self::SetMinimumPathWait { .. } => "SetMinimumPathWait",
        }
    }
}

fn non_negative_duration(seconds: i64, name: &str) -> Result<Duration, OpError> {
    if seconds < 0 {
        return Err(OpError::InvalidArgument(format!(
            "{name} must not be negative, got {seconds} s"
        )));
    }
    Ok(Duration::seconds(seconds))
}

/// The settings field an op writes, for its coalesce key.
fn field_name(op: &SettingsOp) -> &'static str {
    match op {
        SettingsOp::SetTrackHandedness { .. } => "track_handedness",
        SettingsOp::SetLineSortMode { .. } | SettingsOp::StartManualSort => "line_sort_mode",
        SettingsOp::SetDefaultNodeDistance { .. } => "default_node_distance_grid_squares",
        SettingsOp::SetMinimumSeparation { .. } => "minimum_separation",
        SettingsOp::SetStationMargin { .. } => "station_margin",
        SettingsOp::SetIgnoreSameDirectionPlatformConflicts { .. } => {
            "ignore_same_direction_platform_conflicts"
        }
        SettingsOp::SetMinimumHeadway { .. } => "minimum_headway",
        SettingsOp::SetJunctionClearance { .. } => "junction_clearance",
        SettingsOp::SetCheckPlatformLength { .. } => "check_platform_length",
        SettingsOp::SetMinimumPathWait { .. } => "minimum_path_wait",
    }
}

fn start_manual_sort(project: &mut Project) -> OpOutcome {
    if project.settings.line_sort_mode == LineSortMode::Manual {
        return OpOutcome::default();
    }
    project.settings.line_sort_mode = LineSortMode::Manual;
    OpOutcome {
        undoable: false,
        ..OpOutcome::changed(FieldSet::SETTINGS)
    }
}

pub(super) fn apply(project: &mut Project, op: &SettingsOp) -> Result<OpOutcome, OpError> {
    let settings = &mut project.settings;
    match op {
        SettingsOp::SetTrackHandedness { handedness } => settings.track_handedness = *handedness,
        SettingsOp::SetLineSortMode { mode } => settings.line_sort_mode = *mode,
        SettingsOp::StartManualSort => return Ok(start_manual_sort(project)),
        SettingsOp::SetDefaultNodeDistance { grid_squares } => {
            if !grid_squares.is_finite() {
                return Err(OpError::InvalidArgument(format!(
                    "grid_squares must be a finite number, got {grid_squares}"
                )));
            }
            settings.default_node_distance_grid_squares = grid_squares.clamp(
                MIN_NODE_DISTANCE_GRID_SQUARES,
                MAX_NODE_DISTANCE_GRID_SQUARES,
            );
        }
        SettingsOp::SetMinimumSeparation { seconds } => {
            settings.minimum_separation = non_negative_duration(*seconds, "minimum separation")?;
        }
        SettingsOp::SetStationMargin { seconds } => {
            settings.station_margin = non_negative_duration(*seconds, "station margin")?;
        }
        SettingsOp::SetIgnoreSameDirectionPlatformConflicts { ignore } => {
            settings.ignore_same_direction_platform_conflicts = *ignore;
        }
        SettingsOp::SetMinimumHeadway { seconds } => {
            settings.minimum_headway = non_negative_duration(*seconds, "minimum headway")?;
        }
        SettingsOp::SetJunctionClearance { seconds } => {
            settings.junction_clearance = non_negative_duration(*seconds, "junction clearance")?;
        }
        SettingsOp::SetCheckPlatformLength { check } => settings.check_platform_length = *check,
        SettingsOp::SetMinimumPathWait { seconds } => {
            settings.minimum_path_wait = non_negative_duration(*seconds, "minimum path wait")?;
        }
    }
    Ok(OpOutcome {
        coalesce_key: Some(format!("{COALESCE_KEY_PREFIX}{}", field_name(op))),
        ..OpOutcome::changed(FieldSet::SETTINGS)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_distance_is_clamped_like_the_settings_window() {
        let mut project = Project::empty();
        apply(
            &mut project,
            &SettingsOp::SetDefaultNodeDistance { grid_squares: 0.2 },
        )
        .expect("apply");
        assert!((project.settings.default_node_distance_grid_squares - 1.0).abs() < f64::EPSILON);
        apply(
            &mut project,
            &SettingsOp::SetDefaultNodeDistance { grid_squares: 50.0 },
        )
        .expect("apply");
        assert!((project.settings.default_node_distance_grid_squares - 20.0).abs() < f64::EPSILON);
        assert!(apply(
            &mut project,
            &SettingsOp::SetDefaultNodeDistance {
                grid_squares: f64::NAN
            }
        )
        .is_err());
    }

    #[test]
    fn durations_reject_negative_values() {
        let mut project = Project::empty();
        let outcome = apply(
            &mut project,
            &SettingsOp::SetMinimumSeparation { seconds: 90 },
        )
        .expect("apply");
        assert_eq!(project.settings.minimum_separation, Duration::seconds(90));
        assert!(outcome.undoable);
        assert_eq!(outcome.changed, FieldSet::SETTINGS);
        assert!(apply(&mut project, &SettingsOp::SetStationMargin { seconds: -1 }).is_err());
    }

    #[test]
    fn minimum_path_wait_is_set_in_seconds() {
        let mut project = Project::empty();
        assert_eq!(project.settings.minimum_path_wait, Duration::seconds(20));
        apply(&mut project, &SettingsOp::SetMinimumPathWait { seconds: 0 }).expect("apply");
        assert_eq!(project.settings.minimum_path_wait, Duration::zero());
        assert!(apply(&mut project, &SettingsOp::SetMinimumPathWait { seconds: -1 }).is_err());
    }

    #[test]
    fn headway_and_junction_clearance_are_set_in_seconds() {
        let mut project = Project::empty();
        assert_eq!(project.settings.minimum_headway, Duration::seconds(120));
        assert_eq!(project.settings.junction_clearance, Duration::seconds(60));
        let outcome = apply(&mut project, &SettingsOp::SetMinimumHeadway { seconds: 180 })
            .expect("apply");
        assert_eq!(project.settings.minimum_headway, Duration::seconds(180));
        assert_eq!(outcome.coalesce_key.as_deref(), Some("settings:minimum_headway"));
        apply(&mut project, &SettingsOp::SetJunctionClearance { seconds: 45 }).expect("apply");
        assert_eq!(project.settings.junction_clearance, Duration::seconds(45));
        assert!(apply(&mut project, &SettingsOp::SetJunctionClearance { seconds: -5 }).is_err());
        assert!(apply(&mut project, &SettingsOp::SetMinimumHeadway { seconds: -5 }).is_err());
    }

    #[test]
    fn platform_length_checks_are_on_for_new_projects_and_can_be_turned_off() {
        let mut project = Project::empty();
        assert!(project.settings.check_platform_length);
        let outcome = apply(&mut project, &SettingsOp::SetCheckPlatformLength { check: false })
            .expect("apply");
        assert!(!project.settings.check_platform_length);
        assert!(outcome.undoable);
        assert_eq!(outcome.coalesce_key.as_deref(), Some("settings:check_platform_length"));
    }

    #[test]
    fn the_drag_start_sort_flip_is_not_undoable_and_skips_manual_order() {
        let mut project = Project::empty();
        let outcome = apply(&mut project, &SettingsOp::StartManualSort).expect("apply");
        assert_eq!(project.settings.line_sort_mode, LineSortMode::Manual);
        assert!(!outcome.undoable);
        let again = apply(&mut project, &SettingsOp::StartManualSort).expect("apply");
        assert!(again.changed.is_empty());
        let chosen = apply(
            &mut project,
            &SettingsOp::SetLineSortMode {
                mode: LineSortMode::Alphabetical,
            },
        )
        .expect("apply");
        assert!(chosen.undoable);
        assert_eq!(chosen.coalesce_key.as_deref(), Some("settings:line_sort_mode"));
    }
}

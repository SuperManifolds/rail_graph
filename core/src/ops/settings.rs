//! Project settings ops (inventory P2-P6, S11, S15).

use chrono::Duration;
use serde::{Deserialize, Serialize};

use super::{FieldSet, OpError, OpOutcome};
use crate::models::{LineSortMode, Project, TrackHandedness};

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
}

fn non_negative_duration(seconds: i64, name: &str) -> Result<Duration, OpError> {
    if seconds < 0 {
        return Err(OpError::InvalidArgument(format!(
            "{name} must not be negative, got {seconds} s"
        )));
    }
    Ok(Duration::seconds(seconds))
}

pub(super) fn apply(project: &mut Project, op: &SettingsOp) -> Result<OpOutcome, OpError> {
    let settings = &mut project.settings;
    match op {
        SettingsOp::SetTrackHandedness { handedness } => settings.track_handedness = *handedness,
        SettingsOp::SetLineSortMode { mode } => settings.line_sort_mode = *mode,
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
    }
    Ok(OpOutcome::changed(FieldSet::SETTINGS))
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
}

//! Schedule ops (inventory S38-S55).

use serde::{Deserialize, Serialize};

use super::ObjectId;
use crate::models::ScheduleMode;

/// One field of an auto schedule. Times are seconds after midnight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum AutoScheduleField {
    TrainNumberFormat(String),
    /// Lowercase English day names, for example `["monday", "friday"]`.
    DaysOfWeek(Vec<String>),
    FrequencyS(i64),
    FirstDepartureS(i64),
    SyncDepartureOffsets(bool),
    ReturnFirstDepartureS(i64),
    LastDepartureS(i64),
    ReturnLastDepartureS(i64),
}

/// One field of a manual departure. Times are seconds after midnight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum ManualDepartureField {
    TimeS(i64),
    FromStation(ObjectId),
    ToStation(ObjectId),
    DaysOfWeek(Vec<String>),
    TrainNumber(Option<String>),
    RepeatIntervalS(Option<i64>),
    RepeatUntilS(Option<i64>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ScheduleOp {
    SetScheduleMode {
        line: ObjectId,
        mode: ScheduleMode,
    },
    SetAutoSchedule {
        line: ObjectId,
        field: AutoScheduleField,
    },
    /// Add a departure over the forward route's endpoints on all days.
    AddManualDeparture {
        line: ObjectId,
        time_s: Option<i64>,
    },
    /// `departure` is the manual departure's UUID.
    UpdateManualDeparture {
        line: ObjectId,
        departure: String,
        field: ManualDepartureField,
    },
    RemoveManualDeparture {
        line: ObjectId,
        departure: String,
    },
}

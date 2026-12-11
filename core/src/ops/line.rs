//! Line ops (inventory S1, S4-S6, S17-S37).

use serde::{Deserialize, Serialize};

use super::ObjectId;
use crate::models::LineStyle;

/// Which route of a line an op edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteDirection {
    Forward,
    Return,
}

/// Which end of a route an op edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteEnd {
    Start,
    End,
}

/// Which platform of a route segment an op sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlatformEnd {
    Origin,
    Destination,
    Both,
}

/// A single line field (line editor General tab and turnarounds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum LineField {
    Name(String),
    Code(String),
    Color(String),
    Thickness(f64),
    Style(LineStyle),
    DefaultWaitS(i64),
    SyncRoutes(bool),
    ForwardTurnaround(bool),
    ReturnTurnaround(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum LineOp {
    CreateLine {
        name: String,
    },
    DuplicateLine {
        line: ObjectId,
    },
    DeleteLine {
        line: ObjectId,
    },
    SetLineVisible {
        line: ObjectId,
        visible: bool,
    },
    SetLineField {
        line: ObjectId,
        field: LineField,
    },
    CreateRouteBetween {
        line: ObjectId,
        from: ObjectId,
        to: ObjectId,
    },
    ExtendRoute {
        line: ObjectId,
        direction: RouteDirection,
        at: RouteEnd,
        station: ObjectId,
    },
    RemoveEndStop {
        line: ObjectId,
        direction: RouteDirection,
        at: RouteEnd,
    },
    SetSegmentDuration {
        line: ObjectId,
        direction: RouteDirection,
        segment: usize,
        duration_s: Option<i64>,
    },
    SetCumulativeTime {
        line: ObjectId,
        direction: RouteDirection,
        stop: usize,
        time_s: i64,
    },
    SetWaitTime {
        line: ObjectId,
        direction: RouteDirection,
        stop: usize,
        wait_s: i64,
    },
    SetTrack {
        line: ObjectId,
        direction: RouteDirection,
        segment: usize,
        track: usize,
    },
    SetPlatform {
        line: ObjectId,
        direction: RouteDirection,
        segment: usize,
        end: PlatformEnd,
        platform: usize,
    },
    /// Shift departures by `delta_s`; `direction: None` shifts both routes.
    ShiftLine {
        line: ObjectId,
        direction: Option<RouteDirection>,
        delta_s: i64,
    },
}

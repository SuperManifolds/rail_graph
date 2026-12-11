//! Layout ops (inventory L1-L9).

use serde::{Deserialize, Serialize};

use super::ObjectId;
use crate::models::LabelPosition;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NodePosition {
    pub node: ObjectId,
    pub x: f64,
    pub y: f64,
}

/// Which nodes an auto layout moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LayoutScope {
    All,
    Unpositioned,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum LayoutOp {
    SetPositions {
        positions: Vec<NodePosition>,
    },
    RotateNodes {
        nodes: Vec<ObjectId>,
        clockwise: bool,
    },
    AlignNodes {
        nodes: Vec<ObjectId>,
    },
    AdjustSpacing {
        nodes: Vec<ObjectId>,
        increase: bool,
    },
    /// `position: None` means automatic placement.
    SetLabelPosition {
        nodes: Vec<ObjectId>,
        position: Option<LabelPosition>,
    },
    AutoLayout {
        scope: LayoutScope,
    },
    SetAutoLayoutEnabled {
        enabled: bool,
    },
}

//! View ops (inventory V6, V10, V11).

use serde::{Deserialize, Serialize};

use super::ObjectId;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ViewOp {
    CreateViewFromWaypoints {
        name: String,
        waypoints: Vec<ObjectId>,
    },
    OpenLineInView {
        line: ObjectId,
    },
    RenameView {
        view: ObjectId,
        name: String,
    },
}

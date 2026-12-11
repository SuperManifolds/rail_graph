//! Project-file ops (inventory PM3-PM8, EX1).

use serde::{Deserialize, Serialize};

/// Project ids are UUIDs; paths must sit under an owner-listed file root.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ProjectOp {
    New { name: String },
    Load { id: String },
    SaveAs { name: String },
    Duplicate { id: String, name: String },
    ImportProjectFile { path: String },
    ExportProjectFile { id: String, path: String },
    DeleteProject { id: String },
}

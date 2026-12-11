//! Import ops (inventory M2, M9, M17).

use serde::{Deserialize, Serialize};

/// Paths must sit under an owner-listed file root. The `config` objects take
/// the importer settings that the import windows collect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ImportOp {
    ImportNimby {
        path: String,
        config: serde_json::Value,
    },
    ImportCsv {
        path: String,
        config: serde_json::Value,
    },
    ImportJTrainGraph {
        path: String,
    },
}

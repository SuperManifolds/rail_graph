//! Folder and line-tree ops (inventory S7-S10, S12-S14).

use serde::{Deserialize, Serialize};

use super::ObjectId;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum FolderOp {
    CreateFolder {
        name: String,
        color: String,
        parent: Option<ObjectId>,
    },
    EditFolder {
        folder: ObjectId,
        name: Option<String>,
        color: Option<String>,
    },
    /// Child lines and subfolders move to the deleted folder's parent.
    DeleteFolder {
        folder: ObjectId,
    },
    SetFolderCollapsed {
        folder: ObjectId,
        collapsed: bool,
    },
    /// Move a line or folder into `into`, or to the root when `None`.
    MoveItem {
        item: ObjectId,
        into: Option<ObjectId>,
    },
    /// Place a line or folder between two siblings (manual sort order).
    ReorderItem {
        item: ObjectId,
        before: Option<ObjectId>,
        after: Option<ObjectId>,
    },
}

//! Project-file ops (inventory PM3-PM8, EX1). The backend runs them, since
//! they read and write project files; this module holds the project changes
//! they make.

use serde::{Deserialize, Serialize};

use crate::models::{GraphView, Project};

/// Project ids are UUIDs; paths must sit under an owner-listed file root.
/// A project op runs on its own, never in a batch with other ops.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ProjectOp {
    /// Create an empty project and open it. Clears the undo history.
    New { name: String },
    /// Open a saved project. Clears the undo history.
    Load { id: String },
    /// Save a copy of the open project under a new name and id, then open
    /// the copy. Clears the undo history.
    SaveAs { name: String },
    /// Copy a saved project under a new name and id; the open project stays.
    Duplicate { id: String, name: String },
    /// Add a `.rgproject` file to the saved projects under a new id, named
    /// after the file.
    ImportProjectFile { path: String },
    /// Write a saved project to a `.rgproject` file.
    ExportProjectFile { id: String, path: String },
    /// Move a saved project to the trash, where it stays for 30 days. The
    /// open project can't be deleted.
    DeleteProject { id: String },
    /// Put a trashed project back among the saved projects. `entry` names
    /// the trash entry, as `list_trash` returns it.
    RestoreFromTrash { entry: String },
}

impl ProjectOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "New",
        "Load",
        "SaveAs",
        "Duplicate",
        "ImportProjectFile",
        "ExportProjectFile",
        "DeleteProject",
        "RestoreFromTrash",
    ];

    /// Whether the op opens another project in place of the open one;
    /// the others work on saved files only.
    #[must_use]
    pub fn replaces_open_project(&self) -> bool {
        matches!(self, Self::New { .. } | Self::Load { .. } | Self::SaveAs { .. })
    }

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::New { .. } => "New",
            Self::Load { .. } => "Load",
            Self::SaveAs { .. } => "SaveAs",
            Self::Duplicate { .. } => "Duplicate",
            Self::ImportProjectFile { .. } => "ImportProjectFile",
            Self::ExportProjectFile { .. } => "ExportProjectFile",
            Self::DeleteProject { .. } => "DeleteProject",
            Self::RestoreFromTrash { .. } => "RestoreFromTrash",
        }
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// A new empty project named `name`, with the generated main line view.
#[must_use]
pub fn new_project(name: &str) -> Project {
    with_default_view(Project::new_with_name(name.to_string()))
}

/// `project` under a new name and id with fresh timestamps (Save As).
#[must_use]
pub fn saved_as(project: &Project, name: &str) -> Project {
    let mut copy = project.clone();
    copy.metadata.name = name.to_string();
    copy.metadata.id = uuid::Uuid::new_v4().to_string();
    copy.metadata.created_at = now();
    copy.metadata
        .updated_at
        .clone_from(&copy.metadata.created_at);
    copy
}

/// A project read from a file, with a new id and fresh timestamps so it
/// never overwrites a saved project. `name`, usually the file name, renames
/// it.
#[must_use]
pub fn imported(mut project: Project, name: Option<String>) -> Project {
    project.metadata.id = uuid::Uuid::new_v4().to_string();
    project.metadata.created_at = now();
    project
        .metadata
        .updated_at
        .clone_from(&project.metadata.created_at);
    if let Some(name) = name {
        project.metadata.name = name;
    }
    project
}

/// `project` with a generated main line view when it has no views, as every
/// window shows it.
#[must_use]
pub fn with_default_view(mut project: Project) -> Project {
    if project.views.is_empty() {
        project.views = vec![GraphView::default_main_line(&project.graph)];
    }
    project
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_get_new_ids_and_keep_their_content() {
        let mut project = Project::new_with_name("Vestlandet".to_string());
        project.lines = crate::models::Line::create_from_ids(&["R10".to_string()], 0);
        let copy = saved_as(&project, "Vestlandet 2");
        assert_ne!(copy.metadata.id, project.metadata.id);
        assert_eq!(copy.metadata.name, "Vestlandet 2");
        assert_eq!(copy.lines.len(), 1);
        let from_file = imported(project.clone(), Some("vestlandet-export".to_string()));
        assert_ne!(from_file.metadata.id, project.metadata.id);
        assert_eq!(from_file.metadata.name, "vestlandet-export");
        assert_eq!(imported(project.clone(), None).metadata.name, "Vestlandet");
    }

    #[test]
    fn new_projects_and_projects_without_views_get_the_main_line_view() {
        let project = new_project("Bybanen");
        assert_eq!(project.metadata.name, "Bybanen");
        assert_eq!(project.views.len(), 1);
        let kept = with_default_view(project.clone());
        assert_eq!(kept.views, project.views);
    }
}

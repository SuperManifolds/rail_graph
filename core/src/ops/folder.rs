//! Folder and line-tree ops (inventory S7-S10, S12-S14).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{FieldSet, ObjectId, OpError, OpOutcome};
use crate::models::{
    build_tree, find_item_context, is_folder_ancestor, LineFolder, LineSortMode, Project, TreeItem,
};

/// Gap between the sort index of an item dropped at either end of a level
/// and its neighbour's.
const SORT_INDEX_STEP: f64 = 1.0;

/// Where an item goes relative to the target of a reorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    Before,
    After,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum FolderOp {
    /// In manual sort order the folder goes after every other folder.
    CreateFolder {
        name: String,
        /// CSS colour, for example `#808080`.
        color: String,
        parent: Option<ObjectId>,
    },
    EditFolder {
        folder: ObjectId,
        name: Option<String>,
        color: Option<String>,
    },
    /// Child lines and subfolders move to the deleted folder's parent.
    DeleteFolder { folder: ObjectId },
    /// Not undoable.
    SetFolderCollapsed { folder: ObjectId, collapsed: bool },
    /// Move a line or folder into `into`, or to the root when `None`. The
    /// item loses its manual sort position.
    MoveItem {
        item: ObjectId,
        into: Option<ObjectId>,
    },
    /// Place a line or folder just before or after `target`, in `target`'s
    /// folder. Switches the line sort mode to manual and numbers unsorted
    /// lines and folders first.
    ReorderItem {
        item: ObjectId,
        target: ObjectId,
        placement: Placement,
    },
}

impl FolderOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "CreateFolder",
        "EditFolder",
        "DeleteFolder",
        "SetFolderCollapsed",
        "MoveItem",
        "ReorderItem",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::CreateFolder { .. } => "CreateFolder",
            Self::EditFolder { .. } => "EditFolder",
            Self::DeleteFolder { .. } => "DeleteFolder",
            Self::SetFolderCollapsed { .. } => "SetFolderCollapsed",
            Self::MoveItem { .. } => "MoveItem",
            Self::ReorderItem { .. } => "ReorderItem",
        }
    }
}

fn folder_id(project: &Project, id: &ObjectId) -> Result<Uuid, OpError> {
    let ObjectId::Folder(uuid) = id else {
        return Err(OpError::InvalidArgument(format!("{id} is not a folder id")));
    };
    if project.folders.iter().any(|folder| folder.id == *uuid) {
        return Ok(*uuid);
    }
    Err(OpError::NotFound(id.to_string()))
}

fn folder_mut<'a>(project: &'a mut Project, id: &ObjectId) -> Result<&'a mut LineFolder, OpError> {
    let uuid = folder_id(project, id)?;
    project
        .folders
        .iter_mut()
        .find(|folder| folder.id == uuid)
        .ok_or_else(|| OpError::NotFound(id.to_string()))
}

/// A line or folder named by an op.
#[derive(Clone, Copy)]
enum TreeItemId {
    Line(Uuid),
    Folder(Uuid),
}

fn tree_item(project: &Project, id: &ObjectId) -> Result<TreeItemId, OpError> {
    match id {
        ObjectId::Line(uuid) if project.lines.iter().any(|line| line.id == *uuid) => {
            Ok(TreeItemId::Line(*uuid))
        }
        ObjectId::Folder(uuid) if project.folders.iter().any(|folder| folder.id == *uuid) => {
            Ok(TreeItemId::Folder(*uuid))
        }
        ObjectId::Line(_) | ObjectId::Folder(_) => Err(OpError::NotFound(id.to_string())),
        _ => Err(OpError::InvalidArgument(format!(
            "{id} is not a line or folder id"
        ))),
    }
}

fn trimmed_name(name: &str) -> Result<&str, OpError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(OpError::InvalidArgument(
            "folder name must not be empty".to_string(),
        ));
    }
    Ok(trimmed)
}

fn max_folder_sort_index(folders: &[LineFolder]) -> f64 {
    folders
        .iter()
        .filter_map(|folder| folder.sort_index)
        .max_by(f64::total_cmp)
        .unwrap_or(-SORT_INDEX_STEP)
}

fn create_folder(
    project: &mut Project,
    name: &str,
    color: &str,
    parent: Option<&ObjectId>,
) -> Result<OpOutcome, OpError> {
    let name = trimmed_name(name)?;
    let mut folder = match parent {
        Some(parent) => {
            let parent = folder_id(project, parent)?;
            LineFolder::with_parent(name.to_string(), color.to_string(), parent)
        }
        None => LineFolder::new(name.to_string(), color.to_string()),
    };
    if project.settings.line_sort_mode == LineSortMode::Manual {
        folder.sort_index = Some(max_folder_sort_index(&project.folders) + SORT_INDEX_STEP);
    }
    let id = ObjectId::Folder(folder.id);
    project.folders.push(folder);
    Ok(OpOutcome {
        created: vec![id],
        touched: vec![id],
        ..OpOutcome::changed(FieldSet::FOLDERS)
    })
}

fn edit_folder(
    project: &mut Project,
    id: &ObjectId,
    name: Option<&str>,
    color: Option<&str>,
) -> Result<OpOutcome, OpError> {
    let name = name.map(trimmed_name).transpose()?;
    let folder = folder_mut(project, id)?;
    if let Some(name) = name {
        folder.name = name.to_string();
    }
    if let Some(color) = color {
        folder.color = color.to_string();
    }
    Ok(OpOutcome {
        touched: vec![*id],
        ..OpOutcome::changed(FieldSet::FOLDERS)
    })
}

fn delete_folder(project: &mut Project, id: &ObjectId) -> Result<OpOutcome, OpError> {
    let uuid = folder_id(project, id)?;
    let parent = project
        .folders
        .iter()
        .find(|folder| folder.id == uuid)
        .and_then(|folder| folder.parent_folder_id);
    for line in project
        .lines
        .iter_mut()
        .filter(|line| line.folder_id == Some(uuid))
    {
        line.folder_id = parent;
    }
    for folder in project
        .folders
        .iter_mut()
        .filter(|folder| folder.parent_folder_id == Some(uuid))
    {
        folder.parent_folder_id = parent;
    }
    project.folders.retain(|folder| folder.id != uuid);
    Ok(OpOutcome {
        touched: vec![*id],
        ..OpOutcome::changed(FieldSet::FOLDERS | FieldSet::LINES)
    })
}

/// Put `item` under `parent` with `sort_index`. A folder can't go into
/// itself or one of its subfolders.
fn place_item(
    project: &mut Project,
    item: TreeItemId,
    parent: Option<Uuid>,
    sort_index: Option<f64>,
) -> Result<FieldSet, OpError> {
    match item {
        TreeItemId::Line(uuid) => {
            if let Some(line) = project.lines.iter_mut().find(|line| line.id == uuid) {
                line.folder_id = parent;
                line.sort_index = sort_index;
            }
            Ok(FieldSet::LINES)
        }
        TreeItemId::Folder(uuid) => {
            if parent.is_some_and(|parent| is_folder_ancestor(parent, uuid, &project.folders)) {
                return Err(OpError::InvalidArgument(
                    "a folder can't move into itself or one of its subfolders".to_string(),
                ));
            }
            if let Some(folder) = project.folders.iter_mut().find(|folder| folder.id == uuid) {
                folder.parent_folder_id = parent;
                folder.sort_index = sort_index;
            }
            Ok(FieldSet::FOLDERS)
        }
    }
}

fn move_item(
    project: &mut Project,
    item: &ObjectId,
    into: Option<&ObjectId>,
) -> Result<OpOutcome, OpError> {
    let target = tree_item(project, item)?;
    let parent = into.map(|into| folder_id(project, into)).transpose()?;
    let changed = place_item(project, target, parent, None)?;
    Ok(OpOutcome {
        touched: vec![*item],
        ..OpOutcome::changed(changed)
    })
}

/// The sort index between the target and its neighbour on the `placement`
/// side, or one step past the target at either end of the level.
fn sort_index_beside(siblings: &[TreeItem], target_index: usize, placement: Placement) -> f64 {
    let target = &siblings[target_index];
    match placement {
        Placement::Before if target_index > 0 => {
            let previous = siblings[target_index - 1].sort_index().unwrap_or(0.0);
            let current = target.sort_index().unwrap_or(SORT_INDEX_STEP);
            (previous + current) / 2.0
        }
        Placement::Before => siblings[0].sort_index().unwrap_or(0.0) - SORT_INDEX_STEP,
        Placement::After if target_index + 1 < siblings.len() => {
            let current = target.sort_index().unwrap_or(0.0);
            let next = siblings[target_index + 1]
                .sort_index()
                .unwrap_or(SORT_INDEX_STEP);
            (current + next) / 2.0
        }
        Placement::After => target.sort_index().unwrap_or(0.0) + SORT_INDEX_STEP,
    }
}

fn reorder_item(
    project: &mut Project,
    item: &ObjectId,
    target: &ObjectId,
    placement: Placement,
) -> Result<OpOutcome, OpError> {
    let moved = tree_item(project, item)?;
    let target_id = match tree_item(project, target)? {
        TreeItemId::Line(uuid) | TreeItemId::Folder(uuid) => uuid,
    };
    let mut changed = FieldSet::empty();
    if project.settings.line_sort_mode != LineSortMode::Manual {
        project.settings.line_sort_mode = LineSortMode::Manual;
        changed |= FieldSet::SETTINGS;
    }
    // Items moved into a folder have no sort index; number them first so the
    // midpoint is taken between real neighbours.
    changed |= init_sort_indices(project);
    let tree = build_tree(project.lines.clone(), &project.folders,
        LineSortMode::Manual,
    );
    let (siblings, parent) = find_item_context(&tree, target_id, None)
        .ok_or_else(|| OpError::NotFound(target.to_string()))?;
    let target_index = siblings
        .iter()
        .position(|sibling| sibling.id() == target_id)
        .ok_or_else(|| OpError::NotFound(target.to_string()))?;
    let sort_index = sort_index_beside(&siblings, target_index, placement);
    changed |= place_item(project, moved, parent, Some(sort_index))?;
    Ok(OpOutcome {
        touched: vec![*item],
        ..OpOutcome::changed(changed)
    })
}

/// Give every line and folder without a sort index its position in the
/// manual-order tree, level by level. Returns the fields it changed.
pub(super) fn init_sort_indices(project: &mut Project) -> FieldSet {
    let tree = build_tree(project.lines.clone(), &project.folders,
        LineSortMode::Manual,
    );
    let mut changed = FieldSet::empty();
    assign_missing_sort_indices(&tree, project, &mut changed);
    changed
}

/// A level position as a sort index.
fn position_index(position: usize) -> f64 {
    f64::from(u32::try_from(position).unwrap_or(u32::MAX))
}

fn assign_missing_sort_indices(items: &[TreeItem], project: &mut Project, changed: &mut FieldSet) {
    for (position, item) in items.iter().enumerate() {
        let index = position_index(position);
        match item {
            TreeItem::Line(line) if line.sort_index.is_none() => {
                if let Some(line) = project.lines.iter_mut().find(|l| l.id == line.id) {
                    line.sort_index = Some(index);
                    *changed |= FieldSet::LINES;
                }
            }
            TreeItem::Line(_) => {}
            TreeItem::Folder { folder, children } => {
                if folder.sort_index.is_none() {
                    if let Some(folder) = project.folders.iter_mut().find(|f| f.id == folder.id) {
                        folder.sort_index = Some(index);
                        *changed |= FieldSet::FOLDERS;
                    }
                }
                assign_missing_sort_indices(children, project, changed);
            }
        }
    }
}

pub(super) fn apply(project: &mut Project, op: &FolderOp) -> Result<OpOutcome, OpError> {
    match op {
        FolderOp::CreateFolder {
            name,
            color,
            parent,
        } => create_folder(project, name, color, parent.as_ref()),
        FolderOp::EditFolder {
            folder,
            name,
            color,
        } => edit_folder(project, folder, name.as_deref(), color.as_deref()),
        FolderOp::DeleteFolder { folder } => delete_folder(project, folder),
        FolderOp::SetFolderCollapsed { folder, collapsed } => {
            folder_mut(project, folder)?.collapsed = *collapsed;
            Ok(OpOutcome {
                touched: vec![*folder],
                undoable: false,
                ..OpOutcome::changed(FieldSet::FOLDERS)
            })
        }
        FolderOp::MoveItem { item, into } => move_item(project, item, into.as_ref()),
        FolderOp::ReorderItem {
            item,
            target,
            placement,
        } => reorder_item(project, item, target, *placement),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Line;

    fn project_with(names: &[&str]) -> Project {
        let mut project = Project::empty();
        let ids: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        project.lines = Line::create_from_ids(&ids, 0);
        project
    }

    fn line_id(project: &Project, name: &str) -> ObjectId {
        let line = project
            .lines
            .iter()
            .find(|line| line.name == name)
            .expect("line");
        ObjectId::Line(line.id)
    }

    fn line(project: &Project, name: &str) -> Line {
        project
            .lines
            .iter()
            .find(|line| line.name == name)
            .cloned()
            .expect("line")
    }

    fn create(project: &mut Project, name: &str, parent: Option<ObjectId>) -> ObjectId {
        let outcome = apply(
            project,
            &FolderOp::CreateFolder {
                name: name.to_string(),
                color: "#336699".to_string(),
                parent,
            },
        )
        .expect("create");
        outcome.created[0]
    }

    fn folder(project: &Project, id: ObjectId) -> LineFolder {
        let ObjectId::Folder(uuid) = id else {
            panic!("folder id")
        };
        project
            .folders
            .iter()
            .find(|f| f.id == uuid)
            .cloned()
            .expect("folder")
    }

    #[test]
    fn create_trims_the_name_and_sorts_last_in_manual_mode() {
        let mut project = project_with(&[]);
        let first = create(&mut project, "  Regional ", None);
        assert_eq!(folder(&project, first).name, "Regional");
        assert_eq!(folder(&project, first).sort_index, None);
        project.settings.line_sort_mode = LineSortMode::Manual;
        project.folders[0].sort_index = Some(3.0);
        let second = create(&mut project, "Airport", Some(first));
        let created = folder(&project, second);
        assert_eq!(created.sort_index, Some(4.0));
        assert_eq!(created.parent_folder_id, Some(folder(&project, first).id));
        assert!(apply(
            &mut project,
            &FolderOp::CreateFolder {
                name: " ".to_string(),
                color: "#000000".to_string(),
                parent: None
            }
        )
        .is_err());
    }

    #[test]
    fn edit_sets_name_and_colour() {
        let mut project = project_with(&[]);
        let id = create(&mut project, "Regional", None);
        apply(
            &mut project,
            &FolderOp::EditFolder {
                folder: id,
                name: Some("Local".to_string()),
                color: Some("#ff0000".to_string()),
            },
        )
        .expect("edit");
        let edited = folder(&project, id);
        assert_eq!(
            (edited.name.as_str(), edited.color.as_str()),
            ("Local", "#ff0000")
        );
    }

    #[test]
    fn delete_moves_children_to_the_parent() {
        let mut project = project_with(&["R10", "R11"]);
        let outer = create(&mut project, "Outer", None);
        let inner = create(&mut project, "Inner", Some(outer));
        let nested = create(&mut project, "Nested", Some(inner));
        let r10 = line_id(&project, "R10");
        apply(
            &mut project,
            &FolderOp::MoveItem {
                item: r10,
                into: Some(inner),
            },
        )
        .expect("move");
        let outcome =
            apply(&mut project, &FolderOp::DeleteFolder { folder: inner }).expect("delete");
        assert_eq!(outcome.changed, FieldSet::FOLDERS | FieldSet::LINES);
        let outer_uuid = folder(&project, outer).id;
        assert_eq!(line(&project, "R10").folder_id, Some(outer_uuid));
        assert_eq!(folder(&project, nested).parent_folder_id, Some(outer_uuid));
        assert_eq!(project.folders.len(), 2);
    }

    #[test]
    fn collapse_is_not_undoable() {
        let mut project = project_with(&[]);
        let id = create(&mut project, "Regional", None);
        let outcome = apply(
            &mut project,
            &FolderOp::SetFolderCollapsed {
                folder: id,
                collapsed: true,
            },
        )
        .expect("collapse");
        assert!(!outcome.undoable);
        assert!(folder(&project, id).collapsed);
    }

    #[test]
    fn move_clears_the_sort_index_and_rejects_cycles() {
        let mut project = project_with(&["R10"]);
        let outer = create(&mut project, "Outer", None);
        let inner = create(&mut project, "Inner", Some(outer));
        let r10 = line_id(&project, "R10");
        project.lines[0].sort_index = Some(2.0);
        apply(
            &mut project,
            &FolderOp::MoveItem {
                item: r10,
                into: Some(outer),
            },
        )
        .expect("into");
        assert_eq!(
            line(&project, "R10").folder_id,
            Some(folder(&project, outer).id)
        );
        assert_eq!(line(&project, "R10").sort_index, None);
        apply(
            &mut project,
            &FolderOp::MoveItem {
                item: r10,
                into: None,
            },
        )
        .expect("to root");
        assert_eq!(line(&project, "R10").folder_id, None);
        let cycle = apply(
            &mut project,
            &FolderOp::MoveItem {
                item: outer,
                into: Some(inner),
            },
        );
        assert!(matches!(cycle, Err(OpError::InvalidArgument(_))));
        let itself = apply(
            &mut project,
            &FolderOp::MoveItem {
                item: outer,
                into: Some(outer),
            },
        );
        assert!(matches!(itself, Err(OpError::InvalidArgument(_))));
    }

    #[test]
    fn reorder_takes_the_midpoint_and_switches_to_manual_order() {
        let mut project = project_with(&["R10", "R20", "R30"]);
        let (r10, r20, r30) = (
            line_id(&project, "R10"),
            line_id(&project, "R20"),
            line_id(&project, "R30"),
        );
        let outcome = apply(
            &mut project,
            &FolderOp::ReorderItem {
                item: r30,
                target: r20,
                placement: Placement::Before,
            },
        )
        .expect("reorder");
        assert_eq!(project.settings.line_sort_mode, LineSortMode::Manual);
        assert!(outcome
            .changed
            .contains(FieldSet::SETTINGS | FieldSet::LINES));
        // The switch to manual order numbered the lines 0, 1, 2 first.
        assert_eq!(line(&project, "R10").sort_index, Some(0.0));
        assert_eq!(line(&project, "R30").sort_index, Some(0.5));
        apply(
            &mut project,
            &FolderOp::ReorderItem {
                item: r10,
                target: r20,
                placement: Placement::After,
            },
        )
        .expect("after last");
        assert_eq!(line(&project, "R10").sort_index, Some(2.0));
        apply(
            &mut project,
            &FolderOp::ReorderItem {
                item: r20,
                target: r30,
                placement: Placement::Before,
            },
        )
        .expect("before first");
        assert_eq!(line(&project, "R20").sort_index, Some(-0.5));
    }

    #[test]
    fn reorder_into_another_level_takes_the_targets_folder() {
        let mut project = project_with(&["R10", "R20"]);
        project.settings.line_sort_mode = LineSortMode::Manual;
        let regional = create(&mut project, "Regional", None);
        let r20 = line_id(&project, "R20");
        apply(
            &mut project,
            &FolderOp::MoveItem {
                item: r20,
                into: Some(regional),
            },
        )
        .expect("move");
        init_sort_indices(&mut project);
        let r10 = line_id(&project, "R10");
        apply(
            &mut project,
            &FolderOp::ReorderItem {
                item: r10,
                target: r20,
                placement: Placement::After,
            },
        )
        .expect("reorder");
        assert_eq!(
            line(&project, "R10").folder_id,
            Some(folder(&project, regional).id)
        );
        assert_eq!(line(&project, "R10").sort_index, Some(1.0));
    }

    #[test]
    fn sort_index_init_numbers_only_unsorted_items_per_level() {
        let mut project = project_with(&["R10", "R20"]);
        let regional = create(&mut project, "Regional", None);
        let r20 = line_id(&project, "R20");
        apply(
            &mut project,
            &FolderOp::MoveItem {
                item: r20,
                into: Some(regional),
            },
        )
        .expect("move");
        project.lines[0].sort_index = Some(7.0);
        let changed = init_sort_indices(&mut project);
        assert_eq!(changed, FieldSet::LINES | FieldSet::FOLDERS);
        assert_eq!(line(&project, "R10").sort_index, Some(7.0));
        assert_eq!(folder(&project, regional).sort_index, Some(1.0));
        assert_eq!(line(&project, "R20").sort_index, Some(0.0));
        assert_eq!(init_sort_indices(&mut project), FieldSet::empty());
    }
}

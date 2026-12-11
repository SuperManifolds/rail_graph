//! The sidebar's tree of folders and lines, in the project's sort order.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use super::{Line, LineFolder, LineSortMode};

#[derive(Debug, Clone, PartialEq)]
pub enum TreeItem {
    Folder {
        folder: LineFolder,
        children: Vec<TreeItem>,
    },
    Line(Box<Line>),
}

impl TreeItem {
    #[must_use]
    pub fn id(&self) -> Uuid {
        match self {
            TreeItem::Folder { folder, .. } => folder.id,
            TreeItem::Line(line) => line.id,
        }
    }

    #[must_use]
    pub fn sort_index(&self) -> Option<f64> {
        match self {
            TreeItem::Folder { folder, .. } => folder.sort_index,
            TreeItem::Line(line) => line.sort_index,
        }
    }
}

/// The parent a folder is shown under: its parent when that exists and the
/// chain above it has no cycle, otherwise the root.
fn effective_parent(
    folder: &LineFolder,
    folders: &[LineFolder],
    valid_ids: &HashSet<Uuid>,
) -> Option<Uuid> {
    let parent_id = folder
        .parent_folder_id
        .filter(|id| valid_ids.contains(id))?;
    let mut current_id = Some(parent_id);
    let mut visited = HashSet::new();
    while let Some(id) = current_id {
        if id == folder.id || !visited.insert(id) {
            return None;
        }
        current_id = folders
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| f.parent_folder_id);
    }
    Some(parent_id)
}

/// Build the tree of `folders` and `lines`, each level sorted by `sort_mode`.
/// Lines in unknown folders and folders in a parent cycle sit at the root.
#[must_use]
pub fn build_tree(
    lines: Vec<Line>,
    folders: &[LineFolder],
    sort_mode: LineSortMode,
) -> Vec<TreeItem> {
    let valid_folder_ids: HashSet<Uuid> = folders.iter().map(|f| f.id).collect();

    let mut folder_children: HashMap<Option<Uuid>, Vec<TreeItem>> = HashMap::new();
    for line in lines {
        let effective_folder_id = line.folder_id.filter(|id| valid_folder_ids.contains(id));
        folder_children
            .entry(effective_folder_id)
            .or_default()
            .push(TreeItem::Line(Box::new(line)));
    }

    let mut folder_map: HashMap<Option<Uuid>, Vec<LineFolder>> = HashMap::new();
    for folder in folders {
        let parent = effective_parent(folder, folders, &valid_folder_ids);
        folder_map.entry(parent).or_default().push(folder.clone());
    }

    let mut root_items = Vec::new();
    let mut orphaned_items = Vec::new();
    if let Some(root_folders) = folder_map.get(&None) {
        for folder in root_folders {
            let mut visited = HashSet::new();
            root_items.push(build_folder_tree_recursive(
                folder.clone(),
                &folder_map,
                &folder_children,
                sort_mode,
                &mut visited,
                &mut orphaned_items,
            ));
        }
    }
    if let Some(root_lines) = folder_children.get(&None) {
        root_items.extend(root_lines.clone());
    }
    root_items.extend(orphaned_items);
    sort_items(&mut root_items, sort_mode);
    root_items
}

fn build_folder_tree_recursive(
    folder: LineFolder,
    folder_map: &HashMap<Option<Uuid>, Vec<LineFolder>>,
    folder_children: &HashMap<Option<Uuid>, Vec<TreeItem>>,
    sort_mode: LineSortMode,
    visited: &mut HashSet<Uuid>,
    orphaned_items: &mut Vec<TreeItem>,
) -> TreeItem {
    let mut children = Vec::new();
    visited.insert(folder.id);

    if let Some(subfolders) = folder_map.get(&Some(folder.id)) {
        for subfolder in subfolders {
            if visited.contains(&subfolder.id) {
                if let Some(orphaned_lines) = folder_children.get(&Some(subfolder.id)) {
                    orphaned_items.extend(orphaned_lines.clone());
                }
                continue;
            }
            children.push(build_folder_tree_recursive(
                subfolder.clone(),
                folder_map,
                folder_children,
                sort_mode,
                visited,
                orphaned_items,
            ));
        }
    }
    if let Some(lines) = folder_children.get(&Some(folder.id)) {
        children.extend(lines.clone());
    }
    sort_items(&mut children, sort_mode);
    TreeItem::Folder { folder, children }
}

fn item_name(item: &TreeItem) -> &str {
    match item {
        TreeItem::Folder { folder, .. } => &folder.name,
        TreeItem::Line(line) => &line.name,
    }
}

fn sort_items(items: &mut [TreeItem], mode: LineSortMode) {
    match mode {
        LineSortMode::AddedOrder => {}
        LineSortMode::Alphabetical => items.sort_by(|a, b| item_name(a).cmp(item_name(b))),
        LineSortMode::Manual => items.sort_by(|a, b| {
            let a_key = a.sort_index().unwrap_or(f64::MAX);
            let b_key = b.sort_index().unwrap_or(f64::MAX);
            a_key
                .partial_cmp(&b_key)
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
    }
}

/// The children of folder `target_id`, wherever it sits in the tree.
#[must_use]
pub fn find_folder_children(items: &[TreeItem], target_id: Uuid) -> Option<Vec<TreeItem>> {
    for item in items {
        if let TreeItem::Folder { folder, children } = item {
            if folder.id == target_id {
                return Some(children.clone());
            }
            if let Some(found) = find_folder_children(children, target_id) {
                return Some(found);
            }
        }
    }
    None
}

/// The siblings of item `target_id` (itself included) and their parent folder.
#[must_use]
pub fn find_item_context(
    tree_items: &[TreeItem],
    target_id: Uuid,
    parent_folder_id: Option<Uuid>,
) -> Option<(Vec<TreeItem>, Option<Uuid>)> {
    if tree_items.iter().any(|item| item.id() == target_id) {
        return Some((tree_items.to_vec(), parent_folder_id));
    }
    tree_items.iter().find_map(|item| match item {
        TreeItem::Folder { folder, children } => {
            find_item_context(children, target_id, Some(folder.id))
        }
        TreeItem::Line(_) => None,
    })
}

/// Whether `potential_ancestor_id` is `folder_id` or one of its parents.
#[must_use]
pub fn is_folder_ancestor(
    folder_id: Uuid,
    potential_ancestor_id: Uuid,
    folders: &[LineFolder],
) -> bool {
    let mut current_id = Some(folder_id);
    let mut visited = HashSet::new();
    while let Some(id) = current_id {
        if id == potential_ancestor_id {
            return true;
        }
        if !visited.insert(id) {
            return false;
        }
        current_id = folders
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| f.parent_folder_id);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(name: &str, folder: Option<Uuid>, sort_index: Option<f64>) -> Line {
        let mut line = Line::create_from_ids(&[name.to_string()], 0).remove(0);
        line.folder_id = folder;
        line.sort_index = sort_index;
        line
    }

    fn names(items: &[TreeItem]) -> Vec<String> {
        items
            .iter()
            .map(|item| item_name(item).to_string())
            .collect()
    }

    #[test]
    fn levels_sort_by_mode_with_folders_first_in_added_order() {
        let regional = LineFolder::new("Regional".to_string(), "#808080".to_string());
        let lines = vec![
            line("R40", None, Some(0.0)),
            line("L1", Some(regional.id), None),
            line("F4", None, Some(-1.0)),
        ];
        let folders = vec![regional.clone()];
        let added = build_tree(lines.clone(), &folders, LineSortMode::AddedOrder);
        assert_eq!(names(&added), ["Regional", "R40", "F4"]);
        let alphabetical = build_tree(lines.clone(), &folders, LineSortMode::Alphabetical);
        assert_eq!(names(&alphabetical), ["F4", "R40", "Regional"]);
        let manual = build_tree(lines, &folders, LineSortMode::Manual);
        assert_eq!(names(&manual), ["F4", "R40", "Regional"]);
        assert_eq!(
            find_folder_children(&manual, regional.id).map(|c| names(&c)),
            Some(vec!["L1".to_string()])
        );
    }

    #[test]
    fn unknown_folders_and_parent_cycles_fall_back_to_the_root() {
        let mut a = LineFolder::new("A".to_string(), "#808080".to_string());
        let mut b = LineFolder::new("B".to_string(), "#808080".to_string());
        a.parent_folder_id = Some(b.id);
        b.parent_folder_id = Some(a.id);
        let lines = vec![line("R10", Some(Uuid::new_v4()), None)];
        let tree = build_tree(lines, &[a.clone(), b.clone()], LineSortMode::AddedOrder);
        assert_eq!(names(&tree), ["A", "B", "R10"]);
        assert!(is_folder_ancestor(a.id, b.id, &[a.clone(), b.clone()]));
        let (siblings, parent) = find_item_context(&tree, b.id, None).expect("b");
        assert_eq!(siblings.len(), 3);
        assert_eq!(parent, None);
    }
}

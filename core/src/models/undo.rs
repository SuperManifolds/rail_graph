//! Undo history with push-before semantics.
//!
//! Each entry holds the project fields as they were before a change, plus a
//! label and the source that made the change. Undo pops one entry, restores its
//! fields, and pushes the current values of those fields onto the redo stack.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::ops::{FieldSet, IdGenerations, ProjectData, Source};

/// Maximum number of undo (and redo) entries.
pub const UNDO_DEPTH: usize = 100;
/// Changes from one source with the same coalesce key closer together than
/// this join one entry.
pub const UNDO_COALESCE_MS: u64 = 300;

/// The current values of some fields, captured when an entry moves between the
/// undo and redo stacks: the fields, and the generations when the graph is one
/// of them.
pub type Capture = (ProjectData, Option<IdGenerations>);

/// One step of history.
#[derive(Debug, Clone)]
pub struct UndoEntry {
    pub label: String,
    pub source: Source,
    /// The changed fields as they were before the step.
    pub before: ProjectData,
    /// Graph id generations when `before.graph` was captured.
    pub generations: Option<IdGenerations>,
    coalesce_key: Option<String>,
    last_change: Option<Instant>,
}

impl UndoEntry {
    #[must_use]
    pub fn new(
        label: String,
        source: Source,
        before: ProjectData,
        generations: Option<IdGenerations>,
    ) -> Self {
        Self {
            label,
            source,
            before,
            generations,
            coalesce_key: None,
            last_change: None,
        }
    }

    fn joins(&self, source: &Source, key: Option<&str>, now: Instant) -> bool {
        let Some(key) = key else { return false };
        let Some(last_change) = self.last_change else {
            return false;
        };
        !source.is_agent()
            && self.source == *source
            && self.coalesce_key.as_deref() == Some(key)
            && now.saturating_duration_since(last_change) < Duration::from_millis(UNDO_COALESCE_MS)
    }

    fn absorb(&mut self, later: Self, now: Instant) {
        if self.before.graph.is_none() && later.before.graph.is_some() {
            self.generations = later.generations;
        }
        self.before.merge_missing(later.before);
        self.last_change = Some(now);
    }
}

/// Undo and redo stacks with a maximum depth.
#[derive(Debug, Clone)]
pub struct UndoManager {
    undo_stack: VecDeque<UndoEntry>,
    redo_stack: Vec<UndoEntry>,
    max_levels: usize,
    /// Set by undo and redo so the next change never joins an older entry.
    sealed: bool,
}

impl UndoManager {
    /// Create an `UndoManager` with the given maximum depth.
    #[must_use]
    pub fn new(max_levels: usize) -> Self {
        Self {
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            max_levels,
            sealed: false,
        }
    }

    /// Record a change. Clears the redo stack. The entry joins the previous one
    /// when both come from the same non-agent source with the same
    /// `coalesce_key` less than [`UNDO_COALESCE_MS`] apart; the joined entry
    /// keeps the oldest value of each field.
    pub fn push(&mut self, mut entry: UndoEntry, coalesce_key: Option<String>, now: Instant) {
        self.redo_stack.clear();
        let sealed = std::mem::take(&mut self.sealed);
        if let Some(top) = self.undo_stack.back_mut() {
            if !sealed && top.joins(&entry.source, coalesce_key.as_deref(), now) {
                top.absorb(entry, now);
                return;
            }
        }
        entry.coalesce_key = coalesce_key;
        entry.last_change = Some(now);
        self.undo_stack.push_back(entry);
        while self.undo_stack.len() > self.max_levels {
            self.undo_stack.pop_front();
        }
    }

    /// Pop the newest entry. `capture` receives the entry's fields and returns
    /// their current values, which go onto the redo stack under the same label.
    /// The caller restores the returned entry's `before`.
    pub fn undo(&mut self, capture: impl FnOnce(FieldSet) -> Capture) -> Option<UndoEntry> {
        let entry = self.undo_stack.pop_back()?;
        let (current, generations) = capture(entry.before.fields());
        self.redo_stack.push(UndoEntry::new(
            entry.label.clone(),
            entry.source.clone(),
            current,
            generations,
        ));
        if self.redo_stack.len() > self.max_levels {
            self.redo_stack.remove(0);
        }
        self.sealed = true;
        Some(entry)
    }

    /// Pop the newest redo entry. `capture` works as in [`Self::undo`], and the
    /// captured values go back onto the undo stack.
    pub fn redo(&mut self, capture: impl FnOnce(FieldSet) -> Capture) -> Option<UndoEntry> {
        let entry = self.redo_stack.pop()?;
        let (current, generations) = capture(entry.before.fields());
        self.undo_stack.push_back(UndoEntry::new(
            entry.label.clone(),
            entry.source.clone(),
            current,
            generations,
        ));
        while self.undo_stack.len() > self.max_levels {
            self.undo_stack.pop_front();
        }
        self.sealed = true;
        Some(entry)
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Clear all undo/redo history.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.sealed = false;
    }

    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    #[must_use]
    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    /// Undo entries, newest first.
    pub fn undo_entries(&self) -> impl Iterator<Item = &UndoEntry> {
        self.undo_stack.iter().rev()
    }

    /// Redo entries, newest first.
    pub fn redo_entries(&self) -> impl Iterator<Item = &UndoEntry> {
        self.redo_stack.iter().rev()
    }
}

impl Default for UndoManager {
    fn default() -> Self {
        Self::new(UNDO_DEPTH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Line, Project, Stations};

    const LEGACY_KEY: &str = "legacy:main";

    fn window() -> Source {
        Source::Window("main".to_string())
    }

    fn node_distance(project: &Project) -> f64 {
        project.settings.default_node_distance_grid_squares
    }

    /// Record the `fields` of `project` as an entry, then run `change`.
    fn edit(
        project: &mut Project,
        manager: &mut UndoManager,
        fields: FieldSet,
        source: &Source,
        key: Option<&str>,
        now: Instant,
        change: impl FnOnce(&mut Project),
    ) {
        let before = ProjectData::capture(project, fields);
        let entry = UndoEntry::new("edit".to_string(), source.clone(), before, None);
        manager.push(entry, key.map(str::to_string), now);
        change(project);
    }

    fn set_distance(project: &mut Project, manager: &mut UndoManager, value: f64, now: Instant) {
        edit(project, manager, FieldSet::SETTINGS, &window(), None, now, |p| {
            p.settings.default_node_distance_grid_squares = value;
        });
    }

    fn undo(project: &mut Project, manager: &mut UndoManager) -> bool {
        let snapshot = project.clone();
        let Some(entry) = manager.undo(|fields| (ProjectData::capture(&snapshot, fields), None)) else {
            return false;
        };
        entry.before.restore_into(project);
        true
    }

    fn redo(project: &mut Project, manager: &mut UndoManager) -> bool {
        let snapshot = project.clone();
        let Some(entry) = manager.redo(|fields| (ProjectData::capture(&snapshot, fields), None)) else {
            return false;
        };
        entry.before.restore_into(project);
        true
    }

    #[test]
    fn a_single_edit_undoes() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        set_distance(&mut project, &mut manager, 5.0, Instant::now());
        assert!(undo(&mut project, &mut manager));
        assert!((node_distance(&project) - 2.0).abs() < f64::EPSILON);
        assert!(!undo(&mut project, &mut manager));
    }

    #[test]
    fn two_edits_undo_one_at_a_time() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        let start = Instant::now();
        set_distance(&mut project, &mut manager, 5.0, start);
        set_distance(&mut project, &mut manager, 7.0, start + Duration::from_secs(1));
        assert!(undo(&mut project, &mut manager));
        assert!((node_distance(&project) - 5.0).abs() < f64::EPSILON);
        assert!(undo(&mut project, &mut manager));
        assert!((node_distance(&project) - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn redo_works_and_a_new_push_clears_redo() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        let start = Instant::now();
        set_distance(&mut project, &mut manager, 5.0, start);
        assert!(undo(&mut project, &mut manager));
        assert!(redo(&mut project, &mut manager));
        assert!((node_distance(&project) - 5.0).abs() < f64::EPSILON);
        assert!(undo(&mut project, &mut manager));
        assert!(manager.can_redo());
        set_distance(&mut project, &mut manager, 9.0, start + Duration::from_secs(1));
        assert!(!manager.can_redo());
        assert!(!redo(&mut project, &mut manager));
    }

    #[test]
    fn depth_evicts_the_oldest_entry() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        let start = Instant::now();
        for step in 0..=UNDO_DEPTH {
            let step_u32 = u32::try_from(step).expect("small step");
            set_distance(&mut project, &mut manager, f64::from(step_u32) + 3.0, start + Duration::from_secs(u64::from(step_u32)));
        }
        assert_eq!(manager.undo_depth(), UNDO_DEPTH);
        while undo(&mut project, &mut manager) {}
        // The first edit (2.0 -> 3.0) was evicted, so undo stops at 3.0.
        assert!((node_distance(&project) - 3.0).abs() < f64::EPSILON);
    }

    #[test]
    fn same_key_changes_coalesce_within_the_window() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        let start = Instant::now();
        for (offset_ms, value) in [(0, 3.0), (100, 4.0), (200, 5.0)] {
            edit(&mut project, &mut manager, FieldSet::SETTINGS, &window(), Some(LEGACY_KEY), start + Duration::from_millis(offset_ms), |p| {
                p.settings.default_node_distance_grid_squares = value;
            });
        }
        assert_eq!(manager.undo_depth(), 1);
        // Outside the window, a new entry starts.
        edit(&mut project, &mut manager, FieldSet::SETTINGS, &window(), Some(LEGACY_KEY), start + Duration::from_millis(600), |p| {
            p.settings.default_node_distance_grid_squares = 6.0;
        });
        assert_eq!(manager.undo_depth(), 2);
        assert!(undo(&mut project, &mut manager));
        assert!((node_distance(&project) - 5.0).abs() < f64::EPSILON);
        assert!(undo(&mut project, &mut manager));
        assert!((node_distance(&project) - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn agent_entries_never_coalesce() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        let agent = Source::Agent("claude".to_string());
        let start = Instant::now();
        for (offset_ms, value) in [(0, 3.0), (10, 4.0)] {
            edit(&mut project, &mut manager, FieldSet::SETTINGS, &agent, Some("agent"), start + Duration::from_millis(offset_ms), |p| {
                p.settings.default_node_distance_grid_squares = value;
            });
        }
        assert_eq!(manager.undo_depth(), 2);
    }

    #[test]
    fn a_change_after_undo_never_joins_an_older_entry() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        let start = Instant::now();
        edit(&mut project, &mut manager, FieldSet::SETTINGS, &window(), Some(LEGACY_KEY), start, |p| {
            p.settings.default_node_distance_grid_squares = 3.0;
        });
        edit(&mut project, &mut manager, FieldSet::LEGEND, &window(), Some("other"), start + Duration::from_millis(50), |p| {
            p.legend.show_line_blocks = true;
        });
        assert!(undo(&mut project, &mut manager));
        edit(&mut project, &mut manager, FieldSet::SETTINGS, &window(), Some(LEGACY_KEY), start + Duration::from_millis(100), |p| {
            p.settings.default_node_distance_grid_squares = 4.0;
        });
        assert_eq!(manager.undo_depth(), 2);
    }

    #[test]
    fn legacy_graph_then_lines_writes_form_one_entry_that_restores_both() {
        let mut project = Project::empty();
        let station = project.graph.add_or_get_station("Central".to_string());
        project.lines = Line::create_from_ids(&["R10".to_string()], 0);
        let mut manager = UndoManager::default();
        let start = Instant::now();

        // Two writes under one coalesce key, 40 ms apart: graph, then lines.
        edit(&mut project, &mut manager, FieldSet::GRAPH, &window(), Some(LEGACY_KEY), start, |p| {
            p.graph.delete_station(station);
        });
        edit(&mut project, &mut manager, FieldSet::LINES, &window(), Some(LEGACY_KEY), start + Duration::from_millis(40), |p| {
            p.lines.clear();
        });
        assert_eq!(manager.undo_depth(), 1);

        assert!(undo(&mut project, &mut manager));
        assert_eq!(project.graph.graph.node_count(), 1);
        assert_eq!(project.lines.len(), 1);
        assert!(!manager.can_undo());

        assert!(redo(&mut project, &mut manager));
        assert_eq!(project.graph.graph.node_count(), 0);
        assert!(project.lines.is_empty());
    }

    #[test]
    fn undo_keeps_fields_the_entry_did_not_change() {
        let mut project = Project::empty();
        let mut manager = UndoManager::default();
        set_distance(&mut project, &mut manager, 5.0, Instant::now());
        // A change that pushes no entry (a legend toggle).
        project.legend.show_conflicts = false;
        assert!(undo(&mut project, &mut manager));
        assert!(!project.legend.show_conflicts);
    }
}

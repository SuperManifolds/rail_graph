//! The project fields that ops change, and partial snapshots of them.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::models::{GraphView, Legend, Line, LineFolder, Project, ProjectSettings, RailwayGraph};

bitflags::bitflags! {
    /// A set of project fields.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct FieldSet: u8 {
        const GRAPH = 0b0000_0001;
        const LINES = 0b0000_0010;
        const VIEWS = 0b0000_0100;
        const FOLDERS = 0b0000_1000;
        const SETTINGS = 0b0001_0000;
        const LEGEND = 0b0010_0000;
    }
}

/// One of the six project fields that windows hold as signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectField {
    Graph,
    Lines,
    Views,
    Folders,
    Settings,
    Legend,
}

impl ProjectField {
    pub const ALL: [Self; 6] = [
        Self::Graph,
        Self::Lines,
        Self::Views,
        Self::Folders,
        Self::Settings,
        Self::Legend,
    ];

    /// The wire name used in events.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Graph => "graph",
            Self::Lines => "lines",
            Self::Views => "views",
            Self::Folders => "folders",
            Self::Settings => "settings",
            Self::Legend => "legend",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    #[must_use]
    pub fn flag(self) -> FieldSet {
        match self {
            Self::Graph => FieldSet::GRAPH,
            Self::Lines => FieldSet::LINES,
            Self::Views => FieldSet::VIEWS,
            Self::Folders => FieldSet::FOLDERS,
            Self::Settings => FieldSet::SETTINGS,
            Self::Legend => FieldSet::LEGEND,
        }
    }
}

impl fmt::Display for ProjectField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FieldSet {
    /// The fields in this set, in [`ProjectField::ALL`] order.
    pub fn fields(self) -> impl Iterator<Item = ProjectField> {
        ProjectField::ALL
            .into_iter()
            .filter(move |field| self.contains(field.flag()))
    }
}

/// A snapshot of some project fields. `None` means the field is not captured.
#[derive(Debug, Clone, Default)]
pub struct ProjectData {
    pub graph: Option<RailwayGraph>,
    pub lines: Option<Vec<Line>>,
    pub views: Option<Vec<GraphView>>,
    pub folders: Option<Vec<LineFolder>>,
    pub settings: Option<ProjectSettings>,
    pub legend: Option<Legend>,
}

impl ProjectData {
    /// Clone the given fields out of `project`.
    #[must_use]
    pub fn capture(project: &Project, fields: FieldSet) -> Self {
        Self {
            graph: fields
                .contains(FieldSet::GRAPH)
                .then(|| project.graph.clone()),
            lines: fields
                .contains(FieldSet::LINES)
                .then(|| project.lines.clone()),
            views: fields
                .contains(FieldSet::VIEWS)
                .then(|| project.views.clone()),
            folders: fields
                .contains(FieldSet::FOLDERS)
                .then(|| project.folders.clone()),
            settings: fields
                .contains(FieldSet::SETTINGS)
                .then(|| project.settings.clone()),
            legend: fields
                .contains(FieldSet::LEGEND)
                .then(|| project.legend.clone()),
        }
    }

    /// Move the given fields out of `project`, leaving defaults behind.
    #[must_use]
    pub fn take(project: &mut Project, fields: FieldSet) -> Self {
        Self {
            graph: fields
                .contains(FieldSet::GRAPH)
                .then(|| std::mem::take(&mut project.graph)),
            lines: fields
                .contains(FieldSet::LINES)
                .then(|| std::mem::take(&mut project.lines)),
            views: fields
                .contains(FieldSet::VIEWS)
                .then(|| std::mem::take(&mut project.views)),
            folders: fields
                .contains(FieldSet::FOLDERS)
                .then(|| std::mem::take(&mut project.folders)),
            settings: fields
                .contains(FieldSet::SETTINGS)
                .then(|| std::mem::take(&mut project.settings)),
            legend: fields
                .contains(FieldSet::LEGEND)
                .then(|| std::mem::take(&mut project.legend)),
        }
    }

    /// The fields this snapshot holds.
    #[must_use]
    pub fn fields(&self) -> FieldSet {
        let mut set = FieldSet::empty();
        set.set(FieldSet::GRAPH, self.graph.is_some());
        set.set(FieldSet::LINES, self.lines.is_some());
        set.set(FieldSet::VIEWS, self.views.is_some());
        set.set(FieldSet::FOLDERS, self.folders.is_some());
        set.set(FieldSet::SETTINGS, self.settings.is_some());
        set.set(FieldSet::LEGEND, self.legend.is_some());
        set
    }

    /// Write the captured fields back into `project`, leaving the others alone.
    pub fn restore_into(self, project: &mut Project) {
        if let Some(graph) = self.graph {
            project.graph = graph;
        }
        if let Some(lines) = self.lines {
            project.lines = lines;
        }
        if let Some(views) = self.views {
            project.views = views;
        }
        if let Some(folders) = self.folders {
            project.folders = folders;
        }
        if let Some(settings) = self.settings {
            project.settings = settings;
        }
        if let Some(legend) = self.legend {
            project.legend = legend;
        }
    }

    /// Keep only the given fields.
    #[must_use]
    pub fn only(self, fields: FieldSet) -> Self {
        Self {
            graph: self.graph.filter(|_| fields.contains(FieldSet::GRAPH)),
            lines: self.lines.filter(|_| fields.contains(FieldSet::LINES)),
            views: self.views.filter(|_| fields.contains(FieldSet::VIEWS)),
            folders: self.folders.filter(|_| fields.contains(FieldSet::FOLDERS)),
            settings: self.settings.filter(|_| fields.contains(FieldSet::SETTINGS)),
            legend: self.legend.filter(|_| fields.contains(FieldSet::LEGEND)),
        }
    }

    /// Take from `other` every field this snapshot does not hold yet. Fields
    /// already held keep their older value.
    pub fn merge_missing(&mut self, other: Self) {
        if self.graph.is_none() {
            self.graph = other.graph;
        }
        if self.lines.is_none() {
            self.lines = other.lines;
        }
        if self.views.is_none() {
            self.views = other.views;
        }
        if self.folders.is_none() {
            self.folders = other.folders;
        }
        if self.settings.is_none() {
            self.settings = other.settings;
        }
        if self.legend.is_none() {
            self.legend = other.legend;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_names_round_trip() {
        for field in ProjectField::ALL {
            assert_eq!(ProjectField::from_name(field.name()), Some(field));
        }
        assert_eq!(ProjectField::from_name("metadata"), None);
    }

    #[test]
    fn capture_and_restore_touch_only_captured_fields() {
        let mut project = Project::empty();
        project.legend.show_conflicts = true;
        project.settings.default_node_distance_grid_squares = 3.0;
        let snapshot = ProjectData::capture(&project, FieldSet::SETTINGS);
        assert_eq!(snapshot.fields(), FieldSet::SETTINGS);

        project.settings.default_node_distance_grid_squares = 7.0;
        project.legend.show_conflicts = false;
        snapshot.restore_into(&mut project);

        assert!((project.settings.default_node_distance_grid_squares - 3.0).abs() < f64::EPSILON);
        assert!(!project.legend.show_conflicts);
    }

    #[test]
    fn take_moves_only_the_given_fields_out() {
        let mut project = Project::empty();
        project.settings.default_node_distance_grid_squares = 3.0;
        project.legend.show_conflicts = true;
        let taken = ProjectData::take(&mut project, FieldSet::SETTINGS);
        assert_eq!(taken.fields(), FieldSet::SETTINGS);
        let settings = taken.settings.expect("settings taken");
        assert!((settings.default_node_distance_grid_squares - 3.0).abs() < f64::EPSILON);
        assert!(project.legend.show_conflicts, "other fields stay");
    }

    #[test]
    fn only_drops_other_fields() {
        let project = Project::empty();
        let snapshot = ProjectData::capture(&project, FieldSet::all()).only(FieldSet::LINES | FieldSet::LEGEND);
        assert_eq!(snapshot.fields(), FieldSet::LINES | FieldSet::LEGEND);
    }

    #[test]
    fn merge_missing_keeps_older_values() {
        let mut project = Project::empty();
        project.settings.default_node_distance_grid_squares = 3.0;
        let mut older = ProjectData::capture(&project, FieldSet::SETTINGS);
        project.settings.default_node_distance_grid_squares = 5.0;
        let newer = ProjectData::capture(&project, FieldSet::SETTINGS | FieldSet::LEGEND);
        older.merge_missing(newer);
        assert_eq!(older.fields(), FieldSet::SETTINGS | FieldSet::LEGEND);
        let settings = older.settings.expect("settings captured");
        assert!((settings.default_node_distance_grid_squares - 3.0).abs() < f64::EPSILON);
    }
}

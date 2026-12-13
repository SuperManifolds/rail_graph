mod days_of_week;
mod folder;
mod junction;
mod keyboard_shortcuts;
mod line;
mod line_tree;
mod node;
mod project;
mod railway_graph;
mod station;
mod track;
mod undo;
mod user_settings;
mod view;

pub use days_of_week::DaysOfWeek;
pub use folder::LineFolder;
pub use junction::{Junction, RoutingRule};
pub use keyboard_shortcuts::{
    get_all_shortcut_definitions, is_new_window_shortcut, KeyboardShortcut, KeyboardShortcuts,
    RebindError, ShortcutCategory, ShortcutEntry, ShortcutMetadata, ShortcutScope,
};
pub use line::{AlternativePlatforms, EdgeSplit, ExternalBaseline, ExternalRunGroup, ExternalRunRef, Line, LineStyle, PathBlock, PathSegment, StopSegments, ScheduleMode, ManualDeparture, RouteSegment, StopPosition, generate_random_color};
pub use line_tree::{build_tree, find_folder_children, find_item_context, is_folder_ancestor, TreeItem};
pub use node::Node;
pub use project::{Project, ProjectMetadata, Legend, SpacingMode, ProjectSettings, TrackHandedness, LineSortMode, WindowLayout, WindowBounds, CURRENT_PROJECT_VERSION, DEFAULT_JUNCTION_CLEARANCE_S, DEFAULT_MINIMUM_HEADWAY_S, DEFAULT_MINIMUM_PATH_WAIT_S};
pub use railway_graph::{RailwayGraph, Stations, Tracks, Routes, Junctions};
pub use station::{StationNode, Platform, LabelPosition};
pub use track::{BlockBoundary, BlockDirection, TrackSegment, Track, TrackDirection};
pub use undo::{Capture, UndoEntry, UndoManager, UNDO_COALESCE_MS, UNDO_DEPTH};
pub use user_settings::UserSettings;
pub use view::{main_line_ends, GraphView, ViewportState, MAIN_LINE_VIEW_NAME};

#[derive(Clone, Copy, PartialEq)]
pub enum RouteDirection {
    Forward,
    Return,
}

#[derive(Clone, Copy, PartialEq)]
pub enum StationPosition {
    Start,
    End,
}


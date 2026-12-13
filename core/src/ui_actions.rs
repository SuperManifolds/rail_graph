//! View and app actions: everything a user does in a window that changes no
//! project data (inventory V, I, S, C, PM, P and A rows; see
//! `docs/agent-api/actions.md`). The backend forwards them to a window, which
//! runs them as if the user had clicked. Data changes are always ops.
//!
//! Windows also report their UI state to the backend, and the backend keeps
//! an activity log of what agents did; both types live here so the backend
//! and the windows agree on them.

use serde::{Deserialize, Serialize};

use crate::models::KeyboardShortcut;
use crate::ops::ObjectId;

/// Event that carries a [`UiActionEnvelope`] from the backend to a window.
pub const UI_ACTION_EVENT: &str = "agent-ui-action";
/// Event that carries a new [`ActivityEntry`] to every window.
pub const ACTIVITY_EVENT: &str = "agent-activity";
/// Event that carries the agent API's status to every window when the server
/// starts, stops or fails to start.
pub const AGENT_API_STATUS_EVENT: &str = "agent-api-status";
/// Entries the activity log keeps, oldest dropped first.
pub const ACTIVITY_LOG_LIMIT: usize = 200;
/// How long objects an agent touched stay highlighted.
pub const AGENT_HIGHLIGHT_MS: u64 = 3_000;
/// Windows report UI state at most this often.
pub const UI_STATE_DEBOUNCE_MS: u64 = 100;
/// The graph's time axis spans two days.
pub const MAX_VISUALIZATION_TIME_S: i64 = 2 * SECONDS_PER_DAY;
/// Where Report issue opens.
pub const ISSUE_TRACKER_URL: &str =
    "https://github.com/SuperManifolds/rail_graph/issues/new/choose";

const SECONDS_PER_DAY: i64 = 24 * 60 * 60;
/// Tab id of the infrastructure tab in window layouts.
pub const INFRASTRUCTURE_TAB_ID: &str = "infrastructure";
/// Accepted zoom and scale factors of one action.
const MIN_FACTOR: f64 = 0.01;
const MAX_FACTOR: f64 = 100.0;
/// Accepted panel widths, in pixels.
const MIN_PANEL_WIDTH: f64 = 0.0;
const MAX_PANEL_WIDTH: f64 = 2_000.0;

/// A tab of a main window: the infrastructure view or a graph view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TabRef {
    Infrastructure,
    /// A graph view, `view:<uuid>`.
    View {
        view: ObjectId,
    },
}

impl TabRef {
    /// The tab for a window-layout tab id (`infrastructure` or a view uuid).
    #[must_use]
    pub fn from_tab_id(tab_id: &str) -> Option<Self> {
        if tab_id == INFRASTRUCTURE_TAB_ID {
            return Some(Self::Infrastructure);
        }
        let view = uuid::Uuid::parse_str(tab_id).ok()?;
        Some(Self::View {
            view: ObjectId::View(view),
        })
    }

    /// The window-layout tab id, or `None` when `view` is not a view id.
    #[must_use]
    pub fn tab_id(&self) -> Option<String> {
        match self {
            Self::Infrastructure => Some(INFRASTRUCTURE_TAB_ID.to_string()),
            Self::View {
                view: ObjectId::View(id),
            } => Some(id.to_string()),
            Self::View { .. } => None,
        }
    }
}

/// The infrastructure view's editing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EditMode {
    #[default]
    None,
    AddingTrack,
    AddingJunction,
    CreatingView,
}

/// Where the Add Station window places the next station.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StationPlacement {
    /// A canvas position, snapped to the grid.
    Position { x: f64, y: f64 },
    /// On a section (`edge:<index>@<generation>`), splitting it.
    Section { edge: ObjectId },
}

/// A tab of the line editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LineEditorTab {
    #[default]
    General,
    Stops,
    Schedule,
}

impl LineEditorTab {
    /// The tab id the line editor uses.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Stops => "stops",
            Self::Schedule => "schedule",
        }
    }
}

/// One view or app action, tagged by name, for example
/// `{"action": "SwitchTab", "tab": {"kind": "infrastructure"}}`. Update
/// checks and crash reporting have no action: only the owner changes them,
/// in Settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action")]
pub enum UiAction {
    /// V1, V2: show a tab, adding it to the window when missing.
    SwitchTab { tab: TabRef },
    /// V3: add a tab for an existing view or the infrastructure.
    AddTab { tab: TabRef },
    /// V4: close a tab; the view itself is kept.
    CloseTab { tab: TabRef },
    /// V5: the window's tabs in this order; tabs not listed keep their order
    /// after the listed ones.
    ReorderTabs { tabs: Vec<TabRef> },
    /// V7, I6, I9: the infrastructure editing mode.
    SetEditMode { mode: EditMode },
    /// V8: add a node to the view being created.
    AddViewWaypoint { node: ObjectId },
    /// V9: remove the waypoint at `index` (0-based).
    RemoveViewWaypoint { index: usize },
    /// V12: move the active view by screen pixels.
    Pan { dx: f64, dy: f64 },
    /// V13: zoom the active view around its centre (above 1 zooms in).
    Zoom { factor: f64 },
    /// V14: stretch the graph's time axis around its centre (above 1 widens).
    SetTimeScale { factor: f64 },
    /// V15: the active view's default zoom and position: the infrastructure
    /// view fits the whole network, the graph view goes to zoom 1.
    ResetView,
    /// V16: show one day (English name, for example "monday"), or the whole
    /// week with `null`.
    SetDayFilter { day: Option<String> },
    /// V17: the time marker in graph views, seconds after midnight of the
    /// first day (0 to 172800).
    SetVisualizationTime { time_s: i64 },
    /// V18: width of the station label column in graph views, in pixels.
    SetStationLabelWidth { width: f64 },
    /// V19: sidebar width in pixels.
    SetSidebarWidth { width: f64 },
    /// V20.
    ToggleSidebar,
    /// V21: draw lines on the infrastructure.
    SetShowLines { show: bool },
    /// V22.
    SetHideUnscheduled { hide: bool },
    /// V23: gap between lines drawn on the infrastructure, in pixels.
    SetLineGapWidth { width: f64 },
    /// I1.
    OpenAddStation,
    /// I2: where the open Add Station window places the station.
    SetStationPlacement { at: StationPlacement },
    /// I3.
    ClearStationPlacement,
    /// I11: the station or junction editor.
    OpenNodeEditor { node: ObjectId },
    /// I12.
    OpenTrackEditor { edge: ObjectId },
    /// I21: the multi-selection; an empty list clears it.
    SelectNodes { nodes: Vec<ObjectId> },
    /// S2, S3.
    OpenLineEditor {
        line: ObjectId,
        #[serde(default)]
        tab: LineEditorTab,
    },
    /// C1.
    OpenConflictList,
    /// C2: zoom the graph view to a conflict, with the `time`, `node1`,
    /// `node2` and `position` that `get_conflicts` returns.
    GoToConflict {
        time: String,
        node1: ObjectId,
        node2: ObjectId,
        position: f64,
    },
    /// C3: show the next page of the conflict list.
    LoadMoreConflicts,
    /// PM1.
    OpenProjectManager,
    /// P1.
    OpenSettings,
    /// P7.
    OpenDisplayOptions,
    /// A1.
    NewWindow,
    /// A2, A3: move a tab to another main window by label, or into a new
    /// window with `null`.
    MoveTabToWindow { tab: TabRef, window: Option<String> },
    /// A5.
    CheckForUpdates,
    /// A7.
    ReportIssue,
    /// P11: rebind a shortcut; the new-window key (Cmd/Ctrl+Shift+N) and a
    /// key another shortcut in the same view uses are refused.
    SetShortcut {
        id: String,
        shortcut: KeyboardShortcut,
    },
    /// P12.
    ClearShortcut { id: String },
    /// P13.
    ResetShortcut { id: String },
    /// P14.
    ResetAllShortcuts,
    /// Agent only: centre the active view on a node or section, as Follow
    /// agent does.
    CenterOn { object: ObjectId },
}

/// Which part of a window runs an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionScope {
    /// The window itself, on any tab.
    Window,
    /// The infrastructure tab.
    Infrastructure,
    /// A graph view tab.
    Graph,
    /// Whichever tab is active.
    ActiveView,
}

impl UiAction {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "SwitchTab",
        "AddTab",
        "CloseTab",
        "ReorderTabs",
        "SetEditMode",
        "AddViewWaypoint",
        "RemoveViewWaypoint",
        "Pan",
        "Zoom",
        "SetTimeScale",
        "ResetView",
        "SetDayFilter",
        "SetVisualizationTime",
        "SetStationLabelWidth",
        "SetSidebarWidth",
        "ToggleSidebar",
        "SetShowLines",
        "SetHideUnscheduled",
        "SetLineGapWidth",
        "OpenAddStation",
        "SetStationPlacement",
        "ClearStationPlacement",
        "OpenNodeEditor",
        "OpenTrackEditor",
        "SelectNodes",
        "OpenLineEditor",
        "OpenConflictList",
        "GoToConflict",
        "LoadMoreConflicts",
        "OpenProjectManager",
        "OpenSettings",
        "OpenDisplayOptions",
        "NewWindow",
        "MoveTabToWindow",
        "CheckForUpdates",
        "ReportIssue",
        "SetShortcut",
        "ClearShortcut",
        "ResetShortcut",
        "ResetAllShortcuts",
        "CenterOn",
    ];

    /// The variant name, as in the `action` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::SwitchTab { .. } => "SwitchTab",
            Self::AddTab { .. } => "AddTab",
            Self::CloseTab { .. } => "CloseTab",
            Self::ReorderTabs { .. } => "ReorderTabs",
            Self::SetEditMode { .. } => "SetEditMode",
            Self::AddViewWaypoint { .. } => "AddViewWaypoint",
            Self::RemoveViewWaypoint { .. } => "RemoveViewWaypoint",
            Self::Pan { .. } => "Pan",
            Self::Zoom { .. } => "Zoom",
            Self::SetTimeScale { .. } => "SetTimeScale",
            Self::ResetView => "ResetView",
            Self::SetDayFilter { .. } => "SetDayFilter",
            Self::SetVisualizationTime { .. } => "SetVisualizationTime",
            Self::SetStationLabelWidth { .. } => "SetStationLabelWidth",
            Self::SetSidebarWidth { .. } => "SetSidebarWidth",
            Self::ToggleSidebar => "ToggleSidebar",
            Self::SetShowLines { .. } => "SetShowLines",
            Self::SetHideUnscheduled { .. } => "SetHideUnscheduled",
            Self::SetLineGapWidth { .. } => "SetLineGapWidth",
            Self::OpenAddStation => "OpenAddStation",
            Self::SetStationPlacement { .. } => "SetStationPlacement",
            Self::ClearStationPlacement => "ClearStationPlacement",
            Self::OpenNodeEditor { .. } => "OpenNodeEditor",
            Self::OpenTrackEditor { .. } => "OpenTrackEditor",
            Self::SelectNodes { .. } => "SelectNodes",
            Self::OpenLineEditor { .. } => "OpenLineEditor",
            Self::OpenConflictList => "OpenConflictList",
            Self::GoToConflict { .. } => "GoToConflict",
            Self::LoadMoreConflicts => "LoadMoreConflicts",
            Self::OpenProjectManager => "OpenProjectManager",
            Self::OpenSettings => "OpenSettings",
            Self::OpenDisplayOptions => "OpenDisplayOptions",
            Self::NewWindow => "NewWindow",
            Self::MoveTabToWindow { .. } => "MoveTabToWindow",
            Self::CheckForUpdates => "CheckForUpdates",
            Self::ReportIssue => "ReportIssue",
            Self::SetShortcut { .. } => "SetShortcut",
            Self::ClearShortcut { .. } => "ClearShortcut",
            Self::ResetShortcut { .. } => "ResetShortcut",
            Self::ResetAllShortcuts => "ResetAllShortcuts",
            Self::CenterOn { .. } => "CenterOn",
        }
    }

    /// The tab the action needs. A window on another tab switches first.
    #[must_use]
    pub fn scope(&self) -> ActionScope {
        match self {
            Self::SetEditMode { .. }
            | Self::AddViewWaypoint { .. }
            | Self::RemoveViewWaypoint { .. }
            | Self::SetShowLines { .. }
            | Self::SetHideUnscheduled { .. }
            | Self::SetLineGapWidth { .. }
            | Self::OpenAddStation
            | Self::SetStationPlacement { .. }
            | Self::ClearStationPlacement
            | Self::OpenNodeEditor { .. }
            | Self::OpenTrackEditor { .. }
            | Self::SelectNodes { .. } => ActionScope::Infrastructure,
            Self::SetTimeScale { .. }
            | Self::SetVisualizationTime { .. }
            | Self::SetStationLabelWidth { .. }
            | Self::OpenConflictList
            | Self::GoToConflict { .. }
            | Self::LoadMoreConflicts
            | Self::OpenDisplayOptions => ActionScope::Graph,
            Self::Pan { .. }
            | Self::Zoom { .. }
            | Self::ResetView
            | Self::SetSidebarWidth { .. }
            | Self::OpenLineEditor { .. }
            | Self::OpenSettings
            | Self::CenterOn { .. } => ActionScope::ActiveView,
            Self::SwitchTab { .. }
            | Self::AddTab { .. }
            | Self::CloseTab { .. }
            | Self::ReorderTabs { .. }
            | Self::SetDayFilter { .. }
            | Self::ToggleSidebar
            | Self::OpenProjectManager
            | Self::NewWindow
            | Self::MoveTabToWindow { .. }
            | Self::CheckForUpdates
            | Self::ReportIssue
            | Self::SetShortcut { .. }
            | Self::ClearShortcut { .. }
            | Self::ResetShortcut { .. }
            | Self::ResetAllShortcuts => ActionScope::Window,
        }
    }

    /// Whether the action runs in the sidebar, which a window shows first.
    #[must_use]
    pub fn needs_sidebar(&self) -> bool {
        matches!(
            self,
            Self::OpenLineEditor { .. }
                | Self::OpenSettings
                | Self::OpenConflictList
                | Self::LoadMoreConflicts
                | Self::OpenDisplayOptions
                | Self::SetSidebarWidth { .. }
        )
    }

    /// Check the action's arguments before it is sent to a window.
    ///
    /// # Errors
    /// A message naming the bad argument.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::SwitchTab { tab }
            | Self::AddTab { tab }
            | Self::CloseTab { tab }
            | Self::MoveTabToWindow { tab, .. } => check_tab(tab),
            Self::ReorderTabs { tabs } => tabs.iter().try_for_each(check_tab),
            Self::AddViewWaypoint { node } | Self::OpenNodeEditor { node } => check_node(node),
            Self::SelectNodes { nodes } => nodes.iter().try_for_each(check_node),
            Self::OpenTrackEditor { edge } => check_edge(edge),
            Self::SetStationPlacement { at } => check_placement(at),
            Self::OpenLineEditor { line, .. } => match line {
                ObjectId::Line(_) => Ok(()),
                other => Err(format!("{other} is not a line id (line:<uuid>)")),
            },
            Self::GoToConflict {
                time,
                node1,
                node2,
                position,
            } => check_conflict(time, node1, node2, *position),
            Self::CenterOn { object } => match object {
                ObjectId::Node(..) | ObjectId::Edge(..) => Ok(()),
                other => Err(format!("{other} is not a node or section id")),
            },
            Self::Pan { dx, dy } => check_finite("dx", *dx).and(check_finite("dy", *dy)),
            Self::Zoom { factor } | Self::SetTimeScale { factor } => check_factor(*factor),
            Self::SetDayFilter { day: Some(day) } => parse_day(day).map(|_| ()),
            Self::SetVisualizationTime { time_s } => check_visualization_time(*time_s),
            Self::SetStationLabelWidth { width }
            | Self::SetSidebarWidth { width }
            | Self::SetLineGapWidth { width } => check_width(*width),
            _ => Ok(()),
        }
    }
}

fn check_tab(tab: &TabRef) -> Result<(), String> {
    match tab {
        TabRef::Infrastructure
        | TabRef::View {
            view: ObjectId::View(_),
        } => Ok(()),
        TabRef::View { view } => Err(format!("{view} is not a view id (view:<uuid>)")),
    }
}

fn check_node(node: &ObjectId) -> Result<(), String> {
    match node {
        ObjectId::Node(..) => Ok(()),
        other => Err(format!(
            "{other} is not a node id (node:<index>@<generation>)"
        )),
    }
}

fn check_edge(edge: &ObjectId) -> Result<(), String> {
    match edge {
        ObjectId::Edge(..) => Ok(()),
        other => Err(format!(
            "{other} is not a section id (edge:<index>@<generation>)"
        )),
    }
}

fn check_placement(at: &StationPlacement) -> Result<(), String> {
    match at {
        StationPlacement::Position { x, y } => check_finite("x", *x).and(check_finite("y", *y)),
        StationPlacement::Section { edge } => check_edge(edge),
    }
}

fn check_conflict(
    time: &str,
    node1: &ObjectId,
    node2: &ObjectId,
    position: f64,
) -> Result<(), String> {
    check_node(node1)?;
    check_node(node2)?;
    if !(0.0..=1.0).contains(&position) {
        return Err(format!("position must be 0 to 1, got {position}"));
    }
    parse_conflict_time(time).map(|_| ())
}

fn check_finite(name: &str, value: f64) -> Result<(), String> {
    if value.is_finite() {
        return Ok(());
    }
    Err(format!("{name} must be a finite number"))
}

fn check_factor(factor: f64) -> Result<(), String> {
    if factor.is_finite() && (MIN_FACTOR..=MAX_FACTOR).contains(&factor) {
        return Ok(());
    }
    Err(format!(
        "factor must be {MIN_FACTOR} to {MAX_FACTOR}, got {factor}"
    ))
}

fn check_width(width: f64) -> Result<(), String> {
    if width.is_finite() && (MIN_PANEL_WIDTH..=MAX_PANEL_WIDTH).contains(&width) {
        return Ok(());
    }
    Err(format!(
        "width must be {MIN_PANEL_WIDTH} to {MAX_PANEL_WIDTH} px, got {width}"
    ))
}

fn check_visualization_time(time_s: i64) -> Result<(), String> {
    if (0..=MAX_VISUALIZATION_TIME_S).contains(&time_s) {
        return Ok(());
    }
    Err(format!(
        "time_s must be 0 to {MAX_VISUALIZATION_TIME_S}, got {time_s}"
    ))
}

/// A day of the week from its English name, for example "monday" or "Mon".
///
/// # Errors
/// When `day` names no day.
pub fn parse_day(day: &str) -> Result<chrono::Weekday, String> {
    day.parse::<chrono::Weekday>()
        .map_err(|_| format!("unknown day '{day}'"))
}

/// The lowercase English name of `day`, as day filters write it.
#[must_use]
pub fn day_filter_name(day: chrono::Weekday) -> String {
    let index = day.num_days_from_monday() as usize;
    crate::models::DaysOfWeek::day_name(index)
        .unwrap_or_default()
        .to_lowercase()
}

/// The weekday and time of day of a conflict time as `get_conflicts` writes
/// it ("Mon 08:15:30"). A time without a weekday ("08:15:30") has `None`.
///
/// # Errors
/// When `time` has neither form.
pub fn parse_conflict_time(
    time: &str,
) -> Result<(Option<chrono::Weekday>, chrono::NaiveTime), String> {
    let invalid = || format!("invalid time '{time}', expected \"Mon 08:15:30\" or \"08:15:30\"");
    let (day, clock) = match time.trim().split_once(' ') {
        Some((day, clock)) => (Some(parse_day(day).map_err(|_| invalid())?), clock),
        None => (None, time.trim()),
    };
    let clock = chrono::NaiveTime::parse_from_str(clock, "%H:%M:%S").map_err(|_| invalid())?;
    Ok((day, clock))
}

/// A [`UiAction`] addressed to one window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiActionEnvelope {
    /// The window label.
    pub window: String,
    pub action: UiAction,
    /// Numbers the action; the window answers with it once it has run the
    /// action or failed to.
    pub seq: u64,
}

/// A window's viewport: zoom and pan of its active canvas.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ViewportReport {
    pub zoom: f64,
    /// Time axis stretch of graph views.
    pub time_scale: Option<f64>,
    pub pan_x: f64,
    pub pan_y: f64,
}

/// What a window shows, as it reports it to the backend.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UiState {
    pub focused: bool,
    pub active_tab: Option<TabRef>,
    pub tabs: Vec<TabRef>,
    pub sidebar_visible: bool,
    pub viewport: Option<ViewportReport>,
    pub edit_mode: EditMode,
    /// Selected nodes in the infrastructure view.
    pub selection: Vec<ObjectId>,
    /// Lines, nodes and sections with an open editor.
    pub open_editors: Vec<ObjectId>,
    /// The day filter's English day name, or `None` for the whole week.
    pub day_filter: Option<String>,
    /// The graph views' time marker, seconds after midnight of the first day.
    pub visualization_time_s: Option<i64>,
    /// Whether the window pans to what the agent works on.
    pub follow_agent: bool,
}

/// What an activity log entry records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// A committed change.
    Commit,
    /// A change to saved project files that leaves the open project alone.
    ProjectFile,
    /// A view or app action sent to a window.
    UiAction,
    /// A status message from the agent.
    Status,
}

/// One entry of the agent activity log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityEntry {
    /// Increases by one per entry.
    pub seq: u64,
    /// Unix time in milliseconds.
    pub at_ms: u64,
    /// `agent:<client>`.
    pub source: String,
    pub kind: ActivityKind,
    pub message: String,
    /// Ids the change touched, for highlights.
    pub touched: Vec<String>,
    /// The object the agent works on, for Follow agent.
    pub focus: Option<String>,
}

impl ActivityEntry {
    /// The object Follow agent pans to: the focus, or the first touched node
    /// or section.
    #[must_use]
    pub fn follow_target(&self) -> Option<ObjectId> {
        let parse = |text: &String| text.parse::<ObjectId>().ok();
        self.focus.as_ref().and_then(parse).or_else(|| {
            self.touched
                .iter()
                .filter_map(parse)
                .find(|id| matches!(id, ObjectId::Node(..) | ObjectId::Edge(..)))
        })
    }
}

/// Append `entry` to `log`, dropping the oldest entries beyond
/// [`ACTIVITY_LOG_LIMIT`].
pub fn push_activity(log: &mut Vec<ActivityEntry>, entry: ActivityEntry) {
    log.push(entry);
    let excess = log.len().saturating_sub(ACTIVITY_LOG_LIMIT);
    log.drain(..excess);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32) -> ObjectId {
        ObjectId::Node(index, 1)
    }

    #[test]
    fn actions_serialize_with_an_action_tag() {
        let action = UiAction::OpenLineEditor {
            line: ObjectId::Line(uuid::Uuid::nil()),
            tab: LineEditorTab::Schedule,
        };
        let json = serde_json::to_value(&action).expect("serialize");
        assert_eq!(json["action"], "OpenLineEditor");
        assert_eq!(json["tab"], "schedule");
        let back: UiAction = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, action);
        let switch: UiAction =
            serde_json::from_str(r#"{"action": "SwitchTab", "tab": {"kind": "infrastructure"}}"#)
                .expect("switch");
        assert_eq!(switch.name(), "SwitchTab");
        let default_tab: UiAction = serde_json::from_str(&format!(
            r#"{{"action": "OpenLineEditor", "line": "line:{}"}}"#,
            uuid::Uuid::nil()
        ))
        .expect("default tab");
        assert!(matches!(
            default_tab,
            UiAction::OpenLineEditor {
                tab: LineEditorTab::General,
                ..
            }
        ));
    }

    #[test]
    fn update_checks_and_crash_reporting_are_owner_only() {
        for name in ["SetCheckForUpdates", "SetCrashReporting"] {
            let json = serde_json::json!({"action": name, "enabled": false});
            assert!(
                serde_json::from_value::<UiAction>(json).is_err(),
                "{name} is no action"
            );
            assert!(!UiAction::VARIANTS.contains(&name));
        }
    }

    #[test]
    fn variant_names_match_the_serde_tag() {
        let samples = [
            UiAction::ResetView,
            UiAction::Zoom { factor: 1.1 },
            UiAction::SelectNodes { nodes: vec![] },
        ];
        for action in samples {
            let json = serde_json::to_value(&action).expect("serialize");
            assert_eq!(json["action"], action.name());
            assert!(UiAction::VARIANTS.contains(&action.name()));
        }
        let mut sorted = UiAction::VARIANTS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), UiAction::VARIANTS.len(), "no duplicate names");
    }

    #[test]
    fn validate_rejects_wrong_ids_and_out_of_range_values() {
        let line = ObjectId::Line(uuid::Uuid::nil());
        assert!(UiAction::OpenNodeEditor { node: line }.validate().is_err());
        assert!(UiAction::OpenNodeEditor { node: node(3) }
            .validate()
            .is_ok());
        assert!(UiAction::OpenTrackEditor { edge: node(3) }
            .validate()
            .is_err());
        assert!(UiAction::OpenLineEditor {
            line: node(1),
            tab: LineEditorTab::General
        }
        .validate()
        .is_err());
        assert!(UiAction::Zoom { factor: 0.0 }.validate().is_err());
        assert!(UiAction::Zoom { factor: f64::NAN }.validate().is_err());
        assert!(UiAction::Pan {
            dx: f64::INFINITY,
            dy: 0.0
        }
        .validate()
        .is_err());
        assert!(UiAction::SetDayFilter {
            day: Some("someday".into())
        }
        .validate()
        .is_err());
        assert!(UiAction::SetDayFilter {
            day: Some("friday".into())
        }
        .validate()
        .is_ok());
        assert!(UiAction::SetDayFilter { day: None }.validate().is_ok());
        assert!(UiAction::SetVisualizationTime { time_s: -1 }
            .validate()
            .is_err());
        assert!(UiAction::SetVisualizationTime { time_s: 8 * 3600 }
            .validate()
            .is_ok());
        assert!(UiAction::SetSidebarWidth { width: -5.0 }
            .validate()
            .is_err());
        assert!(UiAction::SwitchTab {
            tab: TabRef::View { view: line }
        }
        .validate()
        .is_err());
        let conflict = |time: &str, position| UiAction::GoToConflict {
            time: time.to_string(),
            node1: node(1),
            node2: node(2),
            position,
        };
        assert!(conflict("Mon 08:15:30", 0.5).validate().is_ok());
        assert!(conflict("08:15:30", 0.0).validate().is_ok());
        assert!(conflict("8 o'clock", 0.5).validate().is_err());
        assert!(conflict("Mon 08:15:30", 1.5).validate().is_err());
    }

    #[test]
    fn day_filter_names_round_trip() {
        assert_eq!(day_filter_name(chrono::Weekday::Wed), "wednesday");
        assert_eq!(parse_day(&day_filter_name(chrono::Weekday::Sun)), Ok(chrono::Weekday::Sun));
    }

    #[test]
    fn tab_ids_round_trip() {
        let view = uuid::Uuid::new_v4();
        let tab = TabRef::from_tab_id(&view.to_string()).expect("view tab");
        assert_eq!(tab.tab_id(), Some(view.to_string()));
        assert_eq!(
            TabRef::from_tab_id("infrastructure"),
            Some(TabRef::Infrastructure)
        );
        assert_eq!(TabRef::from_tab_id("not-a-tab"), None);
    }

    #[test]
    fn scopes_send_infrastructure_actions_to_the_infrastructure_tab() {
        assert_eq!(
            UiAction::OpenAddStation.scope(),
            ActionScope::Infrastructure
        );
        assert_eq!(UiAction::OpenConflictList.scope(), ActionScope::Graph);
        assert_eq!(UiAction::ResetView.scope(), ActionScope::ActiveView);
        assert_eq!(UiAction::NewWindow.scope(), ActionScope::Window);
        assert!(UiAction::OpenSettings.needs_sidebar());
        assert!(!UiAction::Zoom { factor: 2.0 }.needs_sidebar());
    }

    #[test]
    fn follow_target_prefers_the_focus_then_graph_objects() {
        let entry = |focus: Option<&str>, touched: &[&str]| ActivityEntry {
            seq: 1,
            at_ms: 0,
            source: "agent:test".into(),
            kind: ActivityKind::Commit,
            message: String::new(),
            touched: touched.iter().map(ToString::to_string).collect(),
            focus: focus.map(str::to_string),
        };
        let line = format!("line:{}", uuid::Uuid::nil());
        assert_eq!(
            entry(Some("edge:4@1"), &["node:1@1"]).follow_target(),
            Some(ObjectId::Edge(4, 1))
        );
        assert_eq!(
            entry(None, &[&line, "node:7@2"]).follow_target(),
            Some(ObjectId::Node(7, 2))
        );
        assert_eq!(entry(None, &[&line]).follow_target(), None);
    }

    #[test]
    fn the_activity_log_keeps_the_newest_entries() {
        let mut log = Vec::new();
        for seq in 0..(ACTIVITY_LOG_LIMIT as u64 + 5) {
            push_activity(
                &mut log,
                ActivityEntry {
                    seq,
                    at_ms: 0,
                    source: "agent:test".into(),
                    kind: ActivityKind::Status,
                    message: String::new(),
                    touched: Vec::new(),
                    focus: None,
                },
            );
        }
        assert_eq!(log.len(), ACTIVITY_LOG_LIMIT);
        assert_eq!(log.first().map(|e| e.seq), Some(5));
    }
}

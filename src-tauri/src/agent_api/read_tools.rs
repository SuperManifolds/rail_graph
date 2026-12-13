//! Read-only MCP tools over the canonical project.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{NaiveTime, Weekday};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use petgraph::visit::{EdgeRef, IntoEdgeReferences};
use railgraph_core::models::Node;
use railgraph_core::ops::ObjectId;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{schemars, tool, tool_handler, tool_router, ErrorData, ServerHandler};
use serde::{Deserialize, Serialize};

use super::dto::{
    self, BlockDto, ConflictDto, ConflictGroupDto, ConflictPage, CrossingDto, FolderDto,
    AtRev, HistoryEntryDto, Ids, JourneyDto, LegendDto, LineDto, LineSummaryDto, NodeDto, Page,
    ProjectSummary, SectionDto, SettingsDto, StationSectionDto, UndoHistoryDto, ViewDto,
};
use railgraph_core::import::nimby_sidecar::station_sections;
use railgraph_core::conflict::{Conflict, ConflictGroup, ConflictGroups, DEFAULT_MAX_CONFLICTS};
use crate::conflicts::{self, ConflictInput};
use super::presence::Presence;
use crate::file_access::SharedRoots;
use crate::project_state::{ProjectState, ReadView};
use railgraph_core::ops::same_session_revs;
use railgraph_core::ui_actions::day_filter_name;

/// Largest page any list tool returns.
pub const MAX_PAGE_LIMIT: usize = 500;
/// Page size when the caller gives no `limit`.
const DEFAULT_PAGE_LIMIT: usize = 100;
/// Accepted formats of `from`/`to` times of day.
const TIME_FORMATS: [&str; 2] = ["%H:%M:%S", "%H:%M"];
/// Largest `cap` of `get_conflicts`: the most conflicts (or groups) its
/// list holds. Totals count every conflict whatever the cap.
pub const MAX_CONFLICT_CAP: usize = 200_000;
/// `get_conflicts` runs kept for later pages and repeat calls.
const CONFLICT_RUNS_KEPT: usize = 4;
/// The day `get_conflicts` covers when the call names none.
const DEFAULT_CONFLICT_DAY: Weekday = Weekday::Mon;
/// The `day` of `get_conflicts` that covers the whole week.
const WHOLE_WEEK: &str = "week";
/// What a `get_conflicts` result says when the call named no day.
const DEFAULT_DAY_NOTE: &str =
    "Monday only, the default: pass day: \"week\" for the whole week, or another day by name.";

/// Name the server reports to MCP clients.
const SERVER_NAME: &str = "railgraph";
const SERVER_INSTRUCTIONS: &str = "Rail Graph project in the running app, shared live with its owner. \
Read tools return JSON. Graph ids look like node:12@3 and edge:57@1; the @n part is a generation that \
changes when the object at that index changes, so re-read ids after edits. Lines, views and folders use \
line:<uuid>, view:<uuid> and folder:<uuid>. Ids and revs belong to one app session: after the app restarts, \
read them again. list_nodes, list_sections, list_station_sections, get_journeys, get_conflicts, \
get_station_crossings and export_nimby_timetable page with limit (at most 500) and cursor and return \
next_cursor; a cursor is refused once project data changes (display options and folder collapse do not \
count), so start again without one, and it only continues the tool and filters (every parameter but limit) \
that returned it. list_lines, list_views, list_folders, list_projects and list_trash return everything at once. \
Every read of project data returns rev, the rev it read. Write tools (edit_line, edit_schedule, \
edit_infrastructure, edit_layout, edit_folders, edit_views, edit_settings, edit_legend, import, apply_ops) \
and undo and redo require expected_rev, the rev of the read the write is based on: a call without it is \
refused, and at another rev nothing changes. Write tools apply ops atomically as one step on the undo stack \
the owner shares; an error result means nothing changed. manage_projects opens, creates, copies and deletes \
project files; New, Load and SaveAs ask the owner first and wait up to 2 minutes for the answer. Deleted \
projects stay in the trash for 30 days (list_trash, restore_from_trash), and a file an export replaces is \
kept in the trash as well. File paths must sit in a folder the owner listed in Settings. undo and redo step \
through the shared history (read get_undo_history for the rev). get_ui_state shows what a window displays, \
ui_action does view and app actions there (tabs, zoom, editors, selection) and waits up to 2 s for the \
window to confirm, and agent_status tells the owner what you are doing; the owner sees each step in an \
activity log. \
solve_timetable proposes a periodic timetable as ops for apply_ops and applies nothing. \
export_nimby_timetable returns the timetable keyed by NIMBY ids for writing back into NIMBY Rails.";

/// The MCP server: read tools here, write tools in `write_tools` and
/// project-file tools in `project_tools`, over a shared [`ProjectState`].
#[derive(Clone)]
pub struct AgentServer {
    pub(super) state: Arc<ProjectState>,
    /// The folders the owner lets the agent read and write files in.
    pub(super) roots: SharedRoots,
    /// Window UI states and the activity log.
    pub(super) presence: Arc<Presence>,
    pub(super) tool_router: ToolRouter<Self>,
    /// Recent `get_conflicts` runs.
    conflict_runs: Arc<ConflictRuns>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Station,
    Junction,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ListNodesParams {
    /// Case-insensitive part of the node name.
    pub name: Option<String>,
    /// Only stations or only junctions.
    pub kind: Option<NodeKind>,
    /// Only passing loops (true) or only other nodes (false).
    pub passing_loop: Option<bool>,
    /// Page size, at most 500. Default 100.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ListSectionsParams {
    /// Page size, at most 500. Default 100.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetLineParams {
    /// Line id (line:<uuid>), or the line's exact name or code.
    pub line: String,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct JourneysParams {
    /// Line ids (line:<uuid>). Default: every visible line.
    pub line_ids: Option<Vec<String>>,
    /// Day of the week, for example "monday". Default: the whole week.
    pub day: Option<String>,
    /// Earliest departure time of day, "HH:MM" or "HH:MM:SS".
    pub from: Option<String>,
    /// Latest departure time of day, "HH:MM" or "HH:MM:SS".
    pub to: Option<String>,
    /// Page size, at most 500. Default 100.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ConflictsParams {
    /// Day of the week, for example "monday", or "week" for the whole week.
    /// Default: Monday.
    pub day: Option<String>,
    /// Most conflicts to list, 1 to 200000; with `group`, most groups to
    /// list. Default 9999. Totals count every match whatever the cap.
    pub cap: Option<usize>,
    /// One row per type, section or node, line pair and directions, with
    /// `count`, `first_time` and `period`. Paging and `cap` apply to groups.
    pub group: Option<bool>,
    /// Line ids (line:<uuid>) to check against each other. Default: every visible line.
    pub line_ids: Option<Vec<String>>,
    /// Section ids (edge:<index>@<generation>). Only conflicts on these sections
    /// or at their end nodes.
    pub edge_ids: Option<Vec<String>>,
    /// Conflict types: `head_on`, `overtaking`, `block_violation`, `platform_violation`,
    /// `invalid_meet`, `platform_too_short`, `headway`, `junction`, `path_blocked`.
    pub types: Option<Vec<String>>,
    /// Earliest time of day, "HH:MM" or "HH:MM:SS".
    pub from: Option<String>,
    /// Latest time of day, "HH:MM" or "HH:MM:SS".
    pub to: Option<String>,
    /// Page size, at most 500. Default 100.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct CrossingsParams {
    /// Day of the week, for example "monday". Default: the whole week.
    pub day: Option<String>,
    /// Line ids (line:<uuid>). Default: every visible line.
    pub line_ids: Option<Vec<String>>,
    /// Earliest time of day, "HH:MM" or "HH:MM:SS".
    pub from: Option<String>,
    /// Latest time of day, "HH:MM" or "HH:MM:SS".
    pub to: Option<String>,
    /// Page size, at most 500. Default 100.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

/// A tool error the agent can read (protocol errors reach it opaquely).
pub(super) fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

pub(super) fn json_result<T: Serialize>(value: &T) -> Result<CallToolResult, ErrorData> {
    let value = serde_json::to_value(value)
        .map_err(|e| ErrorData::internal_error(format!("serialize result: {e}"), None))?;
    Ok(CallToolResult::structured(value))
}

pub(super) fn respond<T: Serialize>(result: Result<T, String>) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(value) => json_result(&value),
        Err(message) => Ok(tool_error(message)),
    }
}

fn parse_day(day: Option<&str>) -> Result<Option<Weekday>, String> {
    day.map(|d| d.parse::<Weekday>().map_err(|_| format!("unknown day '{d}'")))
        .transpose()
}

/// The day a `get_conflicts` call covers (`None` for the whole week) and
/// its name as the result reports it.
fn conflict_day(day: Option<&str>) -> Result<(Option<Weekday>, String), String> {
    let Some(day) = day else {
        return Ok((Some(DEFAULT_CONFLICT_DAY), day_filter_name(DEFAULT_CONFLICT_DAY)));
    };
    if day.eq_ignore_ascii_case(WHOLE_WEEK) {
        return Ok((None, WHOLE_WEEK.to_string()));
    }
    let weekday = railgraph_core::ui_actions::parse_day(day)?;
    Ok((Some(weekday), day_filter_name(weekday)))
}

fn parse_time(time: Option<&str>) -> Result<Option<NaiveTime>, String> {
    let Some(time) = time else { return Ok(None) };
    TIME_FORMATS
        .iter()
        .find_map(|format| NaiveTime::parse_from_str(time, format).ok())
        .map(Some)
        .ok_or_else(|| format!("invalid time '{time}', expected HH:MM or HH:MM:SS"))
}

/// A time-of-day window. `from` after `to` wraps past midnight.
struct TimeWindow {
    from: Option<NaiveTime>,
    to: Option<NaiveTime>,
}

impl TimeWindow {
    fn parse(from: Option<&str>, to: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            from: parse_time(from)?,
            to: parse_time(to)?,
        })
    }

    fn contains(&self, time: NaiveTime) -> bool {
        match (self.from, self.to) {
            (Some(from), Some(to)) if from > to => time >= from || time <= to,
            (from, to) => from.is_none_or(|f| time >= f) && to.is_none_or(|t| time <= t),
        }
    }
}

/// Separator of a cursor's parts.
const CURSOR_SEPARATOR: char = ':';

/// The tool and filters a page cursor belongs to: a cursor only continues
/// the list it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PageScope {
    tool: &'static str,
    filters: u64,
}

impl PageScope {
    /// The list `tool` returns for `filters` (every parameter but `limit`
    /// and `cursor`).
    pub(super) fn new(tool: &'static str, filters: &impl Hash) -> Self {
        let mut hasher = DefaultHasher::new();
        filters.hash(&mut hasher);
        Self {
            tool,
            filters: hasher.finish(),
        }
    }
}

/// A cursor's parts: `<tool>:<filters hash>:<rev>:<offset>`.
struct CursorParts<'a> {
    tool: &'a str,
    filters: &'a str,
    rev: u64,
    offset: usize,
}

impl<'a> CursorParts<'a> {
    fn parse(cursor: &'a str) -> Option<Self> {
        let mut parts = cursor.rsplitn(4, CURSOR_SEPARATOR);
        let offset = parts.next()?.parse().ok()?;
        let rev = parts.next()?.parse().ok()?;
        let filters = parts.next()?;
        let tool = parts.next()?;
        Some(Self {
            tool,
            filters,
            rev,
            offset,
        })
    }
}

/// Offset and size of one page, the data rev (`ReadView::data_rev`) of the
/// list the cursor pages, and the tool and filters it belongs to.
pub(super) struct PageRequest {
    offset: usize,
    limit: usize,
    cursor_rev: Option<u64>,
    scope: PageScope,
}

impl PageRequest {
    pub(super) fn parse(
        scope: PageScope,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Result<Self, String> {
        Self::parse_with_default(scope, limit, cursor, DEFAULT_PAGE_LIMIT)
    }

    /// Like [`Self::parse`], with `default_limit` when `limit` is not given.
    /// A cursor from another tool or made with other filters is refused.
    pub(super) fn parse_with_default(
        scope: PageScope,
        limit: Option<usize>,
        cursor: Option<&str>,
        default_limit: usize,
    ) -> Result<Self, String> {
        let limit = limit.unwrap_or(default_limit);
        if limit == 0 || limit > MAX_PAGE_LIMIT {
            return Err(format!("limit must be 1 to {MAX_PAGE_LIMIT}, got {limit}"));
        }
        let Some(cursor) = cursor else {
            return Ok(Self {
                offset: 0,
                limit,
                cursor_rev: None,
                scope,
            });
        };
        let parts = CursorParts::parse(cursor).ok_or_else(|| {
            format!("invalid cursor '{cursor}': pass next_cursor from the previous page unchanged")
        })?;
        if parts.tool != scope.tool {
            return Err(format!(
                "the cursor belongs to {}, not {}: pass it to the tool that returned it, or start again without a cursor",
                parts.tool, scope.tool
            ));
        }
        if parts.filters != format!("{:016x}", scope.filters) {
            return Err(format!(
                "the cursor was made with other filters: call {} with the same parameters (limit aside) as the page that returned it, or start again without a cursor",
                scope.tool
            ));
        }
        Ok(Self {
            offset: parts.offset,
            limit,
            cursor_rev: Some(parts.rev),
            scope,
        })
    }

    /// Whether this is the first page (no cursor given).
    pub(super) fn is_first(&self) -> bool {
        self.cursor_rev.is_none()
    }

    /// Refuse a cursor made at another data rev than `data_rev`, where the
    /// list may have shifted. Commits that change no project data (display
    /// options, folder collapse) keep cursors valid.
    pub(super) fn check_rev(&self, data_rev: u64) -> Result<(), String> {
        match self.cursor_rev {
            Some(then) if !same_session_revs(then, data_rev) => Err(format!(
                "the cursor is from another app session (the project is at data rev {data_rev}): start again without a cursor"
            )),
            Some(then) if then != data_rev => Err(format!(
                "the project data changed since this list was read (data rev {then}, now {data_rev}): start again without a cursor"
            )),
            _ => Ok(()),
        }
    }

    /// The cursor of the page starting at `offset` of this tool's list,
    /// read at `data_rev`.
    pub(super) fn cursor(&self, data_rev: u64, offset: usize) -> String {
        let PageScope { tool, filters } = self.scope;
        let separator = CURSOR_SEPARATOR;
        format!("{tool}{separator}{filters:016x}{separator}{data_rev}{separator}{offset}")
    }

    /// The page's index range within `len` items and the cursor for the
    /// next page of the list read at `data_rev`. A cursor whose offset is
    /// past the list's last item is refused.
    pub(super) fn bounds(
        &self,
        len: usize,
        data_rev: u64,
    ) -> Result<(std::ops::Range<usize>, Option<String>), String> {
        if !self.is_first() && self.offset >= len {
            return Err(format!(
                "the cursor's offset {} is past the end of the list ({len} items): start again without a cursor",
                self.offset
            ));
        }
        let start = self.offset.min(len);
        let end = start.saturating_add(self.limit).min(len);
        let next = (end < len).then(|| self.cursor(data_rev, end));
        Ok((start..end, next))
    }

    /// The page's slice of `items` and the cursor for the next page.
    fn slice<'a, T>(&self, items: &'a [T], data_rev: u64) -> Result<(&'a [T], Option<String>), String> {
        let (range, next) = self.bounds(items.len(), data_rev)?;
        Ok((&items[range], next))
    }

    /// The page of `items` read at `view`'s revs, with their total.
    fn page<T>(&self, mut items: Vec<T>, view: &ReadView) -> Result<Page<T>, String> {
        let total = items.len();
        let (range, next_cursor) = self.bounds(total, view.data_rev)?;
        Ok(Page {
            total,
            items: items.drain(range).collect(),
            next_cursor,
            rev: view.rev,
        })
    }
}

fn parse_line_ids(view: &ReadView, line_ids: Option<&[String]>) -> Result<HashSet<uuid::Uuid>, String> {
    let Some(line_ids) = line_ids else {
        return Ok(view
            .project
            .lines
            .iter()
            .filter(|line| line.visible)
            .map(|line| line.id)
            .collect());
    };
    line_ids
        .iter()
        .map(|text| match text.parse::<ObjectId>() {
            Ok(ObjectId::Line(id)) if view.project.lines.iter().any(|l| l.id == id) => Ok(id),
            Ok(ObjectId::Line(_)) => Err(format!("{text} not found")),
            _ => Err(format!("'{text}' is not a line id (line:<uuid>)")),
        })
        .collect()
}

fn parse_edge_ids(view: &ReadView, edge_ids: Option<&[String]>) -> Result<Option<Vec<usize>>, String> {
    let Some(edge_ids) = edge_ids else { return Ok(None) };
    edge_ids
        .iter()
        .map(|text| {
            let id: ObjectId = text.parse().map_err(|e| format!("{e}"))?;
            view.generations
                .resolve_edge(&view.project.graph, &id)
                .map(EdgeIndex::index)
                .map_err(|e| e.to_string())
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn conflict_types(types: Option<&[String]>) -> Result<Option<HashSet<String>>, String> {
    const KNOWN: [&str; 9] = dto::CONFLICT_TYPE_NAMES;
    let Some(types) = types else { return Ok(None) };
    if let Some(unknown) = types.iter().find(|t| !KNOWN.contains(&t.as_str())) {
        return Err(format!("unknown conflict type '{unknown}'; use one of {KNOWN:?}"));
    }
    Ok(Some(types.iter().cloned().collect()))
}

fn conflict_cap(cap: Option<usize>) -> Result<usize, String> {
    let cap = cap.unwrap_or(DEFAULT_MAX_CONFLICTS);
    if cap == 0 || cap > MAX_CONFLICT_CAP {
        return Err(format!("cap must be 1 to {MAX_CONFLICT_CAP}, got {cap}"));
    }
    Ok(cap)
}

/// The parsed filters and paging of a `get_conflicts` call.
struct ConflictQuery {
    window: TimeWindow,
    page: PageRequest,
    types: Option<HashSet<String>>,
    cap: usize,
    /// The day covered; `None` for the whole week.
    day: Option<Weekday>,
    /// The covered day's name, or "week".
    day_name: String,
    /// Set when the call named no day.
    day_note: Option<&'static str>,
}

impl ConflictQuery {
    /// `get_conflicts` pages one list per set of filters.
    fn scope(params: &ConflictsParams) -> PageScope {
        let filters = (
            &params.day,
            params.cap,
            params.group,
            &params.line_ids,
            &params.edge_ids,
            &params.types,
            &params.from,
            &params.to,
        );
        PageScope::new("get_conflicts", &filters)
    }

    fn parse(params: &ConflictsParams) -> Result<Self, String> {
        let (day, day_name) = conflict_day(params.day.as_deref())?;
        Ok(Self {
            day,
            day_name,
            day_note: params.day.is_none().then_some(DEFAULT_DAY_NOTE),
            window: TimeWindow::parse(params.from.as_deref(), params.to.as_deref())?,
            page: PageRequest::parse(
                Self::scope(params),
                params.limit,
                params.cursor.as_deref(),
            )?,
            types: conflict_types(params.types.as_deref())?,
            cap: conflict_cap(params.cap)?,
        })
    }
}

/// What a detection run reads under the project lock.
struct DetectionInput {
    input: ConflictInput,
    line_ids: HashSet<uuid::Uuid>,
    edges: Option<Vec<usize>>,
    generations: railgraph_core::ops::IdGenerations,
    /// The revs of the project the run read.
    rev: u64,
    data_rev: u64,
}

/// A capped conflict detection run and what is needed to name its objects.
struct Detection {
    report: conflicts::ConflictReport,
    generations: railgraph_core::ops::IdGenerations,
    graph: railgraph_core::models::RailwayGraph,
    rev: u64,
    data_rev: u64,
}

/// The conflicts a `get_conflicts` call asks for: in its time window, of its
/// types, on its sections or at their end nodes.
struct ConflictFilter<'a> {
    query: &'a ConflictQuery,
    station_nodes: &'a [NodeIndex],
    edges: Option<HashSet<usize>>,
    edge_nodes: HashSet<NodeIndex>,
}

impl<'a> ConflictFilter<'a> {
    fn new(
        query: &'a ConflictQuery,
        graph: &railgraph_core::models::RailwayGraph,
        edges: Option<&[usize]>,
        station_nodes: &'a [NodeIndex],
    ) -> Self {
        let edge_nodes = edges
            .iter()
            .copied()
            .flatten()
            .filter_map(|&e| graph.graph.edge_endpoints(EdgeIndex::new(e)))
            .flat_map(|(a, b)| [a, b])
            .collect();
        Self {
            query,
            station_nodes,
            edges: edges.map(|e| e.iter().copied().collect()),
            edge_nodes,
        }
    }

    fn on_edges(&self, conflict: &Conflict) -> bool {
        let Some(edges) = &self.edges else { return true };
        if let Some(edge) = conflict.edge_index {
            return edges.contains(&edge);
        }
        self.station_nodes
            .get(conflict.station1_idx)
            .is_some_and(|n| self.edge_nodes.contains(n))
    }

    fn matches(&self, conflict: &Conflict) -> bool {
        self.query.window.contains(conflict.time.time())
            && self
                .query
                .types
                .as_ref()
                .is_none_or(|t| t.contains(dto::conflict_type_name(conflict.conflict_type)))
            && self.on_edges(conflict)
    }
}

/// Every matching conflict of a run, counted (and grouped when asked)
/// without keeping it; the list keeps the first `cap`.
struct ConflictTally {
    total: usize,
    counts_by_type: BTreeMap<&'static str, usize>,
    /// The first `cap` matching conflicts in detection order; empty when
    /// grouping.
    listed: Vec<Conflict>,
    groups: Option<ConflictGroups>,
    cap: usize,
}

impl ConflictTally {
    fn new(cap: usize, grouped: bool) -> Self {
        Self {
            total: 0,
            counts_by_type: BTreeMap::new(),
            listed: Vec::new(),
            groups: grouped.then(ConflictGroups::default),
            cap,
        }
    }

    fn add(&mut self, conflict: Conflict) {
        self.total += 1;
        *self
            .counts_by_type
            .entry(dto::conflict_type_name(conflict.conflict_type))
            .or_insert(0) += 1;
        if let Some(groups) = &mut self.groups {
            groups.add(&conflict);
        } else if self.listed.len() < self.cap {
            self.listed.push(conflict);
        }
    }
}

/// A whole-period `get_conflicts` run, ready to page, and what is needed to
/// name its objects.
struct ConflictRun {
    /// Every matching conflict.
    total: usize,
    counts_by_type: BTreeMap<&'static str, usize>,
    /// Flat runs: the first `cap` matching conflicts, sorted by time.
    listed: Vec<Conflict>,
    /// Grouped runs: every group, ordered by its first conflict.
    groups: Vec<ConflictGroup>,
    station_nodes: Vec<NodeIndex>,
    generations: railgraph_core::ops::IdGenerations,
    graph: railgraph_core::models::RailwayGraph,
}

/// What a run answers: the data rev it read, the call's filters (period
/// and cap included) and whether it groups.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunKey {
    data_rev: u64,
    scope: PageScope,
    grouped: bool,
}

/// The last `CONFLICT_RUNS_KEPT` `get_conflicts` runs, so pages and repeat
/// calls skip detection until project data changes (which moves the data
/// rev and so misses every kept run). Shared by every request.
#[derive(Default)]
pub struct ConflictRuns {
    /// Oldest first.
    entries: Mutex<VecDeque<(RunKey, Arc<ConflictRun>)>>,
    /// How many runs detection has made.
    #[cfg(test)]
    detections: std::sync::atomic::AtomicUsize,
}

impl ConflictRuns {
    fn lock(&self) -> MutexGuard<'_, VecDeque<(RunKey, Arc<ConflictRun>)>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The run kept for `key`, which becomes the newest.
    fn get(&self, key: &RunKey) -> Option<Arc<ConflictRun>> {
        let mut entries = self.lock();
        let position = entries.iter().position(|(kept, _)| kept == key)?;
        let entry = entries.remove(position)?;
        let run = Arc::clone(&entry.1);
        entries.push_back(entry);
        Some(run)
    }

    /// Keep `run` for `key`, dropping the oldest run when full.
    fn insert(&self, key: RunKey, run: Arc<ConflictRun>) {
        let mut entries = self.lock();
        entries.retain(|(kept, _)| *kept != key);
        if entries.len() == CONFLICT_RUNS_KEPT {
            entries.pop_front();
        }
        entries.push_back((key, run));
    }
}

fn time_order(a: &Conflict, b: &Conflict) -> std::cmp::Ordering {
    (a.time, &a.journey1_id, &a.journey2_id).cmp(&(b.time, &b.journey1_id, &b.journey2_id))
}

pub(super) async fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, ErrorData> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| ErrorData::internal_error(format!("task failed: {e}"), None))
}

impl AgentServer {
    pub fn new(state: Arc<ProjectState>, roots: SharedRoots, presence: Arc<Presence>) -> Self {
        Self {
            state,
            roots,
            presence,
            tool_router: Self::tool_router()
                + Self::write_tool_router()
                + Self::project_tool_router()
                + Self::ui_tool_router()
                + Self::solver_tool_router()
                + Self::export_tool_router(),
            conflict_runs: Arc::default(),
        }
    }

    /// Share `runs` with the other servers of the same app, so each request
    /// reuses earlier `get_conflicts` runs.
    #[must_use]
    pub fn with_conflict_runs(mut self, runs: Arc<ConflictRuns>) -> Self {
        self.conflict_runs = runs;
        self
    }

    fn summary(view: &ReadView) -> ProjectSummary {
        let graph = &view.project.graph.graph;
        let stations = graph.node_weights().filter(|n| n.is_station()).count();
        ProjectSummary {
            id: view.project.metadata.id.clone(),
            name: view.project.metadata.name.clone(),
            rev: view.rev,
            nodes: graph.node_count(),
            stations,
            junctions: graph.node_count() - stations,
            sections: graph.edge_count(),
            lines: view.project.lines.len(),
            views: view.project.views.len(),
            folders: view.project.folders.len(),
            can_undo: view.undo.can_undo(),
            can_redo: view.undo.can_redo(),
        }
    }

    fn nodes(view: &ReadView, params: &ListNodesParams) -> Vec<NodeDto> {
        let ids = Ids {
            generations: view.generations,
            graph: &view.project.graph,
        };
        let name = params.name.as_deref().map(str::to_lowercase);
        let graph = &view.project.graph.graph;
        graph
            .node_indices()
            .filter_map(|index| Some((index, graph.node_weight(index)?)))
            .filter(|(_, node)| match params.kind {
                Some(NodeKind::Station) => node.is_station(),
                Some(NodeKind::Junction) => node.is_junction(),
                None => true,
            })
            .filter(|(_, node)| {
                params.passing_loop.is_none_or(|wanted| {
                    node.as_station().is_some_and(|s| s.passing_loop) == wanted
                })
            })
            .filter(|(_, node)| {
                name.as_deref()
                    .is_none_or(|part| node.display_name().to_lowercase().contains(part))
            })
            .map(|(index, node): (NodeIndex, &Node)| NodeDto::new(&ids, index, node))
            .collect()
    }

    fn sections(view: &ReadView) -> Vec<SectionDto> {
        let ids = Ids {
            generations: view.generations,
            graph: &view.project.graph,
        };
        view.project
            .graph
            .graph
            .edge_references()
            .map(|edge| SectionDto {
                id: ids.edge(edge.id().index()),
                from: ids.node(edge.source()),
                to: ids.node(edge.target()),
                from_name: ids.node_name(edge.source()),
                to_name: ids.node_name(edge.target()),
                tracks: edge
                    .weight()
                    .tracks
                    .iter()
                    .map(|t| dto::track_direction(t.direction))
                    .collect(),
                distance: edge.weight().distance,
                default_platform_from: edge.weight().default_platform_source,
                default_platform_to: edge.weight().default_platform_target,
                blocks: edge.weight().blocks.iter().map(BlockDto::new).collect(),
            })
            .collect()
    }

    fn station_sections(view: &ReadView) -> Vec<StationSectionDto> {
        let ids = Ids {
            generations: view.generations,
            graph: &view.project.graph,
        };
        station_sections(&view.project.graph)
            .iter()
            .map(|section| StationSectionDto::new(&ids, section.from, section.to, &section.edges))
            .collect()
    }

    fn line(view: &ReadView, key: &str) -> Result<LineDto, String> {
        let by_id = match key.parse::<ObjectId>() {
            Ok(ObjectId::Line(id)) => Some(id),
            _ => None,
        };
        let line = view
            .project
            .lines
            .iter()
            .find(|line| by_id.map_or(line.name == key || line.code == key, |id| line.id == id))
            .ok_or_else(|| format!("line '{key}' not found"))?;
        let ids = Ids {
            generations: view.generations,
            graph: &view.project.graph,
        };
        Ok(LineDto::new(&ids, line))
    }

    fn history(view: &ReadView) -> UndoHistoryDto {
        let entry = |e: &railgraph_core::models::UndoEntry| HistoryEntryDto {
            label: e.label.clone(),
            source: e.source.to_string(),
        };
        UndoHistoryDto {
            undo: view.undo.undo_entries().map(entry).collect(),
            redo: view.undo.redo_entries().map(entry).collect(),
        }
    }

    fn journeys_page(&self, params: &JourneysParams) -> Result<Page<JourneyDto>, String> {
        let day = parse_day(params.day.as_deref())?;
        let window = TimeWindow::parse(params.from.as_deref(), params.to.as_deref())?;
        let filters = (&params.line_ids, &params.day, &params.from, &params.to);
        let page = PageRequest::parse(
            PageScope::new("get_journeys", &filters),
            params.limit,
            params.cursor.as_deref(),
        )?;
        let (input, line_ids, generations, (rev, data_rev)) = self.state.read(|view| {
            page.check_rev(view.data_rev)?;
            let line_ids = parse_line_ids(view, params.line_ids.as_deref())?;
            Ok::<_, String>((
                ConflictInput::from_project(view.project),
                line_ids,
                view.generations.clone(),
                (view.rev, view.data_rev),
            ))
        })?;
        let lines: Vec<_> = input
            .lines
            .iter()
            .filter(|line| line_ids.contains(&line.id))
            .cloned()
            .collect();
        let mut journeys: Vec<_> = conflicts::journeys(&input.graph, &lines, day)
            .into_iter()
            .filter(|j| window.contains(j.departure_time.time()))
            .collect();
        journeys.sort_by(|a, b| {
            (a.departure_time, &a.train_number).cmp(&(b.departure_time, &b.train_number))
        });
        let ids = Ids {
            generations: &generations,
            graph: &input.graph,
        };
        let (items, next_cursor) = page.slice(&journeys, data_rev)?;
        Ok(Page {
            total: journeys.len(),
            items: items.iter().map(|j| JourneyDto::new(&ids, j)).collect(),
            next_cursor,
            rev,
        })
    }

    /// Read what a detection run needs under the lock, after checking the
    /// page's cursor.
    fn detection_input(
        &self,
        (line_ids, edge_ids): (Option<&[String]>, Option<&[String]>),
        page: &PageRequest,
    ) -> Result<DetectionInput, String> {
        self.state.read(|view| {
            page.check_rev(view.data_rev)?;
            Ok(DetectionInput {
                input: ConflictInput::from_project(view.project),
                line_ids: parse_line_ids(view, line_ids)?,
                edges: parse_edge_ids(view, edge_ids)?,
                generations: view.generations.clone(),
                rev: view.rev,
                data_rev: view.data_rev,
            })
        })
    }

    /// Detect conflicts and crossings for the given lines and day, up to
    /// `cap` conflicts.
    fn detect(
        &self,
        day: Option<&str>,
        ids: (Option<&[String]>, Option<&[String]>),
        cap: usize,
        page: &PageRequest,
    ) -> Result<Detection, String> {
        let day = parse_day(day)?;
        let read = self.detection_input(ids, page)?;
        let report = conflicts::detect(
            &read.input,
            &read.line_ids,
            day,
            read.edges.as_deref(),
            conflicts::JourneyOrder::Stable,
            cap,
        );
        Ok(Detection {
            report,
            generations: read.generations,
            graph: read.input.graph,
            rev: read.rev,
            data_rev: read.data_rev,
        })
    }

    /// The whole-period run of a `get_conflicts` call (grouped when
    /// `grouped`), kept from an earlier call at the same data rev or made
    /// now, and the revs read.
    fn conflict_run(
        &self,
        params: &ConflictsParams,
        query: &ConflictQuery,
        grouped: bool,
    ) -> Result<(Arc<ConflictRun>, u64, u64), String> {
        let (rev, data_rev) = self.state.read(|view| {
            query.page.check_rev(view.data_rev)?;
            Ok::<_, String>((view.rev, view.data_rev))
        })?;
        let key = |data_rev| RunKey {
            data_rev,
            scope: ConflictQuery::scope(params),
            grouped,
        };
        if let Some(run) = self.conflict_runs.get(&key(data_rev)) {
            return Ok((run, rev, data_rev));
        }
        let (run, rev, data_rev) = self.detect_run(params, query, grouped)?;
        let run = Arc::new(run);
        self.conflict_runs.insert(key(data_rev), Arc::clone(&run));
        Ok((run, rev, data_rev))
    }

    /// Detect every conflict of a `get_conflicts` call over its whole
    /// period and tally (and group when `grouped`) those it asks for.
    fn detect_run(
        &self,
        params: &ConflictsParams,
        query: &ConflictQuery,
        grouped: bool,
    ) -> Result<(ConflictRun, u64, u64), String> {
        let read = self.detection_input(
            (params.line_ids.as_deref(), params.edge_ids.as_deref()),
            &query.page,
        )?;
        #[cfg(test)]
        self.conflict_runs
            .detections
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let station_nodes = conflicts::station_nodes(&read.input.graph);
        let mut tally = ConflictTally::new(query.cap, grouped);
        {
            let filter =
                ConflictFilter::new(query, &read.input.graph, read.edges.as_deref(), &station_nodes);
            conflicts::detect_into(
                &read.input,
                &read.line_ids,
                query.day,
                read.edges.as_deref(),
                conflicts::JourneyOrder::Stable,
                |conflict| {
                    if filter.matches(&conflict) {
                        tally.add(conflict);
                    }
                },
            );
        }
        let mut listed = tally.listed;
        listed.sort_by(time_order);
        let run = ConflictRun {
            total: tally.total,
            counts_by_type: tally.counts_by_type,
            listed,
            groups: tally.groups.map(ConflictGroups::into_groups).unwrap_or_default(),
            station_nodes,
            generations: read.generations,
            graph: read.input.graph,
        };
        Ok((run, read.rev, read.data_rev))
    }

    /// Matching conflicts over the whole period: exact `total` and
    /// `counts_by_type`, and a time-sorted list of the first `cap`, paged.
    fn conflicts_page(&self, params: &ConflictsParams) -> Result<ConflictPage<ConflictDto>, String> {
        let query = ConflictQuery::parse(params)?;
        let (run, rev, data_rev) = self.conflict_run(params, &query, false)?;
        let ids = Ids {
            generations: &run.generations,
            graph: &run.graph,
        };
        let (items, next_cursor) = query.page.slice(&run.listed, data_rev)?;
        Ok(ConflictPage {
            total: run.total,
            truncated: run.listed.len() < run.total,
            counts_by_type: run.counts_by_type.clone(),
            conflicts: None,
            items: items
                .iter()
                .map(|c| ConflictDto::new(&ids, &run.station_nodes, c))
                .collect(),
            next_cursor,
            rev,
            listed: run.listed.len(),
            day: query.day_name,
            note: query.day_note,
        })
    }

    /// Matching conflicts over the whole period grouped by type, place,
    /// line pair and directions; `cap` limits the groups listed.
    fn conflict_groups_page(
        &self,
        params: &ConflictsParams,
    ) -> Result<ConflictPage<ConflictGroupDto>, String> {
        let query = ConflictQuery::parse(params)?;
        let (run, rev, data_rev) = self.conflict_run(params, &query, true)?;
        let mut counts_by_type = BTreeMap::new();
        for group in &run.groups {
            *counts_by_type
                .entry(dto::conflict_type_name(group.first.conflict_type))
                .or_insert(0) += 1;
        }
        let total = run.groups.len();
        let groups = &run.groups[..total.min(query.cap)];
        let ids = Ids {
            generations: &run.generations,
            graph: &run.graph,
        };
        let (items, next_cursor) = query.page.slice(groups, data_rev)?;
        Ok(ConflictPage {
            total,
            truncated: groups.len() < total,
            counts_by_type,
            conflicts: Some(run.total),
            items: items
                .iter()
                .map(|g| ConflictGroupDto::new(&ids, &run.station_nodes, g))
                .collect(),
            next_cursor,
            rev,
            listed: groups.len(),
            day: query.day_name,
            note: query.day_note,
        })
    }

    fn crossings_page(&self, params: &CrossingsParams) -> Result<Page<CrossingDto>, String> {
        let window = TimeWindow::parse(params.from.as_deref(), params.to.as_deref())?;
        let filters = (&params.day, &params.line_ids, &params.from, &params.to);
        let page = PageRequest::parse(
            PageScope::new("get_station_crossings", &filters),
            params.limit,
            params.cursor.as_deref(),
        )?;
        let Detection {
            report,
            generations,
            graph,
            rev,
            data_rev,
        } = self.detect(
            params.day.as_deref(),
            (params.line_ids.as_deref(), None),
            DEFAULT_MAX_CONFLICTS,
            &page,
        )?;
        let mut matching: Vec<_> = report
            .crossings
            .iter()
            .filter(|c| window.contains(c.time.time()))
            .collect();
        matching.sort_by(|a, b| {
            (a.time, &a.journey1_id, &a.journey2_id).cmp(&(b.time, &b.journey1_id, &b.journey2_id))
        });
        let ids = Ids {
            generations: &generations,
            graph: &graph,
        };
        let (items, next_cursor) = page.slice(&matching, data_rev)?;
        Ok(Page {
            total: matching.len(),
            items: items
                .iter()
                .map(|c| CrossingDto::new(&ids, &report.station_nodes, c))
                .collect(),
            next_cursor,
            rev,
        })
    }
}

#[tool_router]
impl AgentServer {
    #[tool(description = "Project name, id, current rev, and counts of nodes, stations, junctions, sections, lines, views and folders.")]
    async fn get_project_summary(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(Self::summary))
    }

    #[tool(description = "List stations and junctions with ids, platforms (names, plus platform_details with length_m and arrive_from), positions, NIMBY ids and, for junctions, grade_separated. Filter by name part, kind or passing_loop. Paged.")]
    async fn list_nodes(
        &self,
        Parameters(params): Parameters<ListNodesParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let filters = (&params.name, params.kind, params.passing_loop);
        let scope = PageScope::new("list_nodes", &filters);
        respond(PageRequest::parse(scope, params.limit, params.cursor.as_deref()).and_then(|page| {
            self.state.read(|view| {
                page.check_rev(view.data_rev)?;
                page.page(Self::nodes(view, &params), view)
            })
        }))
    }

    #[tool(description = "List track sections (graph edges) with ids, end nodes, track directions, distance, default platforms and block signals. A section can end at a junction or a passing loop; list_station_sections gives the station-to-station chains a NIMBY sidecar names. Paged.")]
    async fn list_sections(
        &self,
        Parameters(params): Parameters<ListSectionsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let scope = PageScope::new("list_sections", &());
        respond(PageRequest::parse(scope, params.limit, params.cursor.as_deref()).and_then(|page| {
            self.state.read(|view| {
                page.check_rev(view.data_rev)?;
                page.page(Self::sections(view), view)
            })
        }))
    }

    #[tool(description = "List lines with ids, names, codes, visibility, folder and schedule summary.")]
    async fn list_lines(&self) -> Result<CallToolResult, ErrorData> {
        let (lines, rev): (Vec<LineSummaryDto>, u64) = self.state.read(|view| {
            (view.project.lines.iter().map(LineSummaryDto::new).collect(), view.rev)
        });
        json_result(&serde_json::json!({ "lines": lines, "rev": rev }))
    }

    #[tool(description = "One line in full: schedule, routes (section ids, tracks, platforms, times), manual departures, NIMBY line id, train length, minimum turnaround and fleet in the save.")]
    async fn get_line(
        &self,
        Parameters(params): Parameters<GetLineParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(self.state.read(|view| {
            Self::line(view, &params.line).map(|data| AtRev {
                data,
                rev: view.rev,
            })
        }))
    }

    #[tool(description = "List graph views (time-distance diagrams) with ids, station range, sections and source line.")]
    async fn list_views(&self) -> Result<CallToolResult, ErrorData> {
        let (views, rev): (Vec<ViewDto>, u64) = self.state.read(|view| {
            let ids = Ids {
                generations: view.generations,
                graph: &view.project.graph,
            };
            (view.project.views.iter().map(|v| ViewDto::new(&ids, v)).collect(), view.rev)
        });
        json_result(&serde_json::json!({ "views": views, "rev": rev }))
    }

    #[tool(description = "List the station-to-station chains a NIMBY sidecar section names, the way the sidecar import matches them: each pair of stations (not passing loops, or with a NIMBY id) joined by sections through passing loops and junctions only, with the section ids in order from `from`, the summed distance and both stations' NIMBY ids. A pair whose route passes another stopping station is not listed. Paged.")]
    async fn list_station_sections(
        &self,
        Parameters(params): Parameters<ListSectionsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let scope = PageScope::new("list_station_sections", &());
        let page = match PageRequest::parse(scope, params.limit, params.cursor.as_deref()) {
            Ok(page) => page,
            Err(message) => return respond::<()>(Err(message)),
        };
        let state = Arc::clone(&self.state);
        respond(
            run_blocking(move || {
                state.read(|view| {
                    page.check_rev(view.data_rev)?;
                    page.page(Self::station_sections(view), view)
                })
            })
            .await?,
        )
    }

    #[tool(description = "List line folders with ids, parents and sort order.")]
    async fn list_folders(&self) -> Result<CallToolResult, ErrorData> {
        let (folders, rev): (Vec<FolderDto>, u64) = self.state.read(|view| {
            (view.project.folders.iter().map(FolderDto::new).collect(), view.rev)
        });
        json_result(&serde_json::json!({ "folders": folders, "rev": rev }))
    }

    #[tool(description = "Project settings: track handedness, line sort mode, node distance, conflict separation, margins, minimum headway, junction clearance, whether new nodes are laid out automatically and whether stops at platforms shorter than the train are reported.")]
    async fn get_settings(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(|view| AtRev {
            data: SettingsDto::new(&view.project.settings),
            rev: view.rev,
        }))
    }

    #[tool(description = "Graph display options (legend): conflict markers, line blocks, spacing mode.")]
    async fn get_legend(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(|view| AtRev {
            data: LegendDto::new(&view.project.legend),
            rev: view.rev,
        }))
    }

    #[tool(description = "The shared undo and redo history, newest first, with labels and sources.")]
    async fn get_undo_history(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(|view| AtRev {
            data: Self::history(view),
            rev: view.rev,
        }))
    }

    #[tool(description = "Train journeys (every run of every line) with stop times, sorted by departure. Paged.")]
    async fn get_journeys(
        &self,
        Parameters(params): Parameters<JourneysParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
        respond(run_blocking(move || server.journeys_page(&params)).await?)
    }

    #[tool(description = "Scheduling conflicts between lines, sorted by time. day picks the period: a day by name, or \"week\" for the whole week; without day the result covers Monday only and says so in day and note. total and counts_by_type count every matching conflict over the whole requested period; the paged list holds up to cap of them (listed), and truncated is true when it holds fewer than total. \
Types: head_on, overtaking, block_violation (single track; per block when the section has blocks), platform_violation, \
invalid_meet (a single-track meet at a station with no loop and under two platforms, on one platform, or on a platform shorter than a train), \
platform_too_short (a stop at a platform shorter than the train; reported only while the check_platform_length setting is on), headway (same-direction trains on one track closer than the minimum headway, \
or in one block), junction (crossing or merging movements through a flat junction within the junction clearance), \
path_blocked (a train waiting at a NIMBY path signal for the track segments of its block, up to the next path signal or block balise: line1 is the waiting train, line2 the train it waits for last, overlap_s the wait, from the minimum_path_wait setting up; headway and block_violation are not reported inside a path block). \
Each item names line1/line2 (line:<uuid>), direction1/direction2 (forward or return) and overlap_s, the seconds the two occupations overlap. \
cap defaults to 9999, at most 200000. group: true returns one row per type, section or node, line pair and directions \
with count, first_time and period (seconds between occurrences, null when irregular), plus conflicts (every matching conflict); overlap_s is the group's \
longest, total and counts_by_type count groups, and cap and paging apply to groups.")]
    async fn get_conflicts(
        &self,
        Parameters(params): Parameters<ConflictsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
        if params.group.unwrap_or(false) {
            return respond(run_blocking(move || server.conflict_groups_page(&params)).await?);
        }
        respond(run_blocking(move || server.conflicts_page(&params)).await?)
    }

    #[tool(description = "Trains crossing at stations (meets), sorted by time. Paged.")]
    async fn get_station_crossings(
        &self,
        Parameters(params): Parameters<CrossingsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
        respond(run_blocking(move || server.crossings_page(&params)).await?)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AgentServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(SERVER_INSTRUCTIONS)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::agent_api::presence::tests::FakeHost;
    use crate::project_state::tests::{rev, state_with_events};
    use railgraph_core::models::{
        Line, Project, RouteSegment, Stations, Track, TrackDirection, Tracks,
    };

    const PAGE: usize = 500;
    const CAP: usize = 100;

    fn test_presence() -> Arc<Presence> {
        FakeHost::with_windows(&[("main", true)]).presence()
    }
    const RUN_MINUTES: i64 = 5;
    const HEADWAY_MINUTES: i64 = 1;
    const LINE_COUNT: u8 = 4;
    const LINE_OFFSET_S: i64 = 15;

    /// Bergen - Arna - Voss on single track, `line_count` lines each running
    /// every minute each way from 05:00 to 23:00. Four lines give well over
    /// 10,000 conflicts on one day.
    pub fn crowded_single_track(line_count: u8) -> Project {
        let single = || {
            vec![Track {
                direction: TrackDirection::Bidirectional,
            }]
        };
        let mut project = Project::empty();
        let a = project.graph.add_or_get_station("Bergen".to_string());
        let b = project.graph.add_or_get_station("Arna".to_string());
        let c = project.graph.add_or_get_station("Voss".to_string());
        let ab = project.graph.add_track(a, b, single(), Some(8.0));
        let bc = project.graph.add_track(b, c, single(), Some(60.0));
        let mut line = Line::create_from_ids(&["L1".to_string()], 0).remove(0);
        let segment = |edge: petgraph::stable_graph::EdgeIndex| RouteSegment {
            edge_index: edge.index(),
            track_index: 0,
            origin_platform: 0,
            destination_platform: 0,
            duration: Some(chrono::Duration::minutes(RUN_MINUTES)),
            wait_time: chrono::Duration::seconds(30),
            external_stop_idx: None,
            alternative_platforms: railgraph_core::models::AlternativePlatforms::default(),
        };
        line.forward_route = vec![segment(ab), segment(bc)];
        line.frequency = chrono::Duration::minutes(HEADWAY_MINUTES);
        let day = line.first_departure.date();
        line.first_departure = day.and_hms_opt(5, 0, 0).expect("time");
        line.return_first_departure = day.and_hms_opt(5, 0, 0).expect("time");
        line.last_departure = day.and_hms_opt(23, 0, 0).expect("time");
        line.return_last_departure = day.and_hms_opt(23, 0, 0).expect("time");
        line.apply_route_sync_if_enabled();
        project.lines = (0..line_count)
            .map(|copy| {
                let mut copy_line = line.clone();
                copy_line.id = uuid::Uuid::new_v4();
                copy_line.name = format!("L{}", copy + 1);
                let offset = chrono::Duration::seconds(i64::from(copy) * LINE_OFFSET_S);
                copy_line.first_departure += offset;
                copy_line.return_first_departure += offset;
                copy_line
            })
            .collect();
        project
    }

    #[test]
    fn conflicts_page_through_a_truncated_list() {
        let (state, _events) = state_with_events(crowded_single_track(LINE_COUNT));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let mut params = ConflictsParams {
            day: Some("monday".to_string()),
            limit: Some(PAGE),
            ..ConflictsParams::default()
        };
        let first = server.conflicts_page(&params).expect("first page");
        assert!(first.truncated, "more than the cap must be reported as truncated");
        assert!(first.total > DEFAULT_MAX_CONFLICTS);
        assert_eq!(first.listed, DEFAULT_MAX_CONFLICTS);
        assert_eq!(first.counts_by_type.values().sum::<usize>(), first.total);
        assert_eq!(first.items.len(), PAGE);

        let mut seen = first.items.len();
        let mut pages = 1;
        let mut cursor = first.next_cursor;
        while let Some(next) = cursor {
            params.cursor = Some(next);
            let page = server.conflicts_page(&params).expect("page");
            assert_eq!(page.total, first.total, "total is stable across pages");
            seen += page.items.len();
            pages += 1;
            cursor = page.next_cursor;
        }
        assert_eq!(seen, first.listed);
        assert_eq!(pages, first.listed.div_ceil(PAGE));

        params.cursor = None;
        params.limit = Some(MAX_PAGE_LIMIT + 1);
        assert!(server.conflicts_page(&params).is_err());
        params.limit = Some(PAGE);
        params.cursor = Some("not-a-number".to_string());
        assert!(server.conflicts_page(&params).is_err());
    }

    #[test]
    fn conflict_filters_narrow_the_total() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let morning = ConflictsParams {
            day: Some("monday".to_string()),
            from: Some("05:00".to_string()),
            to: Some("05:30".to_string()),
            ..ConflictsParams::default()
        };
        let page = server.conflicts_page(&morning).expect("page");
        assert!(page.total > 0);
        assert!(page.total < DEFAULT_MAX_CONFLICTS);
        let unknown_type = ConflictsParams {
            types: Some(vec!["collision".to_string()]),
            ..ConflictsParams::default()
        };
        assert!(server.conflicts_page(&unknown_type).is_err());
    }

    #[test]
    fn the_cap_limits_the_list_and_marks_it_truncated() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let mut params = ConflictsParams {
            day: Some("monday".to_string()),
            cap: Some(CAP),
            limit: Some(PAGE),
            ..ConflictsParams::default()
        };
        let page = server.conflicts_page(&params).expect("page");
        assert!(page.truncated);
        assert_eq!((page.listed, page.items.len()), (CAP, CAP));
        assert!(page.total > CAP);
        assert!(page.conflicts.is_none());
        params.cap = Some(0);
        assert!(server.conflicts_page(&params).is_err());
        params.cap = Some(MAX_CONFLICT_CAP + 1);
        assert!(server.conflicts_page(&params).is_err());
    }

    #[test]
    fn conflict_groups_count_repeating_patterns() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let window = ConflictsParams {
            day: Some("monday".to_string()),
            from: Some("06:00".to_string()),
            to: Some("07:59:59".to_string()),
            cap: Some(MAX_CONFLICT_CAP),
            limit: Some(PAGE),
            ..ConflictsParams::default()
        };
        let flat = server.conflicts_page(&window).expect("flat");
        assert!(!flat.truncated);
        let grouped = server.conflict_groups_page(&window).expect("grouped");
        assert!(!grouped.truncated);
        assert_eq!(grouped.conflicts, Some(flat.total));
        assert_eq!(grouped.items.iter().map(|g| g.count).sum::<usize>(), flat.total);
        assert_eq!(grouped.counts_by_type.values().sum::<usize>(), grouped.total);
        assert!(grouped.total * 10 < flat.total, "{} groups of {}", grouped.total, flat.total);
        // A train every minute each way: some pattern repeats every 60 s.
        assert!(grouped.items.iter().any(|g| g.count > 1 && g.period == Some(60)));
        let line = server
            .state
            .read(|view| ObjectId::Line(view.project.lines[0].id).to_string());
        for group in &grouped.items {
            assert_eq!(group.conflict.line1, line);
            assert_eq!(group.conflict.line2, line);
            assert!(["forward", "return"].contains(&group.conflict.direction1));
            assert!(["forward", "return"].contains(&group.conflict.direction2));
            assert!(group.conflict.overlap_s >= 0);
            assert!(group.first_time.starts_with("Mon 0"));
        }

        let one = ConflictsParams {
            cap: Some(1),
            ..window
        };
        let capped = server.conflict_groups_page(&one).expect("capped");
        assert_eq!((capped.listed, capped.items.len()), (1, 1));
        assert_eq!(capped.total, grouped.total, "every group counts");
        assert_eq!(capped.conflicts, grouped.conflicts);
        assert!(capped.truncated);
    }

    /// Monday's conflicts of `project`'s visible lines, every one detected.
    fn every_monday_conflict(server: &AgentServer) -> usize {
        let (input, lines) = server.state.read(|view| {
            let lines = view.project.lines.iter().map(|line| line.id).collect();
            (ConflictInput::from_project(view.project), lines)
        });
        conflicts::detect(&input, &lines, Some(Weekday::Mon), None, conflicts::JourneyOrder::Stable, usize::MAX)
            .conflicts
            .len()
    }

    #[test]
    fn totals_and_groups_count_every_conflict_past_the_cap() {
        let (state, _events) = state_with_events(crowded_single_track(LINE_COUNT));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let every = every_monday_conflict(&server);
        assert!(every > MAX_CONFLICT_CAP / 10, "the fixture is large: {every}");
        let params = ConflictsParams {
            day: Some("monday".to_string()),
            cap: Some(CAP),
            limit: Some(PAGE),
            ..ConflictsParams::default()
        };
        let flat = server.conflicts_page(&params).expect("flat");
        assert_eq!(flat.total, every);
        assert_eq!(flat.counts_by_type.values().sum::<usize>(), every);
        assert_eq!(flat.listed, CAP);
        let grouped = server
            .conflict_groups_page(&ConflictsParams {
                group: Some(true),
                ..params
            })
            .expect("grouped");
        assert_eq!(grouped.conflicts, Some(every));
        assert!(grouped.total > CAP, "{} groups", grouped.total);
        assert_eq!(grouped.listed, CAP);
        assert_eq!(grouped.counts_by_type.values().sum::<usize>(), grouped.total);
    }

    #[test]
    fn pages_and_repeat_calls_reuse_a_run_until_project_data_changes() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let detections = || {
            server
                .conflict_runs
                .detections
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        let first = server.conflicts_page(&monday(CAP, None)).expect("first page");
        assert_eq!(detections(), 1);
        let cursor = first.next_cursor.clone().expect("more pages");
        server.conflicts_page(&monday(CAP, Some(&cursor))).expect("second page");
        let again = server.conflicts_page(&monday(CAP, None)).expect("repeat");
        assert_eq!((again.total, again.listed), (first.total, first.listed));
        assert_eq!(detections(), 1, "the second page and the repeat reuse the run");
        let grouped = ConflictsParams {
            group: Some(true),
            ..monday(CAP, None)
        };
        server.conflict_groups_page(&grouped).expect("grouped");
        assert_eq!(detections(), 2, "other filters run detection");

        let window = railgraph_core::ops::Source::Window("main".to_string());
        let hide_conflicts = railgraph_core::ops::Op::Legend(
            railgraph_core::ops::LegendOp::SetShowConflicts { show: false },
        );
        server.state.commit(&window, "Hide conflicts", &[hide_conflicts]).expect("legend");
        let after_display = server.conflicts_page(&monday(CAP, None)).expect("after legend");
        assert_eq!(detections(), 2, "a display change keeps the run");
        assert_eq!(after_display.rev, rev(1), "the page carries the current rev");

        let margin = railgraph_core::ops::Op::Settings(
            railgraph_core::ops::SettingsOp::SetStationMargin { seconds: 45 },
        );
        server.state.commit(&window, "Margin", &[margin]).expect("margin");
        server.conflicts_page(&monday(CAP, None)).expect("after a data edit");
        assert_eq!(detections(), 3, "a data edit runs detection again");

        for day in ["tuesday", "wednesday", "thursday", "friday"] {
            let other_day = ConflictsParams {
                day: Some(day.to_string()),
                ..monday(CAP, None)
            };
            server.conflicts_page(&other_day).expect("another day");
        }
        server.conflicts_page(&monday(CAP, None)).expect("evicted");
        assert_eq!(detections(), 8, "four newer runs pushed Monday out");
    }

    #[test]
    fn a_display_change_keeps_a_cursor_and_a_data_edit_refuses_it() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let first = server.conflicts_page(&monday(CAP, None)).expect("first page");
        let cursor = first.next_cursor.expect("more pages");
        let window = railgraph_core::ops::Source::Window("main".to_string());
        let hide_conflicts = railgraph_core::ops::Op::Legend(
            railgraph_core::ops::LegendOp::SetShowConflicts { show: false },
        );
        server
            .state
            .commit(&window, "Hide conflicts", &[hide_conflicts])
            .expect("legend");
        let next = server
            .conflicts_page(&monday(CAP, Some(&cursor)))
            .expect("a display change keeps the cursor");
        assert_eq!(next.rev, rev(1), "the page carries the new rev");
        assert_eq!(next.total, first.total);

        let margin = railgraph_core::ops::Op::Settings(
            railgraph_core::ops::SettingsOp::SetStationMargin { seconds: 45 },
        );
        server.state.commit(&window, "Margin", &[margin]).expect("margin");
        let refused = server
            .conflicts_page(&monday(CAP, Some(&cursor)))
            .expect_err("a data edit");
        assert!(refused.contains("changed since"), "{refused}");
    }

    #[test]
    fn journeys_page_and_filter_by_time() {
        let (state, _events) = state_with_events(crowded_single_track(LINE_COUNT));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let params = JourneysParams {
            day: Some("monday".to_string()),
            from: Some("06:00".to_string()),
            to: Some("06:09:59".to_string()),
            ..JourneysParams::default()
        };
        let page = server.journeys_page(&params).expect("journeys");
        // Ten departures each way per line in 06:00-06:09.
        assert_eq!(page.total, 20 * usize::from(LINE_COUNT));
        assert!(page.items.iter().all(|j| j.stops.len() == 3));
    }

    #[test]
    fn a_cursor_continues_only_its_list_at_its_rev() {
        let scope = || PageScope::new("list_sections", &());
        let first = PageRequest::parse(scope(), Some(2), None).expect("first page");
        let at = rev(3);
        assert_eq!(first.check_rev(at), Ok(()), "the first page takes any rev");
        let cursor = first.cursor(at, 2);
        let next = PageRequest::parse(scope(), Some(2), Some(&cursor)).expect("next page");
        assert_eq!(next.check_rev(at), Ok(()));
        let changed = next.check_rev(at + 1).expect_err("another rev");
        assert!(changed.contains("changed since"), "{changed}");
        let restarted = next
            .check_rev(at + railgraph_core::ops::REV_EPOCH_STRIDE)
            .expect_err("another session");
        assert!(restarted.contains("another app session"), "{restarted}");
        let other_tool =
            PageRequest::parse(PageScope::new("list_nodes", &()), Some(2), Some(&cursor))
                .err()
                .expect("another tool");
        assert!(other_tool.contains("belongs to list_sections"), "{other_tool}");
        assert!(PageRequest::parse(scope(), Some(2), Some("3:2")).is_err(), "the old cursor shape");
    }

    /// Monday's conflicts, `limit` to a page, from `cursor`.
    fn monday(limit: usize, cursor: Option<&str>) -> ConflictsParams {
        ConflictsParams {
            day: Some("monday".to_string()),
            limit: Some(limit),
            cursor: cursor.map(str::to_string),
            ..ConflictsParams::default()
        }
    }

    #[test]
    fn conflict_cursors_are_bound_to_their_filters_rev_and_list() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let first = server.conflicts_page(&monday(CAP, None)).expect("first page");
        assert_eq!(first.rev, rev(0), "the page carries its rev");
        let cursor = first.next_cursor.expect("more pages");

        let bigger_pages = server.conflicts_page(&monday(PAGE, Some(&cursor)));
        assert!(bigger_pages.is_ok(), "limit is no filter: {:?}", bigger_pages.err());
        let tuesday = ConflictsParams {
            day: Some("tuesday".to_string()),
            ..monday(CAP, Some(&cursor))
        };
        let other_filters = server.conflicts_page(&tuesday).expect_err("other filters");
        assert!(other_filters.contains("other filters"), "{other_filters}");
        let journeys = JourneysParams {
            cursor: Some(cursor.clone()),
            ..JourneysParams::default()
        };
        let other_tool = server.journeys_page(&journeys).expect_err("another tool");
        assert!(other_tool.contains("belongs to get_conflicts"), "{other_tool}");

        let past_end = PageRequest::parse(ConflictQuery::scope(&monday(CAP, None)), Some(CAP), None)
            .expect("page")
            .cursor(rev(0), first.total);
        let beyond = server
            .conflicts_page(&monday(CAP, Some(&past_end)))
            .expect_err("past the end");
        assert!(beyond.contains("past the end"), "{beyond}");

        let margin = railgraph_core::ops::Op::Settings(
            railgraph_core::ops::SettingsOp::SetStationMargin { seconds: 45 },
        );
        let window = railgraph_core::ops::Source::Window("main".to_string());
        server
            .state
            .commit(&window, "Margin", &[margin])
            .expect("commit");
        let outdated = server
            .conflicts_page(&monday(CAP, Some(&cursor)))
            .expect_err("outdated");
        assert!(outdated.contains("changed since"), "{outdated}");
    }

    #[test]
    fn time_window_wraps_past_midnight() {
        let window = TimeWindow::parse(Some("23:00"), Some("01:00")).expect("window");
        let at = |h, m| NaiveTime::from_hms_opt(h, m, 0).expect("time");
        assert!(window.contains(at(23, 30)));
        assert!(window.contains(at(0, 30)));
        assert!(!window.contains(at(12, 0)));
        assert!(TimeWindow::parse(Some("25:00"), None).is_err());
    }

    #[test]
    fn read_tools_show_the_nimby_sidecar_fields() {
        use railgraph_core::models::{BlockBoundary, BlockDirection, Junction, Junctions};

        let mut project = crowded_single_track(1);
        let arna = project.graph.get_station_index("Arna").expect("arna");
        if let Some(station) = project.graph.graph[arna].as_station_mut() {
            station.platforms[0].length_m = Some(220.0);
            station.platforms[0].arrive_from = vec!["0x1".to_string()];
        }
        let edge = project.graph.graph.edge_indices().next().expect("edge");
        project.graph.graph[edge].blocks = vec![BlockBoundary {
            at_km: 4.0,
            track: 0,
            direction: BlockDirection::Forward,
            signal_id: Some("3101.2".to_string()),
        }];
        project.graph.add_junction(Junction {
            name: Some("Bergen fork".to_string()),
            position: None,
            routing_rules: Vec::new(),
            label_position: None,
            external_id: None,
            grade_separated: true,
        });
        let line = &mut project.lines[0];
        line.external_id = Some("0x10".to_string());
        line.train_length_m = Some(180.0);
        line.min_turnaround_s = Some(600);
        line.fleet_in_save = Some(4);
        let line_id = ObjectId::Line(line.id).to_string();
        let (state, _events) = state_with_events(project);

        let (nodes, sections, line, settings) = state.read(|view| {
            let nodes = serde_json::to_value(AgentServer::nodes(view, &ListNodesParams::default())).expect("nodes");
            let sections = serde_json::to_value(AgentServer::sections(view)).expect("sections");
            let line = serde_json::to_value(AgentServer::line(view, &line_id).expect("line")).expect("line");
            let settings = serde_json::to_value(SettingsDto::new(&view.project.settings)).expect("settings");
            (nodes, sections, line, settings)
        });
        let arna = nodes.as_array().expect("nodes").iter().find(|n| n["name"] == "Arna").expect("arna");
        assert_eq!(arna["platform_details"][0], serde_json::json!({"name": arna["platforms"][0], "length_m": 220.0, "arrive_from": ["0x1"]}));
        assert!(arna.get("grade_separated").is_none(), "stations have no grade_separated");
        let fork = nodes.as_array().expect("nodes").iter().find(|n| n["kind"] == "junction").expect("junction");
        assert_eq!(fork["grade_separated"], true);
        assert_eq!(sections[0]["blocks"], serde_json::json!([{"at_km": 4.0, "track": 0, "direction": "forward", "signal_id": "3101.2"}]));
        assert_eq!(
            (line["external_id"].clone(), line["train_length_m"].clone(), line["min_turnaround_s"].clone(), line["fleet_in_save"].clone()),
            ("0x10".into(), 180.0.into(), 600.into(), 4.into())
        );
        assert_eq!(settings["auto_layout_enabled"], true);
    }

    #[test]
    fn get_conflicts_covers_monday_unless_asked_for_the_week() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let server = AgentServer::new(state, SharedRoots::default(), test_presence());
        let on = |day: Option<&str>| ConflictsParams {
            day: day.map(str::to_string),
            ..ConflictsParams::default()
        };
        let default = server.conflicts_page(&on(None)).expect("default");
        let monday = server.conflicts_page(&on(Some("monday"))).expect("monday");
        let week = server.conflicts_page(&on(Some("week"))).expect("week");
        assert_eq!(default.day, "monday");
        assert!(default.note.is_some_and(|note| note.contains("day: \"week\"")));
        assert_eq!(
            (default.total, &default.counts_by_type),
            (monday.total, &monday.counts_by_type)
        );
        assert!(monday.total > 0);
        assert_eq!((monday.day.as_str(), monday.note), ("monday", None));
        assert_eq!((week.day.as_str(), week.note), ("week", None));
        assert!(week.total > monday.total, "the week has more than Monday");

        let grouped = |day: Option<&str>| ConflictsParams {
            group: Some(true),
            ..on(day)
        };
        let default = server.conflict_groups_page(&grouped(None)).expect("default groups");
        let monday = server.conflict_groups_page(&grouped(Some("monday"))).expect("monday groups");
        assert_eq!(default.day, "monday");
        assert!(default.note.is_some());
        assert_eq!(default.conflicts, monday.conflicts);
        assert_eq!(default.total, monday.total);
        let week = server.conflict_groups_page(&grouped(Some("Week"))).expect("week groups");
        assert_eq!(week.day, "week");
        assert!(week.conflicts > monday.conflicts);
    }
}

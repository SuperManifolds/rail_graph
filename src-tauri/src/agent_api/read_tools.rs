//! Read-only MCP tools over the canonical project.

use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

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
use railgraph_core::conflict::{group_conflicts, Conflict, DEFAULT_MAX_CONFLICTS};
use crate::conflicts::{self, ConflictInput};
use super::presence::Presence;
use crate::file_access::SharedRoots;
use crate::project_state::{ProjectState, ReadView};
use railgraph_core::ops::same_session_revs;

/// Largest page any list tool returns.
pub const MAX_PAGE_LIMIT: usize = 500;
/// Page size when the caller gives no `limit`.
const DEFAULT_PAGE_LIMIT: usize = 100;
/// Accepted formats of `from`/`to` times of day.
const TIME_FORMATS: [&str; 2] = ["%H:%M:%S", "%H:%M"];
/// Largest `cap` of `get_conflicts`. Grouped calls detect up to this many
/// conflicts before grouping them.
pub const MAX_CONFLICT_CAP: usize = 200_000;

/// Name the server reports to MCP clients.
const SERVER_NAME: &str = "railgraph";
const SERVER_INSTRUCTIONS: &str = "Rail Graph project in the running app, shared live with its owner. \
Read tools return JSON. Graph ids look like node:12@3 and edge:57@1; the @n part is a generation that \
changes when the object at that index changes, so re-read ids after edits. Lines, views and folders use \
line:<uuid>, view:<uuid> and folder:<uuid>. Ids and revs belong to one app session: after the app restarts, \
read them again. list_nodes, list_sections, list_station_sections, get_journeys, get_conflicts, \
get_station_crossings and export_nimby_timetable page with limit (at most 500) and cursor and return \
next_cursor; a cursor holds the rev it was read at and is refused once the project changes, so start again \
without one, and it only continues the tool and filters (every parameter but limit) that returned it. \
list_lines, list_views, list_folders, list_projects and list_trash return everything at once. \
Every read of project data returns rev, the rev it read: pass it as expected_rev to a write tool to apply \
the write only to the project as read. \
Write tools (edit_line, edit_schedule, edit_infrastructure, edit_layout, edit_folders, edit_views, \
edit_settings, edit_legend, import, apply_ops) apply ops atomically as one step on the undo stack the \
owner shares; an error result means nothing changed. manage_projects opens, creates, copies and deletes \
project files; deleted projects stay in the trash for 30 days (list_trash, restore_from_trash). File \
paths must sit in a folder the owner listed in Settings. undo and redo step through the shared history. \
get_ui_state shows what a window displays, ui_action does view and app actions there (tabs, zoom, editors, \
selection), and agent_status tells the owner what you are doing; the owner sees each step in an activity log. \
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
    /// Day of the week, for example "monday". Default: the whole week.
    pub day: Option<String>,
    /// Most conflicts to detect, 1 to 200000; with `group`, most groups to
    /// return. Default 9999.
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
    /// `invalid_meet`, `platform_too_short`, `headway`, `junction`.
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

/// Offset and size of one page, the rev of the list the cursor pages, and
/// the tool and filters it belongs to.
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

    /// Refuse a cursor made at another rev than `rev`, where the list may
    /// have shifted.
    pub(super) fn check_rev(&self, rev: u64) -> Result<(), String> {
        match self.cursor_rev {
            Some(then) if !same_session_revs(then, rev) => Err(format!(
                "the cursor is from another app session (the project is at rev {rev}): start again without a cursor"
            )),
            Some(then) if then != rev => Err(format!(
                "the project changed since this list was read (rev {then}, now {rev}): start again without a cursor"
            )),
            _ => Ok(()),
        }
    }

    /// The cursor of the page starting at `offset` of this tool's list,
    /// read at `rev`.
    pub(super) fn cursor(&self, rev: u64, offset: usize) -> String {
        let PageScope { tool, filters } = self.scope;
        let separator = CURSOR_SEPARATOR;
        format!("{tool}{separator}{filters:016x}{separator}{rev}{separator}{offset}")
    }

    /// The page's index range within `len` items and the cursor for the
    /// next page of the list read at `rev`. A cursor whose offset is past
    /// the list's last item is refused.
    pub(super) fn bounds(
        &self,
        len: usize,
        rev: u64,
    ) -> Result<(std::ops::Range<usize>, Option<String>), String> {
        if !self.is_first() && self.offset >= len {
            return Err(format!(
                "the cursor's offset {} is past the end of the list ({len} items): start again without a cursor",
                self.offset
            ));
        }
        let start = self.offset.min(len);
        let end = start.saturating_add(self.limit).min(len);
        let next = (end < len).then(|| self.cursor(rev, end));
        Ok((start..end, next))
    }

    /// The page's slice of `items` and the cursor for the next page.
    fn slice<'a, T>(&self, items: &'a [T], rev: u64) -> Result<(&'a [T], Option<String>), String> {
        let (range, next) = self.bounds(items.len(), rev)?;
        Ok((&items[range], next))
    }

    /// The page of `items` read at `rev`, with their total.
    fn page<T>(&self, mut items: Vec<T>, rev: u64) -> Result<Page<T>, String> {
        let total = items.len();
        let (range, next_cursor) = self.bounds(total, rev)?;
        Ok(Page {
            total,
            items: items.drain(range).collect(),
            next_cursor,
            rev,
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
    const KNOWN: [&str; 8] = dto::CONFLICT_TYPE_NAMES;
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
        Ok(Self {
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

/// A conflict detection run and what is needed to name its objects.
struct Detection {
    report: conflicts::ConflictReport,
    generations: railgraph_core::ops::IdGenerations,
    graph: railgraph_core::models::RailwayGraph,
    edges: Option<Vec<usize>>,
    /// The rev of the project the run read.
    rev: u64,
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
        }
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
        let (input, line_ids, generations, rev) = self.state.read(|view| {
            page.check_rev(view.rev)?;
            let line_ids = parse_line_ids(view, params.line_ids.as_deref())?;
            Ok::<_, String>((
                ConflictInput::from_project(view.project),
                line_ids,
                view.generations.clone(),
                view.rev,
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
        let (items, next_cursor) = page.slice(&journeys, rev)?;
        Ok(Page {
            total: journeys.len(),
            items: items.iter().map(|j| JourneyDto::new(&ids, j)).collect(),
            next_cursor,
            rev,
        })
    }

    /// Detect conflicts and crossings for the given lines and day.
    fn detect(
        &self,
        day: Option<&str>,
        (line_ids, edge_ids): (Option<&[String]>, Option<&[String]>),
        cap: usize,
        page: &PageRequest,
    ) -> Result<Detection, String> {
        let day = parse_day(day)?;
        let (input, line_ids, edges, generations, rev) = self.state.read(|view| {
            page.check_rev(view.rev)?;
            Ok::<_, String>((
                ConflictInput::from_project(view.project),
                parse_line_ids(view, line_ids)?,
                parse_edge_ids(view, edge_ids)?,
                view.generations.clone(),
                view.rev,
            ))
        })?;
        let report = conflicts::detect(
            &input,
            &line_ids,
            day,
            edges.as_deref(),
            conflicts::JourneyOrder::Stable,
            cap,
        );
        Ok(Detection {
            report,
            generations,
            graph: input.graph,
            edges,
            rev,
        })
    }

    /// Conflicts in the query's window, of its types, on its sections,
    /// sorted by time.
    fn matching_conflicts<'a>(detection: &'a Detection, query: &ConflictQuery) -> Vec<&'a Conflict> {
        let graph = &detection.graph;
        let edge_set: Option<HashSet<usize>> =
            detection.edges.as_ref().map(|e| e.iter().copied().collect());
        let edge_nodes: HashSet<NodeIndex> = detection
            .edges
            .iter()
            .flatten()
            .filter_map(|&e| graph.graph.edge_endpoints(EdgeIndex::new(e)))
            .flat_map(|(a, b)| [a, b])
            .collect();
        let on_edges = |c: &Conflict| {
            let Some(edge_set) = &edge_set else { return true };
            if let Some(edge) = c.edge_index {
                return edge_set.contains(&edge);
            }
            detection
                .report
                .station_nodes
                .get(c.station1_idx)
                .is_some_and(|n| edge_nodes.contains(n))
        };
        let mut matching: Vec<_> = detection
            .report
            .conflicts
            .iter()
            .filter(|c| query.window.contains(c.time.time()))
            .filter(|c| {
                query
                    .types
                    .as_ref()
                    .is_none_or(|t| t.contains(dto::conflict_type_name(c.conflict_type)))
            })
            .filter(|c| on_edges(c))
            .collect();
        matching.sort_by(|a, b| {
            (a.time, &a.journey1_id, &a.journey2_id).cmp(&(b.time, &b.journey1_id, &b.journey2_id))
        });
        matching
    }

    fn detect_for(&self, params: &ConflictsParams, query: &ConflictQuery, cap: usize) -> Result<Detection, String> {
        self.detect(
            params.day.as_deref(),
            (params.line_ids.as_deref(), params.edge_ids.as_deref()),
            cap,
            &query.page,
        )
    }

    fn conflicts_page(&self, params: &ConflictsParams) -> Result<ConflictPage<ConflictDto>, String> {
        let query = ConflictQuery::parse(params)?;
        let detection = self.detect_for(params, &query, query.cap)?;
        let truncated = detection.report.conflicts.len() >= query.cap;
        let matching = Self::matching_conflicts(&detection, &query);
        let mut counts_by_type = BTreeMap::new();
        for conflict in &matching {
            *counts_by_type
                .entry(dto::conflict_type_name(conflict.conflict_type))
                .or_insert(0) += 1;
        }
        let ids = Ids {
            generations: &detection.generations,
            graph: &detection.graph,
        };
        let (items, next_cursor) = query.page.slice(&matching, detection.rev)?;
        Ok(ConflictPage {
            total: matching.len(),
            truncated,
            counts_by_type,
            conflicts: None,
            items: items
                .iter()
                .map(|c| ConflictDto::new(&ids, &detection.report.station_nodes, c))
                .collect(),
            next_cursor,
            rev: detection.rev,
        })
    }

    /// Matching conflicts grouped by type, place, line pair and directions.
    /// Detection runs up to `MAX_CONFLICT_CAP`; `cap` limits the groups.
    fn conflict_groups_page(
        &self,
        params: &ConflictsParams,
    ) -> Result<ConflictPage<ConflictGroupDto>, String> {
        let query = ConflictQuery::parse(params)?;
        let detection = self.detect_for(params, &query, MAX_CONFLICT_CAP)?;
        let matching = Self::matching_conflicts(&detection, &query);
        let mut groups = group_conflicts(matching.iter().copied());
        let truncated =
            detection.report.conflicts.len() >= MAX_CONFLICT_CAP || groups.len() > query.cap;
        groups.truncate(query.cap);
        let mut counts_by_type = BTreeMap::new();
        for group in &groups {
            *counts_by_type
                .entry(dto::conflict_type_name(group.first.conflict_type))
                .or_insert(0) += 1;
        }
        let ids = Ids {
            generations: &detection.generations,
            graph: &detection.graph,
        };
        let (items, next_cursor) = query.page.slice(&groups, detection.rev)?;
        Ok(ConflictPage {
            total: groups.len(),
            truncated,
            counts_by_type,
            conflicts: Some(groups.iter().map(|g| g.count).sum()),
            items: items
                .iter()
                .map(|g| ConflictGroupDto::new(&ids, &detection.report.station_nodes, g))
                .collect(),
            next_cursor,
            rev: detection.rev,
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
            ..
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
        let (items, next_cursor) = page.slice(&matching, rev)?;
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
                page.check_rev(view.rev)?;
                page.page(Self::nodes(view, &params), view.rev)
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
                page.check_rev(view.rev)?;
                page.page(Self::sections(view), view.rev)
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
                    page.check_rev(view.rev)?;
                    page.page(Self::station_sections(view), view.rev)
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

    #[tool(description = "Project settings: track handedness, line sort mode, node distance, conflict separation, margins, minimum headway, junction clearance and whether new nodes are laid out automatically.")]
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

    #[tool(description = "Scheduling conflicts between lines, sorted by time, with total, truncated (cap reached) and counts_by_type. Paged. \
Types: head_on, overtaking, block_violation (single track; per block when the section has blocks), platform_violation, \
invalid_meet (a single-track meet at a station with no loop and under two platforms, on one platform, or on a platform shorter than a train), \
platform_too_short (a stop at a platform shorter than the train), headway (same-direction trains on one track closer than the minimum headway, \
or in one block), junction (crossing or merging movements through a flat junction within the junction clearance). \
Each item names line1/line2 (line:<uuid>), direction1/direction2 (forward or return) and overlap_s, the seconds the two occupations overlap. \
cap (default 9999, at most 200000) stops detection. group: true returns one row per type, section or node, line pair and directions \
with count, first_time and period (seconds between occurrences, null when irregular), plus conflicts (the total); overlap_s is the group's \
longest, and cap and paging apply to groups.")]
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
        Arc::new(Presence::new(FakeHost::with_windows(&[("main", true)])))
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
        assert!(first.total >= DEFAULT_MAX_CONFLICTS);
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
        assert_eq!(seen, first.total);
        assert_eq!(pages, first.total.div_ceil(PAGE));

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
    fn the_cap_stops_detection_and_marks_the_list_truncated() {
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
        assert_eq!(page.total, CAP);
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
        assert_eq!((capped.total, capped.items.len()), (1, 1));
        assert!(capped.truncated);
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
}

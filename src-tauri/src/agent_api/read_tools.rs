//! Read-only MCP tools over the canonical project.

use std::collections::{BTreeMap, HashSet};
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
    self, ConflictDto, ConflictPage, CrossingDto, FolderDto, HistoryEntryDto, Ids, JourneyDto,
    LegendDto, LineDto, LineSummaryDto, NodeDto, Page, ProjectSummary, SectionDto, SettingsDto,
    UndoHistoryDto, ViewDto,
};
use crate::conflicts::{self, ConflictInput};
use super::presence::Presence;
use crate::file_access::SharedRoots;
use crate::project_state::{ProjectState, ReadView};

/// Largest page any list tool returns.
pub const MAX_PAGE_LIMIT: usize = 500;
/// Page size when the caller gives no `limit`.
const DEFAULT_PAGE_LIMIT: usize = 100;
/// Accepted formats of `from`/`to` times of day.
const TIME_FORMATS: [&str; 2] = ["%H:%M:%S", "%H:%M"];

/// Name the server reports to MCP clients.
const SERVER_NAME: &str = "railgraph";
const SERVER_INSTRUCTIONS: &str = "Rail Graph project in the running app, shared live with its owner. \
Read tools return JSON. Graph ids look like node:12@3 and edge:57@1; the @n part is a generation that \
changes when the object at that index changes, so re-read ids after edits. Lines, views and folders use \
line:<uuid>, view:<uuid> and folder:<uuid>. List tools page with limit (at most 500) and cursor. \
Write tools (edit_line, edit_schedule, edit_infrastructure, edit_layout, edit_folders, edit_views, \
edit_settings, edit_legend, import, apply_ops) apply ops atomically as one step on the undo stack the \
owner shares; an error result means nothing changed. manage_projects opens, creates, copies and deletes \
project files; deleted projects stay in the trash for 30 days (list_trash, restore_from_trash). File \
paths must sit in a folder the owner listed in Settings. undo and redo step through the shared history. \
get_ui_state shows what a window displays, ui_action does view and app actions there (tabs, zoom, editors, \
selection), and agent_status tells the owner what you are doing; the owner sees each step in an activity log.";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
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
    /// Line ids (line:<uuid>) to check against each other. Default: every visible line.
    pub line_ids: Option<Vec<String>>,
    /// Section ids (edge:<index>@<generation>). Only conflicts on these sections
    /// or at their end nodes.
    pub edge_ids: Option<Vec<String>>,
    /// Conflict types: `head_on`, `overtaking`, `block_violation`, `platform_violation`.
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

/// Offset and size of one page.
struct PageRequest {
    offset: usize,
    limit: usize,
}

impl PageRequest {
    fn parse(limit: Option<usize>, cursor: Option<&str>) -> Result<Self, String> {
        let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
        if limit == 0 || limit > MAX_PAGE_LIMIT {
            return Err(format!("limit must be 1 to {MAX_PAGE_LIMIT}, got {limit}"));
        }
        let offset = match cursor {
            Some(cursor) => cursor
                .parse()
                .map_err(|_| format!("invalid cursor '{cursor}'"))?,
            None => 0,
        };
        Ok(Self { offset, limit })
    }

    /// The page's index range within `len` items and the cursor for the
    /// next page.
    fn bounds(&self, len: usize) -> (std::ops::Range<usize>, Option<String>) {
        let start = self.offset.min(len);
        let end = start.saturating_add(self.limit).min(len);
        let next = (end < len).then(|| end.to_string());
        (start..end, next)
    }

    /// The page's slice of `items` and the cursor for the next page.
    fn slice<'a, T>(&self, items: &'a [T]) -> (&'a [T], Option<String>) {
        let (range, next) = self.bounds(items.len());
        (&items[range], next)
    }

    /// The page of `items`, with their total.
    fn page<T>(&self, mut items: Vec<T>) -> Page<T> {
        let total = items.len();
        let (range, next_cursor) = self.bounds(total);
        Page {
            total,
            items: items.drain(range).collect(),
            next_cursor,
        }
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
    const KNOWN: [&str; 4] = ["head_on", "overtaking", "block_violation", "platform_violation"];
    let Some(types) = types else { return Ok(None) };
    if let Some(unknown) = types.iter().find(|t| !KNOWN.contains(&t.as_str())) {
        return Err(format!("unknown conflict type '{unknown}'; use one of {KNOWN:?}"));
    }
    Ok(Some(types.iter().cloned().collect()))
}

/// A conflict detection run and what is needed to name its objects.
struct Detection {
    report: conflicts::ConflictReport,
    generations: railgraph_core::ops::IdGenerations,
    graph: railgraph_core::models::RailwayGraph,
    edges: Option<Vec<usize>>,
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
                + Self::ui_tool_router(),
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
            })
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
        let page = PageRequest::parse(params.limit, params.cursor.as_deref())?;
        let (input, line_ids, generations) = self.state.read(|view| {
            let line_ids = parse_line_ids(view, params.line_ids.as_deref())?;
            Ok::<_, String>((
                ConflictInput::from_project(view.project),
                line_ids,
                view.generations.clone(),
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
        let (items, next_cursor) = page.slice(&journeys);
        Ok(Page {
            total: journeys.len(),
            items: items.iter().map(|j| JourneyDto::new(&ids, j)).collect(),
            next_cursor,
        })
    }

    /// Detect conflicts and crossings for the given lines and day.
    fn detect(
        &self,
        day: Option<&str>,
        line_ids: Option<&[String]>,
        edge_ids: Option<&[String]>,
    ) -> Result<Detection, String> {
        let day = parse_day(day)?;
        let (input, line_ids, edges, generations) = self.state.read(|view| {
            Ok::<_, String>((
                ConflictInput::from_project(view.project),
                parse_line_ids(view, line_ids)?,
                parse_edge_ids(view, edge_ids)?,
                view.generations.clone(),
            ))
        })?;
        let report = conflicts::detect(
            &input,
            &line_ids,
            day,
            edges.as_deref(),
            conflicts::JourneyOrder::Stable,
        );
        Ok(Detection {
            report,
            generations,
            graph: input.graph,
            edges,
        })
    }

    fn conflicts_page(&self, params: &ConflictsParams) -> Result<ConflictPage, String> {
        let window = TimeWindow::parse(params.from.as_deref(), params.to.as_deref())?;
        let page = PageRequest::parse(params.limit, params.cursor.as_deref())?;
        let types = conflict_types(params.types.as_deref())?;
        let Detection {
            report,
            generations,
            graph,
            edges,
        } = self.detect(
            params.day.as_deref(),
            params.line_ids.as_deref(),
            params.edge_ids.as_deref(),
        )?;
        let truncated = report.conflicts.len() >= railgraph_core::conflict::MAX_CONFLICTS;
        let edge_set: Option<HashSet<usize>> = edges.as_ref().map(|e| e.iter().copied().collect());
        let edge_nodes: HashSet<NodeIndex> = edges
            .iter()
            .flatten()
            .filter_map(|&e| graph.graph.edge_endpoints(EdgeIndex::new(e)))
            .flat_map(|(a, b)| [a, b])
            .collect();
        let on_edges = |c: &railgraph_core::conflict::Conflict| {
            let Some(edge_set) = &edge_set else { return true };
            if let Some(edge) = c.edge_index {
                return edge_set.contains(&edge);
            }
            report
                .station_nodes
                .get(c.station1_idx)
                .is_some_and(|n| edge_nodes.contains(n))
        };
        let mut matching: Vec<_> = report
            .conflicts
            .iter()
            .filter(|c| window.contains(c.time.time()))
            .filter(|c| {
                types
                    .as_ref()
                    .is_none_or(|t| t.contains(dto::conflict_type_name(c.conflict_type)))
            })
            .filter(|c| on_edges(c))
            .collect();
        matching.sort_by(|a, b| {
            (a.time, &a.journey1_id, &a.journey2_id).cmp(&(b.time, &b.journey1_id, &b.journey2_id))
        });
        let mut counts_by_type = BTreeMap::new();
        for conflict in &matching {
            *counts_by_type
                .entry(dto::conflict_type_name(conflict.conflict_type))
                .or_insert(0) += 1;
        }
        let ids = Ids {
            generations: &generations,
            graph: &graph,
        };
        let (items, next_cursor) = page.slice(&matching);
        Ok(ConflictPage {
            total: matching.len(),
            truncated,
            counts_by_type,
            items: items
                .iter()
                .map(|c| ConflictDto::new(&ids, &report.station_nodes, c))
                .collect(),
            next_cursor,
        })
    }

    fn crossings_page(&self, params: &CrossingsParams) -> Result<Page<CrossingDto>, String> {
        let window = TimeWindow::parse(params.from.as_deref(), params.to.as_deref())?;
        let page = PageRequest::parse(params.limit, params.cursor.as_deref())?;
        let Detection {
            report,
            generations,
            graph,
            ..
        } = self.detect(params.day.as_deref(), params.line_ids.as_deref(), None)?;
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
        let (items, next_cursor) = page.slice(&matching);
        Ok(Page {
            total: matching.len(),
            items: items
                .iter()
                .map(|c| CrossingDto::new(&ids, &report.station_nodes, c))
                .collect(),
            next_cursor,
        })
    }
}

#[tool_router]
impl AgentServer {
    #[tool(description = "Project name, id, current rev, and counts of nodes, stations, junctions, sections, lines, views and folders.")]
    async fn get_project_summary(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(Self::summary))
    }

    #[tool(description = "List stations and junctions with ids, platforms and positions. Filter by name part, kind or passing_loop. Paged.")]
    async fn list_nodes(
        &self,
        Parameters(params): Parameters<ListNodesParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(PageRequest::parse(params.limit, params.cursor.as_deref()).map(|page| {
            let nodes = self.state.read(|view| Self::nodes(view, &params));
            page.page(nodes)
        }))
    }

    #[tool(description = "List track sections (graph edges) with ids, end nodes, track directions, distance and default platforms. Paged.")]
    async fn list_sections(
        &self,
        Parameters(params): Parameters<ListSectionsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(PageRequest::parse(params.limit, params.cursor.as_deref()).map(|page| {
            let sections = self.state.read(Self::sections);
            page.page(sections)
        }))
    }

    #[tool(description = "List lines with ids, names, codes, visibility, folder and schedule summary.")]
    async fn list_lines(&self) -> Result<CallToolResult, ErrorData> {
        let lines: Vec<LineSummaryDto> =
            self.state.read(|view| view.project.lines.iter().map(LineSummaryDto::new).collect());
        json_result(&serde_json::json!({ "lines": lines }))
    }

    #[tool(description = "One line in full: schedule, routes (section ids, tracks, platforms, times) and manual departures.")]
    async fn get_line(
        &self,
        Parameters(params): Parameters<GetLineParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(self.state.read(|view| Self::line(view, &params.line)))
    }

    #[tool(description = "List graph views (time-distance diagrams) with ids, station range, sections and source line.")]
    async fn list_views(&self) -> Result<CallToolResult, ErrorData> {
        let views: Vec<ViewDto> = self.state.read(|view| {
            let ids = Ids {
                generations: view.generations,
                graph: &view.project.graph,
            };
            view.project.views.iter().map(|v| ViewDto::new(&ids, v)).collect()
        });
        json_result(&serde_json::json!({ "views": views }))
    }

    #[tool(description = "List line folders with ids, parents and sort order.")]
    async fn list_folders(&self) -> Result<CallToolResult, ErrorData> {
        let folders: Vec<FolderDto> =
            self.state.read(|view| view.project.folders.iter().map(FolderDto::new).collect());
        json_result(&serde_json::json!({ "folders": folders }))
    }

    #[tool(description = "Project settings: track handedness, line sort mode, node distance, conflict separation and margins.")]
    async fn get_settings(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(|view| SettingsDto::new(&view.project.settings)))
    }

    #[tool(description = "Graph display options (legend): conflict markers, line blocks, spacing mode.")]
    async fn get_legend(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(|view| LegendDto::new(&view.project.legend)))
    }

    #[tool(description = "The shared undo and redo history, newest first, with labels and sources.")]
    async fn get_undo_history(&self) -> Result<CallToolResult, ErrorData> {
        json_result(&self.state.read(Self::history))
    }

    #[tool(description = "Train journeys (every run of every line) with stop times, sorted by departure. Paged.")]
    async fn get_journeys(
        &self,
        Parameters(params): Parameters<JourneysParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
        respond(run_blocking(move || server.journeys_page(&params)).await?)
    }

    #[tool(description = "Scheduling conflicts between lines, sorted by time, with total, truncated (detection cap reached) and counts_by_type. Paged.")]
    async fn get_conflicts(
        &self,
        Parameters(params): Parameters<ConflictsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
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
mod tests {
    use super::*;
    use crate::agent_api::presence::tests::FakeHost;
    use crate::project_state::tests::state_with_events;
    use railgraph_core::models::{
        Line, Project, RouteSegment, Stations, Track, TrackDirection, Tracks,
    };

    const PAGE: usize = 500;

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
    fn crowded_single_track(line_count: u8) -> Project {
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
        assert!(first.total >= railgraph_core::conflict::MAX_CONFLICTS);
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
        assert!(page.total < railgraph_core::conflict::MAX_CONFLICTS);
        let unknown_type = ConflictsParams {
            types: Some(vec!["collision".to_string()]),
            ..ConflictsParams::default()
        };
        assert!(server.conflicts_page(&unknown_type).is_err());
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
    fn time_window_wraps_past_midnight() {
        let window = TimeWindow::parse(Some("23:00"), Some("01:00")).expect("window");
        let at = |h, m| NaiveTime::from_hms_opt(h, m, 0).expect("time");
        assert!(window.contains(at(23, 30)));
        assert!(window.contains(at(0, 30)));
        assert!(!window.contains(at(12, 0)));
        assert!(TimeWindow::parse(Some("25:00"), None).is_err());
    }
}

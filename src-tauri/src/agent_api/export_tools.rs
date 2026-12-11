//! The NIMBY timetable export as an MCP tool: each imported line's stop
//! template and run departures by NIMBY id, for writing back into the save.
//! It returns JSON and writes no file.

use std::collections::{BTreeMap, HashSet};

use railgraph_core::export::nimby::{self, NimbyExport, NimbyLineExport, SkippedLine};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{schemars, tool, tool_router, ErrorData};
use serde::{Deserialize, Serialize};

use super::read_tools::{respond, run_blocking, AgentServer, PageRequest};
use super::solver_tools::parse_lines;

/// Most bytes of line exports one page carries. A page ends before the line
/// that would pass it, so a response stays well under the 4 MiB MCP limit.
const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ExportNimbyParams {
    /// Line ids (line:<uuid>). Default: every line.
    pub line_ids: Option<Vec<String>>,
    /// Compare with the project at this rev (the `rev` of an earlier export
    /// or commit) instead of the import. Revs before the project was opened
    /// or older than the last 256 changes to lines are refused.
    pub since_rev: Option<u64>,
    /// Only lines with `changed: true`.
    pub changed_only: Option<bool>,
    /// Lines per page, at most 500. Default 100. Pages also end before 2 MiB.
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize)]
struct ExportResult {
    /// The rev the export reads. Pass it as `since_rev` after writing the
    /// changes into the save.
    rev: u64,
    since_rev: Option<u64>,
    /// This page's lines by NIMBY line id.
    lines: BTreeMap<String, NimbyLineExport>,
    /// Lines with no NIMBY export, with their names and the reason.
    not_exportable: Vec<SkippedLine>,
    /// Lines over all pages.
    total: usize,
    next_cursor: Option<String>,
}

/// One page of the exported lines, ending early before `MAX_PAGE_BYTES`.
fn page_of(
    lines: Vec<(String, NimbyLineExport)>,
    page: &PageRequest,
) -> (BTreeMap<String, NimbyLineExport>, Option<String>) {
    let (range, mut next_cursor) = page.bounds(lines.len());
    let mut out = BTreeMap::new();
    let mut bytes = 0;
    for (index, (id, line)) in lines
        .into_iter()
        .enumerate()
        .skip(range.start)
        .take(range.len())
    {
        let size = serde_json::to_vec(&line).map_or(0, |json| json.len());
        if !out.is_empty() && bytes + size > MAX_PAGE_BYTES {
            next_cursor = Some(index.to_string());
            break;
        }
        bytes += size;
        out.insert(id, line);
    }
    (out, next_cursor)
}

fn result(
    export: NimbyExport,
    (rev, since_rev): (u64, Option<u64>),
    changed_only: bool,
    page: &PageRequest,
) -> ExportResult {
    let lines: Vec<(String, NimbyLineExport)> = export
        .lines
        .into_iter()
        .filter(|(_, line)| !changed_only || line.changed)
        .collect();
    let total = lines.len();
    let (lines, next_cursor) = page_of(lines, page);
    ExportResult {
        rev,
        since_rev,
        lines,
        not_exportable: export.not_exportable,
        total,
        next_cursor,
    }
}

#[tool_router(router = export_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "Export the timetable for writing back into NIMBY Rails, keyed by NIMBY ids, for lines imported from NIMBY. Per NIMBY line id: template, [arrival, departure] seconds from the run start per NIMBY stop index (the line's stop list, waypoints included), which give the running times and dwells of the game's line stops; runs, by schedule id then shift id, [run index in the shift, departure], the departure being the run's departure from its first stop in local week seconds (Monday 00:00 is 0, the schedule's tz_delta_s already added; subtract it for the save) or null when Rail Graph no longer runs it; changed, template_changed and departures_changed, true when these differ from the import, or from the project at since_rev, so only changed lines need writing. A run covers both directions, so shifting one direction changes the dwell where the line turns. Departures added in Rail Graph, and headway, day and schedule-mode changes, are not exported. not_exportable lists lines made in Rail Graph, imported before the export existed, or exporting a NIMBY line another line already exports, with names and reasons. rev is the rev read: pass it as since_rev next time. Returns JSON; writes no file."
    )]
    async fn export_nimby_timetable(
        &self,
        Parameters(params): Parameters<ExportNimbyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let read = self.state.read(|view| -> Result<_, String> {
            let page = PageRequest::parse(params.limit, params.cursor.as_deref())?;
            let lines: Option<HashSet<uuid::Uuid>> = params
                .line_ids
                .as_deref()
                .map(|ids| parse_lines(view.project, ids).map(|ids| ids.into_iter().collect()))
                .transpose()?;
            let since = params
                .since_rev
                .map(|rev| view.export_history.at(rev, view.rev))
                .transpose()?;
            Ok((view.project.clone(), view.rev, lines, since, page))
        });
        let (project, rev, lines, since, page) = match read {
            Ok(read) => read,
            Err(message) => return respond::<()>(Err(message)),
        };
        let changed_only = params.changed_only.unwrap_or(false);
        let since_rev = params.since_rev;
        let exported = run_blocking(move || {
            let export = nimby::export(&project, lines.as_ref(), since.as_deref());
            result(export, (rev, since_rev), changed_only, &page)
        })
        .await?;
        respond(Ok(exported))
    }
}

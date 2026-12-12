//! The NIMBY timetable export as an MCP tool: each imported line's stop
//! template and run departures by NIMBY id, for writing back into the save.
//! It returns JSON and writes no file.

use std::collections::{BTreeMap, HashSet};

use railgraph_core::export::nimby::{self, NimbyExport, NimbyLineExport, ShiftBreak, SkippedLine};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{schemars, tool, tool_router, ErrorData};
use serde::{Deserialize, Serialize};

use super::read_tools::{cursor, respond, run_blocking, AgentServer, PageRequest};
use super::solver_tools::parse_lines;

/// Most bytes of line exports one page carries; a page ends before the line
/// that would pass it (its first line always goes in). MCP clients cap the
/// tool output they read (Claude Code at about 25,000 tokens by default), so
/// a page stays well under that.
const MAX_PAGE_BYTES: usize = 60_000;
/// Lines per page when the caller gives no `limit`.
const DEFAULT_EXPORT_LIMIT: usize = 10;
/// Most broken shifts one export lists; `broken_shifts_total` counts all.
const MAX_BROKEN_SHIFTS_LISTED: usize = 50;

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ExportNimbyParams {
    /// Line ids (line:<uuid>). Default: every line.
    pub line_ids: Option<Vec<String>>,
    /// Compare with the project at this rev (the `rev` of an earlier export
    /// or commit) instead of the import. Revs before the project was opened,
    /// older than the last 256 changes to lines, or from another app session
    /// are refused.
    pub since_rev: Option<u64>,
    /// Only lines with `changed: true`.
    pub changed_only: Option<bool>,
    /// Lines per page, at most 500. Default 10. A page also ends before
    /// 60,000 bytes of line JSON (its first line always goes in).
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
    /// First page only: pairs of runs in a row of one shift (one train)
    /// where the earlier run now ends after the next starts, involving a
    /// requested line, at most 50.
    broken_shifts: Vec<ShiftBreak>,
    /// First page only: every broken pair, listed or not.
    broken_shifts_total: usize,
}

/// One page of the exported lines read at `rev`, ending early before
/// `MAX_PAGE_BYTES`.
fn page_of(
    lines: Vec<(String, NimbyLineExport)>,
    page: &PageRequest,
    rev: u64,
) -> (BTreeMap<String, NimbyLineExport>, Option<String>) {
    let (range, mut next_cursor) = page.bounds(lines.len(), rev);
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
            next_cursor = Some(cursor(rev, index));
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
    let (lines, next_cursor) = page_of(lines, page, rev);
    let first_page = page.is_first();
    let broken_shifts_total = if first_page {
        export.broken_shifts.len()
    } else {
        0
    };
    let broken_shifts = if first_page {
        export
            .broken_shifts
            .into_iter()
            .take(MAX_BROKEN_SHIFTS_LISTED)
            .collect()
    } else {
        Vec::new()
    };
    ExportResult {
        rev,
        since_rev,
        lines,
        not_exportable: export.not_exportable,
        total,
        next_cursor,
        broken_shifts,
        broken_shifts_total,
    }
}

#[tool_router(router = export_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "Export the timetable for writing back into NIMBY Rails, keyed by NIMBY ids, for lines imported from NIMBY. Per NIMBY line id: template, [arrival, departure] seconds from the run start per NIMBY stop index (the line's stop list, waypoints included), which give the running times and dwells of the game's line stops; runs, by schedule id then shift id, [run index in the shift, departure], the departure being the run's departure from its first stop in local week seconds (Monday 00:00 is 0, the schedule's tz_delta_s already added; subtract it for the save) or null when Rail Graph no longer runs it; changed, template_changed and departures_changed, true when these differ from the import, or from the project at since_rev, so only changed lines need writing. A run covers both directions, so shifting one direction changes the dwell where the line turns. Departures added in Rail Graph, and headway, day and schedule-mode changes, are not exported. A NIMBY shift chains the runs one train makes, often of several lines: broken_shifts (first page, at most 50 of broken_shifts_total) lists runs in a row of a shift where the earlier run now ends after the next starts (gap_s negative, imported_gap_s as imported), so retime those lines together or change the shift in the game. not_exportable lists lines made in Rail Graph, imported before the export existed, or exporting a NIMBY line another line already exports, with names and reasons. rev is the rev read: pass it as since_rev next time. Paged: 10 lines by default and at most 60,000 bytes of lines per page; next_cursor is valid until the project changes. Returns JSON; writes no file."
    )]
    async fn export_nimby_timetable(
        &self,
        Parameters(params): Parameters<ExportNimbyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let read = self.state.read(|view| -> Result<_, String> {
            let page = PageRequest::parse_with_default(
                params.limit,
                params.cursor.as_deref(),
                DEFAULT_EXPORT_LIMIT,
            )?;
            page.check_rev(view.rev)?;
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

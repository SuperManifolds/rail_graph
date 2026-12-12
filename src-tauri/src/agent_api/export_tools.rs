//! The NIMBY timetable export as an MCP tool: each imported line's stop
//! template and run departures by NIMBY id, for writing back into the save.
//! It returns JSON and writes no file.

use std::collections::{BTreeMap, HashSet};

use railgraph_core::export::nimby::{self, NimbyExport, NimbyLineExport, ShiftBreak, SkippedLine};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{schemars, tool, tool_router, ErrorData};
use serde::{Deserialize, Serialize};

use super::read_tools::{respond, run_blocking, AgentServer, PageRequest, PageScope};
use super::solver_tools::parse_lines;

/// Most bytes of JSON one page's whole result takes; a page ends before the
/// line that would pass it (its first line always goes in). MCP clients cap
/// the tool output they read (Claude Code at about 25,000 tokens by
/// default), and rmcp 3.13 sends a structured result twice, as text and as
/// `structuredContent` (`CallToolResult::structured`, model.rs:4426-4433),
/// so a page reaches the client as about twice this many bytes.
const MAX_PAGE_BYTES: usize = 30_000;
/// Lines per page when the caller gives no `limit`.
const DEFAULT_EXPORT_LIMIT: usize = 10;
/// Most broken shifts one export lists; `broken_shifts_total` counts all.
const MAX_BROKEN_SHIFTS_LISTED: usize = 50;
/// Most lines without an export one export lists; `not_exportable_total`
/// counts all.
const MAX_NOT_EXPORTABLE_LISTED: usize = 50;
/// Bytes a line adds to the `lines` map besides its id and its JSON: the
/// colon and the comma.
const MAP_ENTRY_OVERHEAD_BYTES: usize = 2;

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
    /// Lines per page, at most 500. Default 10. A page also ends before its
    /// whole result passes 30,000 bytes of JSON (its first line always goes
    /// in).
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
    /// First page only: lines with no NIMBY export, with their names and
    /// the reason, at most 50.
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
    /// First page only: every line with no NIMBY export, listed or not.
    not_exportable_total: usize,
}

/// Bytes of `value` as JSON.
fn json_bytes(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(0, |json| json.len())
}

/// The first `cap` items of a list the first page carries, and their
/// total; nothing on later pages.
fn first_page_list<T>(items: Vec<T>, cap: usize, page: &PageRequest) -> (Vec<T>, usize) {
    if !page.is_first() {
        return (Vec::new(), 0);
    }
    let total = items.len();
    (items.into_iter().take(cap).collect(), total)
}

/// One page of the export read at `rev` and `data_rev`. Lines go in while
/// the whole result, with the longest cursor it could carry, stays within
/// `MAX_PAGE_BYTES`; the page's first line always goes in.
fn result(
    export: NimbyExport,
    (rev, data_rev, since_rev): (u64, u64, Option<u64>),
    changed_only: bool,
    page: &PageRequest,
) -> Result<ExportResult, String> {
    let NimbyExport {
        lines,
        not_exportable,
        broken_shifts,
    } = export;
    let lines: Vec<(String, NimbyLineExport)> = lines
        .into_iter()
        .filter(|(_, line)| !changed_only || line.changed)
        .collect();
    let total = lines.len();
    let (range, next_cursor) = page.bounds(total, data_rev)?;
    let (not_exportable, not_exportable_total) =
        first_page_list(not_exportable, MAX_NOT_EXPORTABLE_LISTED, page);
    let (broken_shifts, broken_shifts_total) =
        first_page_list(broken_shifts, MAX_BROKEN_SHIFTS_LISTED, page);
    let mut out = ExportResult {
        rev,
        since_rev,
        lines: BTreeMap::new(),
        not_exportable,
        total,
        next_cursor: Some(page.cursor(data_rev, total)),
        broken_shifts,
        broken_shifts_total,
        not_exportable_total,
    };
    let mut bytes = json_bytes(&out);
    out.next_cursor = next_cursor;
    for (index, (id, line)) in lines
        .into_iter()
        .enumerate()
        .skip(range.start)
        .take(range.len())
    {
        let size = json_bytes(&id) + json_bytes(&line) + MAP_ENTRY_OVERHEAD_BYTES;
        if !out.lines.is_empty() && bytes + size > MAX_PAGE_BYTES {
            out.next_cursor = Some(page.cursor(data_rev, index));
            break;
        }
        bytes += size;
        out.lines.insert(id, line);
    }
    Ok(out)
}

#[tool_router(router = export_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "Export the timetable for writing back into NIMBY Rails, keyed by NIMBY ids, for lines imported from NIMBY. Per NIMBY line id: template, [arrival, departure] seconds from the run start per NIMBY stop index (the line's stop list, waypoints included), which give the running times and dwells of the game's line stops; runs, by schedule id then shift id, [run index in the shift, departure], the departure being the run's departure from its first stop in local week seconds (Monday 00:00 is 0, the schedule's tz_delta_s already added; subtract it for the save) or null when Rail Graph no longer runs it; changed, template_changed and departures_changed, true when these differ from the import, or from the project at since_rev, so only changed lines need writing. A run covers both directions, so shifting one direction changes the dwell where the line turns. Departures added in Rail Graph, and headway, day and schedule-mode changes, are not exported. A NIMBY shift chains the runs one train makes, often of several lines: broken_shifts (first page, at most 50 of broken_shifts_total) lists runs in a row of a shift where the earlier run now ends after the next starts (gap_s negative, imported_gap_s as imported), so retime those lines together or change the shift in the game. not_exportable (first page, at most 50 of not_exportable_total) lists lines made in Rail Graph, imported before the export existed, or exporting a NIMBY line another line already exports, with names and reasons. rev is the rev read: pass it as since_rev next time. Paged: 10 lines by default and at most 30,000 bytes of JSON per page; next_cursor is valid until the project data changes and only for this tool with the same line_ids, since_rev and changed_only. Returns JSON; writes no file."
    )]
    async fn export_nimby_timetable(
        &self,
        Parameters(params): Parameters<ExportNimbyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let read = self.state.read(|view| -> Result<_, String> {
            let filters = (&params.line_ids, params.since_rev, params.changed_only);
            let page = PageRequest::parse_with_default(
                PageScope::new("export_nimby_timetable", &filters),
                params.limit,
                params.cursor.as_deref(),
                DEFAULT_EXPORT_LIMIT,
            )?;
            page.check_rev(view.data_rev)?;
            let lines: Option<HashSet<uuid::Uuid>> = params
                .line_ids
                .as_deref()
                .map(|ids| parse_lines(view.project, ids).map(|ids| ids.into_iter().collect()))
                .transpose()?;
            let since = params
                .since_rev
                .map(|rev| view.export_history.at(rev, view.rev))
                .transpose()?;
            Ok((view.project.clone(), (view.rev, view.data_rev), lines, since, page))
        });
        let (project, (rev, data_rev), lines, since, page) = match read {
            Ok(read) => read,
            Err(message) => return respond::<()>(Err(message)),
        };
        let changed_only = params.changed_only.unwrap_or(false);
        let since_rev = params.since_rev;
        let exported = run_blocking(move || {
            let export = nimby::export(&project, lines.as_ref(), since.as_deref());
            result(export, (rev, data_rev, since_rev), changed_only, &page)
        })
        .await?;
        respond(exported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINES: usize = 60;
    const SKIPPED: usize = 200;
    const BROKEN: usize = 200;
    const STOPS: i64 = 40;
    const SHIFTS: usize = 5;
    const RUNS_PER_SHIFT: usize = 20;
    const RUN_S: i64 = 120;

    fn line_export(n: usize) -> NimbyLineExport {
        let shifts = (0..SHIFTS)
            .map(|shift| {
                let runs = (0..RUNS_PER_SHIFT)
                    .map(|run| (run, Some(i64::try_from(run * 3_600).expect("small"))))
                    .collect();
                (format!("0x7{shift:03x}"), runs)
            })
            .collect();
        NimbyLineExport {
            line: format!("line:{}", uuid::Uuid::new_v4()),
            name: format!("Bergensbanen regional {n}"),
            changed: true,
            template_changed: true,
            departures_changed: false,
            template: (0..STOPS)
                .map(|stop| (stop * RUN_S, stop * RUN_S + 30))
                .collect(),
            runs: BTreeMap::from([("0x5a01".to_string(), shifts)]),
        }
    }

    /// Many exportable lines, many lines without an export and many broken
    /// shifts.
    fn crowded_export() -> NimbyExport {
        NimbyExport {
            lines: (0..LINES)
                .map(|n| (format!("0x3{n:04x}"), line_export(n)))
                .collect(),
            not_exportable: (0..SKIPPED)
                .map(|n| SkippedLine {
                    line: format!("line:{}", uuid::Uuid::new_v4()),
                    name: format!("Rail Graph line {n}"),
                    reason: "made in Rail Graph: it has no NIMBY line id".to_string(),
                })
                .collect(),
            broken_shifts: (0..BROKEN)
                .map(|n| ShiftBreak {
                    schedule_id: "0x5a01".to_string(),
                    shift_id: format!("0x7{n:03x}"),
                    run_index: n,
                    line: "0x30001".to_string(),
                    next_run_index: n + 1,
                    next_line: "0x30002".to_string(),
                    gap_s: -90,
                    imported_gap_s: 240,
                })
                .collect(),
        }
    }

    fn scope() -> PageScope {
        PageScope::new("export_nimby_timetable", &())
    }

    #[test]
    fn every_page_of_a_crowded_export_stays_under_the_byte_cap() {
        const REV: u64 = 7_000_000_042;
        let mut cursor: Option<String> = None;
        let mut seen = 0;
        let mut pages = 0;
        loop {
            let page = PageRequest::parse_with_default(
                scope(),
                Some(LINES),
                cursor.as_deref(),
                DEFAULT_EXPORT_LIMIT,
            )
            .expect("page");
            let first = page.is_first();
            let result = result(crowded_export(), (REV, REV, None), false, &page).expect("result");
            let bytes = serde_json::to_vec(&result).expect("json").len();
            assert!(bytes <= MAX_PAGE_BYTES, "page {pages} is {bytes} bytes");
            assert!(!result.lines.is_empty());
            if first {
                assert_eq!(result.not_exportable.len(), MAX_NOT_EXPORTABLE_LISTED);
                assert_eq!(result.not_exportable_total, SKIPPED);
                assert_eq!(result.broken_shifts.len(), MAX_BROKEN_SHIFTS_LISTED);
                assert_eq!(result.broken_shifts_total, BROKEN);
            } else {
                assert!(result.not_exportable.is_empty());
                assert!(result.broken_shifts.is_empty());
            }
            seen += result.lines.len();
            pages += 1;
            cursor = result.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(seen, LINES);
        assert!(pages > 1, "the cap splits the export");
    }
}

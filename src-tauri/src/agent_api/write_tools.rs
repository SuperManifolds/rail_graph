//! Write MCP tools: ops applied through the shared sequencer as the agent.
//!
//! Each call is one atomic commit and one undo entry labelled
//! `agent: <label>`. The source is `agent:<client name>`, where the client
//! name comes from the request's `_meta` client info (MCP stateless
//! requests carry it there) and is `mcp` when the client sends none.

use std::sync::Arc;

use railgraph_core::ops::{
    FolderOp, ImportOp, InfraOp, LayoutOp, LegendOp, LineOp, Op, ProjectOp, ScheduleOp,
    SettingsOp, Source, ViewOp,
};
use railgraph_core::ui_actions::ActivityKind;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{schemars, tool, tool_router, ErrorData, RoleServer};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::read_tools::{json_result, respond, run_blocking, tool_error, AgentServer};
use crate::project_state::{CommitGuard, CommitResult};

/// Prefix of every undo label an agent commit gets.
const AGENT_LABEL_PREFIX: &str = "agent: ";
/// Client name used when a request carries no client info.
const FALLBACK_CLIENT_NAME: &str = "mcp";
/// Longest client name kept in a source label.
const MAX_CLIENT_NAME_CHARS: usize = 64;
/// What a write without `expected_rev` gets.
const MISSING_EXPECTED_REV: &str = "expected_rev is required: pass the rev your last read of the project returned (every read returns rev), so the write applies only to the project as you read it";

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditLineParams {
    /// Line ops, applied in order as one atomic step.
    pub ops: Vec<LineOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditScheduleParams {
    /// Schedule ops, applied in order as one atomic step.
    pub ops: Vec<ScheduleOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditInfrastructureParams {
    /// Infrastructure ops, applied in order as one atomic step.
    pub ops: Vec<InfraOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditLayoutParams {
    /// Layout ops, applied in order as one atomic step.
    pub ops: Vec<LayoutOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditFoldersParams {
    /// Folder and line-tree ops, applied in order as one atomic step.
    pub ops: Vec<FolderOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditViewsParams {
    /// View ops, applied in order as one atomic step.
    pub ops: Vec<ViewOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditSettingsParams {
    /// Settings ops, applied in order as one atomic step.
    pub ops: Vec<SettingsOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditLegendParams {
    /// Display option ops, applied in order. Not undoable.
    pub ops: Vec<LegendOp>,
    /// What the step does, for the activity history. Default: the op names.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ImportParams {
    /// The import, with a path in a folder the owner listed in Settings.
    pub op: ImportOp,
    /// What the step does, for the undo history. Default: the op name.
    pub label: Option<String>,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ApplyOpsParams {
    /// Ops of any group, applied in order as one atomic step.
    pub ops: Vec<Op>,
    /// What the step does, for the undo history.
    pub label: String,
    /// Required: the `rev` of the read (or earlier commit) this write is
    /// based on. The write fails, changing nothing, when the project is at
    /// another rev.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

/// The client name for a source label: letters, digits, `-`, `_` and `.`.
fn client_name(raw: Option<String>) -> String {
    let name: String = raw
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(MAX_CLIENT_NAME_CHARS)
        .collect();
    if name.is_empty() {
        return FALLBACK_CLIENT_NAME.to_string();
    }
    name
}

pub(super) fn agent_source(ctx: &RequestContext<RoleServer>) -> Source {
    Source::Agent(client_name(ctx.meta.client_info().map(|info| info.name)))
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct HistoryParams {
    /// Required: the `rev` `get_undo_history` returned. Nothing is undone or
    /// redone when anyone committed since.
    #[schemars(required)]
    pub expected_rev: Option<u64>,
}

/// What the owner is asked before an agent's project op replaces the open
/// project `open_name`; `load_name` names the project a `Load` opens.
fn replace_question(source: &Source, op: &ProjectOp, open_name: &str, load_name: &str) -> String {
    let action = match op {
        ProjectOp::New { name } => format!("create and open a new project \"{name}\""),
        ProjectOp::SaveAs { name } => {
            format!("save a copy of this project as \"{name}\" and open the copy")
        }
        _ => format!("open the project \"{load_name}\""),
    };
    format!(
        "{source} asks to {action} in place of the open project \"{open_name}\". The open project stays saved, but its undo history is cleared."
    )
}

/// What `undo` and `redo` report: the label of the step, or `None` when
/// there was nothing to undo or redo.
#[derive(Debug, Serialize)]
struct HistoryStepResult {
    step: Option<String>,
}

/// The activity kind of a committed batch: a lone file-level project op
/// leaves the open project alone.
fn activity_kind(ops: &[Op]) -> ActivityKind {
    match ops {
        [Op::Project(op)] if !op.replaces_open_project() => ActivityKind::ProjectFile,
        _ => ActivityKind::Commit,
    }
}

/// The ids a commit created and touched, for highlights.
fn changed_ids(result: &CommitResult) -> Vec<String> {
    result
        .touched
        .iter()
        .chain(&result.created)
        .map(ToString::to_string)
        .collect()
}

/// The undo label: the agent's own label, or the distinct op paths.
fn agent_label(label: Option<String>, ops: &[Op]) -> String {
    let summary = label.filter(|l| !l.trim().is_empty()).unwrap_or_else(|| {
        let mut paths: Vec<String> = Vec::new();
        for path in ops.iter().map(Op::path) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        paths.join(", ")
    });
    format!("{AGENT_LABEL_PREFIX}{}", summary.trim())
}

impl AgentServer {
    /// Commit `ops` as the agent at the rev the call names, which write
    /// tools require.
    async fn commit_at_rev(
        &self,
        ctx: &RequestContext<RoleServer>,
        ops: Vec<Op>,
        label: Option<String>,
        expected_rev: Option<u64>,
    ) -> Result<CallToolResult, ErrorData> {
        if expected_rev.is_none() {
            return Ok(tool_error(MISSING_EXPECTED_REV));
        }
        self.commit_as_agent(ctx, ops, label, expected_rev).await
    }

    /// Ask the owner whether `op`, which replaces the open project, may run.
    /// Call it from a blocking task.
    fn owner_allows(&self, source: &Source, op: &ProjectOp) -> Result<(), String> {
        let open_name = self.state.read(|view| view.project.metadata.name.clone());
        let load_name = match op {
            ProjectOp::Load { id } => self
                .state
                .library()
                .ok()
                .and_then(|library| library.read(id).ok())
                .map_or_else(|| id.clone(), |project| project.metadata.name),
            _ => String::new(),
        };
        self.presence
            .ask_owner(&replace_question(source, op, &open_name, &load_name))
            .map_err(|e| format!("nothing was applied: {e}"))
    }

    /// Commit `ops` as the agent. Nothing changes when the project is not
    /// at `expected_rev`, or when the request is cancelled (or the server
    /// stops) before a heavy op's result is swapped in.
    pub(super) async fn commit_as_agent(
        &self,
        ctx: &RequestContext<RoleServer>,
        ops: Vec<Op>,
        label: Option<String>,
        expected_rev: Option<u64>,
    ) -> Result<CallToolResult, ErrorData> {
        self.commit_as(agent_source(ctx), &ctx.ct, ops, label, expected_rev)
            .await
    }

    /// Commit `ops` as `source`, applying nothing when the project is not
    /// at `expected_rev` or when `cancel` fires before a heavy op's result
    /// is swapped in.
    pub(super) async fn commit_as(
        &self,
        source: Source,
        cancel: &CancellationToken,
        ops: Vec<Op>,
        label: Option<String>,
        expected_rev: Option<u64>,
    ) -> Result<CallToolResult, ErrorData> {
        if ops.is_empty() {
            return Ok(tool_error("ops is empty: pass at least one op"));
        }
        if let [Op::Project(op)] = ops.as_slice() {
            if op.replaces_open_project() {
                let (server, asking, op) = (self.clone(), source.clone(), op.clone());
                let allowed = run_blocking(move || server.owner_allows(&asking, &op)).await?;
                if let Err(refused) = allowed {
                    return Ok(tool_error(refused));
                }
            }
        }
        let label = agent_label(label, &ops);
        let kind = activity_kind(&ops);
        let guard = CommitGuard {
            expected_rev,
            cancel: Some(cancel.clone()),
        };
        let result = Arc::clone(&self.state)
            .commit_ops(
                source.clone(),
                label.clone(),
                ops,
                self.roots.access(),
                guard,
            )
            .await;
        match result {
            Ok(result) => {
                let message = label.trim_start_matches(AGENT_LABEL_PREFIX).to_string();
                self.presence
                    .record(&source, kind, message, changed_ids(&result), None);
                json_result(&result)
            }
            Err(e) => Ok(tool_error(e.to_string())),
        }
    }

    /// Undo or redo the newest step on the shared stack, whoever made it,
    /// when the project is still at `expected_rev`.
    fn history_step(
        &self,
        ctx: &RequestContext<RoleServer>,
        redo: bool,
        expected_rev: Option<u64>,
    ) -> Result<CallToolResult, ErrorData> {
        if expected_rev.is_none() {
            return Ok(tool_error(MISSING_EXPECTED_REV));
        }
        let source = agent_source(ctx);
        let step = if redo {
            self.state.redo(&source, expected_rev)
        } else {
            self.state.undo(&source, expected_rev)
        };
        if let Ok(Some(label)) = &step {
            let verb = if redo { "Redo" } else { "Undo" };
            self.presence
                .record(&source, ActivityKind::Commit, format!("{verb}: {label}"), Vec::new(), None);
        }
        respond(step.map(|step| HistoryStepResult { step }))
    }
}

#[tool_router(router = write_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "Edit lines as one undoable step: create, duplicate, delete, show or hide, set name, code, colour, thickness, style, default wait, route sync and turnarounds, build or extend or trim routes, and set segment times, wait times, tracks and platforms. Lines are named line:<uuid>, stations node:<index>@<generation> (read them with list_lines, get_line, list_nodes). Ops in a batch apply in order, so the segment and stop indices of SetSegmentDuration, SetWaitTime, SetTrack and SetPlatform refer to the route as earlier ops in the batch left it. Returns the new rev and the ids of created lines."
    )]
    async fn edit_line(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditLineParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Line).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Edit line schedules as one undoable step: auto or manual mode, auto-schedule fields (train number format, days, frequency, first and last departures, offset lock), and add, update or remove manual departures. Times are seconds after midnight. Returns the new rev."
    )]
    async fn edit_schedule(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditScheduleParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Schedule).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Edit infrastructure as one undoable step: add stations (single, on an edge, or a chain), join nodes with tracks, insert junctions into edges, rename stations (ids stay valid), set passing loops, platforms and default arrival platforms, set an edge's tracks and distance, set junction names and routing rules, add or remove platforms and tracks in bulk, and delete stations, junctions, edges or several nodes. Deleting a station with one track in and one out bypasses it and moves line routes onto the bypass. Nodes are node:<index>@<generation> and edges edge:<index>@<generation> (read them with list_nodes and list_sections); an id from before a node was deleted is rejected as stale. Returns the new rev, created ids and touched ids."
    )]
    async fn edit_infrastructure(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditInfrastructureParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Infra).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Edit the infrastructure layout as one undoable step: move nodes to canvas positions, rotate, align or respace a selection of stations on the 30-unit grid, set label positions, run the automatic layout (all nodes, or only nodes without a position), and turn automatic layout of new nodes on or off. Returns the new rev."
    )]
    async fn edit_layout(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditLayoutParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Layout).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Edit line folders as one undoable step: create (name, CSS colour, optional parent folder), rename or recolour, delete (its lines and subfolders move to its parent), move a line or folder into a folder or to the root, and place a line or folder before or after another (this switches the line list to manual order). Collapsing a folder is not undoable. Folders are folder:<uuid>, lines line:<uuid> (read them with list_folders and list_lines). Returns the new rev and created folder ids."
    )]
    async fn edit_folders(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditFoldersParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Folder).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Edit graph views (time-distance diagrams) as one undoable step: create a view along the path through waypoint nodes, create a view that follows a line's route, or rename a view. Returns the new rev and created view ids (view:<uuid>); the owner opens them as tabs."
    )]
    async fn edit_views(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditViewsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::View).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Edit project settings as one undoable step: track handedness, line sort mode (AddedOrder, Alphabetical, Manual), default node distance (1-20 grid squares), minimum separation and station margin in seconds, and whether same-direction platform conflicts are ignored. Returns the new rev."
    )]
    async fn edit_settings(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditSettingsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Settings).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Set graph display options: conflict markers, block occupancy on hover, and equal or distance-based station spacing. Display options are not undoable. Returns the new rev."
    )]
    async fn edit_legend(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditLegendParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Legend).collect();
        self.commit_at_rev(&ctx, ops, params.label, params.expected_rev)
            .await
    }

    #[tool(
        description = "Import a timetable file into the open project as one undoable step: a NIMBY Rails export (.json; by default builds stations and tracks, lays them out from coordinates, then adds every line with its schedule and NIMBY ids; options pick lines and passes; sidecar_path adds an infrastructure sidecar, schema v1), a CSV timetable (pass the config analyze_csv returns, edited as needed), or a JTrainGraph file (.fpl). ApplySidecar applies a sidecar to the open project: track counts, loops, junctions and block signals per section, platform lengths, and train length, turnaround and fleet per line; lines on split sections keep running over both halves. Paths must be in a folder the owner listed in Settings; files over 256 MiB are refused. Returns the new rev, created line ids, and warnings for sidecar entries that could not be applied."
    )]
    async fn import(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ImportParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.commit_at_rev(
            &ctx,
            vec![Op::Import(params.op)],
            params.label,
            params.expected_rev,
        )
        .await
    }

    #[tool(
        description = "Undo the newest step on the undo stack the owner shares, whoever made it. Read the stack with get_undo_history first and pass its rev as expected_rev: when anyone committed since, nothing is undone and the call fails. Returns the undone step's label, or null when there is nothing to undo."
    )]
    async fn undo(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<HistoryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.history_step(&ctx, false, params.expected_rev)
    }

    #[tool(
        description = "Redo the newest undone step. Pass the rev of get_undo_history as expected_rev: when anyone committed since, nothing is redone and the call fails. Returns its label, or null when there is nothing to redo."
    )]
    async fn redo(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<HistoryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.history_step(&ctx, true, params.expected_rev)
    }

    #[tool(
        description = "Apply ops of any group atomically as one undoable step: all apply or none does. Each op is {\"group\": ..., \"op\": ..., ...fields}. Returns the new rev and the ids of created objects."
    )]
    async fn apply_ops(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ApplyOpsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.commit_at_rev(&ctx, params.ops, Some(params.label), params.expected_rev)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_api::presence::tests::FakeHost;
    use crate::agent_api::read_tools::tests::crowded_single_track;
    use crate::file_access::SharedRoots;
    use crate::project_state::tests::{rev, state_with_events, state_with_library};
    use railgraph_core::models::Project;
    use railgraph_core::ops::{LayoutScope, LineField, ObjectId, SettingsOp};

    #[test]
    fn a_cancelled_request_token_stops_an_agent_heavy_commit() {
        let (state, _events) = state_with_events(crowded_single_track(1));
        let presence = FakeHost::with_windows(&[("main", true)]).presence();
        let server = AgentServer::new(
            Arc::clone(&state),
            SharedRoots::default(),
            Arc::clone(&presence),
        );
        let layout = || {
            vec![Op::Layout(LayoutOp::AutoLayout {
                scope: LayoutScope::All,
                geographic: None,
            })]
        };
        let agent = Source::Agent("railgraph-test".to_string());
        let commit = |cancel: &CancellationToken| {
            let pending = server.commit_as(agent.clone(), cancel, layout(), None, None);
            tauri::async_runtime::block_on(pending).expect("tool result")
        };

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let refused = commit(&cancelled);
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert!(format!("{refused:?}").contains("cancelled"), "{refused:?}");
        state.read(|view| assert_eq!(view.rev, rev(0), "nothing applied"));
        assert!(presence.activity().is_empty(), "nothing logged");

        let applied = commit(&CancellationToken::new());
        assert_eq!(applied.is_error, Some(false), "{applied:?}");
        state.read(|view| assert_eq!(view.rev, rev(1)));
    }

    #[test]
    fn a_refused_question_leaves_the_open_project_and_its_history() {
        let (state, _events, temp) =
            state_with_library(Project::new_with_name("Vestlandet".to_string()));
        let other = Project::new_with_name("Bybanen".to_string());
        temp.library.write(&other).expect("saved");
        let host = FakeHost::with_windows(&[("main", true)]);
        let server = AgentServer::new(Arc::clone(&state), SharedRoots::default(), host.presence());
        let agent = Source::Agent("claude-code".to_string());
        let cancel = CancellationToken::new();
        let commit = |ops: Vec<Op>| {
            let pending = server.commit_as(agent.clone(), &cancel, ops, None, None);
            tauri::async_runtime::block_on(pending).expect("tool result")
        };
        let margin = Op::Settings(SettingsOp::SetStationMargin { seconds: 45 });
        assert_eq!(commit(vec![margin]).is_error, Some(false));
        *host.owner_answer.lock().expect("owner") = Some(false);

        let replacing = [
            ProjectOp::New { name: "Ofotbanen".to_string() },
            ProjectOp::Load { id: other.metadata.id.clone() },
            ProjectOp::SaveAs { name: "Vestlandet copy".to_string() },
        ];
        for op in replacing {
            let refused = commit(vec![Op::Project(op)]);
            assert_eq!(refused.is_error, Some(true), "{refused:?}");
            assert!(format!("{refused:?}").contains("the owner refused"), "{refused:?}");
        }
        state.read(|view| {
            assert_eq!(view.project.metadata.name, "Vestlandet");
            assert_eq!(view.undo.undo_entries().count(), 1, "the history stays");
            assert_eq!(view.rev, rev(1));
        });
        let asked = host.asked.lock().expect("asked").clone();
        assert_eq!(asked.len(), 3);
        assert!(asked[0].contains("\"Ofotbanen\"") && asked[0].contains("\"Vestlandet\""), "{}", asked[0]);
        assert!(asked[1].contains("\"Bybanen\""), "{}", asked[1]);
        assert!(asked.iter().all(|question| question.starts_with("agent:claude-code")));

        let duplicate = ProjectOp::Duplicate {
            id: other.metadata.id.clone(),
            name: "Bybanen copy".to_string(),
        };
        assert_eq!(commit(vec![Op::Project(duplicate)]).is_error, Some(false));
        assert_eq!(host.asked.lock().expect("asked").len(), 3, "a copy asks nothing");

        *host.owner_answer.lock().expect("owner") = Some(true);
        let allowed = commit(vec![Op::Project(ProjectOp::Load { id: other.metadata.id.clone() })]);
        assert_eq!(allowed.is_error, Some(false), "{allowed:?}");
        state.read(|view| assert_eq!(view.project.metadata.name, "Bybanen"));
    }

    #[test]
    fn client_names_are_sanitized_with_a_fallback() {
        assert_eq!(client_name(Some("claude-code".to_string())), "claude-code");
        assert_eq!(
            client_name(Some("Claude Code 2.1".to_string())),
            "ClaudeCode2.1"
        );
        assert_eq!(client_name(Some("  ".to_string())), FALLBACK_CLIENT_NAME);
        assert_eq!(client_name(None), FALLBACK_CLIENT_NAME);
        assert_eq!(
            client_name(Some("x".repeat(200))).len(),
            MAX_CLIENT_NAME_CHARS
        );
    }

    #[test]
    fn labels_default_to_distinct_op_paths() {
        let line = ObjectId::Line(uuid::Uuid::nil());
        let rename = |name: &str| {
            Op::Line(LineOp::SetLineField {
                line,
                field: LineField::Name(name.to_string()),
            })
        };
        let ops = [
            rename("R10"),
            rename("R11"),
            Op::Settings(SettingsOp::SetStationMargin { seconds: 30 }),
        ];
        assert_eq!(
            agent_label(None, &ops),
            "agent: LineOp::SetLineField, SettingsOp::SetStationMargin"
        );
        assert_eq!(
            agent_label(Some("Rename R10".to_string()), &ops),
            "agent: Rename R10"
        );
    }
}

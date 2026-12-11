//! Write MCP tools: ops applied through the shared sequencer as the agent.
//!
//! Each call is one atomic commit and one undo entry labelled
//! `agent: <label>`. The source is `agent:<client name>`, where the client
//! name comes from the request's `_meta` client info (MCP stateless
//! requests carry it there) and is `mcp` when the client sends none.

use std::sync::Arc;

use railgraph_core::ops::{InfraOp, LayoutOp, LineOp, Op, ScheduleOp, Source};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{schemars, tool, tool_router, ErrorData, RoleServer};
use serde::Deserialize;

use super::read_tools::{json_result, tool_error, AgentServer};

/// Prefix of every undo label an agent commit gets.
const AGENT_LABEL_PREFIX: &str = "agent: ";
/// Client name used when a request carries no client info.
const FALLBACK_CLIENT_NAME: &str = "mcp";
/// Longest client name kept in a source label.
const MAX_CLIENT_NAME_CHARS: usize = 64;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditLineParams {
    /// Line ops, applied in order as one atomic step.
    pub ops: Vec<LineOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditScheduleParams {
    /// Schedule ops, applied in order as one atomic step.
    pub ops: Vec<ScheduleOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditInfrastructureParams {
    /// Infrastructure ops, applied in order as one atomic step.
    pub ops: Vec<InfraOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EditLayoutParams {
    /// Layout ops, applied in order as one atomic step.
    pub ops: Vec<LayoutOp>,
    /// What the step does, for the undo history. Default: the op names.
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ApplyOpsParams {
    /// Ops of any group, applied in order as one atomic step.
    pub ops: Vec<Op>,
    /// What the step does, for the undo history.
    pub label: String,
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

fn agent_source(ctx: &RequestContext<RoleServer>) -> Source {
    Source::Agent(client_name(ctx.meta.client_info().map(|info| info.name)))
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
    async fn commit_as_agent(
        &self,
        ctx: &RequestContext<RoleServer>,
        ops: Vec<Op>,
        label: Option<String>,
    ) -> Result<CallToolResult, ErrorData> {
        if ops.is_empty() {
            return Ok(tool_error("ops is empty: pass at least one op"));
        }
        let label = agent_label(label, &ops);
        let result = Arc::clone(&self.state)
            .commit_ops(agent_source(ctx), label, ops)
            .await;
        match result {
            Ok(result) => json_result(&result),
            Err(e) => Ok(tool_error(e.to_string())),
        }
    }
}

#[tool_router(router = write_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "Edit lines as one undoable step: create, duplicate, delete, show or hide, set name, code, colour, thickness, style, default wait, route sync and turnarounds, build or extend or trim routes, and set segment times, wait times, tracks and platforms. Lines are named line:<uuid>, stations node:<index>@<generation> (read them with list_lines, get_line, list_nodes). Returns the new rev and the ids of created lines."
    )]
    async fn edit_line(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<EditLineParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let ops = params.ops.into_iter().map(Op::Line).collect();
        self.commit_as_agent(&ctx, ops, params.label).await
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
        self.commit_as_agent(&ctx, ops, params.label).await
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
        self.commit_as_agent(&ctx, ops, params.label).await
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
        self.commit_as_agent(&ctx, ops, params.label).await
    }

    #[tool(
        description = "Apply ops of any group atomically as one undoable step: all apply or none does. Each op is {\"group\": ..., \"op\": ..., ...fields}. Returns the new rev and the ids of created objects."
    )]
    async fn apply_ops(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ApplyOpsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.commit_as_agent(&ctx, params.ops, Some(params.label))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use railgraph_core::ops::{LineField, ObjectId, SettingsOp};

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

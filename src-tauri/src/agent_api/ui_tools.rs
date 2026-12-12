//! MCP tools for what the owner sees: window UI state, view and app actions
//! sent to a window, and status messages for the activity log.

use std::sync::Arc;

use railgraph_core::ops::ObjectId;
use railgraph_core::ui_actions::{ActivityKind, UiAction, UiState};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{schemars, tool, tool_router, ErrorData, RoleServer};
use serde::{Deserialize, Serialize};

use super::presence::WindowSummary;
use super::read_tools::{respond, run_blocking, AgentServer};
use super::write_tools::agent_source;

/// Longest status message kept, in characters.
const MAX_STATUS_CHARS: usize = 500;

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct GetUiStateParams {
    /// Main window label from `windows`. Default: the focused main window.
    pub window: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UiActionParams {
    /// Main window label from `get_ui_state`. Default: the focused main window.
    pub window: Option<String>,
    /// The view or app action, for example
    /// `{"action": "OpenLineEditor", "line": "line:<uuid>"}`.
    pub action: UiAction,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AgentStatusParams {
    /// What the agent is doing, shown in the sidebar footer and the activity log.
    pub message: String,
    /// The node or section (node:<index>@<generation>, edge:<index>@<generation>)
    /// the agent works on; windows following the agent pan to it.
    pub focus: Option<String>,
}

#[derive(Debug, Serialize)]
struct UiStateResult {
    window: String,
    /// `None` until the window has reported its state.
    state: Option<UiState>,
    windows: Vec<WindowSummary>,
}

#[derive(Debug, Serialize)]
struct UiActionResult {
    window: String,
    action: &'static str,
}

#[derive(Debug, Serialize)]
struct StatusResult {
    seq: u64,
}

/// The status message, trimmed and cut to [`MAX_STATUS_CHARS`].
fn status_message(message: &str) -> Result<String, String> {
    let message: String = message.trim().chars().take(MAX_STATUS_CHARS).collect();
    if message.is_empty() {
        return Err("message must not be empty".to_string());
    }
    Ok(message)
}

fn parse_focus(focus: Option<&str>) -> Result<Option<String>, String> {
    let Some(text) = focus else { return Ok(None) };
    match text.parse::<ObjectId>() {
        Ok(id @ (ObjectId::Node(..) | ObjectId::Edge(..))) => Ok(Some(id.to_string())),
        Ok(other) => Err(format!("focus {other} is not a node or section id")),
        Err(e) => Err(format!("focus: {e}")),
    }
}

impl AgentServer {
    fn ui_state(&self, window: Option<&str>) -> Result<UiStateResult, String> {
        let window = self.presence.resolve_window(window)?;
        Ok(UiStateResult {
            state: self.presence.ui_state(&window),
            windows: self.presence.windows(),
            window,
        })
    }
}

#[tool_router(router = ui_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "What a main window shows: active tab and open tabs, viewport, infrastructure edit mode and selection, open editors, day filter, time marker, sidebar and Follow agent. Also lists the open main windows."
    )]
    async fn get_ui_state(
        &self,
        Parameters(params): Parameters<GetUiStateParams>,
    ) -> Result<CallToolResult, ErrorData> {
        respond(self.ui_state(params.window.as_deref()))
    }

    #[tool(
        description = "Do a view or app action in a main window, as the owner would: switch, add, close, reorder or move tabs, pan, zoom, reset the view, filter by day, move the time marker, open editors and windows (line, station, track, add station, settings, project manager, conflict list, display options), select nodes, set the infrastructure edit mode, go to a conflict, and rebind shortcuts. Changes no project data (use the edit tools for that); update checks and crash reporting are the owner's only. The window switches to the tab the action needs. Waits up to 2 s for the window to confirm. Returns the window it ran in; an unknown window, an error the window reports, or no confirmation in time is an error."
    )]
    async fn ui_action(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<UiActionParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let action = params.action.name();
        let (presence, source) = (Arc::clone(&self.presence), agent_source(&ctx));
        let sent = run_blocking(move || {
            presence.send_action(&source, params.window.as_deref(), params.action)
        })
        .await?
        .map(|window| UiActionResult { window, action });
        respond(sent)
    }

    #[tool(
        description = "Tell the owner what you are doing: the message shows in the sidebar footer and the activity log, and windows following the agent pan to focus (a node or section id)."
    )]
    async fn agent_status(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<AgentStatusParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let entry = status_message(&params.message).and_then(|message| {
            let focus = parse_focus(params.focus.as_deref())?;
            Ok(self.presence.record(
                &agent_source(&ctx),
                ActivityKind::Status,
                message,
                Vec::new(),
                focus,
            ))
        });
        respond(entry.map(|entry| StatusResult { seq: entry.seq }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_messages_are_trimmed_and_capped() {
        assert_eq!(status_message("  checking R10  "), Ok("checking R10".to_string()));
        assert!(status_message("   ").is_err());
        assert_eq!(
            status_message(&"x".repeat(MAX_STATUS_CHARS * 2)).map(|m| m.len()),
            Ok(MAX_STATUS_CHARS)
        );
    }

    #[test]
    fn focus_must_be_a_node_or_section() {
        assert_eq!(parse_focus(None), Ok(None));
        assert_eq!(parse_focus(Some("edge:3@1")), Ok(Some("edge:3@1".to_string())));
        assert!(parse_focus(Some(&format!("line:{}", uuid::Uuid::nil()))).is_err());
        assert!(parse_focus(Some("nonsense")).is_err());
    }
}

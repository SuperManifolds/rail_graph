//! MCP tools for project files, the trash and file analysis. Project ops run
//! through the shared sequencer as the agent; paths must sit under the
//! owner's agent file folders.

use railgraph_core::import::csv::analyze_csv;
use railgraph_core::ops::{FileSource, Op, ProjectOp};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{schemars, tool, tool_router, ErrorData, RoleServer};
use serde::{Deserialize, Serialize};

use super::read_tools::{json_result, respond, run_blocking, AgentServer};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ManageProjectsParams {
    /// One project op. Ids are the project ids `list_projects` returns.
    pub op: ProjectOp,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ExportProjectParams {
    /// Project id from `list_projects`. Default: the open project.
    pub id: Option<String>,
    /// Target `.rgproject` path in a folder the owner listed in Settings.
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RestoreFromTrashParams {
    /// The `entry` of a project in `list_trash`.
    pub entry: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AnalyzeCsvParams {
    /// CSV path in a folder the owner listed in Settings.
    pub path: String,
}

/// A saved project as `list_projects` reports it.
#[derive(Debug, Serialize)]
struct ProjectEntry {
    id: String,
    name: String,
    updated_at: String,
    /// Whether this is the project open in the app.
    open: bool,
}

/// The file name without its extension.
fn file_stem(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_string)
}

impl AgentServer {
    fn projects(&self) -> Result<Vec<ProjectEntry>, String> {
        let open_id = self.state.read(|view| view.project.metadata.id.clone());
        let library = self.state.library().map_err(|e| e.to_string())?;
        let mut projects: Vec<ProjectEntry> = library
            .list()?
            .into_iter()
            .map(|metadata| ProjectEntry {
                open: metadata.id == open_id,
                id: metadata.id,
                name: metadata.name,
                updated_at: metadata.updated_at,
            })
            .collect();
        projects.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(projects)
    }
}

#[tool_router(router = project_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(description = "Saved projects with ids, names, last change and which one is open in the app.")]
    async fn list_projects(&self) -> Result<CallToolResult, ErrorData> {
        respond(self.projects().map(|projects| serde_json::json!({ "projects": projects })))
    }

    #[tool(description = "Deleted projects in the trash, newest first, with the entry restore_from_trash takes. Entries are purged after 30 days.")]
    async fn list_trash(&self) -> Result<CallToolResult, ErrorData> {
        let trash = self
            .state
            .library()
            .map_err(|e| e.to_string())
            .and_then(crate::library::ProjectLibrary::list_trash);
        respond(trash.map(|entries| serde_json::json!({ "trash": entries })))
    }

    #[tool(
        description = "Read a CSV timetable and suggest its column mapping: the config import takes for ImportCsv. Check and edit the column types before importing. The path must be in a folder the owner listed in Settings."
    )]
    async fn analyze_csv(
        &self,
        Parameters(params): Parameters<AnalyzeCsvParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let access = self.roots.access();
        let analysis = run_blocking(move || {
            let bytes = access.read(&params.path).map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&bytes);
            analyze_csv(&text, file_stem(&params.path))
                .ok_or_else(|| format!("{} is not a CSV timetable", params.path))
        })
        .await?;
        match analysis {
            Ok(config) => json_result(&config),
            Err(message) => respond::<()>(Err(message)),
        }
    }

    #[tool(
        description = "Manage project files with one op: New {name} and Load {id} open a project, SaveAs {name} saves a copy of the open project and opens it (these three clear the undo history and switch every window, so the app asks the owner first and the call waits up to 2 minutes for the answer; a refusal or no answer is an error and changes nothing), Duplicate {id, name} and ImportProjectFile {path} add saved projects, ExportProjectFile {id, path} writes a .rgproject file (through a temporary file, keeping a file it replaces in the trash for 30 days), DeleteProject {id} moves a project to the trash for 30 days (the open project can't be deleted), RestoreFromTrash {entry} brings it back. Paths must be in a folder the owner listed in Settings. Returns the rev and the project ids created or touched."
    )]
    async fn manage_projects(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ManageProjectsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.commit_as_agent(&ctx, vec![Op::Project(params.op)], None, None)
            .await
    }

    #[tool(
        description = "Write a saved project (default: the open one) to a .rgproject file in a folder the owner listed in Settings, through a temporary file beside it. A file it replaces is kept in the app's trash for 30 days."
    )]
    async fn export_project(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<ExportProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = params
            .id
            .unwrap_or_else(|| self.state.read(|view| view.project.metadata.id.clone()));
        let op = ProjectOp::ExportProjectFile {
            id,
            path: params.path,
        };
        self.commit_as_agent(&ctx, vec![Op::Project(op)], None, None)
            .await
    }

    #[tool(description = "Put a deleted project back among the saved projects. Returns its project id.")]
    async fn restore_from_trash(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<RestoreFromTrashParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let op = ProjectOp::RestoreFromTrash {
            entry: params.entry,
        };
        self.commit_as_agent(&ctx, vec![Op::Project(op)], None, None)
            .await
    }
}

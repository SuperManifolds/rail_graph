use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use railgraph_core::auto_layout;
use railgraph_core::models::{Project, ProjectMetadata};
use railgraph_core::ops::{Op, ProjectField, Source};
use tauri::ipc::{InvokeBody, Request, Response};
use tauri::Manager;

use crate::conflicts::{self, ConflictInput};
use crate::project_state;

/// Get the projects directory, creating it if needed.
fn projects_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data dir: {e}"))?;
    let dir = data_dir.join("projects");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create projects dir: {e}"))?;
    Ok(dir)
}

/// Path of a project file. The id must be a UUID, so it cannot leave the
/// projects directory.
fn project_path(app: &tauri::AppHandle, id: &str) -> Result<PathBuf, String> {
    let id = uuid::Uuid::parse_str(id).map_err(|_| format!("Invalid project id: {id}"))?;
    Ok(projects_dir(app)?.join(format!("{id}.rgproject")))
}

fn config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data dir: {e}"))?;
    std::fs::create_dir_all(&data_dir)
        .map_err(|e| format!("Failed to create data dir: {e}"))?;
    Ok(data_dir.join("config.json"))
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct AppConfig {
    current_project_id: Option<String>,
}

fn load_config(app: &tauri::AppHandle) -> AppConfig {
    let Ok(path) = config_path(app) else {
        return AppConfig::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(app: &tauri::AppHandle, config: &AppConfig) -> Result<(), String> {
    let path = config_path(app)?;
    let json = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    std::fs::write(path, json).map_err(|e| format!("Failed to write config: {e}"))
}

// --- Storage Commands ---

/// Save project bytes to filesystem.
/// Expects raw msgpack bytes in the request body with project ID in the `id` header.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn save_project(app: tauri::AppHandle, request: Request<'_>) -> Result<(), String> {
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected raw binary body".into());
    };
    let id = request
        .headers()
        .get("id")
        .and_then(|v| v.to_str().ok())
        .ok_or("Missing project ID header")?;

    let path = project_path(&app, id)?;
    std::fs::write(path, bytes).map_err(|e| format!("Failed to write project: {e}"))
}

/// Load project bytes from filesystem. Returns raw msgpack bytes.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn load_project(app: tauri::AppHandle, id: String) -> Result<Response, String> {
    let path = project_path(&app, &id)?;
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read project: {e}"))?;
    Ok(Response::new(bytes))
}

/// Delete a project from filesystem.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn delete_project(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let path = project_path(&app, &id)?;
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| format!("Failed to delete project: {e}"))?;
    }
    Ok(())
}

/// List all saved projects.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn list_projects(app: tauri::AppHandle) -> Result<Vec<ProjectMetadata>, String> {
    let dir = projects_dir(&app)?;
    let mut projects = Vec::new();

    let entries =
        std::fs::read_dir(&dir).map_err(|e| format!("Failed to read projects dir: {e}"))?;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "rgproject") {
            continue;
        }
        let Some(metadata) = read_project_metadata(&path) else {
            continue;
        };
        projects.push(metadata);
    }

    Ok(projects)
}

fn read_project_metadata(path: &std::path::Path) -> Option<ProjectMetadata> {
    let bytes = std::fs::read(path).ok()?;
    let project = Project::from_bytes(&bytes).ok()?;
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    let updated_at = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| {
            let datetime: chrono::DateTime<chrono::Utc> = t.into();
            datetime.to_rfc3339()
        })
        .unwrap_or_default();

    Some(ProjectMetadata {
        id,
        name: project.metadata.name,
        created_at: updated_at.clone(),
        updated_at,
    })
}

/// Get the current project ID.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn get_current_project_id(app: tauri::AppHandle) -> Option<String> {
    load_config(&app).current_project_id
}

/// Set the current project ID.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn set_current_project_id(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let mut config = load_config(&app);
    config.current_project_id = Some(id);
    save_config(&app, &config)
}

// --- Helpers exposed for main.rs startup ---

pub fn projects_dir_internal(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    projects_dir(app)
}

pub fn get_current_project_id_internal(app: &tauri::AppHandle) -> Option<String> {
    load_config(app).current_project_id
}

// --- Compute Commands ---

/// Detect conflicts in the canonical project between the given lines.
/// Returns raw msgpack `Vec<Conflict>`. The project is cloned under the lock
/// and the detection runs after it is released.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn detect_conflicts(
    state: tauri::State<'_, crate::AppState>,
    visible_line_ids: Vec<uuid::Uuid>,
    day_filter: Option<String>,
    view_edge_filter: Option<Vec<usize>>,
) -> Result<Response, String> {
    let day_filter: Option<chrono::Weekday> = match day_filter {
        Some(day) => Some(day.parse().map_err(|_| format!("Invalid day: {day}"))?),
        None => None,
    };
    let input = state.project.read(|view| ConflictInput::from_project(view.project));
    let line_ids: HashSet<uuid::Uuid> = visible_line_ids.into_iter().collect();

    let result = tauri::async_runtime::spawn_blocking(move || {
        let report = conflicts::detect(
            &input,
            &line_ids,
            day_filter,
            view_edge_filter.as_deref(),
            conflicts::JourneyOrder::AsGenerated,
        );
        rmp_serde::to_vec(&report.conflicts)
            .map_err(|e| format!("Failed to serialize conflicts: {e}"))
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))??;

    Ok(Response::new(result))
}

/// Compute auto-layout positions for the graph.
/// Expects raw msgpack bytes of `LayoutRequest`.
/// Returns raw msgpack `HashMap<usize, (f64, f64)>` of node positions.
#[tauri::command]
pub async fn compute_auto_layout(request: Request<'_>) -> Result<Response, String> {
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected raw binary body".into());
    };
    let bytes = bytes.clone();

    let result = tauri::async_runtime::spawn_blocking(move || {
        #[derive(serde::Deserialize)]
        struct LayoutRequest {
            graph: railgraph_core::models::RailwayGraph,
            geo_hints: Option<auto_layout::GeographicHints>,
            settings: railgraph_core::models::ProjectSettings,
            height: f64,
        }

        let req: LayoutRequest = rmp_serde::from_slice(&bytes)
            .map_err(|e| format!("Failed to deserialize layout request: {e}"))?;

        // The only caller is the post-import layout, which keeps stations the
        // user has already arranged.
        let mut graph = req.graph;
        auto_layout::apply_layout(
            &mut graph,
            req.height,
            &req.settings,
            req.geo_hints.as_ref(),
            auto_layout::LayoutPinning::PreservePositioned,
        );

        let positions: HashMap<usize, (f64, f64)> = graph
            .graph
            .node_indices()
            .filter_map(|idx| {
                let (x, y) = graph.graph.node_weight(idx)?.position()?;
                Some((idx.index(), (x, y)))
            })
            .collect();

        rmp_serde::to_vec(&positions)
            .map_err(|e| format!("Failed to serialize positions: {e}"))
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))??;

    Ok(Response::new(result))
}

// --- Backend-Managed Project State ---

fn source_header(request: &Request<'_>) -> Source {
    let label = request
        .headers()
        .get("source")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown");
    Source::parse(label)
}

/// Legacy whole-field write from a window (kind `field-write`).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn update_field(
    state: tauri::State<'_, crate::AppState>,
    request: Request<'_>,
) -> Result<(), String> {
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected raw binary body".into());
    };
    let field = request
        .headers()
        .get("field")
        .and_then(|v| v.to_str().ok())
        .ok_or("Missing field header")?;
    let field = ProjectField::from_name(field).ok_or_else(|| format!("Unknown field: {field}"))?;
    state
        .project
        .write_field(&source_header(&request), field, bytes)
        .map(|_| ())
}

/// The full project state for window start-up: the current rev as 8
/// little-endian bytes, then the versioned project bytes.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn load_project_state(state: tauri::State<'_, crate::AppState>) -> Result<Response, String> {
    let (rev, project_bytes) = state.project.snapshot_bytes()?;
    let mut bytes = Vec::with_capacity(project_bytes.len() + std::mem::size_of::<u64>());
    bytes.extend_from_slice(&rev.to_le_bytes());
    bytes.extend_from_slice(&project_bytes);
    Ok(Response::new(bytes))
}

/// Replace the canonical project and make it the current project.
fn replace_and_select(
    app: &tauri::AppHandle,
    state: &crate::AppState,
    source: &Source,
    project: Project,
) -> Result<(), String> {
    let id = project.metadata.id.clone();
    state.project.replace(source, project)?;
    let mut config = load_config(app);
    config.current_project_id = Some(id);
    save_config(app, &config)
}

/// Replace the entire project (for project load/import).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn replace_project(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    request: Request<'_>,
) -> Result<(), String> {
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected raw binary body".into());
    };
    let project = Project::from_bytes(bytes).map_err(|e| format!("Deserialize: {e}"))?;
    replace_and_select(&app, &state, &source_header(&request), project)
}

/// Save a copy of the canonical project under a new name and id, then switch
/// to it. Returns the new project id.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn save_project_as(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
    name: String,
) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Project name cannot be empty".to_string());
    }
    let mut project = state.project.read(|view| view.project.clone());
    project.metadata.name = name.to_string();
    project.metadata.id = uuid::Uuid::new_v4().to_string();
    project.metadata.created_at = chrono::Utc::now().to_rfc3339();
    project.metadata.updated_at.clone_from(&project.metadata.created_at);
    let id = project.metadata.id.clone();
    let bytes = project.serialize_to_bytes()?;
    std::fs::write(project_path(&app, &id)?, bytes)
        .map_err(|e| format!("Failed to write project: {e}"))?;
    replace_and_select(&app, &state, &Source::parse(window.label()), project)?;
    Ok(id)
}

/// Result of `apply_ops`.
#[derive(serde::Serialize)]
pub struct CommitResultDto {
    rev: u64,
    created: Vec<String>,
}

/// Apply a batch of ops atomically as one undo step labelled `label`. Heavy
/// ops run on a clone in a blocking task, outside the project lock.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn apply_ops(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
    ops: Vec<Op>,
    label: String,
) -> Result<CommitResultDto, String> {
    let source = Source::parse(window.label());
    let project_state = std::sync::Arc::clone(&state.project);
    let result = if ops.iter().any(project_state::is_heavy) {
        tauri::async_runtime::spawn_blocking(move || {
            project_state.commit_on_clone(&source, &label, |project| {
                project_state::apply_all(project, &ops)
            })
        })
        .await
        .map_err(|e| format!("Task join error: {e}"))?
    } else {
        project_state.commit(&source, &label, &ops)
    };
    let result = result.map_err(|e| e.to_string())?;
    Ok(CommitResultDto {
        rev: result.rev,
        created: result.created.iter().map(ToString::to_string).collect(),
    })
}

/// Undo the newest change. Returns its label, or `None` when there is
/// nothing to undo.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn undo(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Option<String>, String> {
    state.project.undo(&Source::parse(window.label()))
}

/// Redo the newest undone change. Returns its label, or `None`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn redo(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Option<String>, String> {
    state.project.redo(&Source::parse(window.label()))
}

/// Save per-window metadata (viewport states, window layouts) into the project.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn save_window_metadata(
    state: tauri::State<'_, crate::AppState>,
    window_layouts: String,
    viewport_states: String,
) -> Result<(), String> {
    let layouts: Vec<railgraph_core::models::WindowLayout> =
        serde_json::from_str(&window_layouts)
            .map_err(|e| format!("Deserialize layouts: {e}"))?;
    let viewports: HashMap<String, railgraph_core::models::ViewportState> =
        serde_json::from_str(&viewport_states)
            .map_err(|e| format!("Deserialize viewports: {e}"))?;
    state.project.update_window_metadata(layouts, &viewports);
    Ok(())
}

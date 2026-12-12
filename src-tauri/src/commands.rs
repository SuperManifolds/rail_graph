use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use railgraph_core::import::csv::{analyze_csv, CsvImportConfig};
use railgraph_core::import::nimby::{parse_nimby_json, NimbyImportData};
use railgraph_core::models::ProjectMetadata;
use railgraph_core::ops::{FileSource, Op, Source};
use railgraph_core::ui_actions::{ActivityEntry, UiState, ISSUE_TRACKER_URL};
use tauri::ipc::Response;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::conflicts::{self, ConflictInput};
use crate::file_access::FileAccess;
use crate::library::TrashEntry;
use crate::project_state::{CommitGuard, CommitResult, ProjectState};

// --- Storage Commands ---

/// Run `f` on the project state in a blocking task, so a command that
/// waits for the project lock (held through a commit and its hooks) or reads
/// files never holds up the main thread.
async fn on_project_state<T: Send + 'static>(
    state: &crate::AppState,
    f: impl FnOnce(&ProjectState) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let project = Arc::clone(&state.project);
    tauri::async_runtime::spawn_blocking(move || f(&project))
        .await
        .map_err(|e| format!("Task join error: {e}"))?
}

/// List all saved projects.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn list_projects(state: tauri::State<'_, crate::AppState>) -> Result<Vec<ProjectMetadata>, String> {
    on_project_state(&state, |project| project.library().map_err(|e| e.to_string())?.list()).await
}

/// Projects in the trash, newest first.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn list_trash(state: tauri::State<'_, crate::AppState>) -> Result<Vec<TrashEntry>, String> {
    state.project.library().map_err(|e| e.to_string())?.list_trash()
}

/// Get the current project ID.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn get_current_project_id(state: tauri::State<'_, crate::AppState>) -> Option<String> {
    state.project.library().ok()?.current_id()
}

/// Set the current project ID.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn set_current_project_id(state: tauri::State<'_, crate::AppState>, id: String) -> Result<(), String> {
    state.project.library().map_err(|e| e.to_string())?.set_current_id(&id)
}

// --- Import files (the owner picks them in a dialog) ---

/// File name without its extension.
fn file_stem(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_string)
}

fn read_owner_text(path: &str) -> Result<String, String> {
    let bytes = FileAccess::Owner.read(path).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Let the owner pick a file to open. `extensions` filter the dialog;
/// returns `None` when the dialog is cancelled.
#[tauri::command]
pub async fn pick_open_file(
    app: tauri::AppHandle,
    title: String,
    extensions: Vec<String>,
) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let extensions: Vec<&str> = extensions.iter().map(String::as_str).collect();
        let picked = app
            .dialog()
            .file()
            .set_title(title)
            .add_filter("Supported files", &extensions)
            .blocking_pick_file();
        picked
            .map(|path| path.into_path().map(|path| path.to_string_lossy().into_owned()))
            .transpose()
            .map_err(|e| format!("Unsupported file: {e}"))
    })
    .await
    .map_err(|e| format!("File picker failed: {e}"))?
}

/// Let the owner pick where to save a file; returns `None` when cancelled.
#[tauri::command]
pub async fn pick_save_file(
    app: tauri::AppHandle,
    title: String,
    file_name: String,
    extensions: Vec<String>,
) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let extensions: Vec<&str> = extensions.iter().map(String::as_str).collect();
        let picked = app
            .dialog()
            .file()
            .set_title(title)
            .set_file_name(file_name)
            .add_filter("Supported files", &extensions)
            .blocking_save_file();
        picked
            .map(|path| path.into_path().map(|path| path.to_string_lossy().into_owned()))
            .transpose()
            .map_err(|e| format!("Unsupported file: {e}"))
    })
    .await
    .map_err(|e| format!("File picker failed: {e}"))?
}

/// The stations, lines and schedules of a NIMBY Rails export the owner
/// picked, for the import window.
#[tauri::command]
pub async fn read_nimby_file(path: String) -> Result<NimbyImportData, String> {
    tauri::async_runtime::spawn_blocking(move || parse_nimby_json(&read_owner_text(&path)?))
        .await
        .map_err(|e| format!("Task join error: {e}"))?
}

/// The suggested column mapping of a CSV file the owner picked.
#[tauri::command]
pub async fn analyze_csv_file(path: String) -> Result<CsvImportConfig, String> {
    tauri::async_runtime::spawn_blocking(move || {
        analyze_csv(&read_owner_text(&path)?, file_stem(&path)).ok_or_else(|| format!("{path} is not a CSV timetable"))
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))?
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
            railgraph_core::conflict::DEFAULT_MAX_CONFLICTS,
        );
        rmp_serde::to_vec(&report.conflicts)
            .map_err(|e| format!("Failed to serialize conflicts: {e}"))
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))??;

    Ok(Response::new(result))
}

// --- Backend-Managed Project State ---

/// The full project state for window start-up: the current rev as 8
/// little-endian bytes, the length of the id generations as 8 little-endian
/// bytes, the generations as `MessagePack`, then the versioned project bytes.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn load_project_state(state: tauri::State<'_, crate::AppState>) -> Result<Response, String> {
    let (rev, generations, project_bytes) =
        on_project_state(&state, ProjectState::snapshot_bytes).await?;
    let generations = rmp_serde::to_vec(&generations)
        .map_err(|e| format!("Failed to serialize id generations: {e}"))?;
    let generations_len = u64::try_from(generations.len())
        .map_err(|_| "Id generations too large".to_string())?;
    let mut bytes = Vec::with_capacity(
        2 * std::mem::size_of::<u64>() + generations.len() + project_bytes.len(),
    );
    bytes.extend_from_slice(&rev.to_le_bytes());
    bytes.extend_from_slice(&generations_len.to_le_bytes());
    bytes.extend_from_slice(&generations);
    bytes.extend_from_slice(&project_bytes);
    Ok(Response::new(bytes))
}

/// Apply a batch of ops atomically as one undo step labelled `label`, with
/// the calling window as the source. Heavy ops run on a clone in a blocking
/// task, outside the project lock. Paths in the ops come from the owner's
/// file dialogs, so any file may be read or written.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn apply_ops(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
    ops: Vec<Op>,
    label: String,
) -> Result<CommitResult, String> {
    let source = Source::parse(window.label());
    Arc::clone(&state.project)
        .commit_ops(source, label, ops, FileAccess::Owner, CommitGuard::default())
        .await
        .map_err(|e| e.to_string())
}

/// Undo the newest change. Returns its label, or `None` when there is
/// nothing to undo.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn undo(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Option<String>, String> {
    let source = Source::parse(window.label());
    on_project_state(&state, move |project| project.undo(&source)).await
}

/// Redo the newest undone change. Returns its label, or `None`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn redo(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
) -> Result<Option<String>, String> {
    let source = Source::parse(window.label());
    on_project_state(&state, move |project| project.redo(&source)).await
}

/// Save per-window metadata (viewport states, window layouts) into the project.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn save_window_metadata(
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
    on_project_state(&state, move |project| {
        project.update_window_metadata(layouts, &viewports);
        Ok(())
    })
    .await
}

// --- Presence and app actions ---

/// Store what the calling main window shows, for the agent's `get_ui_state`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn report_ui_state(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
    ui_state: UiState,
) {
    state.presence.report(window.label(), ui_state);
}

/// The agent activity log, oldest first.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn agent_activity(state: tauri::State<'_, crate::AppState>) -> Vec<ActivityEntry> {
    state.presence.activity()
}

/// Check for updates and offer to install one, as the menu item does.
#[tauri::command]
pub fn check_for_updates(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        crate::updates::check_interactive(&app).await;
    });
}

/// Open the issue tracker in the browser.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn open_issue_tracker(app: tauri::AppHandle) -> Result<(), String> {
    app.opener()
        .open_url(ISSUE_TRACKER_URL, None::<&str>)
        .map_err(|e| format!("Could not open the issue tracker: {e}"))
}

//! The agent API: an MCP server inside the app, off by default.
//!
//! The owner enables it from Settings > Application or the "Agent API" menu
//! item. It binds 127.0.0.1 only and requires a bearer token, which is kept in
//! the settings store and never logged.

mod auth;
mod dto;
mod export_tools;
#[cfg(test)]
mod parity;
pub mod presence;
mod project_tools;
mod read_tools;
pub mod server;
mod solver_tools;
mod ui_tools;
mod write_tools;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use railgraph_core::ui_actions::AGENT_API_STATUS_EVENT;
use serde::Serialize;
use tauri::menu::CheckMenuItem;
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_store::StoreExt;

use crate::crash_reporting::SETTINGS_STORE;
use crate::file_access::SharedRoots;
use crate::project_state::ProjectState;

/// Port used until the owner picks another.
pub const AGENT_API_DEFAULT_PORT: u16 = 47321;
const ENABLED_KEY: &str = "agent_api_enabled";
const PORT_KEY: &str = "agent_api_port";
const TOKEN_KEY: &str = "agent_api_token";
/// Folders the agent may read from and write to (empty: no file access).
const FILE_ROOTS_KEY: &str = "agent_file_roots";
/// Server name in the suggested `claude mcp add` command.
const MCP_SERVER_NAME: &str = "railgraph";

/// Start/stop control of the server, plus the menu item that mirrors it and
/// the folders the agent may use for files.
#[derive(Default)]
pub struct AgentApi {
    running: Mutex<Option<server::ServerHandle>>,
    menu_item: Mutex<Option<CheckMenuItem<Wry>>>,
    file_roots: SharedRoots,
    /// Held while the server starts or stops, so those never overlap.
    lifecycle: tauri::async_runtime::Mutex<()>,
    /// Why the last start failed, until a start succeeds or the API stops.
    last_error: Mutex<Option<String>>,
    /// The token the running server requires.
    token: auth::SharedToken,
}

/// What Settings shows about the agent API.
#[derive(Debug, Clone, Serialize)]
pub struct AgentApiStatus {
    pub enabled: bool,
    pub running: bool,
    pub port: u16,
    pub url: String,
    pub error: Option<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn store_value(app: &AppHandle, key: &str) -> Option<serde_json::Value> {
    app.store(SETTINGS_STORE).ok()?.get(key)
}

fn save_store_value(app: &AppHandle, key: &str, value: serde_json::Value) -> Result<(), String> {
    let store = app
        .store(SETTINGS_STORE)
        .map_err(|e| format!("Could not open the settings store: {e}"))?;
    store.set(key, value);
    store
        .save()
        .map_err(|e| format!("Could not save the settings store: {e}"))
}

fn stored_enabled(app: &AppHandle) -> bool {
    store_value(app, ENABLED_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn stored_port(app: &AppHandle) -> u16 {
    store_value(app, PORT_KEY)
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok())
        .filter(|&port| port != 0)
        .unwrap_or(AGENT_API_DEFAULT_PORT)
}

/// The stored token, generated and stored on first use.
fn stored_token(app: &AppHandle) -> Result<String, String> {
    if let Some(token) = store_value(app, TOKEN_KEY).and_then(|v| v.as_str().map(str::to_string)) {
        return Ok(token);
    }
    let token = auth::generate_token();
    save_store_value(app, TOKEN_KEY, serde_json::Value::String(token.clone()))?;
    Ok(token)
}

fn stored_file_roots(app: &AppHandle) -> Vec<String> {
    store_value(app, FILE_ROOTS_KEY)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Store the agent's file folders and hand them to the running server.
fn save_file_roots(app: &AppHandle, roots: &[String]) -> Result<(), String> {
    save_store_value(app, FILE_ROOTS_KEY, serde_json::Value::from(roots.to_vec()))?;
    load_file_roots(app);
    Ok(())
}

/// Give the agent the file folders the owner listed in Settings.
pub fn load_file_roots(app: &AppHandle) {
    let roots = stored_file_roots(app).into_iter().map(PathBuf::from).collect();
    app.state::<crate::AppState>().agent_api.file_roots.set(roots);
}

fn endpoint_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}{}", server::MCP_PATH)
}

fn project_state(app: &AppHandle) -> Arc<ProjectState> {
    Arc::clone(&app.state::<crate::AppState>().project)
}

impl AgentApi {
    /// Keep `item` checked while the server runs.
    pub fn set_menu_item(&self, item: CheckMenuItem<Wry>) {
        *lock(&self.menu_item) = Some(item);
    }

    fn sync_menu(&self) {
        let running = self.is_running();
        if let Some(item) = lock(&self.menu_item).as_ref() {
            if let Err(e) = item.set_checked(running) {
                log::warn!("Could not update the Agent API menu item: {e}");
            }
        }
    }

    fn is_running(&self) -> bool {
        lock(&self.running).is_some()
    }

    /// The port the running server listens on.
    fn running_port(&self) -> Option<u16> {
        lock(&self.running)
            .as_ref()
            .map(|handle| handle.addr.port())
    }

    /// Stop the server and wait until its listener is closed.
    async fn stop(&self) {
        let handle = lock(&self.running).take();
        if let Some(handle) = handle {
            handle.stop_and_wait().await;
            log::info!("Agent API stopped");
        }
        *lock(&self.last_error) = None;
    }

    /// Start the server on the stored port. Nothing happens when it already
    /// runs there; on another port it stops first and waits for the old
    /// listener to close. A failure is kept for the status.
    async fn start(&self, app: &AppHandle) -> Result<(), String> {
        let port = stored_port(app);
        if self.running_port() == Some(port) {
            return Ok(());
        }
        self.stop().await;
        let started = match stored_token(app) {
            Ok(token) => {
                self.token.set(&token);
                server::start(
                    project_state(app),
                    self.file_roots.clone(),
                    Arc::clone(&app.state::<crate::AppState>().presence),
                    port,
                    self.token.clone(),
                )
                .await
            }
            Err(e) => Err(e),
        };
        match started {
            Ok(handle) => {
                *lock(&self.running) = Some(handle);
                Ok(())
            }
            Err(e) => {
                *lock(&self.last_error) = Some(e.clone());
                Err(e)
            }
        }
    }

    fn status(&self, app: &AppHandle, error: Option<String>) -> AgentApiStatus {
        let port = stored_port(app);
        let bound = lock(&self.running).as_ref().map(|handle| handle.addr);
        AgentApiStatus {
            enabled: stored_enabled(app),
            running: bound.is_some(),
            port,
            url: bound.map_or_else(
                || endpoint_url(port),
                |addr| format!("http://{addr}{}", server::MCP_PATH),
            ),
            error: error.or_else(|| lock(&self.last_error).clone()),
        }
    }

    /// Update the menu item and send the status to every window, so an open
    /// Settings follows the server. Returns the status sent.
    fn publish(&self, app: &AppHandle, error: Option<String>) -> AgentApiStatus {
        self.sync_menu();
        let status = self.status(app, error);
        if let Err(e) = app.emit(AGENT_API_STATUS_EVENT, &status) {
            log::warn!("Could not send the Agent API status: {e}");
        }
        status
    }

    /// Turn the server on or off and remember the choice. A failed start is
    /// reported in the status and leaves the API off.
    async fn set_enabled(&self, app: &AppHandle, enabled: bool) -> AgentApiStatus {
        let lifecycle = self.lifecycle.lock().await;
        let result = if enabled {
            self.start(app).await
        } else {
            self.stop().await;
            Ok(())
        };
        drop(lifecycle);
        let error = result.err();
        let stored = enabled && error.is_none();
        let save_error = save_store_value(app, ENABLED_KEY, serde_json::Value::Bool(stored)).err();
        self.publish(app, error.or(save_error))
    }
}

impl AgentApi {
    /// Store a new token and require it at once; the old one stops working,
    /// also on a running server.
    async fn regenerate_token(&self, app: &AppHandle) -> Result<(), String> {
        let lifecycle = self.lifecycle.lock().await;
        let token = auth::generate_token();
        save_store_value(app, TOKEN_KEY, serde_json::Value::String(token.clone()))?;
        self.token.set(&token);
        drop(lifecycle);
        log::info!("Agent API token replaced");
        Ok(())
    }
}

/// Start the server at launch when the owner left it enabled. A failure
/// (for example the port in use) stays in the status Settings shows.
pub fn start_if_enabled(app: &AppHandle) {
    if !stored_enabled(app) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let api = &app.state::<crate::AppState>().agent_api;
        let lifecycle = api.lifecycle.lock().await;
        if let Err(e) = api.start(&app).await {
            log::error!("Agent API did not start: {e}");
        }
        drop(lifecycle);
        api.publish(&app, None);
    });
}

/// Whether the menu item should start checked.
pub fn enabled_at_launch(app: &AppHandle) -> bool {
    stored_enabled(app)
}

/// Menu checkbox handler: flip the server on or off.
pub fn toggle_from_menu(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let api = &app.state::<crate::AppState>().agent_api;
        let status = api.set_enabled(&app, !api.is_running()).await;
        if let Some(error) = status.error {
            log::error!("Agent API toggle failed: {error}");
        }
    });
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn agent_api_status(app: AppHandle, state: tauri::State<'_, crate::AppState>) -> AgentApiStatus {
    state.agent_api.status(&app, None)
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn agent_api_set_enabled(
    app: AppHandle,
    state: tauri::State<'_, crate::AppState>,
    enabled: bool,
) -> Result<AgentApiStatus, String> {
    Ok(state.agent_api.set_enabled(&app, enabled).await)
}

/// Change the port; a running server restarts on it.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn agent_api_set_port(
    app: AppHandle,
    state: tauri::State<'_, crate::AppState>,
    port: u16,
) -> Result<AgentApiStatus, String> {
    if port == 0 {
        return Err("Port must be between 1 and 65535".to_string());
    }
    save_store_value(&app, PORT_KEY, serde_json::Value::from(port))?;
    if !state.agent_api.is_running() {
        return Ok(state.agent_api.publish(&app, None));
    }
    Ok(state.agent_api.set_enabled(&app, true).await)
}

/// The `claude mcp add` command for this server, with the token.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn agent_api_mcp_command(app: AppHandle) -> Result<String, String> {
    let token = stored_token(&app)?;
    let url = endpoint_url(stored_port(&app));
    Ok(format!(
        "claude mcp add --scope user --transport http {MCP_SERVER_NAME} {url} --header \"Authorization: Bearer {token}\""
    ))
}

/// Replace the token. Clients must be added again with the new
/// `claude mcp add` command.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn agent_api_regenerate_token(
    app: AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    state.agent_api.regenerate_token(&app).await
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn agent_file_roots(app: AppHandle) -> Vec<String> {
    stored_file_roots(&app)
}

/// Ask the owner for a folder and add it to the agent's file roots.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn agent_file_roots_add(app: AppHandle) -> Result<Vec<String>, String> {
    let dialog_app = app.clone();
    let folder = tauri::async_runtime::spawn_blocking(move || {
        dialog_app.dialog().file().set_title("Agent file root").blocking_pick_folder()
    })
    .await
    .map_err(|e| format!("Folder picker failed: {e}"))?;
    let Some(folder) = folder else {
        return Ok(stored_file_roots(&app));
    };
    let path: PathBuf = folder
        .into_path()
        .map_err(|e| format!("Unsupported folder: {e}"))?;
    let path = path
        .canonicalize()
        .map_err(|e| format!("Cannot use {}: {e}", path.display()))?;
    if !path.is_dir() {
        return Err(format!("{} is not a folder", path.display()));
    }
    let path = path.to_string_lossy().into_owned();
    let mut roots = stored_file_roots(&app);
    if !roots.contains(&path) {
        roots.push(path);
        save_file_roots(&app, &roots)?;
    }
    Ok(roots)
}

#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn agent_file_roots_remove(app: AppHandle, path: String) -> Result<Vec<String>, String> {
    let mut roots = stored_file_roots(&app);
    roots.retain(|root| *root != path);
    save_file_roots(&app, &roots)?;
    Ok(roots)
}

#[cfg(test)]
mod tests;

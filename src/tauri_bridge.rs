use crate::conflict::Conflict;
#[allow(unused_imports)]
use crate::logging::log;
use leptos::{SignalSet, WriteSignal};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

/// Invoke a Tauri command with JSON args (for small payloads).
async fn invoke_json(cmd: &str, args: &JsValue) -> Result<JsValue, String> {
    let window = web_sys::window().ok_or("No window")?;
    let tauri = js_sys::Reflect::get(&window, &"__TAURI__".into())
        .map_err(|_| "Tauri not available")?;
    let core = js_sys::Reflect::get(&tauri, &"core".into())
        .map_err(|_| "Tauri core not available")?;
    let invoke_fn = js_sys::Reflect::get(&core, &"invoke".into())
        .map_err(|_| "invoke not available")?;
    let invoke_fn: js_sys::Function = invoke_fn.dyn_into().map_err(|_| "invoke is not a function")?;

    let promise = invoke_fn
        .call2(&core, &cmd.into(), args)
        .map_err(|e| format!("invoke failed: {e:?}"))?;

    JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("invoke promise rejected: {e:?}"))
}

// --- Storage wrappers ---

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn list_projects() -> Result<Vec<crate::models::ProjectMetadata>, String> {
    let result = invoke_json("list_projects", &JsValue::UNDEFINED).await?;
    serde_wasm_bindgen::from_value(result).map_err(|e| format!("Failed to deserialize: {e}"))
}

/// A deleted project in the trash (see the backend's `library`).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct TrashEntry {
    pub entry: String,
    pub id: String,
    pub name: String,
    pub deleted_at: String,
}

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn list_trash() -> Result<Vec<TrashEntry>, String> {
    from_js_json(&invoke_json("list_trash", &JsValue::UNDEFINED).await?)
}

/// Decode a command result through JSON, which keeps map keys that
/// `serde_wasm_bindgen` would not read (such as numbers).
fn from_js_json<T: serde::de::DeserializeOwned>(value: &JsValue) -> Result<T, String> {
    let json = js_sys::JSON::stringify(value)
        .ok()
        .and_then(|text| text.as_string())
        .ok_or("command returned no JSON")?;
    serde_json::from_str(&json).map_err(|e| format!("Malformed command result: {e}"))
}

/// Encode command arguments (`serde_json` values) as a JS object.
fn js_args(args: &serde_json::Value) -> Result<JsValue, String> {
    js_sys::JSON::parse(&args.to_string()).map_err(|e| format!("Failed to encode arguments: {e:?}"))
}

/// Ask the owner for a file to open, filtered to `extensions`. `None` when
/// the dialog is cancelled.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn pick_open_file(title: &str, extensions: &[&str]) -> Result<Option<String>, String> {
    let args = js_args(&serde_json::json!({ "title": title, "extensions": extensions }))?;
    from_js_json(&invoke_json("pick_open_file", &args).await?)
}

/// Ask the owner where to save a file, starting with `file_name`. `None`
/// when the dialog is cancelled.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn pick_save_file(title: &str, file_name: &str, extensions: &[&str]) -> Result<Option<String>, String> {
    let args = js_args(&serde_json::json!({ "title": title, "fileName": file_name, "extensions": extensions }))?;
    from_js_json(&invoke_json("pick_save_file", &args).await?)
}

/// The stations, lines and schedules of a NIMBY Rails export.
///
/// # Errors
/// Returns an error if the file cannot be read or parsed.
pub async fn read_nimby_file(path: &str) -> Result<crate::import::nimby::NimbyImportData, String> {
    let args = js_args(&serde_json::json!({ "path": path }))?;
    from_js_json(&invoke_json("read_nimby_file", &args).await?)
}

/// The suggested column mapping of a CSV timetable.
///
/// # Errors
/// Returns an error if the file cannot be read or is not a CSV timetable.
pub async fn analyze_csv_file(path: &str) -> Result<crate::import::csv::CsvImportConfig, String> {
    let args = js_args(&serde_json::json!({ "path": path }))?;
    from_js_json(&invoke_json("analyze_csv_file", &args).await?)
}

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn get_current_project_id() -> Result<Option<String>, String> {
    let result = invoke_json("get_current_project_id", &JsValue::UNDEFINED).await?;
    if result.is_null() || result.is_undefined() {
        return Ok(None);
    }
    Ok(result.as_string())
}

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn set_current_project_id(id: &str) -> Result<(), String> {
    let args = js_sys::Object::new();
    js_sys::Reflect::set(&args, &"id".into(), &id.into())
        .map_err(|_| "Failed to set id")?;
    invoke_json("set_current_project_id", &args.into()).await?;
    Ok(())
}

// --- Compute wrappers ---

/// Detect conflicts in the backend's project between the given lines. The
/// backend reads graph, lines and settings from its canonical state.
///
/// # Errors
/// Returns an error if the Tauri command fails or deserialization fails.
pub async fn detect_conflicts_remote(
    visible_line_ids: &[uuid::Uuid],
    day_filter: Option<chrono::Weekday>,
    view_edge_filter: Option<&[usize]>,
) -> Result<Vec<Conflict>, String> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        visible_line_ids: &'a [uuid::Uuid],
        day_filter: Option<String>,
        view_edge_filter: Option<&'a [usize]>,
    }
    let args = Args {
        visible_line_ids,
        day_filter: day_filter.map(|d| d.to_string()),
        view_edge_filter,
    };
    let args = serde_wasm_bindgen::to_value(&args).map_err(|e| format!("Serialize args: {e}"))?;
    let result = invoke_json("detect_conflicts", &args).await?;
    let result_bytes = js_sys::Uint8Array::new(&result).to_vec();
    rmp_serde::from_slice(&result_bytes).map_err(|e| format!("Failed to deserialize conflicts: {e}"))
}

// --- Conflict Detector (drop-in replacement for worker_bridge) ---

pub struct ConflictDetector {
    set_conflicts: WriteSignal<Vec<Conflict>>,
    set_is_calculating: WriteSignal<bool>,
}

impl ConflictDetector {
    #[must_use]
    pub fn new(
        set_conflicts: WriteSignal<Vec<Conflict>>,
        set_is_calculating: WriteSignal<bool>,
    ) -> Self {
        Self {
            set_conflicts,
            set_is_calculating,
        }
    }

    pub fn detect(
        &mut self,
        visible_line_ids: Vec<uuid::Uuid>,
        day_filter: Option<chrono::Weekday>,
        view_edge_filter: Option<Vec<usize>>,
    ) {
        if visible_line_ids.is_empty() {
            self.set_conflicts.set(vec![]);
            self.set_is_calculating.set(false);
            return;
        }

        self.set_is_calculating.set(true);

        let set_conflicts = self.set_conflicts;
        let set_is_calculating = self.set_is_calculating;

        leptos::spawn_local(async move {
            let result = detect_conflicts_remote(
                &visible_line_ids,
                day_filter,
                view_edge_filter.as_deref(),
            )
            .await;

            match result {
                Ok(conflicts) => {
                    set_conflicts.set(conflicts);
                }
                Err(e) => {
                    log!("Conflict detection error: {}", e);
                    set_conflicts.set(vec![]);
                }
            }
            set_is_calculating.set(false);
        });
    }
}

/// Creates signals and detector for async conflict detection
#[must_use]
pub fn create_conflict_detector() -> (
    ConflictDetector,
    leptos::ReadSignal<Vec<Conflict>>,
    leptos::ReadSignal<bool>,
) {
    let (conflicts, set_conflicts) = leptos::create_signal(Vec::new());
    let (is_calculating, set_is_calculating) = leptos::create_signal(false);
    let detector = ConflictDetector::new(set_conflicts, set_is_calculating);
    (detector, conflicts, is_calculating)
}

/// Edge filter type for view-based line filtering
pub type ViewEdgeFilter = Vec<usize>;

// --- Backend-Managed Project State ---

/// Load the full project state from the backend (for window initialization):
/// the rev, the id generations and the versioned project bytes (see
/// `state_sync::logic::decode_project_state`).
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn load_project_state() -> Result<Vec<u8>, String> {
    let result = invoke_json("load_project_state", &JsValue::UNDEFINED).await?;
    let array = js_sys::Uint8Array::new(&result);
    Ok(array.to_vec())
}

/// Request an undo from the backend. Returns the undone step's label, or
/// `None` when there was nothing to undo.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn backend_undo() -> Result<Option<String>, String> {
    let result = invoke_json("undo", &JsValue::UNDEFINED).await?;
    Ok(result.as_string())
}

/// Request a redo from the backend. Returns the redone step's label, or
/// `None` when there was nothing to redo.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn backend_redo() -> Result<Option<String>, String> {
    let result = invoke_json("redo", &JsValue::UNDEFINED).await?;
    Ok(result.as_string())
}

/// The part of an `apply_ops` result windows use: the ids of the objects the
/// commit created and of the objects it changed.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct CommitResult {
    pub created: Vec<railgraph_core::ops::ObjectId>,
    #[serde(default)]
    pub touched: Vec<railgraph_core::ops::ObjectId>,
}

/// Apply ops in the backend as one undoable step labelled `label`, with this
/// window as the source.
///
/// # Errors
/// Returns the op error, or an error if the Tauri command fails.
pub async fn apply_ops(ops: &[railgraph_core::ops::Op], label: &str) -> Result<CommitResult, String> {
    let args = js_args(&serde_json::json!({ "ops": ops, "label": label }))?;
    from_js_json(&invoke_json("apply_ops", &args).await?)
}

/// Save per-window metadata (viewport states, window layouts) to the backend.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn save_window_metadata(layouts_json: &str, viewports_json: &str) -> Result<(), String> {
    let args = js_sys::Object::new();
    js_sys::Reflect::set(&args, &"windowLayouts".into(), &layouts_json.into())
        .map_err(|_| "Failed to set windowLayouts")?;
    js_sys::Reflect::set(&args, &"viewportStates".into(), &viewports_json.into())
        .map_err(|_| "Failed to set viewportStates")?;
    invoke_json("save_window_metadata", &args.into()).await?;
    Ok(())
}

/// Listen for a Tauri event where the payload is a JS object (from backend emit).
/// Converts the object to a JSON string for the callback.
async fn listen_event_object(
    event_name: &str,
    callback: impl Fn(String) + 'static,
) -> Result<JsValue, String> {
    let event_module = get_tauri_module("event")?;
    let listen_fn: js_sys::Function = js_sys::Reflect::get(&event_module, &"listen".into())
        .map_err(|_| "listen not found")?
        .dyn_into()
        .map_err(|_| "listen is not a function")?;

    let closure = Closure::wrap(Box::new(move |event: JsValue| {
        let payload = js_sys::Reflect::get(&event, &"payload".into()).ok();
        let json_str = payload
            .as_ref()
            .and_then(wasm_bindgen::JsValue::as_string)
            .or_else(|| {
                payload.as_ref().and_then(|v| {
                    js_sys::JSON::stringify(v).ok().and_then(|s| s.as_string())
                })
            })
            .unwrap_or_default();
        callback(json_str);
    }) as Box<dyn FnMut(JsValue)>);

    let promise = listen_fn
        .call2(
            &JsValue::NULL,
            &event_name.into(),
            closure.as_ref().unchecked_ref(),
        )
        .map_err(|e| format!("listen failed: {e:?}"))?;
    closure.forget();

    JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("listen rejected: {e:?}"))
}

/// Listen for `project-changed` events from the backend.
///
/// # Errors
/// Returns an error if the listener cannot be registered.
pub async fn listen_project_changed(
    callback: impl Fn(crate::state_sync::logic::ProjectChangedEvent) + 'static,
) -> Result<JsValue, String> {
    listen_event_object("project-changed", move |json| {
        match serde_json::from_str(&json) {
            Ok(event) => callback(event),
            Err(e) => leptos::logging::error!("Malformed project-changed event: {e}"),
        }
    })
    .await
}

/// Get the current Tauri window's label.
#[must_use]
pub fn get_current_window_label() -> Option<String> {
    let window = web_sys::window()?;
    let tauri = js_sys::Reflect::get(&window, &"__TAURI__".into()).ok()?;
    let ww_module = js_sys::Reflect::get(&tauri, &"webviewWindow".into()).ok()?;
    let get_current = js_sys::Reflect::get(&ww_module, &"getCurrentWebviewWindow".into()).ok()?;
    let get_current: js_sys::Function = get_current.dyn_into().ok()?;
    let current = get_current.call0(&JsValue::NULL).ok()?;
    let label = js_sys::Reflect::get(&current, &"label".into()).ok()?;
    label.as_string()
}

/// Get the current window's position and size in physical pixels.
pub async fn get_window_bounds() -> Option<crate::models::WindowBounds> {
    let window = web_sys::window()?;
    let tauri = js_sys::Reflect::get(&window, &"__TAURI__".into()).ok()?;
    let ww_module = js_sys::Reflect::get(&tauri, &"webviewWindow".into()).ok()?;
    let get_current = js_sys::Reflect::get(&ww_module, &"getCurrentWebviewWindow".into()).ok()?;
    let get_current: js_sys::Function = get_current.dyn_into().ok()?;
    let current = get_current.call0(&JsValue::NULL).ok()?;

    let outer_pos_fn: js_sys::Function = js_sys::Reflect::get(&current, &"outerPosition".into())
        .ok()?.dyn_into().ok()?;
    let outer_size_fn: js_sys::Function = js_sys::Reflect::get(&current, &"outerSize".into())
        .ok()?.dyn_into().ok()?;

    let pos_promise = outer_pos_fn.call0(&current).ok()?;
    let size_promise = outer_size_fn.call0(&current).ok()?;

    let pos = JsFuture::from(js_sys::Promise::from(pos_promise)).await.ok()?;
    let size = JsFuture::from(js_sys::Promise::from(size_promise)).await.ok()?;

    let x = js_sys::Reflect::get(&pos, &"x".into()).ok()?.as_f64()?;
    let y = js_sys::Reflect::get(&pos, &"y".into()).ok()?.as_f64()?;
    let width = js_sys::Reflect::get(&size, &"width".into()).ok()?.as_f64()?;
    let height = js_sys::Reflect::get(&size, &"height".into()).ok()?.as_f64()?;

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(crate::models::WindowBounds {
        x: x as i32,
        y: y as i32,
        width: width as u32,
        height: height as u32,
    })
}

/// Close the current window.
pub async fn close_current_window() {
    let Ok(ww_module) = get_tauri_module("webviewWindow") else { return };
    let Ok(get_current) = js_sys::Reflect::get(&ww_module, &"getCurrentWebviewWindow".into()) else { return };
    let Ok(get_current): Result<js_sys::Function, _> = get_current.dyn_into() else { return };
    let Ok(current) = get_current.call0(&JsValue::NULL) else { return };
    let Ok(close_fn) = js_sys::Reflect::get(&current, &"close".into()) else { return };
    let Ok(close_fn): Result<js_sys::Function, _> = close_fn.dyn_into() else { return };
    let Ok(promise) = close_fn.call0(&current) else { return };
    let _ = JsFuture::from(js_sys::Promise::from(promise)).await;
}

/// Create a new main window with the given initial tab.
/// If `saved_window_id` is provided, the window will look up its layout from saved state.
///
/// # Errors
/// Returns an error if window creation fails.
pub async fn create_main_window(
    initial_tab: Option<&str>,
    saved_window_id: Option<&str>,
    bounds: Option<&crate::models::WindowBounds>,
) -> Result<String, String> {
    let window_id = saved_window_id
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), String::from);
    let label = format!("main-{window_id}");
    let mut url = format!("/?main_window=true&window_id={window_id}");
    if let Some(tab) = initial_tab {
        use std::fmt::Write;
        let _ = write!(url, "&initial_tab={tab}");
    }
    let size = bounds
        .map_or((1400, 900), |b| (b.width.max(400), b.height.max(300)));
    let position = bounds.map(|b| (b.x, b.y));
    create_native_window(&label, &url, "RailGraph", size, position).await?;
    Ok(label)
}

// --- Native Window Management ---

fn get_tauri_module(module: &str) -> Result<JsValue, String> {
    let window = web_sys::window().ok_or("No window")?;
    let tauri = js_sys::Reflect::get(&window, &"__TAURI__".into())
        .map_err(|_| "Tauri not available")?;
    js_sys::Reflect::get(&tauri, &module.into())
        .map_err(|e| format!("Tauri module '{module}' not available: {e:?}"))
}

// --- Settings Store (tauri-plugin-store) ---

/// Name of the store file shared with the backend (`updates.rs`, `crash_reporting.rs`).
const SETTINGS_STORE: &str = "settings.json";

/// Call a method on a JS object, awaiting the returned promise.
async fn call_js_method(target: &JsValue, method: &str, args: &[JsValue]) -> Result<JsValue, String> {
    let func: js_sys::Function = js_sys::Reflect::get(target, &method.into())
        .map_err(|_| format!("{method} not found"))?
        .dyn_into()
        .map_err(|_| format!("{method} is not a function"))?;
    let args_array = js_sys::Array::new();
    for arg in args {
        args_array.push(arg);
    }
    let promise = js_sys::Reflect::apply(&func, target, &args_array)
        .map_err(|e| format!("{method} failed: {e:?}"))?;
    JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("{method} rejected: {e:?}"))
}

async fn load_settings_store() -> Result<JsValue, String> {
    let store_module = get_tauri_module("store")?;
    call_js_method(&store_module, "load", &[SETTINGS_STORE.into()]).await
}

/// Read a boolean from the shared settings store, falling back to `default`
/// when the store or key is unavailable.
pub async fn settings_store_get_bool(key: &str, default: bool) -> bool {
    let Ok(store) = load_settings_store().await else {
        return default;
    };
    call_js_method(&store, "get", &[key.into()])
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

/// Write a boolean to the shared settings store and persist it to disk.
///
/// # Errors
/// Returns an error if the store cannot be loaded or saved.
pub async fn settings_store_set_bool(key: &str, value: bool) -> Result<(), String> {
    let store = load_settings_store().await?;
    call_js_method(&store, "set", &[key.into(), JsValue::from_bool(value)]).await?;
    call_js_method(&store, "save", &[]).await?;
    Ok(())
}

/// Resize the current window to a new inner size in logical pixels.
///
/// # Errors
/// Returns an error if the Tauri API is unavailable or the resize fails.
pub async fn set_current_window_logical_size(width: f64, height: f64) -> Result<(), String> {
    let ww_module = get_tauri_module("webviewWindow")?;
    let get_fn: js_sys::Function =
        js_sys::Reflect::get(&ww_module, &"getCurrentWebviewWindow".into())
            .map_err(|_| "getCurrentWebviewWindow not found")?
            .dyn_into()
            .map_err(|_| "getCurrentWebviewWindow is not a function")?;
    let current = get_fn
        .call0(&JsValue::NULL)
        .map_err(|e| format!("getCurrentWebviewWindow failed: {e:?}"))?;

    // setSize requires a LogicalSize/PhysicalSize instance, not a plain object.
    let dpi_module = get_tauri_module("dpi")?;
    let logical_size: js_sys::Function = js_sys::Reflect::get(&dpi_module, &"LogicalSize".into())
        .map_err(|_| "LogicalSize not found")?
        .dyn_into()
        .map_err(|_| "LogicalSize is not a constructor")?;
    let size = js_sys::Reflect::construct(
        &logical_size,
        &js_sys::Array::of2(&width.into(), &height.into()),
    )
    .map_err(|e| format!("LogicalSize construction failed: {e:?}"))?;

    call_js_method(&current, "setSize", &[size]).await?;
    Ok(())
}

/// Create a new native Tauri window.
///
/// # Errors
/// Returns an error if window creation fails.
pub async fn create_native_window(
    label: &str,
    url: &str,
    title: &str,
    size: (u32, u32),
    position: Option<(i32, i32)>,
) -> Result<(), String> {
    let ww_module = get_tauri_module("webviewWindow")?;
    let ww_class = js_sys::Reflect::get(&ww_module, &"WebviewWindow".into())
        .map_err(|_| "WebviewWindow class not found")?;

    let options = js_sys::Object::new();
    js_sys::Reflect::set(&options, &"url".into(), &url.into())
        .map_err(|_| "Failed to set url")?;
    js_sys::Reflect::set(&options, &"title".into(), &title.into())
        .map_err(|_| "Failed to set title")?;
    js_sys::Reflect::set(&options, &"width".into(), &JsValue::from_f64(f64::from(size.0)))
        .map_err(|_| "Failed to set width")?;
    js_sys::Reflect::set(&options, &"height".into(), &JsValue::from_f64(f64::from(size.1)))
        .map_err(|_| "Failed to set height")?;
    js_sys::Reflect::set(&options, &"resizable".into(), &JsValue::TRUE)
        .map_err(|_| "Failed to set resizable")?;
    js_sys::Reflect::set(&options, &"decorations".into(), &JsValue::TRUE)
        .map_err(|_| "Failed to set decorations")?;
    js_sys::Reflect::set(&options, &"shadow".into(), &JsValue::TRUE)
        .map_err(|_| "Failed to set shadow")?;
    if let Some((x, y)) = position {
        js_sys::Reflect::set(&options, &"x".into(), &JsValue::from_f64(f64::from(x)))
            .map_err(|_| "Failed to set x")?;
        js_sys::Reflect::set(&options, &"y".into(), &JsValue::from_f64(f64::from(y)))
            .map_err(|_| "Failed to set y")?;
    } else {
        js_sys::Reflect::set(&options, &"center".into(), &JsValue::TRUE)
            .map_err(|_| "Failed to set center")?;
    }

    // new WebviewWindow(label, options)
    let constructor: js_sys::Function = ww_class.dyn_into()
        .map_err(|_| "WebviewWindow is not a constructor")?;
    let args = js_sys::Array::new();
    args.push(&label.into());
    args.push(&options);
    let instance = js_sys::Reflect::construct(&constructor, &args)
        .map_err(|e| format!("Failed to construct WebviewWindow: {e:?}"))?;

    // Wait for tauri://created event
    let once_fn = js_sys::Reflect::get(&instance, &"once".into())
        .map_err(|_| "once method not found")?;
    let once_fn: js_sys::Function = once_fn.dyn_into()
        .map_err(|_| "once is not a function")?;

    let (tx, rx) = futures_channel::oneshot::channel::<Result<(), String>>();
    let tx = std::cell::RefCell::new(Some(tx));

    let on_created = Closure::once(move |_: JsValue| {
        if let Some(tx) = tx.borrow_mut().take() {
            let _ = tx.send(Ok(()));
        }
    });

    once_fn.call2(&instance, &"tauri://created".into(), on_created.as_ref().unchecked_ref())
        .map_err(|e| format!("Failed to register created listener: {e:?}"))?;
    on_created.forget();

    // Also handle error
    let (err_tx, err_rx) = futures_channel::oneshot::channel::<String>();
    let err_tx = std::cell::RefCell::new(Some(err_tx));

    let on_error = Closure::once(move |e: JsValue| {
        if let Some(tx) = err_tx.borrow_mut().take() {
            let _ = tx.send(format!("Window creation error: {e:?}"));
        }
    });

    once_fn.call2(&instance, &"tauri://error".into(), on_error.as_ref().unchecked_ref())
        .map_err(|e| format!("Failed to register error listener: {e:?}"))?;
    on_error.forget();

    // Wait for either created or error
    futures_lite::future::or(
        async { rx.await.unwrap_or(Err("Channel dropped".into())) },
        async { Err(err_rx.await.unwrap_or_else(|_| "Channel dropped".into())) },
    ).await
}

/// Close a native Tauri window by label.
///
/// # Errors
/// Returns an error if the window cannot be found or closed.
pub async fn close_native_window(label: &str) -> Result<(), String> {
    let ww_module = get_tauri_module("webviewWindow")?;
    let ww_class = js_sys::Reflect::get(&ww_module, &"WebviewWindow".into())
        .map_err(|_| "WebviewWindow class not found")?;

    // WebviewWindow.getByLabel(label)
    let get_by_label = js_sys::Reflect::get(&ww_class, &"getByLabel".into())
        .map_err(|_| "getByLabel not found")?;
    let get_by_label: js_sys::Function = get_by_label.dyn_into()
        .map_err(|_| "getByLabel is not a function")?;

    let instance = get_by_label.call1(&ww_class, &label.into())
        .map_err(|e| format!("getByLabel failed: {e:?}"))?;

    if instance.is_null() || instance.is_undefined() {
        return Ok(());
    }

    let close_fn = js_sys::Reflect::get(&instance, &"close".into())
        .map_err(|_| "close method not found")?;
    let close_fn: js_sys::Function = close_fn.dyn_into()
        .map_err(|_| "close is not a function")?;

    let promise = close_fn.call0(&instance)
        .map_err(|e| format!("close() failed: {e:?}"))?;
    JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("close() promise rejected: {e:?}"))?;

    Ok(())
}

/// Emit a Tauri event with a string payload.
///
/// # Errors
/// Returns an error if the event cannot be emitted.
pub async fn emit_event(event_name: &str, payload: &str) -> Result<(), String> {
    let event_module = get_tauri_module("event")?;
    let emit_fn = js_sys::Reflect::get(&event_module, &"emit".into())
        .map_err(|_| "emit not found")?;
    let emit_fn: js_sys::Function = emit_fn.dyn_into()
        .map_err(|_| "emit is not a function")?;

    let promise = emit_fn.call2(&JsValue::NULL, &event_name.into(), &payload.into())
        .map_err(|e| format!("emit failed: {e:?}"))?;
    JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("emit promise rejected: {e:?}"))?;

    Ok(())
}

/// Listen for a Tauri event once. Calls the callback with the payload string.
///
/// # Errors
/// Returns an error if the listener cannot be registered.
pub async fn listen_event_once(
    event_name: &str,
    callback: impl Fn(String) + 'static,
) -> Result<(), String> {
    let event_module = get_tauri_module("event")?;
    let once_fn = js_sys::Reflect::get(&event_module, &"once".into())
        .map_err(|_| "once not found")?;
    let once_fn: js_sys::Function = once_fn.dyn_into()
        .map_err(|_| "once is not a function")?;

    let closure = Closure::wrap(Box::new(move |event: JsValue| {
        let payload = js_sys::Reflect::get(&event, &"payload".into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        callback(payload);
    }) as Box<dyn FnMut(JsValue)>);

    let promise = once_fn.call2(&JsValue::NULL, &event_name.into(), closure.as_ref().unchecked_ref())
        .map_err(|e| format!("once failed: {e:?}"))?;
    closure.forget();

    JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("once promise rejected: {e:?}"))?;

    Ok(())
}

/// Listen for a Tauri event continuously. Calls the callback each time.
/// Returns an unlisten function ID (the JS promise resolves to an unlisten callback).
///
/// # Errors
/// Returns an error if the listener cannot be registered.
pub async fn listen_event(
    event_name: &str,
    callback: impl Fn(String) + 'static,
) -> Result<JsValue, String> {
    let event_module = get_tauri_module("event")?;
    let listen_fn = js_sys::Reflect::get(&event_module, &"listen".into())
        .map_err(|_| "listen not found")?;
    let listen_fn: js_sys::Function = listen_fn.dyn_into()
        .map_err(|_| "listen is not a function")?;

    let closure = Closure::wrap(Box::new(move |event: JsValue| {
        let payload = js_sys::Reflect::get(&event, &"payload".into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        callback(payload);
    }) as Box<dyn FnMut(JsValue)>);

    let promise = listen_fn.call2(&JsValue::NULL, &event_name.into(), closure.as_ref().unchecked_ref())
        .map_err(|e| format!("listen failed: {e:?}"))?;
    closure.forget();

    let unlisten = JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("listen promise rejected: {e:?}"))?;

    Ok(unlisten)
}

/// Listen for a child window closing. The backend emits a `window-closed:{label}`
/// event when the window is destroyed (see `on_window_event` in the Tauri backend).
///
/// # Errors
/// Returns an error if the listener cannot be registered.
pub fn listen_window_close(
    label: &str,
    callback: impl Fn() + 'static,
) -> Result<(), String> {
    let event_name = format!("window-closed:{label}");
    leptos::spawn_local(async move {
        let _ = listen_event_once(&event_name, move |_| {
            callback();
        }).await;
    });
    Ok(())
}

// --- Agent API (Settings > Application) ---

/// Agent API state as the backend reports it.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct AgentApiStatus {
    pub enabled: bool,
    pub running: bool,
    pub port: u16,
    pub url: String,
    pub error: Option<String>,
}

fn parse_agent_status(value: JsValue) -> Result<AgentApiStatus, String> {
    serde_wasm_bindgen::from_value(value).map_err(|e| format!("Failed to read agent API status: {e}"))
}

fn parse_string_list(value: JsValue) -> Result<Vec<String>, String> {
    serde_wasm_bindgen::from_value(value).map_err(|e| format!("Failed to read folder list: {e}"))
}

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_api_status() -> Result<AgentApiStatus, String> {
    parse_agent_status(invoke_json("agent_api_status", &JsValue::UNDEFINED).await?)
}

/// Listen for the agent API status the backend sends when the server starts,
/// stops or fails to start.
///
/// # Errors
/// Returns an error if the listener cannot be registered.
pub async fn listen_agent_api_status(
    callback: impl Fn(AgentApiStatus) + 'static,
) -> Result<JsValue, String> {
    listen_event_object(railgraph_core::ui_actions::AGENT_API_STATUS_EVENT, move |json| {
        match serde_json::from_str(&json) {
            Ok(status) => callback(status),
            Err(e) => leptos::logging::error!("Malformed agent API status: {e}"),
        }
    })
    .await
}

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_api_set_enabled(enabled: bool) -> Result<AgentApiStatus, String> {
    let args = js_sys::Object::new();
    js_sys::Reflect::set(&args, &"enabled".into(), &JsValue::from_bool(enabled))
        .map_err(|_| "Failed to set enabled")?;
    parse_agent_status(invoke_json("agent_api_set_enabled", &args.into()).await?)
}

/// # Errors
/// Returns an error if the Tauri command fails or the port is invalid.
pub async fn agent_api_set_port(port: u16) -> Result<AgentApiStatus, String> {
    let args = js_sys::Object::new();
    js_sys::Reflect::set(&args, &"port".into(), &JsValue::from(port))
        .map_err(|_| "Failed to set port")?;
    parse_agent_status(invoke_json("agent_api_set_port", &args.into()).await?)
}

/// The `claude mcp add` command, token included. Never log it.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_api_mcp_command() -> Result<String, String> {
    invoke_json("agent_api_mcp_command", &JsValue::UNDEFINED)
        .await?
        .as_string()
        .ok_or_else(|| "No command returned".to_string())
}

/// Replace the agent API token; the old one stops working at once.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_api_regenerate_token() -> Result<(), String> {
    invoke_json("agent_api_regenerate_token", &JsValue::UNDEFINED).await?;
    Ok(())
}

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_file_roots() -> Result<Vec<String>, String> {
    parse_string_list(invoke_json("agent_file_roots", &JsValue::UNDEFINED).await?)
}

/// Ask the owner for a folder and add it to the agent file roots.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_file_roots_add() -> Result<Vec<String>, String> {
    parse_string_list(invoke_json("agent_file_roots_add", &JsValue::UNDEFINED).await?)
}

/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_file_roots_remove(path: String) -> Result<Vec<String>, String> {
    let args = js_sys::Object::new();
    js_sys::Reflect::set(&args, &"path".into(), &JsValue::from(path)).map_err(|_| "Failed to set path")?;
    parse_string_list(invoke_json("agent_file_roots_remove", &args.into()).await?)
}

/// Write `text` to the system clipboard.
///
/// # Errors
/// Returns an error if the clipboard is unavailable or refuses the write.
pub async fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let window = web_sys::window().ok_or("No window")?;
    let navigator = js_sys::Reflect::get(&window, &"navigator".into())
        .map_err(|_| "navigator not available")?;
    let clipboard = js_sys::Reflect::get(&navigator, &"clipboard".into())
        .map_err(|_| "clipboard not available")?;
    call_js_method(&clipboard, "writeText", &[text.into()]).await?;
    Ok(())
}

// --- Presence (agent activity, UI state, view actions) ---

/// Tell the backend what this window shows, for the agent's `get_ui_state`.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn report_ui_state(ui_state: &railgraph_core::ui_actions::UiState) -> Result<(), String> {
    let args = js_args(&serde_json::json!({ "uiState": ui_state }))?;
    invoke_json("report_ui_state", &args).await?;
    Ok(())
}

/// The agent activity log, oldest first.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn agent_activity() -> Result<Vec<railgraph_core::ui_actions::ActivityEntry>, String> {
    from_js_json(&invoke_json("agent_activity", &JsValue::UNDEFINED).await?)
}

/// Listen for view and app actions the agent sends to windows.
///
/// # Errors
/// Returns an error if the listener cannot be registered.
pub async fn listen_agent_ui_actions(
    callback: impl Fn(railgraph_core::ui_actions::UiActionEnvelope) + 'static,
) -> Result<JsValue, String> {
    listen_event_object(railgraph_core::ui_actions::UI_ACTION_EVENT, move |json| {
        match serde_json::from_str(&json) {
            Ok(envelope) => callback(envelope),
            Err(e) => leptos::logging::error!("Malformed agent action: {e}"),
        }
    })
    .await
}

/// Tell the backend whether this window ran the agent's action `seq`:
/// `error` is `None` when it did.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn answer_ui_action(seq: u64, error: Option<String>) -> Result<(), String> {
    let args = js_args(&serde_json::json!({ "seq": seq, "error": error }))?;
    invoke_json("answer_ui_action", &args).await?;
    Ok(())
}

/// Listen for new agent activity entries.
///
/// # Errors
/// Returns an error if the listener cannot be registered.
pub async fn listen_agent_activity(
    callback: impl Fn(railgraph_core::ui_actions::ActivityEntry) + 'static,
) -> Result<JsValue, String> {
    listen_event_object(railgraph_core::ui_actions::ACTIVITY_EVENT, move |json| {
        match serde_json::from_str(&json) {
            Ok(entry) => callback(entry),
            Err(e) => leptos::logging::error!("Malformed agent activity: {e}"),
        }
    })
    .await
}

/// Check for updates, as the menu item does.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn check_for_updates() -> Result<(), String> {
    invoke_json("check_for_updates", &JsValue::UNDEFINED).await?;
    Ok(())
}

/// Open the issue tracker in the browser.
///
/// # Errors
/// Returns an error if the Tauri command fails.
pub async fn open_issue_tracker() -> Result<(), String> {
    invoke_json("open_issue_tracker", &JsValue::UNDEFINED).await?;
    Ok(())
}

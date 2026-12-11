use crate::components::button::Button;
use crate::components::native_window::NativeWindow;
use crate::import::csv::CsvImportConfig;
use crate::import::nimby::{NimbyImportConfig, NimbyImportData};
use crate::window_protocol::{ImporterCsvInit, ImporterCsvResult, ImporterCsvUpdate, ImporterNimbyInit, ImporterNimbyResult, ImporterNimbyUpdate};
use leptos::{component, view, WriteSignal, ReadSignal, IntoView, create_signal, SignalGet, SignalGetUntracked, spawn_local, SignalSet, Signal, Callback};
use railgraph_core::ops::{ImportOp, NimbyImportOptions, Op};

const GRID_SIZE: f64 = 30.0;
/// File types the import button offers.
const IMPORT_EXTENSIONS: [&str; 3] = ["csv", "fpl", "json"];

/// The importer's window state.
#[derive(Clone, Copy)]
struct ImporterState {
    path: ReadSignal<Option<String>>,
    set_path: WriteSignal<Option<String>>,
    set_csv_config: WriteSignal<Option<CsvImportConfig>>,
    set_show_mapper: WriteSignal<bool>,
    set_nimby_data: WriteSignal<Option<NimbyImportData>>,
    set_show_nimby_selector: WriteSignal<bool>,
    set_import_error: WriteSignal<Option<String>>,
}

fn file_extension(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
}

/// Read a NIMBY Rails export in the backend and open the line selector, with
/// the error banner when it does not parse.
async fn open_nimby_selector(path: &str, state: ImporterState) {
    match crate::tauri_bridge::read_nimby_file(path).await {
        Ok(data) => {
            leptos::logging::log!("NIMBY JSON parsed: {} stations, {} lines", data.stations.len(), data.lines.len());
            state.set_nimby_data.set(Some(data));
            state.set_import_error.set(None);
        }
        Err(e) => {
            leptos::logging::error!("Failed to parse NIMBY JSON: {}", e);
            state.set_nimby_data.set(Some(NimbyImportData::default()));
            state.set_import_error.set(Some(e));
        }
    }
    state.set_show_nimby_selector.set(true);
}

/// Suggest a column mapping for a CSV file and open the mapper.
async fn open_csv_mapper(path: &str, state: ImporterState) {
    state.set_import_error.set(None);
    match crate::tauri_bridge::analyze_csv_file(path).await {
        Ok(config) => {
            leptos::logging::log!("CSV analysis successful, {} columns detected", config.columns.len());
            state.set_csv_config.set(Some(config));
            state.set_show_mapper.set(true);
        }
        Err(e) => leptos::logging::error!("Failed to analyze CSV file: {}", e),
    }
}

/// Let the owner pick a timetable file, then import it (`.fpl`) or open the
/// window that configures the import (NIMBY `.json`, CSV otherwise).
async fn pick_and_open(state: ImporterState) {
    let picked = crate::tauri_bridge::pick_open_file("Import timetable", &IMPORT_EXTENSIONS).await;
    let path = match picked {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(e) => {
            leptos::logging::error!("File picker failed: {e}");
            return;
        }
    };
    state.set_path.set(Some(path.clone()));
    match file_extension(&path).as_deref() {
        Some("fpl") => {
            let op = Op::Import(ImportOp::ImportJTrainGraph { path });
            crate::state_sync::dispatch(vec![op], "Import JTrainGraph timetable");
        }
        Some("json") => open_nimby_selector(&path, state).await,
        _ => open_csv_mapper(&path, state).await,
    }
}

/// Import with `op`; on success `on_done` closes the window, on failure the
/// window shows the error.
fn run_import(op: ImportOp, label: &str, state: ImporterState, on_done: impl FnOnce() + 'static) {
    state.set_import_error.set(None);
    crate::state_sync::dispatch_with(vec![Op::Import(op)], label, move |result| match result {
        Ok(_) => on_done(),
        Err(e) => state.set_import_error.set(Some(e)),
    });
}

#[component]
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn Importer(settings: ReadSignal<crate::models::ProjectSettings>) -> impl IntoView {
    let (show_mapper, set_show_mapper) = create_signal(false);
    let (csv_config, set_csv_config) = create_signal(None::<CsvImportConfig>);
    let (import_error, set_import_error) = create_signal(None::<String>);
    let (path, set_path) = create_signal(None::<String>);

    // NIMBY Rails import state
    let (nimby_data, set_nimby_data) = create_signal(None::<NimbyImportData>);
    let (show_nimby_selector, set_show_nimby_selector) = create_signal(false);

    let state = ImporterState {
        path,
        set_path,
        set_csv_config,
        set_show_mapper,
        set_nimby_data,
        set_show_nimby_selector,
        set_import_error,
    };

    let handle_import = move |config: CsvImportConfig| {
        let Some(path) = state.path.get_untracked() else { return };
        run_import(ImportOp::ImportCsv { path, config }, "Import CSV timetable", state, move || {
            set_show_mapper.set(false);
        });
    };

    let handle_nimby_import = move |config: NimbyImportConfig| {
        let Some(path) = state.path.get_untracked() else {
            set_import_error.set(Some("No NIMBY file selected".to_string()));
            return;
        };
        let options = NimbyImportOptions::from_config(&config);
        run_import(ImportOp::ImportNimby { path, options, sidecar_path: None }, "Import NIMBY Rails timetable", state, move || {
            set_show_nimby_selector.set(false);
            set_nimby_data.set(None);
        });
    };

    let csv_result_handler: Box<dyn Fn(String)> = Box::new(move |json: String| {
        match serde_json::from_str::<ImporterCsvResult>(&json) {
            Ok(ImporterCsvResult::Import(config)) => {
                handle_import(config);
            }
            Ok(ImporterCsvResult::Cancel) => {
                set_show_mapper.set(false);
                set_import_error.set(None);
            }
            Err(e) => {
                leptos::logging::error!("Failed to parse ImporterCsvResult: {}", e);
            }
        }
    });

    let nimby_result_handler: Box<dyn Fn(String)> = Box::new(move |json: String| {
        match serde_json::from_str::<ImporterNimbyResult>(&json) {
            Ok(ImporterNimbyResult::Import(config)) => {
                handle_nimby_import(config);
            }
            Ok(ImporterNimbyResult::Cancel) => {
                set_show_nimby_selector.set(false);
                set_nimby_data.set(None);
                set_import_error.set(None);
            }
            Err(e) => {
                leptos::logging::error!("Failed to parse ImporterNimbyResult: {}", e);
            }
        }
    });

    view! {
        <Button
            class="import-button"
            on_click=Callback::new(move |_| spawn_local(pick_and_open(state)))
            shortcut_id="import_data"
            title="Import CSV, JTrainGraph (.fpl), or NIMBY Rails (.json)"
        >
            <i class="fa-solid fa-file-import"></i>
        </Button>

        <NativeWindow
            is_open=Signal::derive(move || show_mapper.get() && csv_config.get().is_some())
            title=Signal::derive(|| "CSV Column Mapping".to_string())
            on_close=move || {
                set_show_mapper.set(false);
                set_import_error.set(None);
            }
            window_type="importer-csv"
            init_data=Signal::derive(move || {
                let Some(config) = csv_config.get() else {
                    return String::new();
                };
                serde_json::to_string(&ImporterCsvInit {
                    config,
                    error: import_error.get(),
                }).unwrap_or_default()
            })
            on_result=csv_result_handler
            update_data=Signal::derive(move || {
                serde_json::to_string(&ImporterCsvUpdate {
                    error: import_error.get(),
                }).unwrap_or_default()
            })
            size=(700, 500)
            position_key="importer-csv"
        />

        <NativeWindow
            is_open=Signal::derive(move || show_nimby_selector.get() && nimby_data.get().is_some())
            title=Signal::derive(|| "Import NIMBY Rails Schedules".to_string())
            on_close=move || {
                set_show_nimby_selector.set(false);
                set_nimby_data.set(None);
                set_import_error.set(None);
            }
            window_type="importer-nimby"
            init_data=Signal::derive(move || {
                let Some(data) = nimby_data.get() else {
                    return String::new();
                };
                let handedness = settings.get().track_handedness;
                let station_spacing = settings.get().default_node_distance_grid_squares * GRID_SIZE;
                serde_json::to_string(&ImporterNimbyInit {
                    data,
                    handedness,
                    station_spacing,
                    error: import_error.get(),
                }).unwrap_or_default()
            })
            on_result=nimby_result_handler
            update_data=Signal::derive(move || {
                serde_json::to_string(&ImporterNimbyUpdate {
                    error: import_error.get(),
                }).unwrap_or_default()
            })
            size=(600, 500)
            position_key="importer-nimby"
        />
    }
}

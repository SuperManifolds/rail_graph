use crate::components::duration_input::DurationInput;
use crate::components::keyboard_shortcuts_editor::KeyboardShortcutsEditor;
use crate::components::tab_view::{Tab, TabPanel, TabView};
use crate::models::TrackHandedness;
use crate::ui_dispatch::{save_app_setting, CHECK_FOR_UPDATES_KEY, CRASH_REPORTING_KEY};
use chrono::Duration;
use railgraph_core::ops::{Op, SettingsOp};
use leptos::{
    component, create_rw_signal, create_signal, view, IntoView, Signal, SignalGet, SignalSet,
    WriteSignal,
};

/// How long the "Copied" confirmation stays on the copy button.
const COPIED_NOTICE_MS: u32 = 2000;

/// Persist an application toggle to the shared settings store.
fn save_app_toggle(key: &'static str, setter: WriteSignal<bool>, checked: bool) {
    setter.set(checked);
    save_app_setting(key, checked);
}

/// Status line for the agent API.
fn agent_api_status_text(status: &crate::tauri_bridge::AgentApiStatus) -> String {
    if let Some(error) = &status.error {
        return error.clone();
    }
    if status.running {
        return format!("Listening on {}", status.url);
    }
    "Off".to_string()
}

/// Run an agent API call and show its status or error.
fn apply_agent_status(
    call: impl std::future::Future<Output = Result<crate::tauri_bridge::AgentApiStatus, String>> + 'static,
    set_status: WriteSignal<Option<crate::tauri_bridge::AgentApiStatus>>,
    set_error: WriteSignal<Option<String>>,
) {
    leptos::spawn_local(async move {
        match call.await {
            Ok(status) => {
                set_error.set(None);
                set_status.set(Some(status));
            }
            Err(e) => set_error.set(Some(e)),
        }
    });
}

/// Keep the shown status on the server's, whoever starts or stops it.
fn follow_agent_status(set_status: WriteSignal<Option<crate::tauri_bridge::AgentApiStatus>>) {
    leptos::spawn_local(async move {
        let listening =
            crate::tauri_bridge::listen_agent_api_status(move |status| set_status.set(Some(status)))
                .await;
        if let Err(e) = listening {
            leptos::logging::error!("Failed to listen for agent API status: {e}");
        }
    });
}

/// Run a file-roots call and show the resulting list or error.
fn apply_file_roots(
    call: impl std::future::Future<Output = Result<Vec<String>, String>> + 'static,
    set_roots: WriteSignal<Vec<String>>,
    set_error: WriteSignal<Option<String>>,
) {
    leptos::spawn_local(async move {
        match call.await {
            Ok(roots) => set_roots.set(roots),
            Err(e) => set_error.set(Some(e)),
        }
    });
}

/// Save a port typed into the port field.
fn set_port(
    text: &str,
    set_status: WriteSignal<Option<crate::tauri_bridge::AgentApiStatus>>,
    set_error: WriteSignal<Option<String>>,
) {
    match text.trim().parse::<u16>() {
        Ok(port) => apply_agent_status(crate::tauri_bridge::agent_api_set_port(port), set_status, set_error),
        Err(_) => set_error.set(Some("Port must be a number from 1 to 65535".to_string())),
    }
}

/// Copy the `claude mcp add` command, which carries the token, to the clipboard.
fn copy_mcp_command(set_copied: WriteSignal<bool>, set_error: WriteSignal<Option<String>>) {
    leptos::spawn_local(async move {
        let copied = match crate::tauri_bridge::agent_api_mcp_command().await {
            Ok(command) => crate::tauri_bridge::copy_to_clipboard(&command).await,
            Err(e) => Err(e),
        };
        match copied {
            Ok(()) => {
                set_copied.set(true);
                gloo_timers::future::TimeoutFuture::new(COPIED_NOTICE_MS).await;
                set_copied.set(false);
            }
            Err(e) => set_error.set(Some(e)),
        }
    });
}

/// Replace the agent API token, so the old command and clients stop working.
fn regenerate_token(set_regenerated: WriteSignal<bool>, set_error: WriteSignal<Option<String>>) {
    leptos::spawn_local(async move {
        match crate::tauri_bridge::agent_api_regenerate_token().await {
            Ok(()) => {
                set_error.set(None);
                set_regenerated.set(true);
            }
            Err(e) => set_error.set(Some(e)),
        }
    });
}

/// Agent API controls: on/off, port, the `claude mcp add` command, a new
/// token, and the folders the agent may use for imports and exports.
#[component]
fn AgentApiSettings() -> impl IntoView {
    let (status, set_status) = create_signal(None::<crate::tauri_bridge::AgentApiStatus>);
    let (roots, set_roots) = create_signal(Vec::<String>::new());
    let (error, set_error) = create_signal(None::<String>);
    let (copied, set_copied) = create_signal(false);
    let (regenerated, set_regenerated) = create_signal(false);

    follow_agent_status(set_status);
    apply_agent_status(crate::tauri_bridge::agent_api_status(), set_status, set_error);
    apply_file_roots(crate::tauri_bridge::agent_file_roots(), set_roots, set_error);

    let enabled = move || status.get().is_some_and(|s| s.enabled);
    let port = move || status.get().map(|s| s.port.to_string()).unwrap_or_default();

    view! {
        <section class="settings-section">
            <h3>"Agent API"</h3>
            <label class="checkbox-label">
                <input
                    type="checkbox"
                    prop:checked=enabled
                    on:change=move |ev| apply_agent_status(
                        crate::tauri_bridge::agent_api_set_enabled(leptos::event_target_checked(&ev)),
                        set_status,
                        set_error,
                    )
                />
                <span>"Let AI agents (MCP clients) read and edit this project"</span>
            </label>
            <p class="help-text">
                {move || status.get().map(|s| agent_api_status_text(&s)).unwrap_or_default()}
            </p>
            <label>
                <span>"Port "</span>
                <input
                    type="number"
                    min="1"
                    max="65535"
                    prop:value=port
                    on:change=move |ev| set_port(&leptos::event_target_value(&ev), set_status, set_error)
                />
            </label>
            <p>
                <button class="reset-all-button" on:click=move |_| copy_mcp_command(set_copied, set_error)>
                    {move || if copied.get() { "Copied" } else { "Copy claude mcp add command" }}
                </button>
            </p>
            <p>
                <button class="reset-all-button" on:click=move |_| regenerate_token(set_regenerated, set_error)>
                    "Regenerate token"
                </button>
            </p>
            <p class="help-text">
                {move || if regenerated.get() {
                    "New token in use: the old one is refused. Copy the command again and add the server to your MCP client again."
                } else {
                    "The command includes the access token. Only programs on this computer can connect."
                }}
            </p>
            <h4>"Agent file folders"</h4>
            <p class="help-text">
                "Agents may only import from and export to these folders. With none, file access is off."
            </p>
            <ul>
                {move || roots.get().into_iter().map(|root| {
                    let remove_path = root.clone();
                    view! {
                        <li>
                            <span>{root}</span>
                            <button
                                class="shortcut-clear"
                                title="Remove folder"
                                on:click=move |_| apply_file_roots(
                                    crate::tauri_bridge::agent_file_roots_remove(remove_path.clone()),
                                    set_roots,
                                    set_error,
                                )
                            >
                                <i class="fa-solid fa-times"></i>
                            </button>
                        </li>
                    }
                }).collect::<Vec<_>>()}
            </ul>
            <button
                class="reset-all-button"
                on:click=move |_| apply_file_roots(crate::tauri_bridge::agent_file_roots_add(), set_roots, set_error)
            >
                "Add folder..."
            </button>
            {move || error.get().map(|e| view! { <p class="help-text">{e}</p> })}
        </section>
    }
}

/// Application-level settings backed by the Tauri store (not project data).
#[component]
fn ApplicationSettings() -> impl IntoView {
    let (check_updates, set_check_updates) = create_signal(true);
    let (crash_reports, set_crash_reports) = create_signal(true);

    leptos::spawn_local(async move {
        set_check_updates
            .set(crate::tauri_bridge::settings_store_get_bool(CHECK_FOR_UPDATES_KEY, true).await);
        set_crash_reports
            .set(crate::tauri_bridge::settings_store_get_bool(CRASH_REPORTING_KEY, true).await);
    });

    view! {
        <div class="settings-content">
            <div class="settings-section">
                <h3>"Updates"</h3>
                <label class="checkbox-label">
                    <input
                        type="checkbox"
                        checked=move || check_updates.get()
                        on:change=move |ev| save_app_toggle(
                            CHECK_FOR_UPDATES_KEY,
                            set_check_updates,
                            leptos::event_target_checked(&ev),
                        )
                    />
                    <span>"Check for updates on launch"</span>
                </label>
                <p class="help-text">
                    "You can always check manually via RailGraph → Check for Updates."
                </p>
            </div>

            <div class="settings-section">
                <h3>"Privacy"</h3>
                <label class="checkbox-label">
                    <input
                        type="checkbox"
                        checked=move || crash_reports.get()
                        on:change=move |ev| save_app_toggle(
                            CRASH_REPORTING_KEY,
                            set_crash_reports,
                            leptos::event_target_checked(&ev),
                        )
                    />
                    <span>"Send automatic crash reports"</span>
                </label>
                <p class="help-text">
                    "Crash diagnostics only — no personal data or project contents. Takes effect on next launch."
                </p>
            </div>

            <AgentApiSettings />
        </div>
    }
}

/// Change one project setting in the backend.
fn set_setting(op: SettingsOp, label: &str) {
    crate::state_sync::dispatch(vec![Op::Settings(op)], label);
}

#[component]
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn SettingsChild() -> impl IntoView {
    let settings = crate::state_sync::mirror().settings;
    let active_tab = create_rw_signal("project".to_string());

    let handle_handedness_change = move |handedness: TrackHandedness| {
        set_setting(SettingsOp::SetTrackHandedness { handedness }, "Set track handedness");
    };

    let handle_node_distance_change = move |grid_squares: f64| {
        set_setting(SettingsOp::SetDefaultNodeDistance { grid_squares }, "Set node distance");
    };

    let handle_minimum_separation_change = move |duration: Duration| {
        let op = SettingsOp::SetMinimumSeparation { seconds: duration.num_seconds() };
        set_setting(op, "Set minimum separation");
    };

    let handle_station_margin_change = move |duration: Duration| {
        let op = SettingsOp::SetStationMargin { seconds: duration.num_seconds() };
        set_setting(op, "Set station margin");
    };

    let handle_minimum_headway_change = move |duration: Duration| {
        let op = SettingsOp::SetMinimumHeadway { seconds: duration.num_seconds() };
        set_setting(op, "Set minimum headway");
    };

    let handle_junction_clearance_change = move |duration: Duration| {
        let op = SettingsOp::SetJunctionClearance { seconds: duration.num_seconds() };
        set_setting(op, "Set junction clearance");
    };

    let handle_minimum_path_wait_change = move |duration: Duration| {
        let op = SettingsOp::SetMinimumPathWait { seconds: duration.num_seconds() };
        set_setting(op, "Set minimum path signal wait");
    };

    let handle_ignore_same_direction_change = move |ignore: bool| {
        let op = SettingsOp::SetIgnoreSameDirectionPlatformConflicts { ignore };
        set_setting(op, "Set platform conflict check");
    };

    let handle_check_platform_length_change = move |check: bool| {
        set_setting(SettingsOp::SetCheckPlatformLength { check }, "Set platform length check");
    };

    let tabs = vec![
        Tab {
            id: "project".to_string(),
            label: "Project Settings".to_string(),
        },
        Tab {
            id: "shortcuts".to_string(),
            label: "Keyboard Shortcuts".to_string(),
        },
        Tab {
            id: "application".to_string(),
            label: "Application".to_string(),
        },
    ];

    view! {
        <div class="child-window-content">
            <TabView tabs=tabs active_tab=active_tab>
                <TabPanel when=Signal::derive(move || active_tab.get() == "project")>
                    <div class="settings-content">
                        <div class="settings-section">
                            <h3>"Track Operation"</h3>
                            <p class="section-description">
                                "Configure default platform and track direction assignments"
                            </p>

                            <div class="radio-group">
                                <label class="radio-label">
                                    <input
                                        type="radio"
                                        name="handedness"
                                        checked=move || matches!(settings.get().track_handedness, TrackHandedness::RightHand)
                                        on:change=move |_| handle_handedness_change(TrackHandedness::RightHand)
                                    />
                                    <span class="radio-text">
                                        <strong>"Right-hand traffic"</strong>
                                        <span class="radio-description">
                                            "Trains drive on the right (forward trains use right platforms, right tracks go forward)"
                                        </span>
                                    </span>
                                </label>

                                <label class="radio-label">
                                    <input
                                        type="radio"
                                        name="handedness"
                                        checked=move || matches!(settings.get().track_handedness, TrackHandedness::LeftHand)
                                        on:change=move |_| handle_handedness_change(TrackHandedness::LeftHand)
                                    />
                                    <span class="radio-text">
                                        <strong>"Left-hand traffic"</strong>
                                        <span class="radio-description">
                                            "Trains drive on the left (forward trains use left platforms, left tracks go forward)"
                                        </span>
                                    </span>
                                </label>
                            </div>
                        </div>

                        <div class="settings-section">
                            <h3>"Layout"</h3>
                            <p class="section-description">
                                "Configure default spacing for station positioning in infrastructure editor"
                            </p>

                            <div class="form-field">
                                <label>
                                    "Default Node Distance "
                                    <span class="help-text">
                                        {move || {
                                            #[allow(clippy::cast_possible_truncation)]
                                            let grid_squares = settings.get().default_node_distance_grid_squares.round() as i32;
                                            format!("(grid squares, {} px)", grid_squares * 30)
                                        }}
                                    </span>
                                </label>
                                <input
                                    type="number"
                                    min="1"
                                    max="20"
                                    step="1"
                                    prop:value=move || {
                                        #[allow(clippy::cast_possible_truncation)]
                                        let grid_squares = settings.get().default_node_distance_grid_squares.round() as i32;
                                        grid_squares.to_string()
                                    }
                                    on:input=move |ev| {
                                        if let Ok(val) = leptos::event_target_value(&ev).parse::<f64>() {
                                            handle_node_distance_change(val);
                                        }
                                    }
                                />
                                <p class="help-text">
                                    "Affects auto-layout, alignment, and rotation operations. Range: 1-20. Default: 4 (120 px)."
                                </p>
                            </div>
                        </div>

                        <div class="settings-section">
                            <h3>"Train Buffers"</h3>
                            <p class="section-description">
                                "Configure timing buffers for conflict detection"
                            </p>

                            <div class="form-field">
                                <label>
                                    "Minimum Separation"
                                </label>
                                <DurationInput
                                    duration=Signal::derive(move || settings.get().minimum_separation)
                                    on_change=handle_minimum_separation_change
                                />
                                <p class="help-text">
                                    "Minimum time separation between trains."
                                </p>
                            </div>

                            <div class="form-field">
                                <label>
                                    "Station Crossing Margin"
                                </label>
                                <DurationInput
                                    duration=Signal::derive(move || settings.get().station_margin)
                                    on_change=handle_station_margin_change
                                />
                                <p class="help-text">
                                    "Time margin for determining if track intersections near stations are valid crossings."
                                </p>
                            </div>

                            <div class="form-field">
                                <label>
                                    "Minimum Headway"
                                </label>
                                <DurationInput
                                    duration=Signal::derive(move || settings.get().minimum_headway)
                                    on_change=handle_minimum_headway_change
                                />
                                <p class="help-text">
                                    "Minimum time between trains entering or leaving the same track in the same direction, on sections without signal blocks."
                                </p>
                            </div>

                            <div class="form-field">
                                <label>
                                    "Junction Clearance"
                                </label>
                                <DurationInput
                                    duration=Signal::derive(move || settings.get().junction_clearance)
                                    on_change=handle_junction_clearance_change
                                />
                                <p class="help-text">
                                    "Minimum time between crossing or merging movements through a junction that is not grade-separated."
                                </p>
                            </div>

                            <div class="form-field">
                                <label>
                                    "Minimum Path Signal Wait"
                                </label>
                                <DurationInput
                                    duration=Signal::derive(move || settings.get().minimum_path_wait)
                                    on_change=handle_minimum_path_wait_change
                                />
                                <p class="help-text">
                                    "Shortest wait at a NIMBY Rails path signal that is reported as a conflict. Trains often run a little early and absorb shorter waits."
                                </p>
                            </div>

                            <div>
                                <label class="checkbox-label">
                                    <input
                                        type="checkbox"
                                        checked=move || settings.get().ignore_same_direction_platform_conflicts
                                        on:change=move |ev| handle_ignore_same_direction_change(leptos::event_target_checked(&ev))
                                    />
                                    <span>"Ignore platform conflicts for same-direction arrivals"</span>
                                </label>
                                <p class="help-text">
                                    "When enabled, trains arriving at the same platform from the same track will not generate conflicts."
                                </p>
                            </div>

                            <div>
                                <label class="checkbox-label">
                                    <input
                                        type="checkbox"
                                        checked=move || settings.get().check_platform_length
                                        on:change=move |ev| handle_check_platform_length_change(leptos::event_target_checked(&ev))
                                    />
                                    <span>"Check platform length"</span>
                                </label>
                                <p class="help-text">
                                    "When enabled, stops at platforms shorter than the train generate conflicts. Meets where a train does not fit are checked either way. Off for NIMBY Rails imports."
                                </p>
                            </div>
                        </div>

                        <p class="help-text settings-live-note">"Changes apply immediately."</p>
                    </div>
                </TabPanel>

                <TabPanel when=Signal::derive(move || active_tab.get() == "shortcuts")>
                    <KeyboardShortcutsEditor />
                </TabPanel>

                <TabPanel when=Signal::derive(move || active_tab.get() == "application")>
                    <ApplicationSettings />
                </TabPanel>
            </TabView>
        </div>
    }
}

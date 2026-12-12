use crate::components::alpha_disclaimer::AlphaDisclaimer;
use crate::components::button::Button;
use crate::components::changelog_popup::ChangelogPopup;
use crate::components::infrastructure_view::InfrastructureView;
use crate::components::project_manager::ProjectManager;
use crate::components::report_issue_button::ReportIssueButton;
use crate::components::time_graph::TimeGraph;
use crate::components::toast::{Toast, ToastNotification};
use crate::conflict::Conflict;
#[allow(unused_imports)]
use crate::logging::log;
use crate::models::{GraphView, Project, ViewportState};
use crate::state_sync::{self, FullLoad};
use crate::user_settings_ext::UserSettingsStorage;
use crate::sync::{self, SyncEnvelope, SyncKind};
use crate::train_journey::TrainJourney;
use crate::tauri_bridge::ConflictDetector;
use railgraph_core::ops::{ObjectId, Op, ViewOp};
use railgraph_core::models::ShortcutScope;
use railgraph_core::ui_actions::{
    day_filter_name, parse_day, push_activity, ActionScope, ActivityEntry, TabRef, UiAction,
    UiState, AGENT_HIGHLIGHT_MS, INFRASTRUCTURE_TAB_ID, UI_STATE_DEBOUNCE_MS,
};
use crate::presence::{parse_ids, Highlights, PresenceSignals};
use crate::ui_dispatch;
use leptos::{
    component, create_effect, create_signal, event_target_value, provide_context, spawn_local,
    store_value, view, Callback, IntoView, Show, Signal, SignalGet, SignalGetUntracked, SignalSet,
    SignalUpdate, SignalWith, SignalWithUntracked, WriteSignal,
};
use wasm_bindgen::JsCast;
use leptos_meta::{provide_meta_context, Title};
use std::collections::HashMap;
use uuid::Uuid;

/// Args for conflict detection: visible line ids, day filter, view edge filter
type ConflictDetectArgs = (Vec<Uuid>, Option<chrono::Weekday>, Option<Vec<usize>>);

#[derive(Clone, PartialEq)]
pub enum AppTab {
    Infrastructure,
    GraphView(Uuid),
}

/// Signals that show a view as a tab of this window.
#[derive(Clone, Copy)]
struct ViewTabs {
    views: leptos::ReadSignal<Vec<GraphView>>,
    set_window_tabs: WriteSignal<Vec<String>>,
    set_viewport_states: WriteSignal<HashMap<Uuid, ViewportState>>,
    set_active_tab: WriteSignal<AppTab>,
}

/// Open a tab for the view in `pending` once the backend's change that
/// created it has reached this window.
fn open_created_view_tabs(
    pending: leptos::ReadSignal<Option<Uuid>>,
    set_pending: WriteSignal<Option<Uuid>>,
    tabs: ViewTabs,
) {
    create_effect(move |_| {
        let Some(view_id) = pending.get() else { return };
        let Some(view) = tabs.views.with(|views| views.iter().find(|v| v.id == view_id).cloned()) else {
            return;
        };
        set_pending.set(None);
        tabs.set_viewport_states.update(|states| {
            states.insert(view_id, view.viewport_state);
        });
        let tab_id = view_id.to_string();
        tabs.set_window_tabs.update(|window_tabs| {
            if !window_tabs.contains(&tab_id) {
                window_tabs.push(tab_id);
            }
        });
        tabs.set_active_tab.set(AppTab::GraphView(view_id));
    });
}

/// Restore the active tab from saved state
fn restore_active_tab(tab_id: &str, views: &[GraphView], set_active_tab: WriteSignal<AppTab>) {
    if tab_id == INFRASTRUCTURE_TAB_ID {
        set_active_tab.set(AppTab::Infrastructure);
        return;
    }

    let Ok(uuid) = Uuid::parse_str(tab_id) else {
        return;
    };

    if views.iter().any(|v| v.id == uuid) {
        set_active_tab.set(AppTab::GraphView(uuid));
    }
}

fn handle_sync_event(
    envelope: SyncEnvelope,
    set_incoming_drag_tab: WriteSignal<Option<(String, String)>>,
    set_drag_was_dropped: WriteSignal<bool>,
    window_tabs: leptos::ReadSignal<Vec<String>>,
    set_window_tabs: WriteSignal<Vec<String>>,
    set_active_tab: WriteSignal<AppTab>,
    views: leptos::ReadSignal<Vec<GraphView>>,
    remote_layouts: leptos::StoredValue<HashMap<String, crate::models::WindowLayout>>,
) {
    match envelope.kind {
        SyncKind::TabDragStart { tab_id } => {
            set_incoming_drag_tab.set(Some((tab_id, envelope.source_window.clone())));
        }
        SyncKind::TabDragCancel => {
            set_incoming_drag_tab.set(None);
        }
        SyncKind::TabDrop { tab_id, target_window, insert_index } => {
            let my = crate::tauri_bridge::get_current_window_label().unwrap_or_default();
            if target_window == my {
                set_window_tabs.update(|tabs| {
                    if !tabs.contains(&tab_id) {
                        let idx = insert_index.min(tabs.len());
                        tabs.insert(idx, tab_id.clone());
                    }
                });
                restore_active_tab(&tab_id, &views.get_untracked(), set_active_tab);
            } else {
                set_window_tabs.update(|tabs| tabs.retain(|t| *t != tab_id));
            }
            set_drag_was_dropped.set(true);
            set_incoming_drag_tab.set(None);
        }
        SyncKind::TabDragEnd { tab_id, screen_x, screen_y } => {
            set_incoming_drag_tab.set(None);
            if screen_x == 0 && screen_y == 0 {
                return;
            }
            leptos::spawn_local(async move {
                let Some(bounds) = crate::tauri_bridge::get_window_bounds().await else {
                    return;
                };
                // screenX/screenY are CSS (logical) pixels; bounds are physical.
                // Scale logical → physical for comparison.
                let scale = web_sys::window()
                    .map_or(1.0, |w| w.device_pixel_ratio());
                #[allow(clippy::cast_possible_truncation)]
                let phys_x = (f64::from(screen_x) * scale) as i32;
                #[allow(clippy::cast_possible_truncation)]
                let phys_y = (f64::from(screen_y) * scale) as i32;
                #[allow(clippy::cast_possible_wrap)]
                let in_x = phys_x >= bounds.x && phys_x <= bounds.x + bounds.width as i32;
                #[allow(clippy::cast_possible_wrap)]
                let in_y = phys_y >= bounds.y && phys_y <= bounds.y + bounds.height as i32;
                if !in_x || !in_y {
                    return;
                }
                let my_label = crate::tauri_bridge::get_current_window_label()
                    .unwrap_or_default();
                let insert_idx = window_tabs.get_untracked().len();
                sync::broadcast_tab_drop(&my_label, &tab_id, &my_label, insert_idx);
                set_window_tabs.update(|tabs| {
                    if !tabs.contains(&tab_id) {
                        tabs.push(tab_id.clone());
                    }
                });
                restore_active_tab(&tab_id, &views.get_untracked(), set_active_tab);
            });
        }
        SyncKind::WindowClosing => {
            remote_layouts.update_value(|layouts| {
                layouts.remove(&envelope.source_window);
            });
        }
        SyncKind::LayoutUpdate { window_id, tab_ids, active_tab_id, bounds } => {
            remote_layouts.update_value(|layouts| {
                layouts.insert(window_id.clone(), crate::models::WindowLayout {
                    window_id: Uuid::parse_str(&window_id).unwrap_or_else(|_| Uuid::new_v4()),
                    tab_ids,
                    active_tab_id,
                    bounds,
                });
            });
        }
    }
}

/// The window's tab strip and active tab.
#[derive(Clone, Copy)]
struct TabControl {
    window_tabs: leptos::ReadSignal<Vec<String>>,
    set_window_tabs: WriteSignal<Vec<String>>,
    active_tab: leptos::ReadSignal<AppTab>,
    set_active_tab: WriteSignal<AppTab>,
    views: leptos::ReadSignal<Vec<GraphView>>,
}

impl TabControl {
    fn is_active(self, tab_id: &str) -> bool {
        match self.active_tab.get_untracked() {
            AppTab::Infrastructure => tab_id == INFRASTRUCTURE_TAB_ID,
            AppTab::GraphView(id) => tab_id == id.to_string(),
        }
    }

    /// Show a tab, adding it to the strip when missing. Views that no
    /// longer exist are skipped.
    fn switch(self, tab_id: &str) {
        let exists = tab_id == INFRASTRUCTURE_TAB_ID
            || Uuid::parse_str(tab_id).is_ok_and(|id| self.views.with_untracked(|views| views.iter().any(|v| v.id == id)));
        if !exists {
            leptos::logging::warn!("No view {tab_id}");
            return;
        }
        self.set_window_tabs.update(|tabs| {
            if !tabs.iter().any(|t| t == tab_id) {
                tabs.push(tab_id.to_string());
            }
        });
        restore_active_tab(tab_id, &self.views.get_untracked(), self.set_active_tab);
    }

    /// Close a tab; when it was active, the first remaining tab shows.
    fn close(self, tab_id: &str) {
        let was_active = self.is_active(tab_id);
        self.set_window_tabs.update(|tabs| tabs.retain(|t| t != tab_id));
        if !was_active {
            return;
        }
        match self.window_tabs.get_untracked().first() {
            Some(first_tab) => restore_active_tab(first_tab, &self.views.get_untracked(), self.set_active_tab),
            None => self.set_active_tab.set(AppTab::Infrastructure),
        }
    }

    /// Put the listed tabs first, in their order; the others follow.
    fn reorder(self, order: &[String]) {
        self.set_window_tabs.update(|tabs| {
            let mut reordered: Vec<String> = order.iter().filter(|t| tabs.contains(t)).cloned().collect();
            reordered.extend(tabs.iter().filter(|t| !order.contains(t)).cloned());
            *tabs = reordered;
        });
    }

    /// Move a tab to another main window, or into a new one.
    fn move_to_window(self, tab_id: &str, target: Option<&str>) {
        let my_label = crate::tauri_bridge::get_current_window_label().unwrap_or_default();
        match target {
            Some(target) if target == my_label => {}
            Some(target) => {
                sync::broadcast_tab_drop(&my_label, tab_id, target, usize::MAX);
                self.close(tab_id);
            }
            None => {
                if self.window_tabs.get_untracked().len() < 2 {
                    leptos::logging::warn!("A window keeps its last tab");
                    return;
                }
                self.close(tab_id);
                let tab_id = tab_id.to_string();
                spawn_local(async move {
                    if let Err(e) = crate::tauri_bridge::create_main_window(Some(&tab_id), None, None).await {
                        leptos::logging::error!("Failed to open the tab in a new window: {e}");
                    }
                });
            }
        }
    }

    /// The first graph view to show: one of this window's tabs, else the
    /// project's first view.
    fn first_view_tab(self) -> Option<String> {
        let views = self.views.get_untracked();
        let in_window = self
            .window_tabs
            .get_untracked()
            .into_iter()
            .find(|tab| Uuid::parse_str(tab).is_ok_and(|id| views.iter().any(|v| v.id == id)));
        in_window.or_else(|| views.first().map(|view| view.id.to_string()))
    }
}

/// The tab order after dropping the dragged view's tab on another view's
/// tab, as tab refs. `None` when nothing moves.
fn dragged_tab_order(tabs: &[String], dragged: Uuid, target: Uuid) -> Option<Vec<TabRef>> {
    if dragged == target {
        return None;
    }
    let from = tabs.iter().position(|t| *t == dragged.to_string())?;
    let to = tabs.iter().position(|t| *t == target.to_string())?;
    let mut order = tabs.to_vec();
    let item = order.remove(from);
    order.insert(to, item);
    Some(order.iter().filter_map(|tab| TabRef::from_tab_id(tab)).collect())
}

/// What the window-level action handler changes.
#[derive(Clone, Copy)]
struct WindowUi {
    tabs: TabControl,
    sidebar_visible: leptos::ReadSignal<bool>,
    set_sidebar_visible: WriteSignal<bool>,
    set_selected_day: WriteSignal<Option<chrono::Weekday>>,
    set_show_project_manager: WriteSignal<bool>,
}

fn tab_ref(tab: &AppTab) -> TabRef {
    match tab {
        AppTab::Infrastructure => TabRef::Infrastructure,
        AppTab::GraphView(id) => TabRef::View { view: ObjectId::View(*id) },
    }
}

/// The shortcut scope of the active tab.
fn shortcut_scope(tab: &AppTab) -> ShortcutScope {
    match tab {
        AppTab::Infrastructure => ShortcutScope::Infrastructure,
        AppTab::GraphView(_) => ShortcutScope::GraphView,
    }
}

/// Show the tab and sidebar `action` needs. Returns whether anything changed,
/// in which case the action runs again once they have mounted.
fn prepare_for(action: &UiAction, ui: WindowUi) -> bool {
    let mut changed = false;
    if action.needs_sidebar() && !ui.sidebar_visible.get_untracked() {
        ui.set_sidebar_visible.set(true);
        changed = true;
    }
    let on_infrastructure = ui.tabs.active_tab.get_untracked() == AppTab::Infrastructure;
    match action.scope() {
        ActionScope::Infrastructure if !on_infrastructure => {
            ui.tabs.switch(INFRASTRUCTURE_TAB_ID);
            changed = true;
        }
        ActionScope::Graph if on_infrastructure => match ui.tabs.first_view_tab() {
            Some(view_tab) => {
                ui.tabs.switch(&view_tab);
                changed = true;
            }
            None => leptos::logging::warn!("{} needs a graph view", action.name()),
        },
        _ => {}
    }
    changed
}

/// Run the actions the window itself owns: tabs, day filter, sidebar and
/// the Project Manager. Actions for a tab or panel that isn't showing run
/// again once it shows.
fn handle_window_action(action: &UiAction, ui: WindowUi) {
    if prepare_for(action, ui) {
        ui_dispatch::run_later(action.clone());
        return;
    }
    match action {
        UiAction::SwitchTab { tab } | UiAction::AddTab { tab } => {
            if let Some(tab_id) = tab.tab_id() {
                ui.tabs.switch(&tab_id);
            }
        }
        UiAction::CloseTab { tab } => {
            if let Some(tab_id) = tab.tab_id() {
                ui.tabs.close(&tab_id);
            }
        }
        UiAction::ReorderTabs { tabs } => {
            let order: Vec<String> = tabs.iter().filter_map(TabRef::tab_id).collect();
            ui.tabs.reorder(&order);
        }
        UiAction::MoveTabToWindow { tab, window } => {
            if let Some(tab_id) = tab.tab_id() {
                ui.tabs.move_to_window(&tab_id, window.as_deref());
            }
        }
        UiAction::SetDayFilter { day } => {
            ui.set_selected_day.set(day.as_deref().and_then(|day| parse_day(day).ok()));
        }
        UiAction::ToggleSidebar => ui.set_sidebar_visible.update(|visible| *visible = !*visible),
        UiAction::OpenProjectManager => ui.set_show_project_manager.set(true),
        _ => {}
    }
}

/// The agent's activity as this window shows it.
#[derive(Clone, Copy)]
struct AgentActivity {
    activity: WriteSignal<Vec<ActivityEntry>>,
    highlight_ids: leptos::RwSignal<Vec<ObjectId>>,
    /// Counts highlight changes, so an old timer leaves a newer highlight.
    highlight_serial: leptos::StoredValue<u64>,
    follow_agent: leptos::RwSignal<bool>,
}

impl AgentActivity {
    /// Show a new entry: log it, highlight what it touched for
    /// `AGENT_HIGHLIGHT_MS`, and pan to it when following the agent.
    fn show(self, entry: ActivityEntry) {
        let ids = parse_ids(&entry.touched);
        if !ids.is_empty() {
            self.highlight(ids);
        }
        if self.follow_agent.get_untracked() {
            if let Some(object) = entry.follow_target() {
                ui_dispatch::run_later(UiAction::CenterOn { object });
            }
        }
        self.activity.update(|log| push_activity(log, entry));
    }

    fn highlight(self, ids: Vec<ObjectId>) {
        self.highlight_serial.update_value(|serial| *serial += 1);
        let serial = self.highlight_serial.get_value();
        self.highlight_ids.set(ids);
        let clear = move || {
            if self.highlight_serial.try_get_value() == Some(serial) {
                self.highlight_ids.set(Vec::new());
            }
        };
        leptos::set_timeout(clear, std::time::Duration::from_millis(AGENT_HIGHLIGHT_MS));
    }

    /// Put the backend's log before entries that arrived while it loaded.
    fn load(self, loaded: Vec<ActivityEntry>) {
        self.activity.update(|log| {
            let last_loaded = loaded.last().map_or(0, |entry| entry.seq);
            let arrived: Vec<ActivityEntry> = log.drain(..).filter(|entry| entry.seq > last_loaded).collect();
            *log = loaded;
            for entry in arrived {
                push_activity(log, entry);
            }
        });
    }
}

/// Load the agent's activity log and follow new entries.
fn listen_for_agent_activity(agent: AgentActivity) {
    spawn_local(async move {
        if let Err(e) = crate::tauri_bridge::listen_agent_activity(move |entry| agent.show(entry)).await {
            leptos::logging::error!("Failed to listen for agent activity: {e}");
        }
        match crate::tauri_bridge::agent_activity().await {
            Ok(loaded) => agent.load(loaded),
            Err(e) => leptos::logging::error!("Failed to load agent activity: {e}"),
        }
    });
}

/// Run the view actions the agent sends to this window and tell the backend
/// whether each ran.
fn listen_for_agent_actions(window_label: String) {
    spawn_local(async move {
        let listening = crate::tauri_bridge::listen_agent_ui_actions(move |envelope| {
            if envelope.window != window_label {
                return;
            }
            let error = ui_dispatch::try_run(envelope.action).err();
            spawn_local(async move {
                if let Err(e) = crate::tauri_bridge::answer_ui_action(envelope.seq, error).await {
                    leptos::logging::error!("Failed to answer the agent's action: {e}");
                }
            });
        })
        .await;
        if let Err(e) = listening {
            leptos::logging::error!("Failed to listen for agent actions: {e}");
        }
    });
}

/// Report the window's UI state to the backend at most every
/// `UI_STATE_DEBOUNCE_MS`, and track focus.
fn report_ui_state(ui_state: leptos::RwSignal<UiState>) {
    let report = store_value(leptos::leptos_dom::helpers::debounce(
        std::time::Duration::from_millis(UI_STATE_DEBOUNCE_MS),
        move |()| {
            let Some(state) = ui_state.try_get_untracked() else { return };
            spawn_local(async move {
                if let Err(e) = crate::tauri_bridge::report_ui_state(&state).await {
                    leptos::logging::warn!("Failed to report UI state: {e}");
                }
            });
        },
    ));
    create_effect(move |_| {
        ui_state.track();
        report.update_value(|report| report(()));
    });
    let focused = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.has_focus().ok())
        .unwrap_or(false);
    ui_dispatch::update_state(|state| state.focused = focused);
    leptos::leptos_dom::helpers::window_event_listener(leptos::ev::focus, |_| {
        ui_dispatch::update_state(|state| state.focused = true);
    });
    leptos::leptos_dom::helpers::window_event_listener(leptos::ev::blur, |_| {
        ui_dispatch::update_state(|state| state.focused = false);
    });
}

async fn save_metadata_snapshot(
    window_id: String,
    tabs: Vec<String>,
    active_tab: Option<String>,
    viewports: HashMap<Uuid, ViewportState>,
) {
    let wid = Uuid::parse_str(&window_id).unwrap_or_else(|_| Uuid::new_v4());
    let layout = crate::models::WindowLayout {
        window_id: wid,
        tab_ids: tabs,
        active_tab_id: active_tab,
        bounds: crate::tauri_bridge::get_window_bounds().await,
    };
    let layouts_json = serde_json::to_string(&vec![layout]).unwrap_or_default();
    let viewports_map: HashMap<String, &ViewportState> = viewports
        .iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let viewports_json = serde_json::to_string(&viewports_map).unwrap_or_default();
    let _ = crate::tauri_bridge::save_window_metadata(&layouts_json, &viewports_json).await;
}

#[component]
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn App(
    #[prop(optional)] window_id: Option<String>,
    #[prop(default = false)] is_secondary: bool,
    #[prop(optional)] initial_tab: Option<String>,
) -> impl IntoView {
    provide_meta_context();

    let window_label = crate::tauri_bridge::get_current_window_label()
        .unwrap_or_else(|| "main".to_string());
    let window_id_stored = store_value(window_id.unwrap_or_else(|| Uuid::new_v4().to_string()));

    let (window_tabs, set_window_tabs) = create_signal(Vec::<String>::new());
    let (incoming_drag_tab, set_incoming_drag_tab) = create_signal(None::<(String, String)>);

    let (active_tab, set_active_tab) = create_signal(AppTab::Infrastructure);

    let (is_loading, set_is_loading) = create_signal(true);
    let (initial_load_complete, set_initial_load_complete) = create_signal(false);

    let (viewport_states, set_viewport_states) =
        create_signal(HashMap::<Uuid, ViewportState>::new());
    let (infrastructure_viewport, set_infrastructure_viewport) =
        create_signal(ViewportState::default());

    let (train_journeys, set_train_journeys) =
        create_signal(std::collections::HashMap::<uuid::Uuid, TrainJourney>::new());
    let (selected_day, set_selected_day) = create_signal(None::<chrono::Weekday>);

    let (show_project_manager, set_show_project_manager) = create_signal(false);
    let (current_project, set_current_project) = create_signal(Project::empty());

    let (sidebar_visible, set_sidebar_visible) = create_signal(true);

    let (user_settings, set_user_settings) = create_signal(crate::models::UserSettings::default());

    let (is_capturing_shortcut, set_is_capturing_shortcut) = create_signal(false);

    let ui_state = ui_dispatch::install(set_user_settings);

    let (manual_open_changelog, set_manual_open_changelog) = create_signal(false);

    let (toast, set_toast) = create_signal(Toast::default());

    let show_toast = move |message: String| {
        set_toast.set(Toast::new(message));

        if let Some(window) = web_sys::window() {
            let callback = wasm_bindgen::closure::Closure::once(move || {
                set_toast.update(|t| t.visible = false);
            });
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                callback.as_ref().unchecked_ref(),
                2000,
            );
            callback.forget();
        }
    };

    // Load user settings on mount
    create_effect(move |_| {
        match crate::models::UserSettings::load() {
            Ok(settings) => {
                set_user_settings.set(settings);
            }
            Err(e) => {
                leptos::logging::warn!("Failed to load user settings: {}", e);
            }
        }
    });

    // Load the project from the backend and keep the project signals in sync
    let initial_tab_mount = initial_tab.clone();
    let on_full_load = move |project: &Project, kind: FullLoad| {
        let project_views = &project.views;
        set_current_project.set(project.clone());

        let viewports: HashMap<Uuid, ViewportState> = project_views
            .iter()
            .map(|v| (v.id, v.viewport_state.clone()))
            .collect();
        set_viewport_states.set(viewports);
        set_infrastructure_viewport.set(project.infrastructure_viewport.clone());

        if kind != FullLoad::Initial {
            return;
        }

        // Populate per-window tabs
        let my_wid = window_id_stored.get_value();
        let tabs = if is_secondary {
            let saved = project.window_layouts.iter()
                .find(|l| l.window_id.to_string() == my_wid);
            if let Some(layout) = saved {
                layout.tab_ids.clone()
            } else if let Some(ref tab_id) = initial_tab_mount {
                vec![tab_id.clone()]
            } else {
                vec![INFRASTRUCTURE_TAB_ID.to_string()]
            }
        } else {
            let saved_layout = project.window_layouts.first();
            if let Some(layout) = saved_layout {
                layout.tab_ids.clone()
            } else {
                let mut tabs: Vec<String> = vec![INFRASTRUCTURE_TAB_ID.to_string()];
                tabs.extend(project_views.iter().map(|v| v.id.to_string()));
                tabs
            }
        };
        set_window_tabs.set(tabs);

        // Restore active tab
        if is_secondary {
            let saved_active = project.window_layouts.iter()
                .find(|l| l.window_id.to_string() == my_wid)
                .and_then(|l| l.active_tab_id.clone());
            if let Some(ref tab_id) = saved_active.or(initial_tab_mount.clone()) {
                restore_active_tab(tab_id, project_views, set_active_tab);
            }
        } else {
            let saved_active = project.window_layouts.first()
                .and_then(|l| l.active_tab_id.clone())
                .or(project.active_tab_id.clone());
            if let Some(tab_id) = saved_active {
                restore_active_tab(&tab_id, project_views, set_active_tab);
            } else if let Some(first_view) = project_views.first() {
                set_active_tab.set(AppTab::GraphView(first_view.id));
            }
        }

        set_initial_load_complete.set(true);
    };
    let project_signals = state_sync::create(on_full_load);
    let state_sync::ProjectSignals {
        graph, lines, views, folders, settings, legend, conflict_inputs_rev, generations,
    } = project_signals;

    let remote_layouts = store_value(HashMap::<String, crate::models::WindowLayout>::new());

    // The agent's activity, highlights of what it touched, Follow agent
    let (activity, set_activity) = create_signal(Vec::<ActivityEntry>::new());
    let follow_agent = leptos::create_rw_signal(false);
    let highlight_ids = leptos::create_rw_signal(Vec::<ObjectId>::new());
    let highlights: Signal<Highlights> = leptos::create_memo(move |_| {
        highlight_ids.with(|ids| {
            if ids.is_empty() {
                return Highlights::default();
            }
            generations.with(|generations| graph.with(|graph| Highlights::resolve(ids, generations, graph)))
        })
    })
    .into();
    provide_context(PresenceSignals { activity, follow_agent });
    listen_for_agent_activity(AgentActivity {
        activity: set_activity,
        highlight_ids,
        highlight_serial: store_value(0),
        follow_agent,
    });
    listen_for_agent_actions(window_label.clone());
    report_ui_state(ui_state);

    // Broadcast window-closing when this window is about to close
    let close_label = window_label.clone();
    leptos::leptos_dom::helpers::window_event_listener(leptos::ev::beforeunload, move |_| {
        sync::broadcast_window_closing(&close_label);
    });

    // Broadcast layout to other windows whenever tabs or active tab change
    let layout_label = window_label.clone();
    let layout_wid = window_id_stored;
    create_effect(move |_| {
        let tabs = window_tabs.get();
        let current_tab = active_tab.get();
        if !initial_load_complete.get_untracked() {
            return;
        }
        let active = match current_tab {
            AppTab::Infrastructure => Some(INFRASTRUCTURE_TAB_ID.to_string()),
            AppTab::GraphView(uuid) => Some(uuid.to_string()),
        };
        sync::broadcast_layout_update(
            &layout_label,
            &layout_wid.get_value(),
            &tabs,
            active.as_deref(),
        );

        let wid = layout_wid.get_value();
        let active_clone = active.clone();
        let tabs_clone = tabs.clone();
        let vp = viewport_states.get_untracked();
        spawn_local(async move {
            save_metadata_snapshot(wid, tabs_clone, active_clone, vp).await;
        });
    });

    // Restore secondary windows from saved layouts on launch
    let is_primary_for_restore = !is_secondary;
    create_effect(move |ran: Option<bool>| {
        if ran.is_some() || !initial_load_complete.get() {
            return true;
        }
        if !is_primary_for_restore {
            return true;
        }
        let proj = current_project.get_untracked();
        for layout in proj.window_layouts.iter().skip(1) {
            let wid = layout.window_id.to_string();
            let bounds = layout.bounds.clone();
            spawn_local(async move {
                if let Err(e) = crate::tauri_bridge::create_main_window(
                    None,
                    Some(&wid),
                    bounds.as_ref(),
                ).await {
                    leptos::logging::error!("Failed to restore window: {e}");
                }
            });
        }
        true
    });

    // Mark loading complete once initial data is loaded
    create_effect(move |_| {
        if initial_load_complete.get() {
            set_is_loading.set(false);
        }
    });

    // Generate train journeys when lines or graph change
    create_effect(move |_| {
        let current_lines = lines.get();
        let current_graph = graph.get();
        let day_filter = selected_day.get();

        let visible_lines: Vec<_> = current_lines
            .into_iter()
            .filter(|line| line.visible)
            .collect();

        let new_journeys =
            TrainJourney::generate_journeys(&visible_lines, &current_graph, day_filter);
        set_train_journeys.set(new_journeys);
    });

    // Compute conflicts at app level
    let (conflicts, set_conflicts) = create_signal(Vec::new());
    let (is_calculating_conflicts, set_is_calculating_conflicts) = create_signal(false);

    let detector = store_value(ConflictDetector::new(set_conflicts, set_is_calculating_conflicts));

    let debounced_detect_conflicts = store_value(leptos::leptos_dom::helpers::debounce(
        std::time::Duration::from_millis(300),
        move |(visible_line_ids, day_filter, view_edge_filter): ConflictDetectArgs| {
            detector.update_value(|d| {
                d.detect(visible_line_ids, day_filter, view_edge_filter);
            });
        },
    ));

    // The backend computes conflicts from its own project, so detection
    // re-runs once the backend holds a change to lines, graph or settings.
    create_effect(move |_| {
        if !initial_load_complete.get() {
            return;
        }

        conflict_inputs_rev.track();
        let day_filter = selected_day.get();

        let view_edge_filter = match active_tab.get() {
            AppTab::GraphView(view_id) => {
                views.get_untracked()
                    .iter()
                    .find(|v| v.id == view_id)
                    .and_then(|v| v.edge_path.clone())
            }
            AppTab::Infrastructure => None,
        };

        let visible_line_ids: Vec<Uuid> = lines
            .get_untracked()
            .iter()
            .filter(|line| line.visible)
            .map(|line| line.id)
            .collect();

        debounced_detect_conflicts.update_value(|f| {
            f((visible_line_ids, day_filter, view_edge_filter));
        });
    });

    let raw_conflicts: Signal<Vec<Conflict>> = conflicts.into();

    let (pending_view_tab, set_pending_view_tab) = create_signal(None::<Uuid>);
    open_created_view_tabs(
        pending_view_tab,
        set_pending_view_tab,
        ViewTabs {
            views,
            set_window_tabs,
            set_viewport_states,
            set_active_tab,
        },
    );
    let on_create_view = Callback::new(move |op: ViewOp| {
        state_sync::dispatch_with(vec![Op::View(op)], "Create view", move |result| {
            if let Some(ObjectId::View(view_id)) = result.ok().and_then(|r| r.created.first().copied()) {
                set_pending_view_tab.set(Some(view_id));
            }
        });
    });

    let tab_control = TabControl {
        window_tabs,
        set_window_tabs,
        active_tab,
        set_active_tab,
        views,
    };
    let window_ui = WindowUi {
        tabs: tab_control,
        sidebar_visible,
        set_sidebar_visible,
        set_selected_day,
        set_show_project_manager,
    };
    ui_dispatch::subscribe(move |action| handle_window_action(action, window_ui));

    // What this window shows, for the agent
    create_effect(move |_| {
        let active = tab_ref(&active_tab.get());
        let tab_refs: Vec<TabRef> = window_tabs.with(|tabs| tabs.iter().filter_map(|tab| TabRef::from_tab_id(tab)).collect());
        let sidebar = sidebar_visible.get();
        let day_filter = selected_day.get().map(day_filter_name);
        let follow = follow_agent.get();
        ui_dispatch::update_state(|state| {
            state.active_tab = Some(active);
            state.tabs = tab_refs;
            state.sidebar_visible = sidebar;
            state.day_filter = day_filter;
            state.follow_agent = follow;
        });
    });

    let (editing_view_id, set_editing_view_id) = create_signal(None::<Uuid>);
    let (edit_name_value, set_edit_name_value) = create_signal(String::new());

    let (dragged_view_id, set_dragged_view_id) = create_signal(None::<Uuid>);
    let (drag_over_view_id, set_drag_over_view_id) = create_signal(None::<Uuid>);
    let (drag_was_dropped, set_drag_was_dropped) = create_signal(false);

    let on_rename_view = move |view_id: Uuid, new_name: String| {
        let unchanged = views.with_untracked(|v| v.iter().any(|view| view.id == view_id && view.name == new_name.trim()));
        if !new_name.trim().is_empty() && !unchanged {
            let op = ViewOp::RenameView { view: ObjectId::View(view_id), name: new_name };
            state_sync::dispatch(vec![Op::View(op)], "Rename view");
        }
        set_editing_view_id.set(None);
    };

    let on_viewport_change = move |view_id: Uuid, viewport_state: ViewportState| {
        set_viewport_states.update(|vs| {
            vs.insert(view_id, viewport_state);
        });
    };

    provide_context((user_settings, set_user_settings));
    provide_context((is_capturing_shortcut, set_is_capturing_shortcut));

    crate::components::tab_shortcuts::setup_tab_switching(is_capturing_shortcut, views);

    // Listen for sync events from other windows
    let sync_my_label = window_label.clone();
    spawn_local(async move {
        let my_label = sync_my_label;
        let _ = sync::listen(move |envelope: SyncEnvelope| {
            if envelope.source_window == my_label {
                return;
            }
            handle_sync_event(
                envelope,
                set_incoming_drag_tab, set_drag_was_dropped,
                window_tabs, set_window_tabs, set_active_tab,
                views, remote_layouts,
            );
        }).await;
    });

    // Keyboard shortcuts
    leptos::leptos_dom::helpers::window_event_listener(leptos::ev::keydown, move |ev| {
        if is_capturing_shortcut.get() {
            return;
        }

        let Some(target) = ev.target() else { return };
        let Ok(element) = target.dyn_into::<web_sys::HtmlElement>() else { return };
        let tag_name = element.tag_name().to_lowercase();
        if tag_name == "input" || tag_name == "textarea" {
            return;
        }

        if ev.repeat() {
            return;
        }

        if crate::models::is_new_window_shortcut(&crate::models::keyboard_shortcut_from_event(&ev)) {
            ev.prevent_default();
            ui_dispatch::run(UiAction::NewWindow);
            return;
        }

        let current_shortcuts = user_settings.get().keyboard_shortcuts;
        let action = current_shortcuts.find_action(
            &ev.code(),
            ev.ctrl_key(),
            ev.shift_key(),
            ev.alt_key(),
            ev.meta_key(),
            shortcut_scope(&active_tab.get_untracked()),
        );

        match action {
            Some("undo") => {
                ev.prevent_default();
                spawn_local(async move {
                    match crate::tauri_bridge::backend_undo().await {
                        Ok(Some(label)) => show_toast(format!("Undo: {label}")),
                        Ok(None) => show_toast("Nothing to undo".to_string()),
                        Err(e) => leptos::logging::error!("Undo failed: {e}"),
                    }
                });
            }
            Some("redo") => {
                ev.prevent_default();
                spawn_local(async move {
                    match crate::tauri_bridge::backend_redo().await {
                        Ok(Some(label)) => show_toast(format!("Redo: {label}")),
                        Ok(None) => show_toast("Nothing to redo".to_string()),
                        Err(e) => leptos::logging::error!("Redo failed: {e}"),
                    }
                });
            }
            _ => {}
        }
    });

    view! {
        <Title text="RailGraph"/>

        <div class="app">
            <div class="app-header">
                <div class="app-header-content">
                    <div class="app-tabs"
                        on:dragover=move |ev| {
                            if incoming_drag_tab.get().is_some() {
                                ev.prevent_default();
                            }
                        }
                        on:drop=move |ev| {
                            ev.prevent_default();
                            set_drag_was_dropped.set(true);
                            if let Some((tab_id, _source)) = incoming_drag_tab.get() {
                                let my_label = crate::tauri_bridge::get_current_window_label()
                                    .unwrap_or_default();
                                let tabs = window_tabs.get();
                                let insert_idx = tabs.len();
                                sync::broadcast_tab_drop(&my_label, &tab_id, &my_label, insert_idx);
                                set_window_tabs.update(|tabs| {
                                    if !tabs.contains(&tab_id) {
                                        tabs.push(tab_id.clone());
                                    }
                                });
                                restore_active_tab(&tab_id, &views.get_untracked(), set_active_tab);
                                set_incoming_drag_tab.set(None);
                            }
                        }
                    >
                    {move || {
                        let tabs = window_tabs.get();
                        let current_views = views.get();
                        tabs.iter().map(|tab_id| {
                            let tab_id = tab_id.clone();
                            if tab_id == INFRASTRUCTURE_TAB_ID {
                                view! {
                                    <div class="tab-button-container tab-pinned">
                                        <button
                                            class=move || if active_tab.get() == AppTab::Infrastructure { "tab-button tab-button-pinned active" } else { "tab-button tab-button-pinned" }
                                            on:click=move |_| ui_dispatch::run(UiAction::SwitchTab { tab: TabRef::Infrastructure })
                                            title="Infrastructure"
                                        >
                                            <i class="fa-solid fa-diagram-project"></i>
                                        </button>
                                        <button
                                            class="tab-close-button"
                                            on:click=move |e| {
                                                e.stop_propagation();
                                                ui_dispatch::run(UiAction::CloseTab { tab: TabRef::Infrastructure });
                                            }
                                            title="Close tab"
                                        >
                                            <i class="fa-solid fa-times"></i>
                                        </button>
                                    </div>
                                }.into_view()
                            } else {
                                let Ok(view_uuid) = Uuid::parse_str(&tab_id) else {
                                    return view! { <div /> }.into_view();
                                };
                                let view_id = view_uuid;
                                let tab_id_for_close = tab_id.clone();
                                let tab_id_for_drag = tab_id.clone();

                                if !current_views.iter().any(|v| v.id == view_id) {
                                    return view! { <div /> }.into_view();
                                }

                                view! {
                                    <div class="tab-button-container">
                                        {move || {
                                            if editing_view_id.get() == Some(view_id) {
                                                view! {
                                                    <input
                                                        type="text"
                                                        class="tab-rename-input"
                                                        value=edit_name_value
                                                        on:input=move |ev| set_edit_name_value.set(event_target_value(&ev))
                                                        on:keydown=move |ev| {
                                                            if ev.key() == "Enter" {
                                                                on_rename_view(view_id, edit_name_value.get());
                                                            } else if ev.key() == "Escape" {
                                                                set_editing_view_id.set(None);
                                                            }
                                                        }
                                                        on:blur=move |_| on_rename_view(view_id, edit_name_value.get())
                                                        prop:autofocus=true
                                                    />
                                                }.into_view()
                                            } else {
                                                let current_name = views.get().iter()
                                                    .find(|v| v.id == view_id)
                                                    .map(|v| v.name.clone())
                                                    .unwrap_or_default();
                                                let is_dragging = move || dragged_view_id.get() == Some(view_id);
                                                let is_drag_over = move || drag_over_view_id.get() == Some(view_id);
                                                let tab_id_for_dragstart = tab_id_for_drag.clone();
                                                let tab_id_for_tearoff = tab_id_for_drag.clone();

                                                view! {
                                                    <button
                                                        class=move || {
                                                            let mut classes = vec!["tab-button"];
                                                            if active_tab.get() == AppTab::GraphView(view_id) {
                                                                classes.push("active");
                                                            }
                                                            if is_dragging() {
                                                                classes.push("dragging");
                                                            }
                                                            if is_drag_over() {
                                                                classes.push("drag-over");
                                                            }
                                                            classes.join(" ")
                                                        }
                                                        draggable="true"
                                                        on:click=move |_| {
                                                            ui_dispatch::run(UiAction::SwitchTab { tab: TabRef::View { view: ObjectId::View(view_id) } });
                                                        }
                                                        on:dragstart=move |ev| {
                                                            set_dragged_view_id.set(Some(view_id));
                                                            set_drag_was_dropped.set(false);
                                                            if let Some(dt) = ev.data_transfer() {
                                                                let _ = dt.set_data("application/x-railgraph-tab", &view_id.to_string());
                                                                dt.set_effect_allowed("move");
                                                            }
                                                            let my_label = crate::tauri_bridge::get_current_window_label()
                                                                .unwrap_or_default();
                                                            sync::broadcast_tab_drag_start(&my_label, &tab_id_for_dragstart);
                                                        }
                                                        on:dragover=move |ev| {
                                                            if dragged_view_id.get().is_some() {
                                                                ev.prevent_default();
                                                                if let Some(dt) = ev.data_transfer() {
                                                                    dt.set_drop_effect("move");
                                                                }
                                                                set_drag_over_view_id.set(Some(view_id));
                                                            }
                                                        }
                                                        on:dragleave=move |_| {
                                                            set_drag_over_view_id.set(None);
                                                        }
                                                        on:drop=move |ev| {
                                                            ev.prevent_default();
                                                            ev.stop_propagation();
                                                            set_drag_was_dropped.set(true);

                                                            if let Some(dragged_id) = dragged_view_id.get() {
                                                                if let Some(order) = dragged_tab_order(&window_tabs.get_untracked(), dragged_id, view_id) {
                                                                    ui_dispatch::run(UiAction::ReorderTabs { tabs: order });
                                                                }
                                                            }

                                                            set_dragged_view_id.set(None);
                                                            set_drag_over_view_id.set(None);
                                                        }
                                                        on:dragend=move |ev| {
                                                            set_dragged_view_id.set(None);
                                                            set_drag_over_view_id.set(None);
                                                            let my_label = crate::tauri_bridge::get_current_window_label()
                                                                .unwrap_or_default();

                                                            if drag_was_dropped.get_untracked() {
                                                                sync::broadcast_tab_drag_cancel(&my_label);
                                                            } else {
                                                                let (sx, sy) = (ev.screen_x(), ev.screen_y());
                                                                let tid = tab_id_for_tearoff.clone();
                                                                sync::broadcast_tab_drag_end(&my_label, &tid, sx, sy);

                                                                let drop_bounds = crate::models::WindowBounds {
                                                                    x: sx,
                                                                    y: sy,
                                                                    width: 1000,
                                                                    height: 700,
                                                                };
                                                                spawn_local(async move {
                                                                    gloo_timers::future::TimeoutFuture::new(300).await;
                                                                    if !drag_was_dropped.get_untracked() && window_tabs.get_untracked().len() > 1 {
                                                                        tab_control.close(&tid);
                                                                        if let Err(e) = crate::tauri_bridge::create_main_window(Some(&tid), None, Some(&drop_bounds)).await {
                                                                            leptos::logging::error!("Failed to create tear-off window: {e}");
                                                                        }
                                                                    }
                                                                });
                                                            }
                                                        }
                                                        on:dblclick=move |e| {
                                                            e.stop_propagation();
                                                            let name = views.get().iter()
                                                                .find(|v| v.id == view_id)
                                                                .map(|v| v.name.clone())
                                                                .unwrap_or_default();
                                                            set_edit_name_value.set(name);
                                                            set_editing_view_id.set(Some(view_id));
                                                        }
                                                    >
                                                        {current_name}
                                                    </button>
                                                }.into_view()
                                            }
                                        }}
                                        <button
                                            class="tab-close-button"
                                            on:click=move |e| {
                                                e.stop_propagation();
                                                if let Some(tab) = TabRef::from_tab_id(&tab_id_for_close) {
                                                    ui_dispatch::run(UiAction::CloseTab { tab });
                                                }
                                            }
                                            title="Close tab"
                                        >
                                            <i class="fa-solid fa-times"></i>
                                        </button>
                                    </div>
                                }.into_view()
                            }
                        }).collect::<Vec<_>>()
                    }}
                    {move || {
                        let tabs = window_tabs.get();
                        let all_views = views.get();
                        let available: Vec<_> = all_views.iter()
                            .filter(|v| !tabs.contains(&v.id.to_string()))
                            .map(|v| (v.id, v.name.clone()))
                            .collect();
                        let has_infra = tabs.iter().any(|tab| tab == INFRASTRUCTURE_TAB_ID);
                        if available.is_empty() && has_infra {
                            return view! { <span /> }.into_view();
                        }
                        view! {
                            <select
                                class="tab-add-select"
                                on:change=move |ev| {
                                    let val = event_target_value(&ev);
                                    if let Some(tab) = TabRef::from_tab_id(&val) {
                                        ui_dispatch::run(UiAction::AddTab { tab });
                                        if let Some(target) = ev.target() {
                                            use wasm_bindgen::JsCast;
                                            if let Ok(sel) = target.dyn_into::<web_sys::HtmlSelectElement>() {
                                                sel.set_value("");
                                            }
                                        }
                                    }
                                }
                            >
                                <option value="" selected disabled>"+"</option>
                                {if has_infra {
                                    None
                                } else {
                                    Some(view! { <option value=INFRASTRUCTURE_TAB_ID>"Infrastructure"</option> })
                                }}
                                {available.into_iter().map(|(id, name)| {
                                    let val = id.to_string();
                                    view! { <option value=val>{name}</option> }
                                }).collect::<Vec<_>>()}
                            </select>
                        }.into_view()
                    }}
                    </div>
                    <div class="app-header-actions">
                        <Button
                            class="button-icon-only"
                            on_click=leptos::Callback::new(move |_| ui_dispatch::run(UiAction::ToggleSidebar))
                            active=Signal::derive(move || sidebar_visible.get())
                            title="Toggle sidebar"
                        >
                            <i class="fa-solid fa-bars-staggered"></i>
                        </Button>
                        <ReportIssueButton />
                    </div>
                </div>
            </div>

            <Show
                when=move || !is_loading.get()
                fallback=|| view! {
                    <div class="loading-overlay">
                        <div class="loading-spinner"></div>
                        <p>"Loading project..."</p>
                    </div>
                }
            >
                {move || match active_tab.get() {
                    AppTab::Infrastructure => view! {
                        <InfrastructureView
                            graph=graph
                            generations=generations
                            lines=lines
                            folders=folders
                            on_create_view=on_create_view
                            settings=settings
                            initial_viewport=infrastructure_viewport.get_untracked()
                            on_viewport_change=Callback::new(move |viewport_state: ViewportState| {
                                set_infrastructure_viewport.set(viewport_state);
                            })
                            sidebar_visible=sidebar_visible
                            highlights=highlights
                        />
                    }.into_view(),
                    AppTab::GraphView(view_id) => {
                        if let Some(view) = views.get().iter().find(|v| v.id == view_id).cloned() {
                            view! {
                                <TimeGraph
                                    lines=lines
                                    folders=folders
                                    graph=graph
                                    legend=legend
                                    settings=settings
                                    view=view
                                    train_journeys=train_journeys
                                    selected_day=selected_day
                                    set_selected_day=set_selected_day
                                    raw_conflicts=raw_conflicts
                                    is_calculating_conflicts=is_calculating_conflicts
                                    on_create_view=on_create_view
                                    on_viewport_change=Callback::new(move |viewport_state: ViewportState| {
                                        on_viewport_change(view_id, viewport_state);
                                    })
                                    on_open_changelog=Callback::new(move |()| {
                                        set_manual_open_changelog.set(true);
                                    })
                                    sidebar_visible=sidebar_visible
                                    generations=generations
                                    highlights=highlights
                                />
                            }.into_view()
                        } else {
                            set_active_tab.set(AppTab::Infrastructure);
                            view! {
                                <div>"View not found"</div>
                            }.into_view()
                        }
                    }
                }}
            </Show>

            <ProjectManager
                is_open=show_project_manager.into()
                on_close=move || set_show_project_manager.set(false)
                current_project=current_project.into()
            />

            <AlphaDisclaimer />
            <ChangelogPopup
                manual_open=Signal::derive(move || manual_open_changelog.get())
                set_manual_open=move |v| set_manual_open_changelog.set(v)
            />
            <ToastNotification toast=toast />
        </div>
    }
}

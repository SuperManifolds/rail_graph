//! The one way to run a view or app action ([`UiAction`]): keyboard
//! shortcuts, toolbar buttons and the agent all call [`run`].
//!
//! App-level actions (new window, updates, app settings, shortcuts) run here.
//! The others go on a per-window bus; the window and the components that own
//! the state an action changes [`subscribe`] to it. Each window also keeps
//! its [`UiState`] here, which it reports to the backend.

use std::cell::Cell;

use leptos::{
    create_effect, spawn_local, untrack, RwSignal, SignalGet, SignalSet,
    SignalUpdate, SignalWithUntracked, WriteSignal,
};
use railgraph_core::ui_actions::{UiAction, UiState};

use crate::models::UserSettings;
use crate::user_settings_ext::UserSettingsStorage;

/// Store key gating the startup update check (read by the backend).
pub const CHECK_FOR_UPDATES_KEY: &str = "check_for_updates";
/// Store key gating crash reporting (read by the backend before Tauri starts).
pub const CRASH_REPORTING_KEY: &str = "crash_reporting";

/// An action on the bus, numbered so each subscriber handles it once.
type Posted = Option<(u64, UiAction)>;

/// The window's action bus, UI state and user settings.
#[derive(Clone, Copy)]
struct UiContext {
    bus: RwSignal<Posted>,
    state: RwSignal<UiState>,
    set_user_settings: WriteSignal<UserSettings>,
}

thread_local! {
    static CONTEXT: Cell<Option<UiContext>> = const { Cell::new(None) };
    static NEXT_SEQ: Cell<u64> = const { Cell::new(0) };
}

fn context() -> Option<UiContext> {
    CONTEXT.with(Cell::get)
}

/// Set up this window's bus and UI state. Main windows call it once, before
/// their components subscribe. Returns the UI state to report.
#[must_use]
pub fn install(set_user_settings: WriteSignal<UserSettings>) -> RwSignal<UiState> {
    let state = RwSignal::new(UiState::default());
    CONTEXT.with(|context| {
        context.set(Some(UiContext {
            bus: RwSignal::new(None),
            state,
            set_user_settings,
        }));
    });
    state
}

/// Run `action` in this window; a failure is logged.
pub fn run(action: UiAction) {
    if let Err(e) = try_run(action) {
        leptos::logging::warn!("{e}");
    }
}

/// Run `action` in this window, or say why it cannot run: no main window,
/// or a refused shortcut change. Actions on the bus go to their
/// subscribers, which log their own failures.
///
/// # Errors
/// A message for the agent that sent the action.
pub fn try_run(action: UiAction) -> Result<(), String> {
    if run_app_action(&action) {
        return Ok(());
    }
    let Some(context) = context() else {
        return Err(format!("{} needs a main window", action.name()));
    };
    if is_shortcut_action(&action) {
        return save_shortcut_change(context.set_user_settings, &action);
    }
    let seq = NEXT_SEQ.with(|next| {
        next.set(next.get() + 1);
        next.get()
    });
    context.bus.set(Some((seq, action)));
    Ok(())
}

/// Run `action` after the current task, once a tab or panel it needs has
/// mounted.
pub fn run_later(action: UiAction) {
    spawn_local(async move { run(action) });
}

/// Call `handler` with every action run after this call, while the calling
/// component lives. The handler runs untracked.
pub fn subscribe(handler: impl Fn(&UiAction) + 'static) {
    let Some(context) = context() else { return };
    let start = context.bus.with_untracked(|posted| posted.as_ref().map_or(0, |(seq, _)| *seq));
    create_effect(move |last: Option<u64>| {
        let last = last.unwrap_or(start);
        let Some((seq, action)) = context.bus.get() else {
            return last;
        };
        if seq <= last {
            return last;
        }
        untrack(|| handler(&action));
        seq
    });
}

/// Change part of this window's UI state.
pub fn update_state(change: impl FnOnce(&mut UiState)) {
    if let Some(context) = context() {
        context.state.update(change);
    }
}

/// Persist an application setting in the settings store the backend reads.
pub fn save_app_setting(key: &'static str, value: bool) {
    spawn_local(async move {
        if let Err(e) = crate::tauri_bridge::settings_store_set_bool(key, value).await {
            leptos::logging::error!("failed to save {key}: {e}");
        }
    });
}

/// Run an action that needs no window state. Returns whether it was one.
fn run_app_action(action: &UiAction) -> bool {
    match action {
        UiAction::NewWindow => spawn_local(async {
            if let Err(e) = crate::tauri_bridge::create_main_window(None, None, None).await {
                leptos::logging::error!("Failed to create new window: {e}");
            }
        }),
        UiAction::CheckForUpdates => spawn_local(async {
            if let Err(e) = crate::tauri_bridge::check_for_updates().await {
                leptos::logging::error!("Update check failed: {e}");
            }
        }),
        UiAction::ReportIssue => spawn_local(async {
            if let Err(e) = crate::tauri_bridge::open_issue_tracker().await {
                leptos::logging::error!("{e}");
            }
        }),
        _ => return false,
    }
    true
}

/// Change `shortcuts` as a shortcut action asks.
fn change_shortcuts(
    shortcuts: &mut crate::models::KeyboardShortcuts,
    action: &UiAction,
    is_mac: bool,
) -> Result<(), String> {
    match action {
        UiAction::SetShortcut { id, shortcut } => shortcuts
            .rebind(id, shortcut.clone())
            .map_err(|e| format!("cannot bind {id}: {e}")),
        UiAction::ClearShortcut { id } => {
            shortcuts.set(id, None);
            Ok(())
        }
        UiAction::ResetShortcut { id } if !shortcuts.reset(id, is_mac) => {
            Err(format!("no shortcut {id}"))
        }
        UiAction::ResetAllShortcuts => {
            *shortcuts = crate::keyboard_shortcuts_ext::default_shortcuts();
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Whether `action` changes keyboard shortcuts.
fn is_shortcut_action(action: &UiAction) -> bool {
    matches!(
        action,
        UiAction::SetShortcut { .. }
            | UiAction::ClearShortcut { .. }
            | UiAction::ResetShortcut { .. }
            | UiAction::ResetAllShortcuts
    )
}

/// Apply a shortcut action to the user settings and save them; other actions
/// change nothing. A rebind onto the new-window key or a key another shortcut
/// of the same view uses is refused and logged.
pub fn apply_shortcut_action(set_user_settings: WriteSignal<UserSettings>, action: &UiAction) {
    if let Err(e) = save_shortcut_change(set_user_settings, action) {
        leptos::logging::error!("{} failed: {e}", action.name());
    }
}

/// [`apply_shortcut_action`], returning why a change was refused.
fn save_shortcut_change(
    set_user_settings: WriteSignal<UserSettings>,
    action: &UiAction,
) -> Result<(), String> {
    if !is_shortcut_action(action) {
        return Ok(());
    }
    let is_mac = crate::keyboard_shortcuts_ext::is_mac_platform();
    set_user_settings
        .try_update(|settings| {
            change_shortcuts(&mut settings.keyboard_shortcuts, action, is_mac)?;
            settings.save()
        })
        .unwrap_or_else(|| Err("the window's settings are gone".to_string()))
}

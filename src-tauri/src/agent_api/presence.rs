//! Presence: what the windows show, which window an agent's view actions go
//! to, and the log of what agents did.
//!
//! Windows report their UI state here. Agent commits, file-level project
//! changes, view actions and status messages become activity entries, which
//! every window shows in its sidebar and uses for highlights.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use railgraph_core::ops::Source;
use railgraph_core::ui_actions::{
    push_activity, ActivityEntry, ActivityKind, UiAction, UiActionEnvelope, UiState,
    ACTIVITY_EVENT, UI_ACTION_EVENT,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

/// Label of the first main window.
const FIRST_MAIN_WINDOW: &str = "main";
/// Prefix of the labels of further main windows.
const MAIN_WINDOW_PREFIX: &str = "main-";

/// Whether `label` names a main window (not a child editor window).
#[must_use]
pub fn is_main_window(label: &str) -> bool {
    label == FIRST_MAIN_WINDOW || label.starts_with(MAIN_WINDOW_PREFIX)
}

/// An open main window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowInfo {
    pub label: String,
    pub focused: bool,
}

/// The windows presence talks to: the running app, or a test double.
pub trait UiHost: Send + Sync {
    /// The open main windows.
    fn main_windows(&self) -> Vec<WindowInfo>;
    /// Deliver a view or app action to its window.
    ///
    /// # Errors
    /// When the event cannot be sent.
    fn send_ui_action(&self, envelope: &UiActionEnvelope) -> Result<(), String>;
    /// Tell every window about a new activity entry.
    fn broadcast_activity(&self, entry: &ActivityEntry);
}

/// [`UiHost`] over the running Tauri app. Every window gets every event and
/// keeps the actions addressed to it.
pub struct TauriHost(pub AppHandle);

impl UiHost for TauriHost {
    fn main_windows(&self) -> Vec<WindowInfo> {
        let mut windows: Vec<WindowInfo> = self
            .0
            .webview_windows()
            .into_iter()
            .filter(|(label, _)| is_main_window(label))
            .map(|(label, window)| WindowInfo {
                focused: window.is_focused().unwrap_or(false),
                label,
            })
            .collect();
        windows.sort_by(|a, b| a.label.cmp(&b.label));
        windows
    }

    fn send_ui_action(&self, envelope: &UiActionEnvelope) -> Result<(), String> {
        self.0
            .emit(UI_ACTION_EVENT, envelope)
            .map_err(|e| format!("could not send the action to {}: {e}", envelope.window))
    }

    fn broadcast_activity(&self, entry: &ActivityEntry) {
        if let Err(e) = self.0.emit(ACTIVITY_EVENT, entry) {
            log::warn!("Could not send agent activity: {e}");
        }
    }
}

/// A main window as `get_ui_state` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowSummary {
    pub label: String,
    pub focused: bool,
    /// Whether the window has reported its UI state.
    pub reported: bool,
}

#[derive(Default)]
struct Inner {
    states: HashMap<String, UiState>,
    /// The main window that reported focus last.
    last_focused: Option<String>,
    log: Vec<ActivityEntry>,
    next_seq: u64,
}

/// UI states of the main windows and the agent activity log.
pub struct Presence {
    host: Box<dyn UiHost>,
    inner: Mutex<Inner>,
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

impl Presence {
    pub fn new(host: impl UiHost + 'static) -> Self {
        Self {
            host: Box::new(host),
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Store what `window` shows. Child windows are ignored.
    pub fn report(&self, window: &str, state: UiState) {
        if !is_main_window(window) {
            return;
        }
        let mut inner = self.lock();
        if state.focused {
            inner.last_focused = Some(window.to_string());
        }
        inner.states.insert(window.to_string(), state);
    }

    /// Drop what a closed window reported.
    pub fn forget(&self, window: &str) {
        let mut inner = self.lock();
        inner.states.remove(window);
        if inner.last_focused.as_deref() == Some(window) {
            inner.last_focused = None;
        }
    }

    /// The window an action goes to: `requested` when it is an open main
    /// window; with no request, the focused main window, else the one
    /// focused last, else the first main window.
    ///
    /// # Errors
    /// When `requested` is not an open main window, or none is open.
    pub fn resolve_window(&self, requested: Option<&str>) -> Result<String, String> {
        let windows = self.host.main_windows();
        let labels: Vec<&str> = windows.iter().map(|w| w.label.as_str()).collect();
        if let Some(label) = requested {
            if labels.contains(&label) {
                return Ok(label.to_string());
            }
            return Err(format!(
                "no main window '{label}'; open main windows: {labels:?}"
            ));
        }
        if let Some(focused) = windows.iter().find(|w| w.focused) {
            return Ok(focused.label.clone());
        }
        let last_focused = self.lock().last_focused.clone();
        last_focused
            .filter(|label| labels.contains(&label.as_str()))
            .or_else(|| {
                labels
                    .iter()
                    .find(|label| **label == FIRST_MAIN_WINDOW)
                    .or_else(|| labels.first())
                    .map(|label| (*label).to_string())
            })
            .ok_or_else(|| "no main window is open".to_string())
    }

    /// The open main windows and whether each has reported its state.
    pub fn windows(&self) -> Vec<WindowSummary> {
        let windows = self.host.main_windows();
        let inner = self.lock();
        windows
            .into_iter()
            .map(|window| WindowSummary {
                reported: inner.states.contains_key(&window.label),
                label: window.label,
                focused: window.focused,
            })
            .collect()
    }

    /// What `window` reported last.
    pub fn ui_state(&self, window: &str) -> Option<UiState> {
        self.lock().states.get(window).cloned()
    }

    /// Send `action` to a window (see [`Self::resolve_window`]) and log it.
    /// Returns the window's label.
    ///
    /// # Errors
    /// When the action's arguments are invalid, the window does not exist,
    /// or the event cannot be sent.
    pub fn send_action(
        &self,
        source: &Source,
        window: Option<&str>,
        action: UiAction,
    ) -> Result<String, String> {
        action.validate()?;
        let window = self.resolve_window(window)?;
        if let UiAction::MoveTabToWindow {
            window: Some(target),
            ..
        } = &action
        {
            self.resolve_window(Some(target))?;
        }
        let name = action.name();
        let envelope = UiActionEnvelope {
            window: window.clone(),
            action,
        };
        self.host.send_ui_action(&envelope)?;
        self.record(
            source,
            ActivityKind::UiAction,
            format!("{name} in {window}"),
            Vec::new(),
            None,
        );
        Ok(window)
    }

    /// Add an entry to the activity log and tell every window.
    pub fn record(
        &self,
        source: &Source,
        kind: ActivityKind,
        message: String,
        touched: Vec<String>,
        focus: Option<String>,
    ) -> ActivityEntry {
        let entry = {
            let mut inner = self.lock();
            inner.next_seq += 1;
            let entry = ActivityEntry {
                seq: inner.next_seq,
                at_ms: unix_ms(),
                source: source.to_string(),
                kind,
                message,
                touched,
                focus,
            };
            push_activity(&mut inner.log, entry.clone());
            entry
        };
        self.host.broadcast_activity(&entry);
        entry
    }

    /// The activity log, oldest first.
    pub fn activity(&self) -> Vec<ActivityEntry> {
        self.lock().log.clone()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Arc;

    use railgraph_core::ui_actions::ACTIVITY_LOG_LIMIT;

    /// Main windows, sent actions and broadcast entries of a fake app.
    #[derive(Default)]
    pub struct FakeHost {
        pub windows: Mutex<Vec<WindowInfo>>,
        pub sent: Mutex<Vec<UiActionEnvelope>>,
        pub broadcast: Mutex<Vec<ActivityEntry>>,
    }

    impl FakeHost {
        pub fn with_windows(labels: &[(&str, bool)]) -> Arc<Self> {
            let host = Self::default();
            *host.windows.lock().expect("windows") = labels
                .iter()
                .map(|(label, focused)| WindowInfo {
                    label: (*label).to_string(),
                    focused: *focused,
                })
                .collect();
            Arc::new(host)
        }
    }

    impl UiHost for Arc<FakeHost> {
        fn main_windows(&self) -> Vec<WindowInfo> {
            self.windows.lock().expect("windows").clone()
        }

        fn send_ui_action(&self, envelope: &UiActionEnvelope) -> Result<(), String> {
            self.sent.lock().expect("sent").push(envelope.clone());
            Ok(())
        }

        fn broadcast_activity(&self, entry: &ActivityEntry) {
            self.broadcast
                .lock()
                .expect("broadcast")
                .push(entry.clone());
        }
    }

    fn agent() -> Source {
        Source::Agent("test".to_string())
    }

    #[test]
    fn actions_go_to_the_focused_window_then_the_last_focused_one() {
        let host = FakeHost::with_windows(&[("main", false), ("main-2", true)]);
        let presence = Presence::new(Arc::clone(&host));
        assert_eq!(presence.resolve_window(None), Ok("main-2".to_string()));

        host.windows.lock().expect("windows")[1].focused = false;
        assert_eq!(presence.resolve_window(None), Ok("main".to_string()));
        presence.report(
            "main-2",
            UiState {
                focused: true,
                ..UiState::default()
            },
        );
        assert_eq!(presence.resolve_window(None), Ok("main-2".to_string()));
        assert_eq!(
            presence.resolve_window(Some("main")),
            Ok("main".to_string())
        );
        assert!(presence.resolve_window(Some("main-9")).is_err());

        host.windows.lock().expect("windows").clear();
        assert!(presence.resolve_window(None).is_err());
    }

    #[test]
    fn sending_an_action_validates_it_and_logs_it() {
        let host = FakeHost::with_windows(&[("main", true)]);
        let presence = Presence::new(Arc::clone(&host));
        let sent = presence.send_action(&agent(), None, UiAction::OpenProjectManager);
        assert_eq!(sent, Ok("main".to_string()));
        assert_eq!(host.sent.lock().expect("sent").len(), 1);
        assert_eq!(presence.activity().len(), 1);
        assert_eq!(presence.activity()[0].kind, ActivityKind::UiAction);

        let bad = UiAction::Zoom { factor: -1.0 };
        assert!(presence.send_action(&agent(), None, bad).is_err());
        let missing = presence.send_action(&agent(), Some("main-404"), UiAction::ResetView);
        assert!(missing.is_err());
        let to_missing = UiAction::MoveTabToWindow {
            tab: railgraph_core::ui_actions::TabRef::Infrastructure,
            window: Some("main-404".to_string()),
        };
        assert!(presence.send_action(&agent(), None, to_missing).is_err());
        assert_eq!(
            host.sent.lock().expect("sent").len(),
            1,
            "nothing else sent"
        );
    }

    #[test]
    fn child_windows_do_not_report_and_closed_windows_are_forgotten() {
        let host = FakeHost::with_windows(&[("main", true)]);
        let presence = Presence::new(Arc::clone(&host));
        presence.report("line-editor-1", UiState::default());
        assert!(presence.ui_state("line-editor-1").is_none());
        presence.report("main", UiState::default());
        assert!(presence.windows()[0].reported);
        presence.forget("main");
        assert!(!presence.windows()[0].reported);
    }

    #[test]
    fn the_log_keeps_the_newest_entries_and_broadcasts_each() {
        let host = FakeHost::with_windows(&[]);
        let presence = Presence::new(Arc::clone(&host));
        for step in 0..=ACTIVITY_LOG_LIMIT {
            presence.record(
                &agent(),
                ActivityKind::Status,
                format!("step {step}"),
                Vec::new(),
                None,
            );
        }
        let log = presence.activity();
        assert_eq!(log.len(), ACTIVITY_LOG_LIMIT);
        assert_eq!(log[0].message, "step 1");
        assert_eq!(
            host.broadcast.lock().expect("broadcast").len(),
            ACTIVITY_LOG_LIMIT + 1
        );
    }
}

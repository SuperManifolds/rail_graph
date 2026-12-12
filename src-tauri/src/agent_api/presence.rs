//! Presence: what the windows show, which window an agent's view actions go
//! to, the answers windows and the owner give, and the log of what agents
//! did.
//!
//! Windows report their UI state here. Agent commits, file-level project
//! changes, view actions and status messages become activity entries, which
//! every window shows in its sidebar and uses for highlights.

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use railgraph_core::ops::Source;
use railgraph_core::ui_actions::{
    push_activity, ActivityEntry, ActivityKind, UiAction, UiActionEnvelope, UiState,
    ACTIVITY_EVENT, UI_ACTION_EVENT,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

/// Label of the first main window.
const FIRST_MAIN_WINDOW: &str = "main";
/// Prefix of the labels of further main windows.
const MAIN_WINDOW_PREFIX: &str = "main-";
/// Longest wait for a window to answer a view action.
const UI_ACTION_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest wait for the owner to answer an agent's request.
const OWNER_ANSWER_TIMEOUT: Duration = Duration::from_mins(2);
/// Title and buttons of the dialog that asks the owner.
const OWNER_DIALOG_TITLE: &str = "Agent request";
const OWNER_DIALOG_ALLOW: &str = "Allow";
const OWNER_DIALOG_REFUSE: &str = "Keep my project";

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
    /// Deliver a view or app action to its window. The window answers
    /// through [`Presence::answer_action`].
    ///
    /// # Errors
    /// When the event cannot be sent.
    fn send_ui_action(&self, envelope: &UiActionEnvelope) -> Result<(), String>;
    /// Tell every window about a new activity entry.
    fn broadcast_activity(&self, entry: &ActivityEntry);
    /// Ask the owner to allow what `message` describes; `answer` gets true
    /// when they do.
    fn ask_owner(&self, message: &str, answer: Box<dyn FnOnce(bool) + Send>);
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

    fn ask_owner(&self, message: &str, answer: Box<dyn FnOnce(bool) + Send>) {
        self.0
            .dialog()
            .message(message)
            .title(OWNER_DIALOG_TITLE)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                OWNER_DIALOG_ALLOW.to_string(),
                OWNER_DIALOG_REFUSE.to_string(),
            ))
            .show(answer);
    }
}

/// A view action waiting for its window's answer.
struct PendingAction {
    window: String,
    answer: mpsc::Sender<Result<(), String>>,
}

/// The answers windows give to view actions, by action seq.
#[derive(Default)]
pub struct ActionReplies {
    pending: Mutex<HashMap<u64, PendingAction>>,
}

impl ActionReplies {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, PendingAction>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Wait for `window`'s answer to the action `seq`.
    fn expect(&self, seq: u64, window: &str) -> mpsc::Receiver<Result<(), String>> {
        let (answer, receiver) = mpsc::channel();
        let window = window.to_string();
        self.lock().insert(seq, PendingAction { window, answer });
        receiver
    }

    /// Pass `window`'s answer on to whoever waits for the action `seq`. An
    /// answer from another window, or to an action nobody waits for any
    /// more, is dropped.
    pub fn answer(&self, window: &str, seq: u64, result: Result<(), String>) {
        let mut pending = self.lock();
        if pending.get(&seq).is_none_or(|action| action.window != window) {
            return;
        }
        if let Some(action) = pending.remove(&seq) {
            let _ = action.answer.send(result);
        }
    }

    fn forget(&self, seq: u64) {
        self.lock().remove(&seq);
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
    /// The seq of the last view action sent.
    last_action_seq: u64,
}

/// UI states of the main windows, the answers to view actions and the agent
/// activity log.
pub struct Presence {
    host: Box<dyn UiHost>,
    inner: Mutex<Inner>,
    replies: Arc<ActionReplies>,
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
            replies: Arc::default(),
        }
    }

    /// Where windows' answers to view actions go.
    #[cfg(test)]
    pub fn replies(&self) -> Arc<ActionReplies> {
        Arc::clone(&self.replies)
    }

    /// `window`'s answer to the view action `seq`.
    pub fn answer_action(&self, window: &str, seq: u64, result: Result<(), String>) {
        self.replies.answer(window, seq, result);
    }

    /// Ask the owner to allow what `message` describes and wait for the
    /// answer, at most `OWNER_ANSWER_TIMEOUT`. Call it from a blocking task.
    ///
    /// # Errors
    /// When the owner refuses or does not answer in time.
    pub fn ask_owner(&self, message: &str) -> Result<(), String> {
        let (sender, receiver) = mpsc::channel();
        self.host.ask_owner(
            message,
            Box::new(move |allowed| {
                let _ = sender.send(allowed);
            }),
        );
        match receiver.recv_timeout(OWNER_ANSWER_TIMEOUT) {
            Ok(true) => Ok(()),
            Ok(false) => Err("the owner refused".to_string()),
            Err(RecvTimeoutError::Timeout) => Err(format!(
                "the owner did not answer within {} s",
                OWNER_ANSWER_TIMEOUT.as_secs()
            )),
            Err(RecvTimeoutError::Disconnected) => {
                Err("the question to the owner closed without an answer".to_string())
            }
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

    /// Send `action` to a window (see [`Self::resolve_window`]), wait for the
    /// window's answer (at most `UI_ACTION_REPLY_TIMEOUT`) and log it. Returns
    /// the window's label. Call it from a blocking task.
    ///
    /// # Errors
    /// When the action's arguments are invalid, the window does not exist,
    /// the event cannot be sent, or the window reports an error or does not
    /// answer in time.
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
        let seq = {
            let mut inner = self.lock();
            inner.last_action_seq += 1;
            inner.last_action_seq
        };
        let envelope = UiActionEnvelope {
            window: window.clone(),
            action,
            seq,
        };
        let answer = self.replies.expect(seq, &window);
        if let Err(e) = self.host.send_ui_action(&envelope) {
            self.replies.forget(seq);
            return Err(e);
        }
        match answer.recv_timeout(UI_ACTION_REPLY_TIMEOUT) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("{window} could not run {name}: {e}")),
            Err(_) => {
                self.replies.forget(seq);
                return Err(format!(
                    "{window} did not confirm {name} within {} s; it may still be loading",
                    UI_ACTION_REPLY_TIMEOUT.as_secs()
                ));
            }
        }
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

    use railgraph_core::ui_actions::ACTIVITY_LOG_LIMIT;

    /// Main windows, sent actions, broadcast entries and questions to the
    /// owner of a fake app. Windows answer actions with `action_answer` and
    /// the owner answers with `owner_answer`; `None` never answers.
    #[derive(Default)]
    pub struct FakeHost {
        pub windows: Mutex<Vec<WindowInfo>>,
        pub sent: Mutex<Vec<UiActionEnvelope>>,
        pub broadcast: Mutex<Vec<ActivityEntry>>,
        pub action_answer: Mutex<Option<Result<(), String>>>,
        pub owner_answer: Mutex<Option<bool>>,
        pub asked: Mutex<Vec<String>>,
        replies: Mutex<Option<Arc<ActionReplies>>>,
    }

    impl FakeHost {
        /// Windows that run every action, and an owner who allows.
        pub fn with_windows(labels: &[(&str, bool)]) -> Arc<Self> {
            let host = Self {
                action_answer: Mutex::new(Some(Ok(()))),
                owner_answer: Mutex::new(Some(true)),
                ..Self::default()
            };
            *host.windows.lock().expect("windows") = labels
                .iter()
                .map(|(label, focused)| WindowInfo {
                    label: (*label).to_string(),
                    focused: *focused,
                })
                .collect();
            Arc::new(host)
        }

        /// Presence over this app, whose windows answer to it.
        pub fn presence(self: &Arc<Self>) -> Arc<Presence> {
            let presence = Arc::new(Presence::new(Arc::clone(self)));
            *self.replies.lock().expect("replies") = Some(presence.replies());
            presence
        }
    }

    impl UiHost for Arc<FakeHost> {
        fn main_windows(&self) -> Vec<WindowInfo> {
            self.windows.lock().expect("windows").clone()
        }

        fn send_ui_action(&self, envelope: &UiActionEnvelope) -> Result<(), String> {
            self.sent.lock().expect("sent").push(envelope.clone());
            let answer = self.action_answer.lock().expect("answer").clone();
            let replies = self.replies.lock().expect("replies").clone();
            if let (Some(answer), Some(replies)) = (answer, replies) {
                replies.answer(&envelope.window, envelope.seq, answer);
            }
            Ok(())
        }

        fn broadcast_activity(&self, entry: &ActivityEntry) {
            self.broadcast
                .lock()
                .expect("broadcast")
                .push(entry.clone());
        }

        fn ask_owner(&self, message: &str, answer: Box<dyn FnOnce(bool) + Send>) {
            self.asked.lock().expect("asked").push(message.to_string());
            if let Some(allowed) = *self.owner_answer.lock().expect("owner") {
                answer(allowed);
            }
        }
    }

    fn agent() -> Source {
        Source::Agent("test".to_string())
    }

    #[test]
    fn actions_go_to_the_focused_window_then_the_last_focused_one() {
        let host = FakeHost::with_windows(&[("main", false), ("main-2", true)]);
        let presence = host.presence();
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
        let presence = host.presence();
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
    fn a_window_error_or_silence_fails_the_action_and_logs_nothing() {
        let host = FakeHost::with_windows(&[("main", true)]);
        let presence = host.presence();
        *host.action_answer.lock().expect("answer") =
            Some(Err("no conflict at Mon 08:15:30".to_string()));
        let failed = presence
            .send_action(&agent(), None, UiAction::OpenConflictList)
            .expect_err("the window's error");
        assert!(failed.contains("no conflict at Mon 08:15:30"), "{failed}");

        *host.action_answer.lock().expect("answer") = None;
        let silent = presence
            .send_action(&agent(), None, UiAction::ResetView)
            .expect_err("no answer");
        assert!(silent.contains("did not confirm ResetView"), "{silent}");
        assert!(presence.activity().is_empty(), "failed actions are not logged");

        let sent = host.sent.lock().expect("sent").clone();
        assert_eq!(sent.len(), 2);
        assert_ne!(sent[0].seq, sent[1].seq, "each action has its own seq");
        // A late answer, or one from another window, reaches nobody.
        presence.answer_action("main", sent[1].seq, Ok(()));
        presence.answer_action("main-2", sent[1].seq + 1, Ok(()));
        *host.action_answer.lock().expect("answer") = Some(Ok(()));
        assert_eq!(
            presence.send_action(&agent(), None, UiAction::ResetView),
            Ok("main".to_string())
        );
    }

    #[test]
    fn only_the_window_an_action_went_to_answers_it() {
        let replies = ActionReplies::default();
        let answer = replies.expect(7, "main");
        replies.answer("main-2", 7, Err("not mine".to_string()));
        assert!(answer.try_recv().is_err(), "another window's answer is dropped");
        replies.answer("main", 7, Ok(()));
        assert_eq!(answer.try_recv(), Ok(Ok(())));
    }

    #[test]
    fn the_owner_allows_or_refuses() {
        let host = FakeHost::with_windows(&[("main", true)]);
        let presence = host.presence();
        assert_eq!(presence.ask_owner("Open Bybanen?"), Ok(()));
        *host.owner_answer.lock().expect("owner") = Some(false);
        assert!(presence.ask_owner("Open Bybanen?").is_err());
        assert_eq!(host.asked.lock().expect("asked").len(), 2);
    }

    #[test]
    fn child_windows_do_not_report_and_closed_windows_are_forgotten() {
        let host = FakeHost::with_windows(&[("main", true)]);
        let presence = host.presence();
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
        let presence = host.presence();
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

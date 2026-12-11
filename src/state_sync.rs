//! The six project signals and their sync with the backend.
//!
//! This module owns the only `WriteSignal`s for `graph`, `lines`, `views`,
//! `folders`, `settings` and `legend`. Components change the project with
//! [`dispatch`], which sends ops to the backend, or through [`LegacyWrite`],
//! whose `legacy_set_*` methods send the whole field (kind `field-write`).
//! Every window applies the backend's `project-changed` events in rev order
//! through one handler, and keeps the graph id generations those events carry.

pub mod logic;

use std::cell::RefCell;
use std::rc::Rc;

use leptos::{
    create_effect, create_signal, spawn_local, store_value, ReadSignal, RwSignal, Signal,
    SignalGet, SignalGetUntracked, SignalSet, SignalUpdate, SignalWithUntracked, WriteSignal,
};

use crate::models::{GraphView, Legend, Line, LineFolder, Project, ProjectSettings, RailwayGraph};
use logic::{FieldUpdate, ProjectChangedEvent, RevTracker, Step};
use crate::tauri_bridge::CommitResult;
use railgraph_core::ops::{IdGenerations, Op};

/// Delay that merges rapid writes of one field into one backend call.
const WRITE_DEBOUNCE_MS: u64 = 16;

/// Write access to one project field through the legacy whole-field path.
/// The field-specific `legacy_set_*` methods go away as each field moves to
/// ops.
pub struct LegacyWrite<T: 'static>(WriteSignal<T>);

impl<T: 'static> Clone for LegacyWrite<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: 'static> Copy for LegacyWrite<T> {}

macro_rules! legacy_setters {
    ($ty:ty, $set:ident, $set_with:ident) => {
        impl LegacyWrite<$ty> {
            /// Replace the whole field and send it to the backend.
            pub fn $set(&self, value: $ty) {
                self.0.set(value);
            }

            /// Change the field in place and send it to the backend.
            pub fn $set_with(&self, change: impl FnOnce(&mut $ty)) {
                self.0.update(change);
            }
        }
    };
}

// Graph writes go through ops; only the importer still writes the whole
// graph. Lines are written whole by the importer and the line tree (folders
// and manual sort order).
legacy_setters!(RailwayGraph, legacy_set_graph, legacy_set_graph_with);
legacy_setters!(Vec<Line>, legacy_set_lines, legacy_set_lines_with);
legacy_setters!(Vec<GraphView>, legacy_set_views, legacy_set_views_with);
legacy_setters!(Vec<LineFolder>, legacy_set_folders, legacy_set_folders_with);
legacy_setters!(ProjectSettings, legacy_set_settings, legacy_set_settings_with);
legacy_setters!(Legend, legacy_set_legend, legacy_set_legend_with);

/// Why the whole project was (re)loaded into the signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullLoad {
    /// The window's first load.
    Initial,
    /// A `replace` event (load, new, Save As).
    Replace,
    /// A reload after a missed event.
    Resync,
}

/// The project signals of one window.
#[derive(Clone, Copy)]
pub struct ProjectSignals {
    pub graph: ReadSignal<RailwayGraph>,
    pub set_graph: LegacyWrite<RailwayGraph>,
    pub lines: ReadSignal<Vec<Line>>,
    pub set_lines: LegacyWrite<Vec<Line>>,
    pub views: ReadSignal<Vec<GraphView>>,
    pub set_views: LegacyWrite<Vec<GraphView>>,
    pub folders: ReadSignal<Vec<LineFolder>>,
    pub set_folders: LegacyWrite<Vec<LineFolder>>,
    pub settings: ReadSignal<ProjectSettings>,
    pub set_settings: LegacyWrite<ProjectSettings>,
    pub legend: ReadSignal<Legend>,
    pub set_legend: LegacyWrite<Legend>,
    /// Counts backend changes to graph, lines or settings (the window's own
    /// legacy writes included) once the backend holds them.
    pub conflict_inputs_rev: ReadSignal<u64>,
    /// Graph id generations as of the last applied event, for naming nodes
    /// and edges in ops.
    pub generations: ReadSignal<IdGenerations>,
}

/// Read-only project signals for a window that changes the project only
/// through ops, such as the line editor.
#[derive(Clone, Copy)]
pub struct ProjectMirror {
    pub graph: ReadSignal<RailwayGraph>,
    pub lines: ReadSignal<Vec<Line>>,
    /// Graph id generations as of the last applied event, for naming nodes
    /// and edges in ops.
    pub generations: ReadSignal<IdGenerations>,
}

#[derive(Clone, Copy)]
struct Readers {
    graph: ReadSignal<RailwayGraph>,
    lines: ReadSignal<Vec<Line>>,
    views: ReadSignal<Vec<GraphView>>,
    folders: ReadSignal<Vec<LineFolder>>,
    settings: ReadSignal<ProjectSettings>,
    legend: ReadSignal<Legend>,
    generations: ReadSignal<IdGenerations>,
    is_from_backend: ReadSignal<bool>,
    conflict_inputs_rev: ReadSignal<u64>,
}

#[derive(Clone, Copy)]
struct Writers {
    graph: WriteSignal<RailwayGraph>,
    lines: WriteSignal<Vec<Line>>,
    views: WriteSignal<Vec<GraphView>>,
    folders: WriteSignal<Vec<LineFolder>>,
    settings: WriteSignal<ProjectSettings>,
    legend: WriteSignal<Legend>,
    generations: WriteSignal<IdGenerations>,
    is_from_backend: WriteSignal<bool>,
    conflict_inputs_rev: WriteSignal<u64>,
}

type FullLoadHandler = Rc<dyn Fn(&Project, FullLoad)>;

impl Writers {
    /// Set signals from the backend without sending them back.
    fn apply_backend_values(self, apply: impl FnOnce()) {
        self.is_from_backend.set(true);
        leptos::batch(apply);
        spawn_local(async move { self.is_from_backend.set(false) });
    }

    fn set_project(self, project: &Project) {
        self.graph.set(project.graph.clone());
        self.lines.set(project.lines.clone());
        self.folders.set(project.folders.clone());
        self.legend.set(project.legend.clone());
        self.settings.set(project.settings.clone());
        self.views.set(logic::views_or_default(project));
    }

    fn set_field(self, update: FieldUpdate) {
        match update {
            FieldUpdate::Graph(value) => self.graph.set(value),
            FieldUpdate::Lines(value) => self.lines.set(value),
            FieldUpdate::Views(value) => self.views.set(value),
            FieldUpdate::Folders(value) => self.folders.set(value),
            FieldUpdate::Settings(value) => self.settings.set(value),
            FieldUpdate::Legend(value) => self.legend.set(value),
            FieldUpdate::Project(project) => self.set_project(&project),
        }
    }

    fn bump_conflict_inputs(self) {
        self.conflict_inputs_rev.update(|rev| *rev += 1);
    }

    /// Track the generation changes of an event, applied or the window's own.
    fn apply_generations(self, event: &ProjectChangedEvent) {
        if !event.generations_delta.is_empty() {
            self.generations
                .update(|generations| generations.apply_delta(&event.generations_delta));
        }
    }
}

/// Send `ops` to the backend as one undoable step labelled `label`. The
/// change reaches this window, like every other, as a `project-changed`
/// event; failures are logged.
pub fn dispatch(ops: Vec<Op>, label: impl Into<String>) {
    dispatch_with(ops, label, |_| {});
}

/// Like [`dispatch`], then hand the commit's result (ids of created and
/// touched objects, or the error) to `on_done`.
pub fn dispatch_with(
    ops: Vec<Op>,
    label: impl Into<String>,
    on_done: impl FnOnce(Result<CommitResult, String>) + 'static,
) {
    let label = label.into();
    spawn_local(async move {
        let result = crate::tauri_bridge::apply_ops(&ops, &label).await;
        if let Err(e) = &result {
            leptos::logging::error!("{label} failed: {e}");
        }
        on_done(result);
    });
}

/// Send a field to the backend whenever a component changes it.
fn intercept<T: serde::Serialize + Clone + 'static>(
    signal: ReadSignal<T>,
    field: &'static str,
    window_label: String,
    is_from_backend: ReadSignal<bool>,
) {
    let debounced = store_value(leptos::leptos_dom::helpers::debounce(
        std::time::Duration::from_millis(WRITE_DEBOUNCE_MS),
        move |bytes: Vec<u8>| {
            let label = window_label.clone();
            spawn_local(async move {
                if let Err(e) = crate::tauri_bridge::update_field(field, &bytes, &label).await {
                    leptos::logging::error!("Failed to send {field}: {e}");
                }
            });
        },
    ));
    create_effect(move |ran: Option<bool>| {
        let value = signal.get();
        if ran.is_none() || is_from_backend.get_untracked() {
            return true;
        }
        if let Ok(bytes) = rmp_serde::to_vec(&value) {
            debounced.update_value(|f| f(bytes));
        }
        true
    });
}

/// Load the project from the backend and hand it to the tracker.
fn load_full(
    writers: Writers,
    tracker: Rc<RefCell<RevTracker>>,
    on_full_load: FullLoadHandler,
    kind: FullLoad,
) {
    spawn_local(async move {
        let loaded = crate::tauri_bridge::load_project_state()
            .await
            .and_then(|bytes| logic::decode_project_state(&bytes));
        let logic::ProjectState {
            rev,
            generations,
            project,
        } = loaded.unwrap_or_else(|e| {
            leptos::logging::error!("Failed to load project state from backend: {e}");
            logic::ProjectState {
                rev: 0,
                generations: IdGenerations::default(),
                project: Project::empty(),
            }
        });
        writers.generations.set(generations);
        writers.apply_backend_values(|| writers.set_project(&project));
        writers.bump_conflict_inputs();
        on_full_load(&project, kind);
        let steps = tracker.borrow_mut().on_loaded(rev);
        run_steps(steps, writers, &tracker, &on_full_load);
    });
}

fn apply_event(event: &ProjectChangedEvent, writers: Writers, on_full_load: &FullLoadHandler) {
    let updates: Vec<FieldUpdate> = event
        .fields
        .iter()
        .filter_map(|(name, encoded)| match logic::decode_field(name, encoded) {
            Ok(update) => Some(update),
            Err(e) => {
                leptos::logging::error!("Skipping field of rev {}: {e}", event.rev);
                None
            }
        })
        .collect();
    let replaced: Option<Project> = updates.iter().find_map(|update| match update {
        FieldUpdate::Project(project) => Some((**project).clone()),
        _ => None,
    });
    writers.apply_backend_values(|| {
        for update in updates {
            writers.set_field(update);
        }
    });
    if let Some(project) = replaced {
        on_full_load(&project, FullLoad::Replace);
    }
}

fn run_steps(
    steps: Vec<Step>,
    writers: Writers,
    tracker: &Rc<RefCell<RevTracker>>,
    on_full_load: &FullLoadHandler,
) {
    for step in steps {
        match step {
            Step::Apply(event) => {
                writers.apply_generations(&event);
                apply_event(&event, writers, on_full_load);
                if event.touches_conflict_inputs() {
                    writers.bump_conflict_inputs();
                }
            }
            Step::Advance(event) => {
                writers.apply_generations(&event);
                if event.touches_conflict_inputs() {
                    writers.bump_conflict_inputs();
                }
            }
            Step::Resync => {
                load_full(
                    writers,
                    Rc::clone(tracker),
                    Rc::clone(on_full_load),
                    FullLoad::Resync,
                );
            }
        }
    }
}

fn create_signals() -> (Readers, Writers) {
    let (graph, set_graph) = create_signal(RailwayGraph::new());
    let (lines, set_lines) = create_signal(Vec::new());
    let (views, set_views) = create_signal(Vec::new());
    let (folders, set_folders) = create_signal(Vec::new());
    let (settings, set_settings) = create_signal(ProjectSettings::default());
    let (legend, set_legend) = create_signal(Legend::default());
    let (generations, set_generations) = create_signal(IdGenerations::default());
    let (is_from_backend, set_is_from_backend) = create_signal(false);
    let (conflict_inputs_rev, set_conflict_inputs_rev) = create_signal(0u64);
    let readers = Readers {
        graph,
        lines,
        views,
        folders,
        settings,
        legend,
        generations,
        is_from_backend,
        conflict_inputs_rev,
    };
    let writers = Writers {
        graph: set_graph,
        lines: set_lines,
        views: set_views,
        folders: set_folders,
        settings: set_settings,
        legend: set_legend,
        generations: set_generations,
        is_from_backend: set_is_from_backend,
        conflict_inputs_rev: set_conflict_inputs_rev,
    };
    (readers, writers)
}

/// Listen for `project-changed`, then load the project from the backend.
fn start_sync(window_label: &str, writers: Writers, on_full_load: FullLoadHandler) {
    let tracker = Rc::new(RefCell::new(RevTracker::new(window_label.to_string())));
    spawn_local(async move {
        let listener_tracker = Rc::clone(&tracker);
        let listener_handler = Rc::clone(&on_full_load);
        let listening = crate::tauri_bridge::listen_project_changed(move |event| {
            let steps = listener_tracker.borrow_mut().on_event(event);
            run_steps(steps, writers, &listener_tracker, &listener_handler);
        })
        .await;
        if let Err(e) = listening {
            leptos::logging::error!("Failed to listen for project changes: {e}");
        }
        load_full(writers, tracker, on_full_load, FullLoad::Initial);
    });
}

/// Create the project signals for this window, load the project from the
/// backend and keep the signals in sync. `on_full_load` runs after each
/// whole-project load with the loaded project.
pub fn create(window_label: &str, on_full_load: impl Fn(&Project, FullLoad) + 'static) -> ProjectSignals {
    let (readers, writers) = create_signals();
    let is_from_backend = readers.is_from_backend;
    intercept(readers.graph, "graph", window_label.to_string(), is_from_backend);
    intercept(readers.lines, "lines", window_label.to_string(), is_from_backend);
    intercept(readers.views, "views", window_label.to_string(), is_from_backend);
    intercept(readers.folders, "folders", window_label.to_string(), is_from_backend);
    intercept(readers.settings, "settings", window_label.to_string(), is_from_backend);
    intercept(readers.legend, "legend", window_label.to_string(), is_from_backend);
    start_sync(window_label, writers, Rc::new(on_full_load));

    ProjectSignals {
        graph: readers.graph,
        set_graph: LegacyWrite(writers.graph),
        lines: readers.lines,
        set_lines: LegacyWrite(writers.lines),
        views: readers.views,
        set_views: LegacyWrite(writers.views),
        folders: readers.folders,
        set_folders: LegacyWrite(writers.folders),
        settings: readers.settings,
        set_settings: LegacyWrite(writers.settings),
        legend: readers.legend,
        set_legend: LegacyWrite(writers.legend),
        conflict_inputs_rev: readers.conflict_inputs_rev,
        generations: readers.generations,
    }
}

/// Read-only project signals for this window, loaded from the backend and
/// kept in sync. The window changes the project only through [`dispatch`].
#[must_use]
pub fn mirror(window_label: &str) -> ProjectMirror {
    let (readers, writers) = create_signals();
    start_sync(window_label, writers, Rc::new(|_: &Project, _: FullLoad| {}));
    ProjectMirror {
        graph: readers.graph,
        lines: readers.lines,
        generations: readers.generations,
    }
}

/// Keep a form field on the backend's value until the user edits it: when
/// `backend` changes and the field still shows the previous backend value,
/// the field takes the new one. `None` (not loaded, or gone) changes nothing.
pub fn follow<T: Clone + PartialEq + 'static>(backend: Signal<Option<T>>, field: RwSignal<T>) {
    let shown = store_value(field.get_untracked());
    create_effect(move |_| {
        let Some(value) = backend.get() else { return };
        let untouched = shown.with_value(|shown| field.with_untracked(|current| current == shown));
        shown.set_value(value.clone());
        if untouched {
            field.set(value);
        }
    });
}

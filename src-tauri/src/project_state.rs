//! The canonical project state and its sequencer.
//!
//! Every change (ops, legacy whole-field writes, undo, redo, project replace)
//! goes through this module under one lock. Each change bumps `rev` and hands
//! exactly one `project-changed` payload to an emitter queue while the lock is
//! still held, so windows receive changes in rev order.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine;
use railgraph_core::models::{
    GraphView, Legend, Line, LineFolder, Project, ProjectSettings, RailwayGraph, UndoEntry,
    UndoManager, ViewportState, WindowLayout,
};
use railgraph_core::ops::{
    self, run_commit_hooks, ApplyCtx, FieldSet, GenerationsDelta, IdGenerations, ObjectId, Op,
    OpError, OpOutcome, ProjectData, ProjectField, Source, Topology,
};
use serde::Serialize;

/// Tauri event name for every project change.
pub const PROJECT_CHANGED_EVENT: &str = "project-changed";
/// Delay before a change is written to disk; later changes restart it.
const DEBOUNCE_SAVE_MS: u64 = 500;
/// Coalesce-key prefix for legacy whole-field writes, followed by the source.
const LEGACY_KEY_PREFIX: &str = "legacy:";
/// Field name carrying the whole project in `replace` events.
pub const REPLACE_FIELD: &str = "project";
const UNDO_LABEL_PREFIX: &str = "Undo: ";
const REDO_LABEL_PREFIX: &str = "Redo: ";
/// Heavy ops get this many attempts at a clone-and-swap before `Busy`.
const HEAVY_ATTEMPTS: usize = 2;

/// How a change came about. Windows skip their own `field-write` events and
/// apply every other event, their own included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeKind {
    Op,
    FieldWrite,
    Replace,
}

/// Payload of the `project-changed` event.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectChanged {
    pub rev: u64,
    pub kind: ChangeKind,
    pub source: String,
    pub label: String,
    /// Changed fields by name, each base64 `MessagePack`. A `replace` event has
    /// one field, `project`, with the versioned project bytes.
    pub fields: BTreeMap<String, String>,
    pub generations_delta: GenerationsDelta,
    pub touched: Vec<String>,
}

/// Result of a successful commit: the project's rev after it, the ids of
/// objects it created and of objects it changed, under the generations after
/// the commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitResult {
    pub rev: u64,
    pub created: Vec<ObjectId>,
    pub touched: Vec<ObjectId>,
}

impl CommitResult {
    /// A commit that changed nothing.
    fn unchanged(rev: u64) -> Self {
        Self {
            rev,
            created: Vec::new(),
            touched: Vec::new(),
        }
    }
}

/// A read-only view of the state, held under the lock.
pub struct ReadView<'a> {
    pub project: &'a Project,
    pub generations: &'a IdGenerations,
    pub undo: &'a UndoManager,
    pub rev: u64,
}

struct Inner {
    project: Project,
    undo: UndoManager,
    rev: u64,
    generations: IdGenerations,
}

struct PendingSave {
    generation: u64,
    id: String,
    bytes: Vec<u8>,
}

/// Debounced project writes to `<dir>/<id>.rgproject`.
struct Saver {
    dir: Option<PathBuf>,
    pending: Arc<Mutex<Option<PendingSave>>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
}

fn write_project_file(dir: &std::path::Path, save: &PendingSave) {
    let path = dir.join(format!("{}.rgproject", save.id));
    if let Err(e) = std::fs::write(&path, &save.bytes) {
        log::error!("Failed to save project {}: {e}", save.id);
    }
}

impl Saver {
    fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            pending: Arc::new(Mutex::new(None)),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    fn lock_pending(&self) -> MutexGuard<'_, Option<PendingSave>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queue a write of `project`. A pending write of another project is
    /// written first, so a project switch never drops it.
    fn queue(&self, project: &Project) {
        let Some(dir) = self.dir.clone() else { return };
        let bytes = match project.serialize_to_bytes() {
            Ok(bytes) => bytes,
            Err(e) => {
                log::error!("Failed to serialize project for save: {e}");
                return;
            }
        };
        let generation = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        {
            let mut pending = self.lock_pending();
            if let Some(other) = pending.take_if(|p| p.id != project.metadata.id) {
                write_project_file(&dir, &other);
            }
            *pending = Some(PendingSave {
                generation,
                id: project.metadata.id.clone(),
                bytes,
            });
        }
        let pending = Arc::clone(&self.pending);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(DEBOUNCE_SAVE_MS));
            let mut pending = pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(save) = pending.take_if(|p| p.generation == generation) {
                write_project_file(&dir, &save);
            }
        });
    }

    /// Write any pending save now.
    fn flush(&self) {
        let Some(dir) = &self.dir else { return };
        let mut pending = self.lock_pending();
        if let Some(save) = pending.take() {
            write_project_file(dir, &save);
        }
    }
}

/// The canonical project, its undo history, its rev and id generations.
pub struct ProjectState {
    inner: Mutex<Inner>,
    events: mpsc::Sender<ProjectChanged>,
    saver: Saver,
}

fn encode_field(project: &Project, field: ProjectField) -> Result<Vec<u8>, String> {
    let bytes = match field {
        ProjectField::Graph => rmp_serde::to_vec(&project.graph),
        ProjectField::Lines => rmp_serde::to_vec(&project.lines),
        ProjectField::Views => rmp_serde::to_vec(&project.views),
        ProjectField::Folders => rmp_serde::to_vec(&project.folders),
        ProjectField::Settings => rmp_serde::to_vec(&project.settings),
        ProjectField::Legend => rmp_serde::to_vec(&project.legend),
    };
    bytes.map_err(|e| format!("Serialize {field}: {e}"))
}

fn encode_fields(project: &Project, fields: FieldSet) -> Result<BTreeMap<String, String>, String> {
    fields
        .fields()
        .map(|field| {
            let bytes = encode_field(project, field)?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            Ok((field.name().to_string(), encoded))
        })
        .collect()
}

/// A decoded whole-field value from a legacy write.
enum FieldValue {
    Graph(RailwayGraph),
    Lines(Vec<Line>),
    Views(Vec<GraphView>),
    Folders(Vec<LineFolder>),
    Settings(ProjectSettings),
    Legend(Legend),
}

impl FieldValue {
    fn decode(field: ProjectField, bytes: &[u8]) -> Result<Self, String> {
        let error = |e: rmp_serde::decode::Error| format!("Deserialize {field}: {e}");
        Ok(match field {
            ProjectField::Graph => Self::Graph(rmp_serde::from_slice(bytes).map_err(error)?),
            ProjectField::Lines => Self::Lines(rmp_serde::from_slice(bytes).map_err(error)?),
            ProjectField::Views => Self::Views(rmp_serde::from_slice(bytes).map_err(error)?),
            ProjectField::Folders => Self::Folders(rmp_serde::from_slice(bytes).map_err(error)?),
            ProjectField::Settings => Self::Settings(rmp_serde::from_slice(bytes).map_err(error)?),
            ProjectField::Legend => Self::Legend(rmp_serde::from_slice(bytes).map_err(error)?),
        })
    }

    fn write_into(self, project: &mut Project) {
        match self {
            Self::Graph(value) => project.graph = value,
            Self::Lines(value) => project.lines = value,
            Self::Views(value) => project.views = value,
            Self::Folders(value) => project.folders = value,
            Self::Settings(value) => project.settings = value,
            Self::Legend(value) => project.legend = value,
        }
    }
}

fn legacy_label(field: ProjectField) -> &'static str {
    match field {
        ProjectField::Graph => "Edit infrastructure",
        ProjectField::Lines => "Edit lines",
        ProjectField::Views => "Edit views",
        ProjectField::Folders => "Edit folders",
        ProjectField::Settings => "Edit settings",
        ProjectField::Legend => "Edit display options",
    }
}

/// Apply `ops` in order, resolving graph ids against `generations`, fold
/// their outcomes, then run the commit hooks (topology relayout and view
/// regeneration) so their changes join the same commit. Stops at the first
/// error, leaving `project` partly changed; callers restore or discard it.
///
/// # Errors
/// The first op error.
pub fn apply_all(
    project: &mut Project,
    generations: &IdGenerations,
    ops: &[Op],
) -> Result<OpOutcome, OpError> {
    let ctx = ApplyCtx { generations };
    let topology = Topology::of(&project.graph);
    let mut outcome = OpOutcome::default();
    for op in ops {
        outcome.merge(ops::apply(project, op, &ctx)?);
    }
    outcome.changed |= run_commit_hooks(project, topology);
    Ok(outcome)
}

/// Ops that take long enough to run on a clone outside the lock.
pub fn is_heavy(op: &Op) -> bool {
    matches!(
        op,
        Op::Import(_) | Op::Layout(railgraph_core::ops::LayoutOp::AutoLayout { .. })
    )
}

enum HistoryStep {
    Undo,
    Redo,
}

impl ProjectState {
    /// Create the state and start its emitter thread, which hands every
    /// `project-changed` payload to `sink` in rev order. `save_dir` is where
    /// project files are written; `None` disables saving.
    pub fn new(
        project: Project,
        sink: impl Fn(ProjectChanged) + Send + 'static,
        save_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        let (events, receiver) = mpsc::channel::<ProjectChanged>();
        std::thread::Builder::new()
            .name("project-events".to_string())
            .spawn(move || {
                for event in receiver {
                    sink(event);
                }
            })
            .expect("spawn project event thread");
        Arc::new(Self {
            inner: Mutex::new(Inner {
                project,
                undo: UndoManager::default(),
                rev: 0,
                generations: IdGenerations::default(),
            }),
            events,
            saver: Saver::new(save_dir),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Run `f` on a read-only view under the lock. Keep `f` short; clone what
    /// a long computation needs and run it after the lock is released.
    pub fn read<R>(&self, f: impl FnOnce(&ReadView) -> R) -> R {
        let inner = self.lock();
        f(&ReadView {
            project: &inner.project,
            generations: &inner.generations,
            undo: &inner.undo,
            rev: inner.rev,
        })
    }

    /// The current rev, id generations and versioned project bytes, for
    /// window start-up.
    pub fn snapshot_bytes(&self) -> Result<(u64, IdGenerations, Vec<u8>), String> {
        let inner = self.lock();
        let bytes = inner.project.serialize_to_bytes()?;
        Ok((inner.rev, inner.generations.clone(), bytes))
    }

    fn emit(&self, event: ProjectChanged) {
        if self.events.send(event).is_err() {
            log::error!("Project event thread stopped; a change was not broadcast");
        }
    }

    /// Record a change that has already been made to `inner.project`: push
    /// the undo entry, bump rev and generations, broadcast and queue the save.
    /// `before` holds at least the changed fields as they were.
    fn finish(
        &self,
        inner: &mut Inner,
        source: &Source,
        label: &str,
        kind: ChangeKind,
        before: ProjectData,
        outcome: OpOutcome,
    ) -> Result<CommitResult, String> {
        let fields = match encode_fields(&inner.project, outcome.changed) {
            Ok(fields) => fields,
            Err(e) => {
                before.restore_into(&mut inner.project);
                return Err(e);
            }
        };
        let before = before.only(outcome.changed);
        let graph_generations = before.graph.as_ref().map(|_| inner.generations.clone());
        let generations_delta =
            before
                .graph
                .as_ref()
                .map_or_else(GenerationsDelta::default, |old| {
                    inner
                        .generations
                        .observe_commit(old, &inner.project.graph, &outcome.renamed)
                });
        let current = |ids: Vec<ObjectId>| -> Vec<ObjectId> {
            ids.into_iter()
                .map(|id| inner.generations.current(id))
                .collect()
        };
        let created = current(outcome.created);
        let touched = current(outcome.touched);
        if outcome.undoable {
            let entry =
                UndoEntry::new(label.to_string(), source.clone(), before, graph_generations);
            inner.undo.push(entry, outcome.coalesce_key, Instant::now());
        }
        inner.rev += 1;
        inner.project.touch_updated_at();
        self.emit(ProjectChanged {
            rev: inner.rev,
            kind,
            source: source.to_string(),
            label: label.to_string(),
            fields,
            generations_delta,
            touched: touched.iter().map(ToString::to_string).collect(),
        });
        self.saver.queue(&inner.project);
        Ok(CommitResult {
            rev: inner.rev,
            created,
            touched,
        })
    }

    /// Apply `ops` atomically as one change labelled `label`: all apply, or
    /// none does and the project is left as it was.
    ///
    /// # Errors
    /// The first op error, after the project has been restored.
    pub fn commit(
        &self,
        source: &Source,
        label: &str,
        ops: &[Op],
    ) -> Result<CommitResult, OpError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let before = ProjectData::capture(&inner.project, FieldSet::all());
        let outcome = match apply_all(&mut inner.project, &inner.generations, ops) {
            Ok(outcome) => outcome,
            Err(e) => {
                before.restore_into(&mut inner.project);
                return Err(e);
            }
        };
        if outcome.changed.is_empty() {
            return Ok(CommitResult::unchanged(inner.rev));
        }
        self.finish(inner, source, label, ChangeKind::Op, before, outcome)
            .map_err(OpError::Internal)
    }

    /// Apply `ops` as one change labelled `label`, like [`Self::commit`].
    /// Heavy ops run on a clone in a blocking task, outside the lock.
    ///
    /// # Errors
    /// The first op error, `Busy`, or `Internal` when the task fails.
    pub async fn commit_ops(
        self: Arc<Self>,
        source: Source,
        label: String,
        ops: Vec<Op>,
    ) -> Result<CommitResult, OpError> {
        if !ops.iter().any(is_heavy) {
            return self.commit(&source, &label, &ops);
        }
        tauri::async_runtime::spawn_blocking(move || {
            self.commit_on_clone(&source, &label, |project, ctx| {
                apply_all(project, ctx.generations, &ops)
            })
        })
        .await
        .map_err(|e| OpError::Internal(format!("task failed: {e}")))?
    }

    /// Run a heavy change on a clone of the project without holding the lock,
    /// then swap the changed fields in if nothing else committed meanwhile.
    /// After `HEAVY_ATTEMPTS` lost races this returns `Busy`. Call it from a
    /// blocking task.
    ///
    /// # Errors
    /// The error from `apply`, or `Busy`.
    pub fn commit_on_clone(
        &self,
        source: &Source,
        label: &str,
        apply: impl Fn(&mut Project, &ApplyCtx) -> Result<OpOutcome, OpError>,
    ) -> Result<CommitResult, OpError> {
        for _ in 0..HEAVY_ATTEMPTS {
            let (start_rev, mut working, generations) = {
                let inner = self.lock();
                (inner.rev, inner.project.clone(), inner.generations.clone())
            };
            let outcome = apply(
                &mut working,
                &ApplyCtx {
                    generations: &generations,
                },
            )?;
            let mut inner = self.lock();
            if inner.rev != start_rev {
                continue;
            }
            if outcome.changed.is_empty() {
                return Ok(CommitResult::unchanged(inner.rev));
            }
            let before = ProjectData::capture(&inner.project, outcome.changed);
            ProjectData::capture(&working, outcome.changed).restore_into(&mut inner.project);
            return self
                .finish(&mut inner, source, label, ChangeKind::Op, before, outcome)
                .map_err(OpError::Internal);
        }
        Err(OpError::Busy)
    }

    /// Legacy whole-field write from a window. Undoable except for the legend;
    /// writes from one source within the coalesce window join one undo entry
    /// whatever the field, so a graph write and a lines write for one action
    /// undo together. A graph write runs the commit hooks; when they change
    /// anything the event is kind `op`, so the writing window applies it too.
    ///
    /// # Errors
    /// When the bytes do not decode as the field.
    pub fn write_field(
        &self,
        source: &Source,
        field: ProjectField,
        bytes: &[u8],
    ) -> Result<u64, String> {
        let value = FieldValue::decode(field, bytes)?;
        let mut inner = self.lock();
        let hooked = field == ProjectField::Graph;
        let captured = if hooked {
            FieldSet::GRAPH | FieldSet::VIEWS
        } else {
            field.flag()
        };
        let before = ProjectData::capture(&inner.project, captured);
        let topology = Topology::of(&inner.project.graph);
        value.write_into(&mut inner.project);
        let hook_changes = if hooked {
            run_commit_hooks(&mut inner.project, topology)
        } else {
            FieldSet::empty()
        };
        let outcome = OpOutcome {
            undoable: field != ProjectField::Legend,
            coalesce_key: Some(format!("{LEGACY_KEY_PREFIX}{source}")),
            ..OpOutcome::changed(field.flag() | hook_changes)
        };
        let kind = if hook_changes.is_empty() {
            ChangeKind::FieldWrite
        } else {
            ChangeKind::Op
        };
        let label = legacy_label(field);
        self.finish(&mut inner, source, label, kind, before, outcome)
            .map(|result| result.rev)
    }

    /// Undo the newest entry. Returns its label, or `None` when there is
    /// nothing to undo.
    ///
    /// # Errors
    /// When the restored fields cannot be serialized for the event.
    pub fn undo(&self, source: &Source) -> Result<Option<String>, String> {
        self.step_history(source, &HistoryStep::Undo)
    }

    /// Redo the newest undone entry. Returns its label, or `None`.
    ///
    /// # Errors
    /// When the restored fields cannot be serialized for the event.
    pub fn redo(&self, source: &Source) -> Result<Option<String>, String> {
        self.step_history(source, &HistoryStep::Redo)
    }

    fn step_history(&self, source: &Source, step: &HistoryStep) -> Result<Option<String>, String> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let generations_now = inner.generations.clone();
        let project = &inner.project;
        let capture = |fields: FieldSet| {
            let generations = fields
                .contains(FieldSet::GRAPH)
                .then(|| generations_now.clone());
            (ProjectData::capture(project, fields), generations)
        };
        let entry = match step {
            HistoryStep::Undo => inner.undo.undo(capture),
            HistoryStep::Redo => inner.undo.redo(capture),
        };
        let Some(mut entry) = entry else {
            return Ok(None);
        };
        let changed = entry.before.fields();
        let mut generations_delta = GenerationsDelta::default();
        if let Some(restored) = entry.before.graph.take() {
            let current = std::mem::replace(&mut inner.project.graph, restored);
            generations_delta = match &entry.generations {
                Some(snapshot) => {
                    inner
                        .generations
                        .observe_restore(&current, &inner.project.graph, snapshot)
                }
                None => inner
                    .generations
                    .observe_replace(&current, &inner.project.graph),
            };
        }
        entry.before.restore_into(&mut inner.project);
        let fields = encode_fields(&inner.project, changed)?;
        inner.rev += 1;
        inner.project.touch_updated_at();
        let prefix = match step {
            HistoryStep::Undo => UNDO_LABEL_PREFIX,
            HistoryStep::Redo => REDO_LABEL_PREFIX,
        };
        self.emit(ProjectChanged {
            rev: inner.rev,
            kind: ChangeKind::Op,
            source: source.to_string(),
            label: format!("{prefix}{}", entry.label),
            fields,
            generations_delta,
            touched: Vec::new(),
        });
        self.saver.queue(&inner.project);
        Ok(Some(entry.label))
    }

    /// Replace the whole project (load, new, Save As). Writes any pending save
    /// of the old project first, clears undo, and invalidates every graph id.
    ///
    /// # Errors
    /// When the new project cannot be serialized for the event.
    pub fn replace(&self, source: &Source, project: Project) -> Result<u64, String> {
        let bytes = project.serialize_to_bytes()?;
        let mut guard = self.lock();
        let inner = &mut *guard;
        self.saver.flush();
        let old = std::mem::replace(&mut inner.project, project);
        inner.undo.clear();
        let generations_delta = inner
            .generations
            .observe_replace(&old.graph, &inner.project.graph);
        inner.rev += 1;
        let mut fields = BTreeMap::new();
        fields.insert(
            REPLACE_FIELD.to_string(),
            base64::engine::general_purpose::STANDARD.encode(bytes),
        );
        self.emit(ProjectChanged {
            rev: inner.rev,
            kind: ChangeKind::Replace,
            source: source.to_string(),
            label: format!("Open {}", inner.project.metadata.name),
            fields,
            generations_delta,
            touched: Vec::new(),
        });
        self.saver.queue(&inner.project);
        Ok(inner.rev)
    }

    /// Merge window layouts (by window id) and per-view viewports into the
    /// project. Window metadata is not a project change: no event, no undo.
    pub fn update_window_metadata(
        &self,
        layouts: Vec<WindowLayout>,
        viewports: &std::collections::HashMap<String, ViewportState>,
    ) {
        let mut inner = self.lock();
        let project = &mut inner.project;
        for incoming in layouts {
            if let Some(existing) = project
                .window_layouts
                .iter_mut()
                .find(|l| l.window_id == incoming.window_id)
            {
                *existing = incoming;
            } else {
                project.window_layouts.push(incoming);
            }
        }
        for view in &mut project.views {
            if let Some(viewport) = viewports.get(&view.id.to_string()) {
                view.viewport_state = viewport.clone();
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use railgraph_core::models::{Stations, Track, TrackDirection, Tracks};
    use railgraph_core::ops::{LegendOp, SettingsOp};

    const EVENT_TIMEOUT: Duration = Duration::from_secs(5);

    /// A state whose events go to a channel instead of windows.
    pub(crate) fn state_with_events(
        project: Project,
    ) -> (Arc<ProjectState>, mpsc::Receiver<ProjectChanged>) {
        let (sender, receiver) = mpsc::channel();
        let state = ProjectState::new(
            project,
            move |event| {
                let _ = sender.send(event);
            },
            None,
        );
        (state, receiver)
    }

    fn window() -> Source {
        Source::Window("main".to_string())
    }

    fn margin(seconds: i64) -> Op {
        Op::Settings(SettingsOp::SetStationMargin { seconds })
    }

    fn margin_seconds(state: &ProjectState) -> i64 {
        state.read(|view| view.project.settings.station_margin.num_seconds())
    }

    fn graph_bytes(graph: &RailwayGraph) -> Vec<u8> {
        rmp_serde::to_vec(graph).expect("serialize graph")
    }

    fn single_track() -> Vec<Track> {
        vec![Track {
            direction: TrackDirection::Bidirectional,
        }]
    }

    #[test]
    fn commit_applies_and_broadcasts_one_event() {
        let (state, events) = state_with_events(Project::empty());
        let result = state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        assert_eq!(result.rev, 1);
        assert_eq!(margin_seconds(&state), 45);
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.rev, 1);
        assert_eq!(event.kind, ChangeKind::Op);
        assert_eq!(event.label, "Set margin");
        assert_eq!(event.fields.keys().collect::<Vec<_>>(), vec!["settings"]);
    }

    #[test]
    fn a_failing_op_rolls_back_the_whole_batch() {
        let (state, events) = state_with_events(Project::empty());
        let ops = [
            margin(45),
            Op::Legend(LegendOp::SetShowConflicts { show: false }),
            margin(-5),
        ];
        let error = state
            .commit(&window(), "Batch", &ops)
            .expect_err("must fail");
        assert!(matches!(error, OpError::InvalidArgument(_)));
        assert_eq!(margin_seconds(&state), 30);
        state.read(|view| {
            assert!(view.project.legend.show_conflicts);
            assert_eq!(view.rev, 0);
            assert!(!view.undo.can_undo());
        });
        assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn unimplemented_ops_are_rejected_atomically() {
        let (state, _events) = state_with_events(Project::empty());
        let ops = [
            margin(45),
            Op::Folder(railgraph_core::ops::FolderOp::DeleteFolder {
                folder: ObjectId::Folder(uuid::Uuid::nil()),
            }),
        ];
        let error = state
            .commit(&window(), "Batch", &ops)
            .expect_err("must fail");
        assert!(matches!(error, OpError::NotYetImplemented(_)));
        assert_eq!(margin_seconds(&state), 30);
    }

    #[test]
    fn events_leave_in_rev_order_under_concurrent_commits() {
        let (state, events) = state_with_events(Project::empty());
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                let state = Arc::clone(&state);
                std::thread::spawn(move || {
                    for step in 0..25 {
                        let source = Source::Window(format!("window-{thread}"));
                        state
                            .commit(&source, "Set margin", &[margin(thread * 100 + step)])
                            .expect("commit");
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("thread");
        }
        let revs: Vec<u64> = (0..200)
            .map(|_| events.recv_timeout(EVENT_TIMEOUT).expect("event").rev)
            .collect();
        assert_eq!(revs, (1..=200).collect::<Vec<u64>>());
    }

    #[test]
    fn undo_and_redo_go_through_the_sequencer_with_labels() {
        let (state, events) = state_with_events(Project::empty());
        state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        let agent = Source::Agent("claude".to_string());
        assert_eq!(
            state.undo(&agent).expect("undo").as_deref(),
            Some("Set margin")
        );
        assert_eq!(margin_seconds(&state), 30);
        assert_eq!(
            state.redo(&agent).expect("redo").as_deref(),
            Some("Set margin")
        );
        assert_eq!(margin_seconds(&state), 45);
        assert_eq!(state.redo(&agent).expect("redo"), None);

        let labels: Vec<(u64, String, ChangeKind)> = (0..3)
            .map(|_| {
                let e = events.recv_timeout(EVENT_TIMEOUT).expect("event");
                (e.rev, e.label, e.kind)
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                (1, "Set margin".to_string(), ChangeKind::Op),
                (2, "Undo: Set margin".to_string(), ChangeKind::Op),
                (3, "Redo: Set margin".to_string(), ChangeKind::Op),
            ]
        );
    }

    #[test]
    fn legacy_writes_are_field_writes_and_the_legend_is_not_undoable() {
        let (state, events) = state_with_events(Project::empty());
        let legend = Legend {
            show_conflicts: false,
            ..Legend::default()
        };
        let bytes = rmp_serde::to_vec(&legend).expect("serialize");
        state
            .write_field(&window(), ProjectField::Legend, &bytes)
            .expect("write");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.kind, ChangeKind::FieldWrite);
        assert_eq!(event.source, "main");
        state.read(|view| {
            assert!(!view.project.legend.show_conflicts);
            assert!(!view.undo.can_undo());
        });
    }

    #[test]
    fn legacy_delete_station_graph_then_lines_undoes_in_one_step() {
        let mut project = Project::empty();
        let a = project.graph.add_or_get_station("A".to_string());
        let b = project.graph.add_or_get_station("B".to_string());
        project.graph.add_track(a, b, single_track(), None);
        project.lines = Line::create_from_ids(&["R10".to_string()], 0);
        let (state, _events) = state_with_events(project.clone());

        let mut graph = project.graph.clone();
        graph.delete_station(b);
        state
            .write_field(&window(), ProjectField::Graph, &graph_bytes(&graph))
            .expect("graph write");
        let lines_bytes = rmp_serde::to_vec(&Vec::<Line>::new()).expect("serialize");
        state
            .write_field(&window(), ProjectField::Lines, &lines_bytes)
            .expect("lines write");

        assert_eq!(
            state.undo(&window()).expect("undo").as_deref(),
            Some("Edit infrastructure")
        );
        state.read(|view| {
            assert_eq!(view.project.graph.graph.node_count(), 2);
            assert_eq!(view.project.lines.len(), 1);
            assert!(!view.undo.can_undo());
        });
    }

    /// A1: index reuse across delete with bypass, add, undo and reload.
    #[test]
    fn stale_graph_ids_are_rejected_across_reuse_undo_and_reload() {
        let mut project = Project::empty();
        let a = project.graph.add_or_get_station("A".to_string());
        let b = project.graph.add_or_get_station("B".to_string());
        let c = project.graph.add_or_get_station("C".to_string());
        project.graph.add_track(a, b, single_track(), None);
        project.graph.add_track(b, c, single_track(), None);
        let (state, _events) = state_with_events(project.clone());
        let ids_at_start = state.read(|view| {
            let nodes: Vec<ObjectId> = view
                .project
                .graph
                .graph
                .node_indices()
                .map(|n| view.generations.node_id(n))
                .collect();
            let edges: Vec<ObjectId> = view
                .project
                .graph
                .graph
                .edge_indices()
                .map(|e| view.generations.edge_id(e))
                .collect();
            (nodes, edges)
        });
        let id_b = state.read(|view| view.generations.node_id(b));

        // Delete B with a bypass edge (one legacy write).
        let mut graph = project.graph.clone();
        graph.delete_station(b);
        state
            .write_field(&window(), ProjectField::Graph, &graph_bytes(&graph))
            .expect("delete");
        // Add D into the freed slot (a second write, outside the coalesce window).
        std::thread::sleep(Duration::from_millis(
            railgraph_core::models::UNDO_COALESCE_MS + 50,
        ));
        let d = graph.add_or_get_station("D".to_string());
        assert_eq!(d, b);
        state
            .write_field(&window(), ProjectField::Graph, &graph_bytes(&graph))
            .expect("add");
        let id_d = state.read(|view| view.generations.node_id(d));

        let assert_stale = |id: &ObjectId| {
            state.read(|view| {
                let result = match id {
                    ObjectId::Node(..) => view
                        .generations
                        .resolve_node(&view.project.graph, id)
                        .map(|_| ()),
                    _ => view
                        .generations
                        .resolve_edge(&view.project.graph, id)
                        .map(|_| ()),
                };
                assert!(
                    matches!(result, Err(OpError::StaleId(_) | OpError::NotFound(_))),
                    "{id} must be rejected, got {result:?}"
                );
            });
        };
        assert_stale(&id_b);
        for edge in &ids_at_start.1 {
            assert_stale(edge);
        }

        // Undo the add: D's id goes stale.
        state.undo(&window()).expect("undo");
        assert_stale(&id_d);
        assert_stale(&id_b);

        // Reload the project from MessagePack: every earlier id goes stale.
        let (_, _, bytes) = state.snapshot_bytes().expect("bytes");
        let reloaded = Project::from_bytes(&bytes).expect("reload");
        let id_a = state.read(|view| view.generations.node_id(a));
        state.replace(&window(), reloaded).expect("replace");
        assert_stale(&id_a);
        for node in &ids_at_start.0 {
            assert_stale(node);
        }
        // Current ids resolve.
        state.read(|view| {
            let fresh = view.generations.node_id(a);
            assert_eq!(
                view.generations.resolve_node(&view.project.graph, &fresh),
                Ok(a)
            );
            assert!(!view.undo.can_undo());
        });
    }

    #[test]
    fn heavy_commits_retry_once_then_report_busy() {
        let (state, _events) = state_with_events(Project::empty());
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let interfering = Arc::clone(&state);
        let result = state.commit_on_clone(&window(), "Heavy", |project, _| {
            if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                interfering
                    .commit(&window(), "Meanwhile", &[margin(60)])
                    .expect("commit");
            }
            project.legend.show_line_blocks = true;
            Ok(OpOutcome::changed(FieldSet::LEGEND))
        });
        assert!(result.is_ok());
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        state.read(|view| {
            assert!(view.project.legend.show_line_blocks);
            assert_eq!(view.project.settings.station_margin.num_seconds(), 60);
        });

        let always = Arc::clone(&state);
        let busy = state.commit_on_clone(&window(), "Heavy", |_, _| {
            always
                .commit(&window(), "Meanwhile", &[margin(61)])
                .expect("commit");
            Ok(OpOutcome::changed(FieldSet::LEGEND))
        });
        assert_eq!(busy, Err(OpError::Busy));
    }

    #[test]
    fn replace_flushes_the_old_projects_pending_save() {
        let dir = std::env::temp_dir().join(format!("railgraph-save-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let old = Project::empty();
        let old_id = old.metadata.id.clone();
        let state = ProjectState::new(old, |_| {}, Some(dir.clone()));
        state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        state.replace(&window(), Project::empty()).expect("replace");
        let saved = std::fs::read(dir.join(format!("{old_id}.rgproject")))
            .expect("old project written at once");
        let saved = Project::from_bytes(&saved).expect("valid project");
        assert_eq!(saved.settings.station_margin.num_seconds(), 45);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn glasgow_project_loads_and_round_trips_through_replace() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../glasgow.rgproject"))
            .expect("read glasgow.rgproject");
        let project = Project::from_bytes(&bytes).expect("glasgow.rgproject loads");
        assert!(project.graph.graph.node_count() > 0);
        let (state, events) = state_with_events(Project::empty());
        state.replace(&window(), project.clone()).expect("replace");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.kind, ChangeKind::Replace);
        assert!(event.fields.contains_key(REPLACE_FIELD));
        state.read(|view| {
            assert_eq!(
                view.project.graph.graph.node_count(),
                project.graph.graph.node_count()
            );
            assert_eq!(view.project.lines.len(), project.lines.len());
        });
    }

    #[test]
    fn agent_shift_and_window_rename_both_survive_and_undo_one_at_a_time() {
        use railgraph_core::models::Line;
        use railgraph_core::ops::{LineField, LineOp};

        let mut project = Project::empty();
        project.lines = Line::create_from_ids(&["R10".to_string()], 0);
        let first_departure = project.lines[0].first_departure;
        let line = ObjectId::Line(project.lines[0].id);
        let (state, _events) = state_with_events(project);
        let agent = Source::Agent("claude-code".to_string());
        let shift = Op::Line(LineOp::ShiftLine {
            line,
            direction: None,
            delta_s: 240,
        });
        let rename = Op::Line(LineOp::SetLineField {
            line,
            field: LineField::Name("R10 Vossebanen".to_string()),
        });
        state
            .commit(&agent, "agent: shift R10", &[shift])
            .expect("shift");
        state
            .commit(&window(), "Rename line", &[rename])
            .expect("rename");
        let shifted = first_departure + chrono::Duration::seconds(240);
        let read = |state: &ProjectState| {
            state.read(|view| {
                let line = &view.project.lines[0];
                (line.name.clone(), line.first_departure)
            })
        };
        assert_eq!(read(&state), ("R10 Vossebanen".to_string(), shifted));

        assert_eq!(
            state.undo(&window()).expect("undo").as_deref(),
            Some("Rename line")
        );
        assert_eq!(read(&state), ("R10".to_string(), shifted));
        assert_eq!(
            state.undo(&window()).expect("undo").as_deref(),
            Some("agent: shift R10")
        );
        assert_eq!(read(&state), ("R10".to_string(), first_departure));
    }

    #[test]
    fn agent_line_edits_never_coalesce() {
        use railgraph_core::models::Line;
        use railgraph_core::ops::{LineField, LineOp};

        let mut project = Project::empty();
        project.lines = Line::create_from_ids(&["R10".to_string()], 0);
        let line = ObjectId::Line(project.lines[0].id);
        let (state, _events) = state_with_events(project);
        let agent = Source::Agent("claude-code".to_string());
        for name in ["R11", "R12"] {
            let op = Op::Line(LineOp::SetLineField {
                line,
                field: LineField::Name(name.to_string()),
            });
            state
                .commit(&agent, "agent: rename", &[op])
                .expect("rename");
        }
        state.read(|view| assert_eq!(view.undo.undo_entries().count(), 2));
    }

    /// Bergen - Arna - Voss, positioned, with a "Main Line" view over it.
    fn positioned_corridor() -> Project {
        let mut project = Project::empty();
        let names = ["Bergen", "Arna", "Voss"];
        let nodes: Vec<_> = names
            .iter()
            .map(|name| project.graph.add_or_get_station((*name).to_string()))
            .collect();
        for (step, node) in nodes.iter().enumerate() {
            let x = f64::from(u32::try_from(step).expect("small")) * 90.0;
            project.graph.set_station_position(*node, (x, 0.0));
        }
        project
            .graph
            .add_track(nodes[0], nodes[1], single_track(), Some(8.0));
        project
            .graph
            .add_track(nodes[1], nodes[2], single_track(), Some(60.0));
        project.views = vec![railgraph_core::models::GraphView::default_main_line(
            &project.graph,
        )];
        project
    }

    fn node_id(state: &ProjectState, name: &str) -> ObjectId {
        state.read(|view| {
            let index = view.project.graph.get_station_index(name).expect("station");
            view.generations.node_id(index)
        })
    }

    fn add_station(name: &str, connect_to: Option<ObjectId>) -> Op {
        Op::Infra(railgraph_core::ops::InfraOp::AddStation {
            name: name.to_string(),
            passing_loop: false,
            platforms: Vec::new(),
            position: None,
            connect_to,
            split_edge: None,
        })
    }

    #[test]
    fn commit_hooks_join_the_commit_and_undo_with_it() {
        let project = positioned_corridor();
        let main_line_before = project.views[0].clone();
        let (state, events) = state_with_events(project);
        let voss = node_id(&state, "Voss");
        // Myrdal extends the main line; Finse has no position or neighbour.
        let ops = [
            add_station("Myrdal", Some(voss)),
            add_station("Finse", None),
        ];
        let result = state
            .commit(&window(), "Add stations", &ops)
            .expect("commit");
        assert_eq!(result.rev, 1);

        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.rev, 1);
        assert!(event.fields.contains_key("graph"));
        assert!(
            event.fields.contains_key("views"),
            "fields: {:?}",
            event.fields.keys()
        );
        assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
        state.read(|view| {
            let graph = &view.project.graph;
            let finse = graph.get_station_index("Finse").expect("finse");
            assert!(
                graph.get_station_position(finse).is_some(),
                "relayout placed Finse"
            );
            assert_ne!(
                view.project.views[0], main_line_before,
                "main line regenerated"
            );
            assert_eq!(view.undo.undo_entries().count(), 1);
        });

        state.undo(&window()).expect("undo");
        state.read(|view| {
            assert_eq!(view.project.graph.graph.node_count(), 3);
            assert_eq!(view.project.views[0], main_line_before);
            assert!(!view.undo.can_undo());
        });
    }

    #[test]
    fn hooks_leave_positioned_graphs_and_views_alone_without_topology_changes() {
        let project = positioned_corridor();
        let views_before = project.views.clone();
        let (state, events) = state_with_events(project);
        let arna = node_id(&state, "Arna");
        let rename = Op::Infra(railgraph_core::ops::InfraOp::EditStation {
            node: arna,
            field: railgraph_core::ops::StationField::Name("Arna stasjon".to_string()),
        });
        state
            .commit(&window(), "Rename station", &[rename])
            .expect("rename");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.fields.keys().collect::<Vec<_>>(), vec!["graph"]);
        state.read(|view| assert_eq!(view.project.views, views_before));
    }

    #[test]
    fn legacy_graph_writes_run_hooks_and_reach_the_writing_window() {
        let project = positioned_corridor();
        let mut graph = project.graph.clone();
        let (state, events) = state_with_events(project);
        graph.add_or_get_station("Finse".to_string());
        state
            .write_field(&window(), ProjectField::Graph, &graph_bytes(&graph))
            .expect("write");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.kind, ChangeKind::Op, "hook changes reach the writer");
        state.read(|view| {
            let finse = view
                .project
                .graph
                .get_station_index("Finse")
                .expect("finse");
            assert!(view.project.graph.get_station_position(finse).is_some());
        });

        // A write that leaves the topology alone stays a field write.
        let moved = state.read(|view| view.project.graph.clone());
        state
            .write_field(&window(), ProjectField::Graph, &graph_bytes(&moved))
            .expect("write");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.kind, ChangeKind::FieldWrite);
    }

    /// An editor opened on a station keeps its id. After the agent deletes
    /// the station (and adds another into the freed slot), the editor's save
    /// is rejected as stale instead of editing the new station.
    #[test]
    fn editor_save_with_a_stale_station_id_is_rejected() {
        let (state, _events) = state_with_events(positioned_corridor());
        let editor_id = node_id(&state, "Arna");
        let agent = Source::Agent("claude-code".to_string());
        let delete = Op::Infra(railgraph_core::ops::InfraOp::DeleteStation { node: editor_id });
        state
            .commit(&agent, "agent: delete Arna", &[delete])
            .expect("delete");
        let added = state
            .commit(&agent, "agent: add Dale", &[add_station("Dale", None)])
            .expect("add");
        let ObjectId::Node(dale_index, _) = added.created[0] else {
            panic!("created station id");
        };
        let ObjectId::Node(editor_index, _) = editor_id else {
            panic!("node id");
        };
        assert_eq!(dale_index, editor_index, "Dale reuses Arna's slot");

        let save = Op::Infra(railgraph_core::ops::InfraOp::EditStation {
            node: editor_id,
            field: railgraph_core::ops::StationField::Name("Arna stasjon".to_string()),
        });
        let error = state
            .commit(&window(), "Edit station", &[save])
            .expect_err("stale");
        assert!(matches!(error, OpError::StaleId(_)), "got {error:?}");
        state.read(|view| {
            assert!(view.project.graph.get_station_index("Dale").is_some());
            assert!(view
                .project
                .graph
                .get_station_index("Arna stasjon")
                .is_none());
        });
        // The created id carries the generation after the commit.
        state.read(|view| {
            let dale = view.project.graph.get_station_index("Dale").expect("dale");
            assert_eq!(added.created[0], view.generations.node_id(dale));
        });
    }

    #[test]
    fn renaming_a_station_keeps_its_id() {
        let (state, events) = state_with_events(positioned_corridor());
        let arna = node_id(&state, "Arna");
        for name in ["Arna stasjon", "Arna"] {
            let rename = Op::Infra(railgraph_core::ops::InfraOp::EditStation {
                node: arna,
                field: railgraph_core::ops::StationField::Name(name.to_string()),
            });
            state
                .commit(&window(), "Rename station", &[rename])
                .expect("rename");
            let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
            assert!(event.generations_delta.is_empty());
        }
        assert_eq!(node_id(&state, "Arna"), arna);
    }

    #[test]
    fn auto_layout_runs_on_a_clone_as_one_commit() {
        let mut project = positioned_corridor();
        let finse = project.graph.add_or_get_station("Finse".to_string());
        let (state, _events) = state_with_events(project);
        let ops = vec![
            Op::Layout(railgraph_core::ops::LayoutOp::SetAutoLayoutEnabled { enabled: true }),
            Op::Layout(railgraph_core::ops::LayoutOp::AutoLayout {
                scope: railgraph_core::ops::LayoutScope::All,
            }),
        ];
        assert!(ops.iter().any(is_heavy));
        let result = tauri::async_runtime::block_on(Arc::clone(&state).commit_ops(
            window(),
            "Auto layout".to_string(),
            ops,
        ))
        .expect("layout");
        assert_eq!(result.rev, 1);
        state.read(|view| {
            assert!(view.project.graph.get_station_position(finse).is_some());
            assert_eq!(view.undo.undo_entries().count(), 1);
        });
    }
}

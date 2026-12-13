//! The canonical project state and its sequencer.
//!
//! Every change (ops, undo, redo, project replace) goes through this module
//! under one lock. Each change bumps `rev` and hands
//! exactly one `project-changed` payload to an emitter queue while the lock is
//! still held, so windows receive changes in rev order.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use railgraph_core::export::nimby::{self, Fingerprint};
use railgraph_core::models::{
    Line, Project, UndoEntry, UndoManager, ViewportState, WindowLayout,
};
use railgraph_core::ops::{
    self, fields_of, first_rev, imported, new_project, run_commit_hooks, same_session_revs, saved_as,
    with_default_view, ApplyCtx, FieldSet, FileSource, GenerationsDelta, HookBaseline,
    IdGenerations, ObjectId, Op, OpError, OpOutcome, ProjectData, ProjectField, ProjectOp, Source,
    MAX_SESSION_EPOCH,
};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::file_access::FileAccess;
use crate::library::{unix_now, write_atomically, ProjectLibrary};

/// Tauri event name for every project change.
pub const PROJECT_CHANGED_EVENT: &str = "project-changed";
/// Delay before a change is written to disk; later changes restart it.
const DEBOUNCE_SAVE_MS: u64 = 500;
/// Field name carrying the whole project in `replace` events.
pub const REPLACE_FIELD: &str = "project";
const UNDO_LABEL_PREFIX: &str = "Undo: ";
const REDO_LABEL_PREFIX: &str = "Redo: ";
/// Heavy ops get this many attempts on a clone outside the lock; the next
/// one runs under the lock, so it always completes.
const HEAVY_ATTEMPTS_ON_CLONE: usize = 2;
/// Changes to lines whose NIMBY export fingerprints are kept for exports
/// that compare with an earlier rev.
pub const EXPORT_HISTORY_DEPTH: usize = 256;

/// How a change came about: ops (undo and redo included) or a whole-project
/// replace. Every window applies every event, its own included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeKind {
    Op,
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
    /// What the ops could not apply as asked (for example sidecar sections
    /// that match no chain).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl CommitResult {
    /// A commit that changed nothing.
    fn unchanged(rev: u64) -> Self {
        Self {
            rev,
            created: Vec::new(),
            touched: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

/// Fingerprints of each line's NIMBY export by line id.
pub type ExportFingerprints = Arc<HashMap<uuid::Uuid, Fingerprint>>;

/// The NIMBY export fingerprints after each change to lines, oldest first,
/// so an export can compare with an earlier rev. Cleared when the project
/// is replaced.
#[derive(Default)]
pub struct ExportHistory {
    entries: VecDeque<(u64, ExportFingerprints)>,
    /// The graph changed since the newest entry, so lines that did not
    /// change since then may export differently.
    graph_changed: bool,
}

impl ExportHistory {
    fn starting_at(rev: u64, project: &Project) -> Self {
        let mut history = Self::default();
        history.push(rev, nimby::fingerprints(project));
        history
    }

    fn push(&mut self, rev: u64, fingerprints: HashMap<uuid::Uuid, Fingerprint>) {
        if self.entries.len() == EXPORT_HISTORY_DEPTH {
            self.entries.pop_front();
        }
        self.entries.push_back((rev, Arc::new(fingerprints)));
        self.graph_changed = false;
    }

    /// Note a commit at `rev` that changed `changed` of `project`. When it
    /// changed lines, record the fingerprints: from scratch after a graph
    /// change, else only for lines that differ from `old_lines` (the lines
    /// before the commit, when known).
    fn observe(
        &mut self,
        rev: u64,
        project: &Project,
        changed: FieldSet,
        old_lines: Option<&[Line]>,
    ) {
        self.graph_changed |= changed.contains(FieldSet::GRAPH);
        if !changed.contains(FieldSet::LINES) {
            return;
        }
        let fingerprints = match (self.graph_changed, old_lines, self.entries.back()) {
            (false, Some(old_lines), Some((_, previous))) => {
                nimby::fingerprints_after_line_change(project, old_lines, previous)
            }
            _ => nimby::fingerprints(project),
        };
        self.push(rev, fingerprints);
    }

    /// The fingerprints at `rev`: those of the last change to lines at or
    /// before it.
    ///
    /// # Errors
    /// When `rev` is after `current`, or older than the oldest kept change.
    pub fn at(&self, rev: u64, current: u64) -> Result<ExportFingerprints, String> {
        if !same_session_revs(rev, current) {
            return Err(format!(
                "since_rev {rev} is from another app session (the project is at rev {current}): \
                 export without since_rev to compare with the import"
            ));
        }
        if rev > current {
            return Err(format!(
                "since_rev {rev} is ahead of the project, which is at rev {current}"
            ));
        }
        self.entries
            .iter()
            .rev()
            .find(|(recorded, _)| *recorded <= rev)
            .map(|(_, fingerprints)| Arc::clone(fingerprints))
            .ok_or_else(|| {
                let oldest = self.entries.front().map_or(current, |(recorded, _)| *recorded);
                format!(
                    "since_rev {rev} is older than the oldest kept state (rev {oldest}; the last \
                     {EXPORT_HISTORY_DEPTH} changes to lines since the project was opened are \
                     kept): export without since_rev to compare with the import"
                )
            })
    }
}

/// A read-only view of the state, held under the lock.
pub struct ReadView<'a> {
    pub project: &'a Project,
    pub generations: &'a IdGenerations,
    pub undo: &'a UndoManager,
    pub rev: u64,
    pub export_history: &'a ExportHistory,
    /// Like `rev`, but moved only by changes to project data: display
    /// options, folder collapse and the sort-mode flip at drag start (the
    /// commits that are not undoable) leave it alone.
    pub data_rev: u64,
}

struct Inner {
    project: Project,
    undo: UndoManager,
    rev: u64,
    generations: IdGenerations,
    export_history: ExportHistory,
    /// The rev at which the open project was opened; every replace moves it.
    opened_rev: u64,
    /// See [`ReadView::data_rev`].
    data_rev: u64,
}

/// Debounced project writes to `<dir>/<id>.rgproject`. A commit only
/// counts a save as due and wakes the saver thread, which waits until no
/// save has been due for `DEBOUNCE_SAVE_MS`, copies the project under the
/// state lock, and encodes and writes it outside that lock.
struct Saver {
    dir: Option<PathBuf>,
    /// Wakes the saver thread; `None` without a project directory.
    wake: Option<mpsc::Sender<()>>,
    /// Saves due so far.
    due: AtomicU64,
    /// The due count the last write covered. Held while a write runs, so
    /// writes never overtake each other.
    written: Mutex<u64>,
}

fn write_project_file(dir: &Path, project: &Project) {
    let id = &project.metadata.id;
    let written = project.serialize_to_bytes().and_then(|bytes| {
        write_atomically(&dir.join(format!("{id}.rgproject")), &bytes).map_err(|e| e.to_string())
    });
    if let Err(e) = written {
        log::error!("Failed to save project {id}: {e}");
    }
}

/// The saver thread: after each wake-up, wait until the wake-ups stop for
/// `DEBOUNCE_SAVE_MS`, then save. Ends with the state.
fn run_saver(state: &Weak<ProjectState>, wake: &mpsc::Receiver<()>) {
    let debounce = Duration::from_millis(DEBOUNCE_SAVE_MS);
    while wake.recv().is_ok() {
        loop {
            match wake.recv_timeout(debounce) {
                Ok(()) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        let Some(state) = state.upgrade() else { return };
        state.save_due();
    }
}

impl Saver {
    /// A saver writing to `dir`, with its thread saving `state`.
    fn start(dir: Option<PathBuf>, state: Weak<ProjectState>) -> Self {
        let wake = dir.as_ref().and_then(|_| {
            let (wake, woken) = mpsc::channel();
            std::thread::Builder::new()
                .name("project-saver".to_string())
                .spawn(move || run_saver(&state, &woken))
                .map_err(|e| log::error!("Project saver thread did not start: {e}"))
                .ok()
                .map(|_| wake)
        });
        Self {
            dir,
            wake,
            due: AtomicU64::new(0),
            written: Mutex::new(0),
        }
    }

    fn lock_written(&self) -> MutexGuard<'_, u64> {
        self.written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Count a save of the open project as due. Call it with the state lock
    /// held.
    fn queue(&self) {
        let Some(wake) = &self.wake else { return };
        self.due.fetch_add(1, Ordering::SeqCst);
        if wake.send(()).is_err() {
            log::error!("Project saver thread stopped; a change was not saved");
        }
    }

    /// Whether a save is due that no write covered yet.
    fn is_due(&self) -> bool {
        self.dir.is_some() && self.due.load(Ordering::SeqCst) > *self.lock_written()
    }

    /// Write `project` as the save numbered `due`, unless a write already
    /// covered that number.
    fn write(&self, due: u64, project: &Project) {
        let Some(dir) = &self.dir else { return };
        let mut written = self.lock_written();
        if due <= *written {
            return;
        }
        *written = due;
        write_project_file(dir, project);
    }

    /// Write `project`, the open project, now if a save is due. Call it with
    /// the state lock held.
    fn flush(&self, project: &Project) {
        self.write(self.due.load(Ordering::SeqCst), project);
    }
}

/// The canonical project, its undo history, its rev and id generations.
pub struct ProjectState {
    inner: Mutex<Inner>,
    events: mpsc::Sender<ProjectChanged>,
    saver: Saver,
    library: Option<ProjectLibrary>,
    /// Set while a timetable solve runs; one runs at a time.
    solving: Arc<AtomicBool>,
}

/// What a commit checks before it changes the project.
#[derive(Debug, Clone, Default)]
pub struct CommitGuard {
    /// The rev the caller read the project at; the commit fails with
    /// `StaleRev` when the project has moved on by the time the call
    /// arrives. A heavy commit checks it once, on arrival: its retries run
    /// on the project as it is then.
    pub expected_rev: Option<u64>,
    /// Cancelled when the caller no longer wants the result (an MCP request
    /// that was cancelled, or a server that stopped); a heavy commit then
    /// applies nothing.
    pub cancel: Option<CancellationToken>,
}

impl CommitGuard {
    /// Fail when the project is not at the expected rev.
    fn check_rev(&self, current: u64) -> Result<(), OpError> {
        match self.expected_rev {
            Some(expected) if expected != current => Err(OpError::StaleRev { expected, current }),
            _ => Ok(()),
        }
    }

    /// Fail when the caller cancelled.
    fn check_cancelled(&self) -> Result<(), OpError> {
        if self
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(OpError::Aborted(
                "the request was cancelled or the agent API stopped before the change was applied"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Holds the solve slot while a solve runs; dropping it frees the slot.
pub struct SolveSlot(Arc<AtomicBool>);

impl Drop for SolveSlot {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// A random epoch for this app session, so revs and ids from another
/// session are recognised.
fn random_session_epoch() -> u32 {
    rand::random_range(1..MAX_SESSION_EPOCH)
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

/// Apply `ops` in order through `ctx` (an op naming a node or edge an earlier
/// op of the batch removed or replaced fails as stale), fold their outcomes,
/// then run the
/// commit hooks (topology relayout, view regeneration, sort-index init) so
/// their changes join the same commit. Stops at the first error, leaving
/// `project` partly changed; callers restore or discard it.
///
/// # Errors
/// The first op error.
pub fn apply_all(project: &mut Project, ctx: &ApplyCtx, ops: &[Op]) -> Result<OpOutcome, OpError> {
    let baseline = HookBaseline::of(project);
    let mut outcome = ops::apply_batch(project, ops, ctx)?;
    let baseline = if outcome.laid_out {
        baseline.keeping_layout()
    } else {
        baseline
    };
    outcome.changed |= run_commit_hooks(project, baseline);
    Ok(outcome)
}

/// The project op of a batch, when it has one; it must be the only op.
fn single_project_op(ops: &[Op]) -> Result<Option<&ProjectOp>, OpError> {
    let Some(project_op) = ops.iter().find_map(|op| match op {
        Op::Project(project_op) => Some(project_op),
        _ => None,
    }) else {
        return Ok(None);
    };
    if ops.len() > 1 {
        return Err(OpError::InvalidArgument(
            "a project op must be the only op in its batch".to_string(),
        ));
    }
    Ok(Some(project_op))
}

/// A project name with surrounding space removed; it must not be empty.
fn project_name(name: &str) -> Result<&str, OpError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(OpError::InvalidArgument("project name cannot be empty".to_string()));
    }
    Ok(trimmed)
}

/// The `project:<uuid>` id of a saved project.
fn project_object(id: &str) -> Result<ObjectId, OpError> {
    uuid::Uuid::parse_str(id)
        .map(ObjectId::Project)
        .map_err(|_| OpError::InvalidArgument(format!("invalid project id: {id}")))
}

/// The file name without its extension, for naming an imported project.
fn file_stem(path: &str) -> Option<String> {
    Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_string)
}

/// Ops that take long enough to run on a clone outside the lock.
pub fn is_heavy(op: &Op) -> bool {
    matches!(
        op,
        Op::Import(_) | Op::Layout(railgraph_core::ops::LayoutOp::AutoLayout { .. })
    )
}

/// Fail when the project opened at `opened_rev` is no longer the open one.
fn check_same_project(opened_rev: u64, now_opened_rev: u64) -> Result<(), OpError> {
    if opened_rev == now_opened_rev {
        return Ok(());
    }
    Err(OpError::Aborted(
        "another project was opened while the op ran".to_string(),
    ))
}

enum HistoryStep {
    Undo,
    Redo,
}

impl ProjectState {
    /// Create the state for a new app session and start its emitter thread,
    /// which hands every `project-changed` payload to `sink` in rev order.
    /// `library` holds the project files; `None` disables saving and
    /// project-file ops. The session gets a random epoch: revs start at its
    /// first rev and ids carry its generations.
    pub fn new(
        project: Project,
        sink: impl Fn(ProjectChanged) + Send + 'static,
        library: Option<ProjectLibrary>,
    ) -> Arc<Self> {
        Self::in_session(project, sink, library, random_session_epoch())
    }

    /// Like [`Self::new`], in the session with `epoch` (below
    /// `MAX_SESSION_EPOCH`).
    pub fn in_session(
        project: Project,
        sink: impl Fn(ProjectChanged) + Send + 'static,
        library: Option<ProjectLibrary>,
        epoch: u32,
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
        let save_dir = library.as_ref().map(|library| library.projects_dir().to_path_buf());
        let project = with_default_view(project);
        let generations = IdGenerations::for_session(epoch);
        let rev = first_rev(generations.epoch());
        let export_history = ExportHistory::starting_at(rev, &project);
        Arc::new_cyclic(|state| Self {
            inner: Mutex::new(Inner {
                project,
                undo: UndoManager::default(),
                rev,
                generations,
                export_history,
                opened_rev: rev,
                data_rev: rev,
            }),
            events,
            saver: Saver::start(save_dir, state.clone()),
            library,
            solving: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Take the solve slot, or `None` while another solve holds it.
    pub fn try_begin_solve(&self) -> Option<SolveSlot> {
        self.solving
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| SolveSlot(Arc::clone(&self.solving)))
    }

    /// Whether a solve holds the slot, without taking it.
    #[cfg(test)]
    pub fn is_solving(&self) -> bool {
        self.solving.load(Ordering::SeqCst)
    }

    /// Write any pending save now, for example when the app quits.
    pub fn flush_saves(&self) {
        let inner = self.lock();
        self.saver.flush(&inner.project);
    }

    /// Save the open project when a save is due: copy it under the lock,
    /// then encode and write it outside the lock.
    fn save_due(&self) {
        let (due, project) = {
            let inner = self.lock();
            if !self.saver.is_due() {
                return;
            }
            (self.saver.due.load(Ordering::SeqCst), inner.project.clone())
        };
        self.saver.write(due, &project);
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
            export_history: &inner.export_history,
            data_rev: inner.data_rev,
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
                    inner.generations.observe_commit(
                        old,
                        &inner.project.graph,
                        &outcome.renamed,
                        &outcome.removed,
                    )
                });
        let current = |ids: Vec<ObjectId>| -> Vec<ObjectId> {
            ids.into_iter()
                .map(|id| inner.generations.current(id))
                .collect()
        };
        let created = current(outcome.created);
        let touched = current(outcome.touched);
        inner.rev += 1;
        inner.export_history.observe(
            inner.rev,
            &inner.project,
            outcome.changed,
            before.lines.as_deref(),
        );
        if outcome.undoable {
            let entry =
                UndoEntry::new(label.to_string(), source.clone(), before, graph_generations);
            inner.undo.push(entry, outcome.coalesce_key, Instant::now());
            inner.data_rev += 1;
        }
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
        self.saver.queue();
        Ok(CommitResult {
            rev: inner.rev,
            created,
            touched,
            warnings: outcome.warnings,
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
        self.commit_guarded(source, label, ops, &CommitGuard::default())
    }

    /// [`Self::commit`], after checking `guard` under the lock.
    ///
    /// # Errors
    /// `StaleRev` or `Aborted` from the guard, or the first op error, after
    /// the project has been restored.
    pub fn commit_guarded(
        &self,
        source: &Source,
        label: &str,
        ops: &[Op],
        guard: &CommitGuard,
    ) -> Result<CommitResult, OpError> {
        let mut locked = self.lock();
        let inner = &mut *locked;
        guard.check_cancelled()?;
        guard.check_rev(inner.rev)?;
        self.apply_locked(inner, source, label, (None, fields_of(ops)), |project, ctx| {
            apply_all(project, ctx, ops)
        })
    }

    /// Run `apply` on the project with the lock held and record the change;
    /// on an error the project is restored. `files` serves the ops' file
    /// reads, and `fields` are the fields `apply` can change, which are
    /// copied before it runs.
    fn apply_locked(
        &self,
        inner: &mut Inner,
        source: &Source,
        label: &str,
        (files, fields): (Option<&dyn FileSource>, FieldSet),
        apply: impl FnOnce(&mut Project, &ApplyCtx) -> Result<OpOutcome, OpError>,
    ) -> Result<CommitResult, OpError> {
        let before = ProjectData::capture(&inner.project, fields);
        let ctx = ApplyCtx {
            generations: &inner.generations,
            files,
        };
        let outcome = match apply(&mut inner.project, &ctx) {
            Ok(outcome) => outcome,
            Err(e) => {
                before.restore_into(&mut inner.project);
                return Err(e);
            }
        };
        if outcome.changed.is_empty() {
            return Ok(CommitResult::unchanged(inner.rev));
        }
        debug_assert!(
            fields.contains(outcome.changed),
            "{label} changed fields it did not copy"
        );
        if !fields.contains(outcome.changed) {
            log::error!(
                "{label} changed {:?}, outside the {fields:?} copied before it",
                outcome.changed
            );
        }
        self.finish(inner, source, label, ChangeKind::Op, before, outcome)
            .map_err(OpError::Internal)
    }

    /// Apply `ops` as one change labelled `label`, like [`Self::commit`],
    /// in a blocking task so the commit and its hooks never hold up the
    /// caller's thread. Heavy ops run on a clone outside the lock and read
    /// their files through `files`. A project op runs on its own. `guard`
    /// is checked before anything changes.
    ///
    /// # Errors
    /// The first op error, `StaleRev`, `Aborted`, or `Internal` when the
    /// task fails.
    pub async fn commit_ops(
        self: Arc<Self>,
        source: Source,
        label: String,
        ops: Vec<Op>,
        files: FileAccess,
        guard: CommitGuard,
    ) -> Result<CommitResult, OpError> {
        let project_op = single_project_op(&ops)?.cloned();
        tauri::async_runtime::spawn_blocking(move || {
            if let Some(project_op) = project_op {
                guard.check_cancelled()?;
                guard.check_rev(self.read(|view| view.rev))?;
                return self.run_project_op(&source, &project_op, &files);
            }
            if !ops.iter().any(is_heavy) {
                return self.commit_guarded(&source, &label, &ops, &guard);
            }
            self.commit_on_clone(&source, &label, &files, &guard, |project, ctx| {
                apply_all(project, ctx, &ops)
            })
        })
        .await
        .map_err(|e| OpError::Internal(format!("task failed: {e}")))?
    }

    /// Run a heavy change on a clone of the project without holding the lock,
    /// then swap the changed fields in if nothing else committed meanwhile.
    /// After `HEAVY_ATTEMPTS_ON_CLONE` lost races it runs once more under the
    /// lock, so it always completes while other commits wait. `guard`'s
    /// expected rev is checked once, when the call arrives; commits that land
    /// while it runs make it retry, not fail. It applies nothing, without a
    /// retry, when another project was opened meanwhile or `guard` was
    /// cancelled. Call it from a blocking task.
    ///
    /// # Errors
    /// The error from `apply`, `Aborted` or `StaleRev`.
    pub fn commit_on_clone(
        &self,
        source: &Source,
        label: &str,
        files: &FileAccess,
        guard: &CommitGuard,
        apply: impl Fn(&mut Project, &ApplyCtx) -> Result<OpOutcome, OpError>,
    ) -> Result<CommitResult, OpError> {
        let opened_rev = {
            let inner = self.lock();
            guard.check_cancelled()?;
            guard.check_rev(inner.rev)?;
            inner.opened_rev
        };
        for _ in 0..HEAVY_ATTEMPTS_ON_CLONE {
            let (start_rev, mut working, generations) = {
                let inner = self.lock();
                guard.check_cancelled()?;
                check_same_project(opened_rev, inner.opened_rev)?;
                (inner.rev, inner.project.clone(), inner.generations.clone())
            };
            let outcome = apply(
                &mut working,
                &ApplyCtx {
                    generations: &generations,
                    files: Some(files as &dyn FileSource),
                },
            )?;
            let mut inner = self.lock();
            guard.check_cancelled()?;
            check_same_project(opened_rev, inner.opened_rev)?;
            if inner.rev != start_rev {
                continue;
            }
            if outcome.changed.is_empty() {
                return Ok(CommitResult::unchanged(inner.rev));
            }
            let before = ProjectData::take(&mut inner.project, outcome.changed);
            ProjectData::take(&mut working, outcome.changed).restore_into(&mut inner.project);
            return self
                .finish(&mut inner, source, label, ChangeKind::Op, before, outcome)
                .map_err(OpError::Internal);
        }
        let mut locked = self.lock();
        let inner = &mut *locked;
        guard.check_cancelled()?;
        check_same_project(opened_rev, inner.opened_rev)?;
        let files: &dyn FileSource = files;
        self.apply_locked(inner, source, label, (Some(files), FieldSet::all()), apply)
    }

    /// Undo the newest entry, unless the project is not at `expected_rev`.
    /// Returns its label, or `None` when there is nothing to undo.
    ///
    /// # Errors
    /// When the project is not at `expected_rev`, or the restored fields
    /// cannot be serialized for the event.
    pub fn undo(&self, source: &Source, expected_rev: Option<u64>) -> Result<Option<String>, String> {
        self.step_history(source, &HistoryStep::Undo, expected_rev)
    }

    /// Redo the newest undone entry, unless the project is not at
    /// `expected_rev`. Returns its label, or `None`.
    ///
    /// # Errors
    /// When the project is not at `expected_rev`, or the restored fields
    /// cannot be serialized for the event.
    pub fn redo(&self, source: &Source, expected_rev: Option<u64>) -> Result<Option<String>, String> {
        self.step_history(source, &HistoryStep::Redo, expected_rev)
    }

    fn step_history(
        &self,
        source: &Source,
        step: &HistoryStep,
        expected_rev: Option<u64>,
    ) -> Result<Option<String>, String> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        CommitGuard {
            expected_rev,
            cancel: None,
        }
        .check_rev(inner.rev)
        .map_err(|e| e.to_string())?;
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
        inner.data_rev += 1;
        inner
            .export_history
            .observe(inner.rev, &inner.project, changed, None);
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
        self.saver.queue();
        Ok(Some(entry.label))
    }

    /// Replace the whole project (load, new, Save As). Writes any pending save
    /// of the old project first, clears undo, and invalidates every graph id.
    ///
    /// # Errors
    /// When the new project cannot be serialized for the event.
    pub fn replace(&self, source: &Source, project: Project) -> Result<u64, String> {
        let mut inner = self.lock();
        self.replace_locked(&mut inner, source, project)
    }

    /// [`Self::replace`] with the lock already held.
    fn replace_locked(
        &self,
        inner: &mut Inner,
        source: &Source,
        project: Project,
    ) -> Result<u64, String> {
        let project = with_default_view(project);
        let bytes = project.serialize_to_bytes()?;
        self.saver.flush(&inner.project);
        let old = std::mem::replace(&mut inner.project, project);
        inner.undo.clear();
        let generations_delta = inner
            .generations
            .observe_replace(&old.graph, &inner.project.graph);
        inner.rev += 1;
        inner.data_rev += 1;
        inner.opened_rev = inner.rev;
        inner.export_history = ExportHistory::starting_at(inner.rev, &inner.project);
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
        self.saver.queue();
        Ok(inner.rev)
    }

    /// The project files.
    ///
    /// # Errors
    /// When the state runs without project files (tests).
    pub fn library(&self) -> Result<&ProjectLibrary, OpError> {
        self.library
            .as_ref()
            .ok_or_else(|| OpError::Internal("project files are not available".to_string()))
    }

    fn open_project_id(&self) -> String {
        self.read(|view| view.project.metadata.id.clone())
    }

    /// The open project when `id` names it, else the saved file.
    fn project_or_saved(&self, library: &ProjectLibrary, id: &str) -> Result<Project, OpError> {
        if self.open_project_id() == id {
            return Ok(self.read(|view| view.project.clone()));
        }
        library.read(id).map_err(OpError::NotFound)
    }

    /// Save `project`, open it in place of the current one (kind `replace`,
    /// undo cleared) and remember it as the current project.
    fn open(&self, source: &Source, project: Project) -> Result<CommitResult, OpError> {
        let library = self.library()?;
        library.write(&project).map_err(OpError::Internal)?;
        let mut inner = self.lock();
        self.open_locked(&mut inner, library, source, project)
    }

    /// Open `project` with the lock held and remember it as the current one.
    fn open_locked(
        &self,
        inner: &mut Inner,
        library: &ProjectLibrary,
        source: &Source,
        project: Project,
    ) -> Result<CommitResult, OpError> {
        let id = project.metadata.id.clone();
        let rev = self
            .replace_locked(inner, source, project)
            .map_err(OpError::Internal)?;
        library.set_current_id(&id).map_err(OpError::Internal)?;
        Ok(CommitResult {
            rev,
            created: vec![project_object(&id)?],
            touched: Vec::new(),
            warnings: Vec::new(),
        })
    }

    /// Open the saved project `id`. The pending save is written first, and
    /// the open project reopens from memory, so a load never brings back an
    /// older file. The lock is held throughout, so a delete of `id` cannot
    /// interleave.
    fn load(
        &self,
        library: &ProjectLibrary,
        source: &Source,
        id: &str,
    ) -> Result<CommitResult, OpError> {
        let mut inner = self.lock();
        self.saver.flush(&inner.project);
        let project = if inner.project.metadata.id == id {
            inner.project.clone()
        } else {
            library.read(id).map_err(OpError::NotFound)?
        };
        self.open_locked(&mut inner, library, source, project)
    }

    /// Move the saved project `id` to the trash, unless it is open. The lock
    /// is held throughout, so a load of `id` cannot interleave.
    fn delete(&self, library: &ProjectLibrary, id: &str) -> Result<(), OpError> {
        let inner = self.lock();
        if inner.project.metadata.id == id {
            return Err(OpError::InvalidArgument(
                "the open project can't be deleted; open another project first".to_string(),
            ));
        }
        library.trash(id, unix_now()).map_err(OpError::NotFound)?;
        Ok(())
    }

    /// The result of a file-level op, which leaves the open project alone.
    fn file_result(&self, created: Vec<ObjectId>, touched: Vec<ObjectId>) -> CommitResult {
        CommitResult {
            rev: self.read(|view| view.rev),
            created,
            touched,
            warnings: Vec::new(),
        }
    }

    /// Run a project-file op. `New`, `Load` and `SaveAs` replace the open
    /// project; the others work on saved files and leave it alone. Paths
    /// are checked against `files`.
    ///
    /// # Errors
    /// Invalid names, ids or paths, the open project as a delete target,
    /// and file errors.
    pub fn run_project_op(
        &self,
        source: &Source,
        op: &ProjectOp,
        files: &FileAccess,
    ) -> Result<CommitResult, OpError> {
        let library = self.library()?;
        match op {
            ProjectOp::New { name } => self.open(source, new_project(project_name(name)?)),
            ProjectOp::Load { id } => self.load(library, source, id),
            ProjectOp::SaveAs { name } => {
                let name = project_name(name)?;
                let copy = self.read(|view| saved_as(view.project, name));
                self.open(source, copy)
            }
            ProjectOp::Duplicate { id, name } => {
                let name = project_name(name)?;
                let copy = self
                    .project_or_saved(library, id)?
                    .duplicate_with_name(name.to_string());
                library.write(&copy).map_err(OpError::Internal)?;
                Ok(self.file_result(vec![project_object(&copy.metadata.id)?], Vec::new()))
            }
            ProjectOp::ImportProjectFile { path } => {
                let bytes = files.read(path)?;
                let project = Project::from_bytes(&bytes).map_err(OpError::InvalidArgument)?;
                let project = imported(project, file_stem(path));
                library.write(&project).map_err(OpError::Internal)?;
                Ok(self.file_result(vec![project_object(&project.metadata.id)?], Vec::new()))
            }
            ProjectOp::ExportProjectFile { id, path } => {
                let target = files.writable(path)?;
                let bytes = self
                    .project_or_saved(library, id)?
                    .serialize_to_bytes()
                    .map_err(OpError::Internal)?;
                library
                    .replace_file(&target, &bytes, unix_now())
                    .map_err(OpError::Internal)?;
                Ok(self.file_result(Vec::new(), vec![project_object(id)?]))
            }
            ProjectOp::DeleteProject { id } => {
                self.delete(library, id)?;
                Ok(self.file_result(Vec::new(), vec![project_object(id)?]))
            }
            ProjectOp::RestoreFromTrash { entry } => {
                let id = library.restore(entry).map_err(OpError::InvalidArgument)?;
                Ok(self.file_result(vec![project_object(&id)?], Vec::new()))
            }
        }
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
    use crate::library::tests::TempLibrary;
    use railgraph_core::models::{Line, RouteDirection, Stations, Track, TrackDirection, Tracks};
    use railgraph_core::ops::{
        FolderOp, ImportOp, InfraOp, LegendOp, LineOp, Placement, SettingsOp,
    };

    const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
    /// Session epoch of test states. It is not 0, so a test that loses the
    /// epoch somewhere sees ids and revs from another session.
    pub(crate) const TEST_EPOCH: u32 = 7;
    /// Session epoch of a state that stands for the app after a restart.
    const LATER_EPOCH: u32 = 8;

    /// The rev `steps` commits after a test state was created.
    pub(crate) fn rev(steps: u64) -> u64 {
        first_rev(TEST_EPOCH) + steps
    }

    /// A state whose events go to a channel instead of windows.
    pub(crate) fn state_with_events(
        project: Project,
    ) -> (Arc<ProjectState>, mpsc::Receiver<ProjectChanged>) {
        let (sender, receiver) = mpsc::channel();
        let state = ProjectState::in_session(
            project,
            move |event| {
                let _ = sender.send(event);
            },
            None,
            TEST_EPOCH,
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
        assert_eq!(result.rev, rev(1));
        assert_eq!(margin_seconds(&state), 45);
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.rev, rev(1));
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
            assert_eq!(view.rev, rev(0));
            assert!(!view.undo.can_undo());
        });
        assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn project_ops_in_a_batch_are_rejected_atomically() {
        let (state, _events) = state_with_events(Project::empty());
        let ops = vec![
            margin(45),
            Op::Project(ProjectOp::New {
                name: "Bybanen".to_string(),
            }),
        ];
        let error = tauri::async_runtime::block_on(Arc::clone(&state).commit_ops(
            window(),
            "Batch".to_string(),
            ops.clone(),
            FileAccess::Owner,
            CommitGuard::default(),
        ))
        .expect_err("must fail");
        assert!(matches!(error, OpError::InvalidArgument(_)));
        let error = state
            .commit(&window(), "Batch", &ops)
            .expect_err("must fail");
        assert!(matches!(error, OpError::InvalidArgument(_)));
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
        assert_eq!(revs, (1..=200).map(rev).collect::<Vec<u64>>());
    }

    #[test]
    fn undo_and_redo_go_through_the_sequencer_with_labels() {
        let (state, events) = state_with_events(Project::empty());
        state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        let agent = Source::Agent("claude".to_string());
        assert_eq!(
            state.undo(&agent, None).expect("undo").as_deref(),
            Some("Set margin")
        );
        assert_eq!(margin_seconds(&state), 30);
        assert_eq!(
            state.redo(&agent, None).expect("redo").as_deref(),
            Some("Set margin")
        );
        assert_eq!(margin_seconds(&state), 45);
        assert_eq!(state.redo(&agent, None).expect("redo"), None);

        let labels: Vec<(u64, String, ChangeKind)> = (0..3)
            .map(|_| {
                let e = events.recv_timeout(EVENT_TIMEOUT).expect("event");
                (e.rev, e.label, e.kind)
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                (rev(1), "Set margin".to_string(), ChangeKind::Op),
                (rev(2), "Undo: Set margin".to_string(), ChangeKind::Op),
                (rev(3), "Redo: Set margin".to_string(), ChangeKind::Op),
            ]
        );
    }

    #[test]
    fn legend_ops_are_not_undoable() {
        let (state, events) = state_with_events(Project::empty());
        let hide = Op::Legend(LegendOp::SetShowConflicts { show: false });
        state
            .commit(&window(), "Hide conflicts", &[hide])
            .expect("commit");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.kind, ChangeKind::Op);
        assert_eq!(event.source, "main");
        state.read(|view| {
            assert!(!view.project.legend.show_conflicts);
            assert!(!view.undo.can_undo());
        });
    }

    #[test]
    fn deleting_a_station_on_a_route_undoes_in_one_step() {
        let mut project = positioned_corridor();
        let bergen = project.graph.get_station_index("Bergen").expect("bergen");
        let voss = project.graph.get_station_index("Voss").expect("voss");
        let mut line = Line::create_from_ids(&["R10".to_string()], 0).remove(0);
        assert!(line.create_route_between_stations(
            bergen,
            voss,
            &project.graph,
            RouteDirection::Forward,
            project.settings.track_handedness,
        ));
        project.lines.push(line);
        let (state, _events) = state_with_events(project);
        let arna = node_id(&state, "Arna");
        let delete = Op::Infra(InfraOp::DeleteStation { node: arna });
        state
            .commit(&window(), "Delete station", &[delete])
            .expect("delete");
        state.read(|view| {
            assert_eq!(view.project.graph.graph.node_count(), 2);
            assert_eq!(view.project.lines[0].forward_route.len(), 1);
        });
        assert_eq!(
            state.undo(&window(), None).expect("undo").as_deref(),
            Some("Delete station")
        );
        state.read(|view| {
            assert_eq!(view.project.graph.graph.node_count(), 3);
            assert_eq!(view.project.lines[0].forward_route.len(), 2);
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
        let (state, _events) = state_with_events(project);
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
        let id_b = node_id(&state, "B");

        // Delete B, which bypasses it with a new edge.
        let delete = Op::Infra(InfraOp::DeleteStation { node: id_b });
        state
            .commit(&window(), "Delete B", &[delete])
            .expect("delete");
        // Add D into the freed slot.
        let added = state
            .commit(&window(), "Add D", &[add_station("D", None)])
            .expect("add");
        let id_d = added.created[0];
        let (ObjectId::Node(d_index, _), ObjectId::Node(b_index, _)) = (id_d, id_b) else {
            panic!("node ids");
        };
        assert_eq!(d_index, b_index, "D reuses B's slot");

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
        state.undo(&window(), None).expect("undo");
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
    fn heavy_commits_retry_on_a_clone_then_run_under_the_lock() {
        let (state, _events) = state_with_events(Project::empty());
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let interfering = Arc::clone(&state);
        let result = state.commit_on_clone(
            &window(),
            "Heavy",
            &FileAccess::Owner,
            &CommitGuard::default(),
            |project, _| {
                if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    interfering
                        .commit(&window(), "Meanwhile", &[margin(60)])
                        .expect("commit");
                }
                project.legend.show_line_blocks = true;
                Ok(OpOutcome::changed(FieldSet::LEGEND))
            },
        );
        assert!(result.is_ok());
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        state.read(|view| {
            assert!(view.project.legend.show_line_blocks);
            assert_eq!(view.project.settings.station_margin.num_seconds(), 60);
        });

    }

    /// Once `start` is set, commit a new station margin from the window, 31
    /// to 59 s in turn, until `stop` is set.
    fn commit_until_stopped(state: &ProjectState, start: &AtomicBool, stop: &AtomicBool) {
        while !start.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        let mut seconds = 31;
        while !stop.load(Ordering::SeqCst) {
            state
                .commit(&window(), "Meanwhile", &[margin(seconds)])
                .expect("commit");
            seconds = 31 + (seconds - 30) % 29;
        }
    }

    /// While another thread commits without pause, an agent's heavy commit
    /// at the rev it read loses its races on clones and completes on the
    /// attempt under the lock; one at an older rev is refused on arrival.
    #[test]
    fn a_heavy_commit_completes_while_another_thread_commits_continuously() {
        const APPLY_TIME: Duration = Duration::from_millis(20);
        let (state, _events) = state_with_events(Project::empty());
        let (start, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let committer = {
            let (state, start, stop) = (Arc::clone(&state), Arc::clone(&start), Arc::clone(&stop));
            std::thread::spawn(move || commit_until_stopped(&state, &start, &stop))
        };
        let agent = Source::Agent("claude-code".to_string());
        let read_at = state.read(|view| view.rev);
        let guard = CommitGuard {
            expected_rev: Some(read_at),
            cancel: None,
        };
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let result = state.commit_on_clone(
            &agent,
            "agent: Import",
            &FileAccess::Owner,
            &guard,
            |project, _| {
                attempts.fetch_add(1, Ordering::SeqCst);
                start.store(true, Ordering::SeqCst);
                std::thread::sleep(APPLY_TIME);
                project.legend.show_line_blocks = true;
                Ok(OpOutcome::changed(FieldSet::LEGEND))
            },
        );
        stop.store(true, Ordering::SeqCst);
        committer.join().expect("committer");
        assert!(result.is_ok(), "got {result:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), HEAVY_ATTEMPTS_ON_CLONE + 1);
        state.read(|view| assert!(view.project.legend.show_line_blocks));

        let late = state.commit_on_clone(&agent, "agent: Import", &FileAccess::Owner, &guard, |_, _| {
            attempts.fetch_add(1, Ordering::SeqCst);
            Ok(OpOutcome::changed(FieldSet::LEGEND))
        });
        assert!(matches!(late, Err(OpError::StaleRev { .. })), "got {late:?}");
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            HEAVY_ATTEMPTS_ON_CLONE + 1,
            "no apply call at an old rev"
        );
    }

    /// An undo or redo that expects a rev the project has left changes
    /// nothing; one at the current rev steps through the history.
    #[test]
    fn undo_and_redo_expecting_an_old_rev_change_nothing() {
        let (state, _events) = state_with_events(Project::empty());
        let agent = Source::Agent("claude-code".to_string());
        state
            .commit(&agent, "agent: Margin 45", &[margin(45)])
            .expect("agent commit");
        let read_at = state.read(|view| view.rev);
        state
            .commit(&window(), "Margin 60", &[margin(60)])
            .expect("owner commit");
        let refused = state.undo(&agent, Some(read_at)).expect_err("stale undo");
        assert!(refused.contains("not the expected rev"), "{refused}");
        assert_eq!(margin_seconds(&state), 60);
        state.read(|view| {
            assert_eq!(view.rev, rev(2));
            assert_eq!(view.undo.undo_entries().count(), 2);
        });

        let now = state.read(|view| view.rev);
        assert_eq!(
            state.undo(&agent, Some(now)).expect("undo").as_deref(),
            Some("Margin 60")
        );
        assert!(state.redo(&agent, Some(now)).is_err(), "undo moved the rev");
        assert_eq!(margin_seconds(&state), 45);
    }

    #[test]
    fn replace_flushes_the_old_projects_pending_save() {
        let temp = TempLibrary::new();
        let old = Project::empty();
        let old_id = old.metadata.id.clone();
        let library = ProjectLibrary::open(&temp.dir).expect("library");
        let state = ProjectState::new(old, |_| {}, Some(library));
        state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        state.replace(&window(), Project::empty()).expect("replace");
        let saved = temp
            .library
            .read(&old_id)
            .expect("old project written at once");
        assert_eq!(saved.settings.station_margin.num_seconds(), 45);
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
            state.undo(&window(), None).expect("undo").as_deref(),
            Some("Rename line")
        );
        assert_eq!(read(&state), ("R10".to_string(), shifted));
        assert_eq!(
            state.undo(&window(), None).expect("undo").as_deref(),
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
        assert_eq!(result.rev, rev(1));

        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(event.rev, rev(1));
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

        state.undo(&window(), None).expect("undo");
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

    fn resolves_node(state: &ProjectState, id: &ObjectId) -> Result<(), OpError> {
        state.read(|view| {
            view.generations
                .resolve_node(&view.project.graph, id)
                .map(|_| ())
        })
    }

    fn resolves_edge(state: &ProjectState, id: &ObjectId) -> Result<(), OpError> {
        state.read(|view| {
            view.generations
                .resolve_edge(&view.project.graph, id)
                .map(|_| ())
        })
    }

    #[test]
    fn a_station_deleted_and_added_again_in_one_commit_gets_a_new_id() {
        let (state, _events) = state_with_events(positioned_corridor());
        let arna = node_id(&state, "Arna");
        let ops = [
            Op::Infra(InfraOp::DeleteStation { node: arna }),
            add_station("Arna", None),
        ];
        state
            .commit(&window(), "Replace Arna", &ops)
            .expect("commit");
        let new_arna = node_id(&state, "Arna");
        let (ObjectId::Node(old_slot, _), ObjectId::Node(new_slot, _)) = (arna, new_arna) else {
            panic!("node ids");
        };
        assert_eq!(new_slot, old_slot, "the new Arna refills the old slot");
        assert_ne!(new_arna, arna);
        assert!(matches!(
            resolves_node(&state, &arna),
            Err(OpError::StaleId(_))
        ));
        assert_eq!(resolves_node(&state, &new_arna), Ok(()));
    }

    #[test]
    fn an_edge_deleted_and_added_again_in_one_commit_gets_a_new_id() {
        let (state, _events) = state_with_events(positioned_corridor());
        let (bergen, arna) = (node_id(&state, "Bergen"), node_id(&state, "Arna"));
        let edge = state.read(|view| {
            let graph = &view.project.graph;
            let index = graph
                .graph
                .find_edge(
                    graph.get_station_index("Bergen").expect("bergen"),
                    graph.get_station_index("Arna").expect("arna"),
                )
                .expect("edge");
            view.generations.edge_id(index)
        });
        let ops = [
            Op::Infra(InfraOp::DeleteTrack { edge }),
            Op::Infra(InfraOp::AddTrack {
                a: bergen,
                b: arna,
                tracks: 1,
                distance: Some(8.0),
            }),
        ];
        let result = state
            .commit(&window(), "Replace the track", &ops)
            .expect("commit");
        let ObjectId::Edge(old_slot, _) = edge else {
            panic!("edge id");
        };
        assert!(
            matches!(result.created.as_slice(), [ObjectId::Edge(slot, _)] if *slot == old_slot),
            "the new edge refills the old slot: {:?}",
            result.created
        );
        assert!(matches!(
            resolves_edge(&state, &edge),
            Err(OpError::StaleId(_))
        ));
        assert_eq!(resolves_edge(&state, &result.created[0]), Ok(()));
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
                geographic: None,
            }),
        ];
        assert!(ops.iter().any(is_heavy));
        let result = tauri::async_runtime::block_on(Arc::clone(&state).commit_ops(
            window(),
            "Auto layout".to_string(),
            ops,
            FileAccess::Owner,
            CommitGuard::default(),
        ))
        .expect("layout");
        assert_eq!(result.rev, rev(1));
        state.read(|view| {
            assert!(view.project.graph.get_station_position(finse).is_some());
            assert_eq!(view.undo.undo_entries().count(), 1);
        });
    }

    /// A state over a library in a temporary folder.
    pub(crate) fn state_with_library(
        project: Project,
    ) -> (
        Arc<ProjectState>,
        mpsc::Receiver<ProjectChanged>,
        TempLibrary,
    ) {
        let temp = TempLibrary::new();
        let library = ProjectLibrary::open(&temp.dir).expect("library");
        temp.library.write(&project).expect("save");
        let (sender, receiver) = mpsc::channel();
        let state = ProjectState::in_session(
            project,
            move |event| {
                let _ = sender.send(event);
            },
            Some(library),
            TEST_EPOCH,
        );
        (state, receiver, temp)
    }

    fn run(
        state: &Arc<ProjectState>,
        source: Source,
        op: Op,
        files: FileAccess,
    ) -> Result<CommitResult, OpError> {
        tauri::async_runtime::block_on(Arc::clone(state).commit_ops(
            source,
            "Project".to_string(),
            vec![op],
            files,
            CommitGuard::default(),
        ))
    }

    fn project_op(op: ProjectOp) -> Op {
        Op::Project(op)
    }

    fn open_name(state: &ProjectState) -> String {
        state.read(|view| view.project.metadata.name.clone())
    }

    fn created_project(result: &CommitResult) -> String {
        let ObjectId::Project(id) = result.created[0] else {
            panic!("project id");
        };
        id.to_string()
    }

    #[test]
    fn new_load_and_save_as_replace_the_project_and_clear_undo() {
        let first = Project::new_with_name("Vestlandet".to_string());
        let first_id = first.metadata.id.clone();
        let (state, events, temp) = state_with_library(first);
        state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        events.recv_timeout(EVENT_TIMEOUT).expect("margin event");

        let created = run(
            &state,
            window(),
            project_op(ProjectOp::New {
                name: " Bybanen ".to_string(),
            }),
            FileAccess::Owner,
        )
        .expect("new");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("replace event");
        assert_eq!(event.kind, ChangeKind::Replace);
        assert_eq!(open_name(&state), "Bybanen");
        state.read(|view| {
            assert!(!view.undo.can_undo());
            assert_eq!(
                view.project.views.len(),
                1,
                "a new project gets the main line view"
            );
        });
        let bybanen_id = created_project(&created);
        assert_eq!(
            temp.library.current_id().as_deref(),
            Some(bybanen_id.as_str())
        );

        run(
            &state,
            window(),
            project_op(ProjectOp::SaveAs {
                name: "Bybanen 2".to_string(),
            }),
            FileAccess::Owner,
        )
        .expect("save as");
        assert_eq!(open_name(&state), "Bybanen 2");
        let mut names: Vec<String> = temp
            .library
            .list()
            .expect("list")
            .into_iter()
            .map(|m| m.name)
            .collect();
        names.sort();
        assert_eq!(names, ["Bybanen", "Bybanen 2", "Vestlandet"]);

        run(
            &state,
            window(),
            project_op(ProjectOp::Load {
                id: first_id.clone(),
            }),
            FileAccess::Owner,
        )
        .expect("load");
        assert_eq!(open_name(&state), "Vestlandet");
        assert_eq!(temp.library.current_id(), Some(first_id));
        let bad = run(
            &state,
            window(),
            project_op(ProjectOp::Load {
                id: "../config".to_string(),
            }),
            FileAccess::Owner,
        );
        assert!(bad.is_err());
        assert!(run(
            &state,
            window(),
            project_op(ProjectOp::New {
                name: "  ".to_string()
            }),
            FileAccess::Owner
        )
        .is_err());
    }

    #[test]
    fn agents_delete_to_the_trash_without_asking_and_restore() {
        let open = Project::new_with_name("Open".to_string());
        let open_id = open.metadata.id.clone();
        let (state, _events, temp) = state_with_library(open);
        let agent = Source::Agent("claude-code".to_string());
        let duplicate = run(
            &state,
            agent.clone(),
            project_op(ProjectOp::Duplicate {
                id: open_id.clone(),
                name: "Copy".to_string(),
            }),
            FileAccess::Roots(Vec::new()),
        )
        .expect("duplicate");
        let copy_id = created_project(&duplicate);
        assert_eq!(
            open_name(&state),
            "Open",
            "duplicating leaves the open project"
        );

        let refused = run(
            &state,
            agent.clone(),
            project_op(ProjectOp::DeleteProject { id: open_id }),
            FileAccess::Roots(Vec::new()),
        );
        assert!(
            matches!(refused, Err(OpError::InvalidArgument(_))),
            "the open project stays"
        );

        run(
            &state,
            agent.clone(),
            project_op(ProjectOp::DeleteProject {
                id: copy_id.clone(),
            }),
            FileAccess::Roots(Vec::new()),
        )
        .expect("delete");
        let trash = temp.library.list_trash().expect("trash");
        assert_eq!(trash.len(), 1);
        assert_eq!(trash[0].name, "Copy");
        assert!(temp
            .library
            .list()
            .expect("list")
            .iter()
            .all(|m| m.id != copy_id));

        let restored = run(
            &state,
            agent,
            project_op(ProjectOp::RestoreFromTrash {
                entry: trash[0].entry.clone(),
            }),
            FileAccess::Roots(Vec::new()),
        )
        .expect("restore");
        assert_eq!(created_project(&restored), copy_id);
        assert!(temp.library.list_trash().expect("trash").is_empty());
    }

    #[test]
    fn agent_file_ops_stay_inside_the_file_roots() {
        let (state, _events, temp) =
            state_with_library(Project::new_with_name("Vestlandet".to_string()));
        let open_id = state.read(|view| view.project.metadata.id.clone());
        let root = temp.dir.join("agent-files");
        std::fs::create_dir_all(&root).expect("root");
        let agent = Source::Agent("claude-code".to_string());
        let roots = FileAccess::Roots(vec![root.clone()]);
        let inside = root
            .join("vestlandet.rgproject")
            .to_string_lossy()
            .into_owned();
        let outside = temp
            .dir
            .join("vestlandet.rgproject")
            .to_string_lossy()
            .into_owned();

        let export = |path: &str| ProjectOp::ExportProjectFile {
            id: open_id.clone(),
            path: path.to_string(),
        };
        run(
            &state,
            agent.clone(),
            project_op(export(&inside)),
            roots.clone(),
        )
        .expect("export inside");
        assert!(run(
            &state,
            agent.clone(),
            project_op(export(&outside)),
            roots.clone()
        )
        .is_err());
        assert!(!std::path::Path::new(&outside).exists());

        let imported = run(
            &state,
            agent.clone(),
            project_op(ProjectOp::ImportProjectFile {
                path: inside.clone(),
            }),
            roots.clone(),
        )
        .expect("import inside");
        let imported = temp
            .library
            .read(&created_project(&imported))
            .expect("saved");
        assert_eq!(imported.metadata.name, "vestlandet");
        assert_ne!(imported.metadata.id, open_id);

        std::fs::copy(&inside, &outside).expect("copy outside");
        let refused = run(
            &state,
            agent.clone(),
            project_op(ProjectOp::ImportProjectFile {
                path: outside.clone(),
            }),
            roots.clone(),
        );
        assert!(matches!(refused, Err(OpError::InvalidArgument(_))));
        let import_outside = Op::Import(ImportOp::ImportJTrainGraph { path: outside });
        let refused = run(&state, agent, import_outside, roots);
        assert!(
            matches!(refused, Err(OpError::InvalidArgument(message)) if message.contains("outside"))
        );
    }

    #[test]
    fn an_agent_export_over_a_file_keeps_the_old_one_in_the_trash() {
        let (state, _events, temp) =
            state_with_library(Project::new_with_name("Vestlandet".to_string()));
        let open_id = state.read(|view| view.project.metadata.id.clone());
        let root = temp.dir.join("agent-files");
        std::fs::create_dir_all(&root).expect("root");
        let target = root.join("timetable.json");
        std::fs::write(&target, b"NIMBY timetable export").expect("existing file");
        let export = ProjectOp::ExportProjectFile {
            id: open_id,
            path: target.to_string_lossy().into_owned(),
        };
        let agent = Source::Agent("claude-code".to_string());
        run(&state, agent, project_op(export), FileAccess::Roots(vec![root.clone()]))
            .expect("export");
        let exported = std::fs::read(&target).expect("exported");
        assert_eq!(
            Project::from_bytes(&exported).expect("a project").metadata.name,
            "Vestlandet"
        );
        let trashed = temp.dir.join(crate::library::TRASHED_FILES_DIR);
        let kept: Vec<Vec<u8>> = std::fs::read_dir(&trashed)
            .expect("trashed files")
            .flatten()
            .map(|entry| std::fs::read(entry.path()).expect("kept file"))
            .collect();
        assert_eq!(kept, vec![b"NIMBY timetable export".to_vec()]);
        let names: Vec<_> = std::fs::read_dir(&root).expect("root").flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("timetable.json")], "no temporary file");
    }

    #[test]
    fn the_drag_start_sort_flip_is_not_undoable_and_a_reorder_is_one_step() {
        let mut project = Project::empty();
        project.lines = Line::create_from_ids(&["R10".to_string(), "R20".to_string()], 0);
        let (r10, r20) = (
            ObjectId::Line(project.lines[0].id),
            ObjectId::Line(project.lines[1].id),
        );
        let (state, events) = state_with_events(project);
        state
            .commit(
                &window(),
                "Start drag",
                &[Op::Settings(SettingsOp::StartManualSort)],
            )
            .expect("flip");
        let event = events.recv_timeout(EVENT_TIMEOUT).expect("event");
        assert_eq!(
            event.fields.keys().collect::<Vec<_>>(),
            vec!["lines", "settings"],
            "the hook numbered the lines"
        );
        state.read(|view| assert!(!view.undo.can_undo()));

        let reorder = Op::Folder(FolderOp::ReorderItem {
            item: r20,
            target: r10,
            placement: Placement::Before,
        });
        state
            .commit(&window(), "Move line", &[reorder])
            .expect("reorder");
        let order = |state: &ProjectState| {
            state.read(|view| {
                view.project
                    .lines
                    .iter()
                    .map(|line| line.sort_index)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(order(&state), vec![Some(0.0), Some(-1.0)]);
        state.undo(&window(), None).expect("undo");
        assert_eq!(order(&state), vec![Some(0.0), Some(1.0)]);
        state.read(|view| assert!(!view.undo.can_undo()));
    }

    /// The owner's NSB network as NIMBY Rails exports it.
    const NSB_EXPORT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../timetable.json");
    /// The most an NSB import commit may take in a debug build: imported,
    /// laid out by the import and given its Main Line, about 5 s on the
    /// owner's Mac.
    const NSB_IMPORT_BUDGET: Duration = Duration::from_secs(30);

    #[test]
    fn an_nsb_import_commit_sets_the_main_line_within_its_budget() {
        let (state, _events) = state_with_events(new_project("NSB"));
        let import = Op::Import(ImportOp::ImportNimby {
            path: NSB_EXPORT.to_string(),
            options: railgraph_core::ops::NimbyImportOptions::default(),
            sidecar_path: None,
        });
        let committing = Arc::clone(&state);
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let started = Instant::now();
            let result = tauri::async_runtime::block_on(committing.commit_ops(
                window(),
                "Import NSB".to_string(),
                vec![import],
                FileAccess::Owner,
                CommitGuard::default(),
            ));
            let _ = sender.send((result, started.elapsed()));
        });
        let (result, elapsed) = receiver
            .recv_timeout(NSB_IMPORT_BUDGET)
            .unwrap_or_else(|_| panic!("the import commit took over {NSB_IMPORT_BUDGET:?}"));
        eprintln!("NSB import commit: {elapsed:?}");
        assert_eq!(result.expect("NSB imports").rev, rev(1));
        state.read(|view| {
            let main_line = &view.project.views[0];
            assert_eq!(main_line.name, railgraph_core::models::MAIN_LINE_VIEW_NAME);
            assert!(main_line.station_range.is_some(), "the Main Line is set");
            assert!(main_line
                .calculate_path(&view.project.graph)
                .is_some_and(|path| path.len() > 2));
        });
    }

    const BERGENSBANEN_EXPORT: &str =
        include_str!("../../core/tests/fixtures/nimby_bergensbanen_export.json");

    /// Serves the Bergensbanen NIMBY export for every path.
    struct BergensbanenFile;

    impl FileSource for BergensbanenFile {
        fn read(&self, _path: &str) -> Result<Vec<u8>, OpError> {
            Ok(BERGENSBANEN_EXPORT.as_bytes().to_vec())
        }
    }

    /// The Bergensbanen NIMBY export imported: lines R40 (NIMBY id `0x10`)
    /// and FLM (`0x11`).
    pub(crate) fn bergensbanen() -> Project {
        let mut project = Project::empty();
        let generations = IdGenerations::default();
        let ctx = ApplyCtx {
            generations: &generations,
            files: Some(&BergensbanenFile),
        };
        let import = Op::Import(ImportOp::ImportNimby {
            path: "bergensbanen.json".to_string(),
            options: railgraph_core::ops::NimbyImportOptions::default(),
            sidecar_path: None,
        });
        ops::apply(&mut project, &import, &ctx).expect("import");
        project
    }

    fn nimby_line(state: &ProjectState, nimby_id: &str) -> uuid::Uuid {
        state.read(|view| {
            view.project
                .lines
                .iter()
                .find(|line| line.external_id.as_deref() == Some(nimby_id))
                .map(|line| line.id)
                .expect("imported line")
        })
    }

    fn fingerprint_at(
        state: &ProjectState,
        rev: u64,
        line: uuid::Uuid,
    ) -> Result<Option<Fingerprint>, String> {
        state.read(|view| {
            view.export_history
                .at(rev, view.rev)
                .map(|prints| prints.get(&line).copied())
        })
    }

    #[test]
    fn export_history_answers_earlier_revs_until_evicted_or_replaced() {
        let (state, _events) = state_with_events(bergensbanen());
        let r40 = nimby_line(&state, "0x10");
        let imported = fingerprint_at(&state, rev(0), r40)
            .expect("the first rev")
            .expect("R40 exports");

        let shift = Op::Line(LineOp::ShiftLine {
            line: ObjectId::Line(r40),
            direction: None,
            delta_s: 240,
        });
        let shifted = state
            .commit(&window(), "Shift R40", &[shift])
            .expect("shift")
            .rev;
        let after = fingerprint_at(&state, shifted, r40)
            .expect("now")
            .expect("R40 exports");
        assert_eq!(after.template, imported.template);
        assert_ne!(after.departures, imported.departures);
        assert_eq!(fingerprint_at(&state, shifted - 1, r40), Ok(Some(imported)));
        assert!(
            fingerprint_at(&state, shifted + 1, r40).is_err(),
            "a rev ahead of the project"
        );

        let margin = state
            .commit(&window(), "Margin", &[margin(30)])
            .expect("settings only")
            .rev;
        assert_eq!(
            fingerprint_at(&state, margin, r40),
            Ok(Some(after)),
            "the last line change before a rev counts"
        );

        for step in 0..EXPORT_HISTORY_DEPTH {
            let visible = Op::Line(LineOp::SetLineVisible {
                line: ObjectId::Line(r40),
                visible: step % 2 == 0,
            });
            state
                .commit(&window(), "Toggle", &[visible])
                .expect("toggle");
        }
        let evicted = fingerprint_at(&state, shifted, r40).expect_err("the shift has been evicted");
        assert!(
            evicted.contains("older than the oldest kept state"),
            "{evicted}"
        );

        let opened = state.replace(&window(), bergensbanen()).expect("replace");
        assert!(
            fingerprint_at(&state, opened - 1, r40).is_err(),
            "revs before the project was opened"
        );
        let reopened_r40 = nimby_line(&state, "0x10");
        assert!(fingerprint_at(&state, opened, reopened_r40)
            .expect("opened")
            .is_some());
    }

    #[test]
    fn export_history_refingerprints_changed_lines_until_the_graph_changes() {
        let project = bergensbanen();
        let r40 = project
            .lines
            .iter()
            .find(|line| line.external_id.as_deref() == Some("0x10"))
            .map(|line| line.id)
            .expect("R40");
        let real = nimby::fingerprints(&project)[&r40];
        let marked = Fingerprint {
            template: real.template.wrapping_add(1),
            departures: real.departures,
        };
        let mut history = ExportHistory::starting_at(rev(0), &project);
        let mut kept = nimby::fingerprints(&project);
        kept.insert(r40, marked);
        history.push(rev(0), kept);
        let newest = |history: &ExportHistory| history.entries.back().expect("entry").1[&r40];

        history.observe(rev(1), &project, FieldSet::LINES, Some(&project.lines));
        assert_eq!(newest(&history), marked, "an unchanged line keeps its fingerprint");
        history.observe(rev(2), &project, FieldSet::GRAPH, None);
        assert_eq!(history.entries.back().expect("entry").0, rev(1), "no line changed");
        history.observe(rev(3), &project, FieldSet::LINES, Some(&project.lines));
        assert_eq!(newest(&history), real, "after a graph change every line is recounted");
    }

    /// M1: an id an earlier op of the batch freed and another op refilled.
    #[test]
    fn a_batch_naming_a_slot_it_freed_and_refilled_fails_as_stale() {
        let (state, events) = state_with_events(positioned_corridor());
        let arna = node_id(&state, "Arna");
        let ops = [
            Op::Infra(InfraOp::DeleteStation { node: arna }),
            add_station("Dale", None),
            Op::Infra(InfraOp::EditStation {
                node: arna,
                field: railgraph_core::ops::StationField::Name("Renamed".to_string()),
            }),
        ];
        let error = state.commit(&window(), "Batch", &ops).expect_err("stale");
        assert!(matches!(error, OpError::StaleId(_)), "got {error:?}");
        state.read(|view| {
            assert!(
                view.project.graph.get_station_index("Arna").is_some(),
                "rolled back"
            );
            assert!(view.project.graph.get_station_index("Dale").is_none());
            assert_eq!(view.rev, rev(0));
        });
        assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
    }

    /// M2: loading the open project keeps a change whose save is pending.
    #[test]
    fn loading_the_open_project_keeps_its_pending_change() {
        let first = Project::new_with_name("Vestlandet".to_string());
        let id = first.metadata.id.clone();
        let (state, _events, temp) = state_with_library(first);
        state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        run(
            &state,
            window(),
            project_op(ProjectOp::Load { id: id.clone() }),
            FileAccess::Owner,
        )
        .expect("load");
        assert_eq!(
            margin_seconds(&state),
            45,
            "the open project reloads from memory"
        );
        let saved = temp.library.read(&id).expect("saved");
        assert_eq!(
            saved.settings.station_margin.num_seconds(),
            45,
            "the pending save was written first"
        );
        state.read(|view| assert!(!view.undo.can_undo()));
    }

    /// M7: revs and ids carry the session epoch.
    #[test]
    fn revs_and_ids_from_another_session_are_refused() {
        let (earlier, _earlier_events) = state_with_events(positioned_corridor());
        let earlier = {
            let old_arna = node_id(&earlier, "Arna");
            let old_rev = earlier.read(|view| view.rev);
            (old_arna, old_rev)
        };
        let later = ProjectState::in_session(positioned_corridor(), |_| {}, None, LATER_EPOCH);
        let (old_arna, old_rev) = earlier;
        let new_rev = later.read(|view| view.rev);
        assert_eq!(new_rev, ops::first_rev(LATER_EPOCH));

        let rename = |node| {
            Op::Infra(InfraOp::EditStation {
                node,
                field: railgraph_core::ops::StationField::Name("Arna stasjon".to_string()),
            })
        };
        let error = later
            .commit(&window(), "Rename", &[rename(old_arna)])
            .expect_err("other session");
        assert!(matches!(error, OpError::OtherSession(_)), "got {error:?}");
        assert!(error.to_string().contains("another app session"), "{error}");
        later
            .commit(&window(), "Rename", &[rename(node_id(&later, "Arna"))])
            .expect("current id");

        let since = later.read(|view| view.export_history.at(old_rev, view.rev).map(|_| ()));
        assert!(since.is_err_and(|e| e.contains("another app session")));
        let guard = CommitGuard {
            expected_rev: Some(old_rev),
            cancel: None,
        };
        let error = later
            .commit_guarded(&window(), "Margin", &[margin(45)], &guard)
            .expect_err("stale rev");
        assert!(error.to_string().contains("another app session"), "{error}");
    }

    /// M12: a commit that expects a rev the project left changes nothing.
    #[test]
    fn a_commit_expecting_an_old_rev_changes_nothing() {
        let (state, _events) = state_with_events(Project::empty());
        let read_at = state.read(|view| view.rev);
        let guard = CommitGuard {
            expected_rev: Some(read_at),
            cancel: None,
        };
        state
            .commit_guarded(&window(), "Margin", &[margin(45)], &guard)
            .expect("at the expected rev");
        let error = state
            .commit_guarded(&window(), "Margin", &[margin(60)], &guard)
            .expect_err("stale");
        assert_eq!(
            error,
            OpError::StaleRev {
                expected: read_at,
                current: read_at + 1
            }
        );
        assert_eq!(margin_seconds(&state), 45);
    }

    /// A heavy commit that expects a rev the project already left applies
    /// nothing and never computes.
    #[test]
    fn a_heavy_commit_expecting_an_old_rev_never_applies() {
        let (state, _events) = state_with_events(Project::empty());
        let read_at = state.read(|view| view.rev);
        state
            .commit(&window(), "Margin", &[margin(45)])
            .expect("commit");
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let guard = CommitGuard {
            expected_rev: Some(read_at),
            cancel: None,
        };
        let result = state.commit_on_clone(
            &window(),
            "Import",
            &FileAccess::Owner,
            &guard,
            |project, _| {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                project.legend.show_line_blocks = true;
                Ok(OpOutcome::changed(FieldSet::LEGEND))
            },
        );
        assert_eq!(
            result,
            Err(OpError::StaleRev {
                expected: read_at,
                current: rev(1)
            })
        );
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 0);
        state.read(|view| {
            assert!(!view.project.legend.show_line_blocks);
            assert_eq!(view.rev, rev(1));
        });
    }

    /// A heavy commit that expects the rev it arrived at retries when
    /// another commit lands during its apply: its expected rev is checked
    /// on arrival only.
    #[test]
    fn a_heavy_commit_expecting_the_rev_it_arrived_at_retries_a_lost_race() {
        let (state, _events) = state_with_events(Project::empty());
        let read_at = state.read(|view| view.rev);
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let interfering = Arc::clone(&state);
        let guard = CommitGuard {
            expected_rev: Some(read_at),
            cancel: None,
        };
        let result = state.commit_on_clone(
            &window(),
            "Import",
            &FileAccess::Owner,
            &guard,
            |project, _| {
                if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    interfering
                        .commit(&window(), "Meanwhile", &[margin(60)])
                        .expect("commit");
                }
                project.legend.show_line_blocks = true;
                Ok(OpOutcome::changed(FieldSet::LEGEND))
            },
        );
        assert_eq!(result.map(|done| done.rev), Ok(rev(2)));
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        state.read(|view| {
            assert!(view.project.legend.show_line_blocks, "the heavy change applies");
            assert_eq!(view.project.settings.station_margin.num_seconds(), 60);
        });
    }

    /// M10: a heavy commit whose project was replaced while it ran fails
    /// without a retry and leaves the new project alone.
    #[test]
    fn a_heavy_commit_fails_when_another_project_opens_meanwhile() {
        let (state, _events) = state_with_events(Project::empty());
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let replacing = Arc::clone(&state);
        let result = state.commit_on_clone(
            &window(),
            "Import",
            &FileAccess::Owner,
            &CommitGuard::default(),
            |project, _| {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                replacing
                    .replace(&window(), Project::new_with_name("Bybanen".to_string()))
                    .expect("replace");
                project.settings.station_margin = chrono::Duration::seconds(77);
                Ok(OpOutcome::changed(FieldSet::SETTINGS))
            },
        );
        assert!(matches!(result, Err(OpError::Aborted(_))), "got {result:?}");
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "no retry on the new project"
        );
        assert_eq!(open_name(&state), "Bybanen");
        assert_eq!(margin_seconds(&state), 30);
    }

    /// M11: a heavy commit whose request was cancelled applies nothing.
    #[test]
    fn a_cancelled_heavy_commit_applies_nothing() {
        let (state, _events) = state_with_events(Project::empty());
        let cancel = CancellationToken::new();
        let guard = CommitGuard {
            expected_rev: None,
            cancel: Some(cancel.clone()),
        };
        let result = state.commit_on_clone(
            &window(),
            "Import",
            &FileAccess::Owner,
            &guard,
            |project, _| {
                cancel.cancel();
                project.settings.station_margin = chrono::Duration::seconds(77);
                Ok(OpOutcome::changed(FieldSet::SETTINGS))
            },
        );
        assert!(matches!(result, Err(OpError::Aborted(_))), "got {result:?}");
        assert_eq!(margin_seconds(&state), 30);
        state.read(|view| assert_eq!(view.rev, rev(0)));
        let ops = vec![Op::Layout(railgraph_core::ops::LayoutOp::AutoLayout {
            scope: railgraph_core::ops::LayoutScope::All,
            geographic: None,
        })];
        let cancelled = tauri::async_runtime::block_on(Arc::clone(&state).commit_ops(
            window(),
            "Layout".to_string(),
            ops,
            FileAccess::Owner,
            guard,
        ));
        assert!(
            matches!(cancelled, Err(OpError::Aborted(_))),
            "got {cancelled:?}"
        );
    }

    /// M11: one solve at a time.
    #[test]
    fn only_one_solve_holds_the_slot() {
        let (state, _events) = state_with_events(Project::empty());
        let slot = state.try_begin_solve().expect("free");
        assert!(state.try_begin_solve().is_none(), "a second solve is busy");
        drop(slot);
        assert!(
            state.try_begin_solve().is_some(),
            "free again once the first ends"
        );
    }

    /// L4: a pending save is written on demand, through a temporary file.
    #[test]
    fn flushing_writes_the_pending_save_and_leaves_no_temporary_file() {
        let project = Project::new_with_name("Vestlandet".to_string());
        let id = project.metadata.id.clone();
        let (state, _events, temp) = state_with_library(project);
        state
            .commit(&window(), "Set margin", &[margin(45)])
            .expect("commit");
        state.flush_saves();
        let saved = temp.library.read(&id).expect("saved");
        assert_eq!(saved.settings.station_margin.num_seconds(), 45);
        let leftovers: Vec<_> = std::fs::read_dir(temp.library.projects_dir())
            .expect("projects dir")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn a_burst_of_commits_is_saved_once_it_ends_with_its_last_state() {
        const BURST: i64 = 10;
        const GAP: Duration = Duration::from_millis(20);
        const SAVE_WAIT: Duration = Duration::from_secs(5);
        let project = Project::new_with_name("Vestlandet".to_string());
        let id = project.metadata.id.clone();
        let (state, _events, temp) = state_with_library(project);
        let saved_margin = || {
            temp.library
                .read(&id)
                .expect("saved")
                .settings
                .station_margin
                .num_seconds()
        };
        let first = saved_margin();
        for step in 1..=BURST {
            state
                .commit(&window(), "Set margin", &[margin(first + step)])
                .expect("commit");
            std::thread::sleep(GAP);
        }
        assert_eq!(saved_margin(), first, "nothing is written while commits keep coming");
        let started = Instant::now();
        while saved_margin() != first + BURST {
            assert!(started.elapsed() < SAVE_WAIT, "the last state was not saved");
            std::thread::sleep(GAP);
        }
    }
}

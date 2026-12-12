//! Typed operations on a project.
//!
//! Every data-changing user action maps to an [`Op`] (see
//! `docs/agent-api/actions.md`). The backend applies ops through one sequencer,
//! so the UI and the agent API share the same code path.

mod batch;
mod data;
mod folder;
mod generations;
mod hooks;
mod id;
mod import;
mod infra;
mod layout;
mod legend;
mod line;
mod project;
mod schedule;
mod settings;
mod view;

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use batch::apply_batch;
pub use data::{FieldSet, ProjectData, ProjectField};
pub use folder::{FolderOp, Placement};
pub use generations::{
    first_rev, same_session_revs, GenerationsDelta, IdGenerations, RemovedSlots,
    GENERATION_EPOCH_STRIDE, MAX_SESSION_EPOCH, REV_EPOCH_STRIDE,
};
pub use hooks::{run_commit_hooks, HookBaseline, HOOKS};
pub use id::{ObjectId, ObjectIdParseError};
pub use import::{ImportOp, NimbyImportOptions};
pub use infra::{BatchStation, DistanceChange, EdgeEnd, InfraOp, RoutingRuleSpec, StationField};
pub(crate) use infra::split_edge_with_node;
pub use layout::{LayoutOp, LayoutScope, NodePosition, LAYOUT_CANVAS_HEIGHT};
pub use legend::LegendOp;
pub use line::{LineField, LineOp, PlatformEnd, RouteDirection, RouteEnd};
pub use project::{imported, new_project, saved_as, with_default_view, ProjectOp};
pub use schedule::{day_names, parse_days, AutoScheduleField, ManualDepartureField, ScheduleOp};
pub use settings::{SettingsOp, MAX_NODE_DISTANCE_GRID_SQUARES, MIN_NODE_DISTANCE_GRID_SQUARES};
pub use view::ViewOp;

use crate::models::Project;

const AGENT_SOURCE_PREFIX: &str = "agent:";
const BACKEND_SOURCE: &str = "backend";

/// One operation, tagged by group and then by op name, for example
/// `{"group": "settings", "op": "SetStationMargin", "seconds": 30}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "group", rename_all = "snake_case")]
pub enum Op {
    Infra(InfraOp),
    Layout(LayoutOp),
    Line(LineOp),
    Schedule(ScheduleOp),
    Folder(FolderOp),
    View(ViewOp),
    Settings(SettingsOp),
    Legend(LegendOp),
    Project(ProjectOp),
    Import(ImportOp),
}

impl Op {
    /// The group enum name, for example `SettingsOp`.
    #[must_use]
    pub fn group_name(&self) -> &'static str {
        match self {
            Self::Infra(_) => "InfraOp",
            Self::Layout(_) => "LayoutOp",
            Self::Line(_) => "LineOp",
            Self::Schedule(_) => "ScheduleOp",
            Self::Folder(_) => "FolderOp",
            Self::View(_) => "ViewOp",
            Self::Settings(_) => "SettingsOp",
            Self::Legend(_) => "LegendOp",
            Self::Project(_) => "ProjectOp",
            Self::Import(_) => "ImportOp",
        }
    }

    /// The variant name within the group, as in the `op` tag.
    #[must_use]
    pub fn variant_name(&self) -> &'static str {
        match self {
            Self::Infra(op) => op.name(),
            Self::Layout(op) => op.name(),
            Self::Line(op) => op.name(),
            Self::Schedule(op) => op.name(),
            Self::Folder(op) => op.name(),
            Self::View(op) => op.name(),
            Self::Settings(op) => op.name(),
            Self::Legend(op) => op.name(),
            Self::Project(op) => op.name(),
            Self::Import(op) => op.name(),
        }
    }

    /// The op path as written in `docs/agent-api/actions.md`, for example
    /// `SettingsOp::SetStationMargin`.
    #[must_use]
    pub fn path(&self) -> String {
        format!("{}::{}", self.group_name(), self.variant_name())
    }

    /// The fields a commit of this op can change, the commit hooks'
    /// changes included: views follow ops that add or remove nodes and
    /// edges, and sort indices follow a switch to manual line order.
    #[must_use]
    pub fn fields(&self) -> FieldSet {
        match self {
            Self::Infra(_) => FieldSet::GRAPH | FieldSet::LINES | FieldSet::VIEWS,
            Self::Layout(LayoutOp::SetAutoLayoutEnabled { .. }) => FieldSet::SETTINGS,
            Self::Layout(_) => FieldSet::GRAPH,
            Self::Line(_) | Self::Schedule(_) => FieldSet::LINES,
            Self::Folder(_)
            | Self::Settings(SettingsOp::SetLineSortMode { .. } | SettingsOp::StartManualSort) => {
                FieldSet::FOLDERS | FieldSet::LINES | FieldSet::SETTINGS
            }
            Self::View(_) => FieldSet::VIEWS,
            Self::Settings(_) => FieldSet::SETTINGS,
            Self::Legend(_) => FieldSet::LEGEND,
            Self::Project(_) | Self::Import(_) => FieldSet::all(),
        }
    }
}

/// The fields a commit of `ops` can change (see [`Op::fields`]): what the
/// commit copies before it applies them.
#[must_use]
pub fn fields_of(ops: &[Op]) -> FieldSet {
    ops.iter().map(Op::fields).collect()
}

/// Every op group by enum name, with its variant names, in the order of
/// [`Op`]'s variants.
pub const GROUPS: &[(&str, &[&str])] = &[
    ("InfraOp", InfraOp::VARIANTS),
    ("LayoutOp", LayoutOp::VARIANTS),
    ("LineOp", LineOp::VARIANTS),
    ("ScheduleOp", ScheduleOp::VARIANTS),
    ("FolderOp", FolderOp::VARIANTS),
    ("ViewOp", ViewOp::VARIANTS),
    ("SettingsOp", SettingsOp::VARIANTS),
    ("LegendOp", LegendOp::VARIANTS),
    ("ProjectOp", ProjectOp::VARIANTS),
    ("ImportOp", ImportOp::VARIANTS),
];

/// Whether `path` (`<Group>Op::<Variant>`) names an op.
#[must_use]
pub fn is_op_path(path: &str) -> bool {
    let Some((group, variant)) = path.split_once("::") else {
        return false;
    };
    GROUPS
        .iter()
        .any(|(name, variants)| *name == group && variants.contains(&variant))
}

/// Who asked for a change.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Source {
    /// A window, by its Tauri label.
    Window(String),
    /// An agent connected to the agent API, by client name.
    Agent(String),
    /// The backend itself.
    Backend,
}

impl Source {
    /// Parse a source label: `agent:<name>`, `backend`, or a window label.
    #[must_use]
    pub fn parse(label: &str) -> Self {
        if let Some(name) = label.strip_prefix(AGENT_SOURCE_PREFIX) {
            return Self::Agent(name.to_string());
        }
        if label == BACKEND_SOURCE {
            return Self::Backend;
        }
        Self::Window(label.to_string())
    }

    #[must_use]
    pub fn is_agent(&self) -> bool {
        matches!(self, Self::Agent(_))
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Window(label) => f.write_str(label),
            Self::Agent(name) => write!(f, "{AGENT_SOURCE_PREFIX}{name}"),
            Self::Backend => f.write_str(BACKEND_SOURCE),
        }
    }
}

impl Serialize for Source {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::parse(&String::deserialize(deserializer)?))
    }
}

/// What an applied op changed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OpOutcome {
    pub changed: FieldSet,
    pub touched: Vec<ObjectId>,
    pub created: Vec<ObjectId>,
    pub undoable: bool,
    /// Entries from the same source with the same key, close together in
    /// time, join one undo entry.
    pub coalesce_key: Option<String>,
    /// Stations renamed by the op, with their new names. A rename keeps the
    /// station's id.
    pub renamed: Vec<(petgraph::stable_graph::NodeIndex, String)>,
    /// The op laid the graph out itself, so the topology hook leaves the
    /// positions alone.
    pub laid_out: bool,
    /// What the op could not apply as asked, for the caller to read.
    pub warnings: Vec<String>,
    /// Graph slots the op removed, refilled or not.
    pub removed: RemovedSlots,
}

impl OpOutcome {
    /// An undoable change to `changed` with nothing touched or created.
    #[must_use]
    pub fn changed(changed: FieldSet) -> Self {
        Self {
            changed,
            undoable: true,
            ..Self::default()
        }
    }

    /// Fold a later op's outcome into this one, for a batch.
    pub fn merge(&mut self, other: Self) {
        self.changed |= other.changed;
        self.touched.extend(other.touched);
        self.created.extend(other.created);
        self.undoable |= other.undoable;
        if self.coalesce_key != other.coalesce_key {
            self.coalesce_key = None;
        }
        self.renamed.extend(other.renamed);
        self.laid_out |= other.laid_out;
        self.warnings.extend(other.warnings);
        self.removed.extend(other.removed);
    }
}

/// Why an op failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpError {
    /// The id names an older generation of a graph index.
    StaleId(String),
    NotFound(String),
    InvalidArgument(String),
    /// The backend could not finish the commit.
    Internal(String),
    /// The caller expected the project at another rev: it changed since the
    /// caller read it, or the rev comes from another app session.
    StaleRev {
        expected: u64,
        current: u64,
    },
    /// The id was read in another app session.
    OtherSession(String),
    /// Nothing was applied, for the reason given (for example the request
    /// was cancelled, or another project was opened while the op ran).
    Aborted(String),
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleId(id) => {
                write!(f, "{id} is stale: the object changed, read the current id")
            }
            Self::NotFound(id) => write!(f, "{id} not found"),
            Self::InvalidArgument(message) => write!(f, "invalid argument: {message}"),
            Self::Internal(message) => write!(f, "internal error: {message}"),
            Self::StaleRev { expected, current } if !same_session_revs(*expected, *current) => write!(
                f,
                "rev {expected} is from another app session (the project is at rev {current}): read the project again"
            ),
            Self::StaleRev { expected, current } => write!(
                f,
                "the project is at rev {current}, not the expected rev {expected}: it changed since it was read; read it again and retry"
            ),
            Self::OtherSession(id) => write!(
                f,
                "{id} is from another app session (the app restarted since it was read): read the current ids"
            ),
            Self::Aborted(reason) => write!(f, "nothing was applied: {reason}"),
        }
    }
}

impl std::error::Error for OpError {}

/// Reads the files that import ops name. The backend checks each path
/// against what the op's source may read.
pub trait FileSource {
    /// The file's bytes.
    ///
    /// # Errors
    /// When the path is refused or the file cannot be read.
    fn read(&self, path: &str) -> Result<Vec<u8>, OpError>;
}

/// Read-only context for ops: it resolves node and edge ids against the
/// current generations, and reads import files when the commit allows it.
pub struct ApplyCtx<'a> {
    pub generations: &'a IdGenerations,
    /// `None` where no file may be read; import ops then fail.
    pub files: Option<&'a dyn FileSource>,
}

impl ApplyCtx<'_> {
    /// # Errors
    /// See [`IdGenerations::resolve_node`].
    pub fn resolve_node(
        &self,
        project: &Project,
        id: &ObjectId,
    ) -> Result<petgraph::stable_graph::NodeIndex, OpError> {
        self.generations.resolve_node(&project.graph, id)
    }

    /// # Errors
    /// See [`IdGenerations::resolve_edge`].
    pub fn resolve_edge(
        &self,
        project: &Project,
        id: &ObjectId,
    ) -> Result<petgraph::stable_graph::EdgeIndex, OpError> {
        self.generations.resolve_edge(&project.graph, id)
    }
}

/// Apply one op to `project`, resolving graph ids through `ctx`.
///
/// # Errors
/// Returns the op's error. `project` may be partly changed on error; the
/// sequencer restores its before-copy.
pub fn apply(project: &mut Project, op: &Op, ctx: &ApplyCtx) -> Result<OpOutcome, OpError> {
    let outcome = apply_op(project, op, ctx)?;
    debug_assert!(
        op.fields().contains(outcome.changed),
        "{} changed {:?}, outside its fields",
        op.path(),
        outcome.changed
    );
    Ok(outcome)
}

fn apply_op(project: &mut Project, op: &Op, ctx: &ApplyCtx) -> Result<OpOutcome, OpError> {
    match op {
        Op::Settings(op) => settings::apply(project, op),
        Op::Legend(op) => Ok(legend::apply(project, op)),
        Op::Line(op) => line::apply(project, op, ctx),
        Op::Schedule(op) => schedule::apply(project, op, ctx),
        Op::Infra(op) => infra::apply(project, op, ctx),
        Op::Layout(op) => layout::apply(project, op, ctx),
        Op::Folder(op) => folder::apply(project, op),
        Op::View(op) => view::apply(project, op, ctx),
        Op::Import(op) => import::apply(project, op, ctx),
        Op::Project(_) => Err(OpError::InvalidArgument(format!(
            "{} works on project files: send it on its own",
            op.path()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_copies_the_fields_its_ops_and_hooks_can_change() {
        let drag = Op::Layout(LayoutOp::SetPositions { positions: Vec::new() });
        assert_eq!(fields_of(&[drag]), FieldSet::GRAPH);
        let delete = Op::Infra(InfraOp::DeleteTrack { edge: ObjectId::Edge(0, 0) });
        assert_eq!(fields_of(&[delete]), FieldSet::GRAPH | FieldSet::LINES | FieldSet::VIEWS);
        let legend = Op::Legend(LegendOp::SetShowConflicts { show: true });
        assert_eq!(fields_of(std::slice::from_ref(&legend)), FieldSet::LEGEND);
        let sort = Op::Settings(SettingsOp::StartManualSort);
        assert_eq!(
            fields_of(&[legend, sort]),
            FieldSet::LEGEND | FieldSet::SETTINGS | FieldSet::LINES | FieldSet::FOLDERS
        );
        assert_eq!(fields_of(&[]), FieldSet::empty());
    }

    #[test]
    fn op_serializes_with_group_and_op_tags() {
        let op = Op::Settings(SettingsOp::SetStationMargin { seconds: 45 });
        let json = serde_json::to_value(&op).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({"group": "settings", "op": "SetStationMargin", "seconds": 45})
        );
        let back: Op = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, op);
        assert_eq!(op.path(), "SettingsOp::SetStationMargin");
    }

    #[test]
    fn op_paths_are_checked_against_the_groups() {
        assert!(is_op_path("LineOp::ShiftLine"));
        assert!(is_op_path("SettingsOp::StartManualSort"));
        assert!(!is_op_path("LineOp::Teleport"));
        assert!(!is_op_path("TrainOp::ShiftLine"));
        assert!(!is_op_path("ShiftLine"));
        let groups: Vec<&str> = GROUPS.iter().map(|(name, _)| *name).collect();
        let op = Op::Legend(LegendOp::SetShowConflicts { show: true });
        assert!(groups.contains(&op.group_name()));
        assert_eq!(GROUPS.len(), 10);
    }

    #[test]
    fn project_ops_do_not_apply_to_a_project() {
        let mut project = Project::empty();
        let op = Op::Project(ProjectOp::Load {
            id: uuid::Uuid::nil().to_string(),
        });
        let generations = IdGenerations::default();
        let result = apply(
            &mut project,
            &op,
            &ApplyCtx {
                generations: &generations,
                files: None,
            },
        );
        assert!(matches!(result, Err(OpError::InvalidArgument(message)) if message.contains("ProjectOp::Load")));
    }

    #[test]
    fn source_round_trips_through_labels() {
        assert_eq!(
            Source::parse("agent:claude"),
            Source::Agent("claude".to_string())
        );
        assert_eq!(Source::parse("backend"), Source::Backend);
        assert_eq!(
            Source::parse("main-1"),
            Source::Window("main-1".to_string())
        );
        assert_eq!(
            Source::Agent("claude".to_string()).to_string(),
            "agent:claude"
        );
        assert!(Source::parse("agent:x").is_agent());
    }

    #[test]
    fn merge_keeps_key_only_when_equal() {
        let mut first = OpOutcome {
            coalesce_key: Some("k".into()),
            ..OpOutcome::changed(FieldSet::LINES)
        };
        first.merge(OpOutcome {
            coalesce_key: Some("k".into()),
            ..OpOutcome::changed(FieldSet::GRAPH)
        });
        assert_eq!(first.coalesce_key.as_deref(), Some("k"));
        assert_eq!(first.changed, FieldSet::LINES | FieldSet::GRAPH);
        first.merge(OpOutcome::changed(FieldSet::LEGEND));
        assert_eq!(first.coalesce_key, None);
    }
}

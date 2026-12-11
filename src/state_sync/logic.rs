//! Pure rules for applying `project-changed` events, testable natively.

use std::collections::BTreeMap;

use base64::Engine;
use serde::Deserialize;

use crate::models::{GraphView, Legend, Line, LineFolder, Project, ProjectSettings, RailwayGraph};
use railgraph_core::ops::{GenerationsDelta, IdGenerations, ProjectField};

/// Field name carrying the whole project in `replace` events.
const REPLACE_FIELD: &str = "project";

/// How a change came about (see the backend's `project_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeKind {
    Op,
    FieldWrite,
    Replace,
}

/// The `project-changed` payload.
#[derive(Debug, Clone, Deserialize)]
pub struct ProjectChangedEvent {
    pub rev: u64,
    pub kind: ChangeKind,
    pub source: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    #[serde(default)]
    pub generations_delta: GenerationsDelta,
    #[serde(default)]
    pub touched: Vec<String>,
}

impl ProjectChangedEvent {
    /// True when the change can alter conflicts: graph, lines or settings, or
    /// a whole-project replace.
    #[must_use]
    pub fn touches_conflict_inputs(&self) -> bool {
        self.kind == ChangeKind::Replace
            || [
                ProjectField::Graph,
                ProjectField::Lines,
                ProjectField::Settings,
            ]
            .iter()
            .any(|field| self.fields.contains_key(field.name()))
    }
}

/// What a window does with one event.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Apply the event's fields.
    Apply(ProjectChangedEvent),
    /// The window's own legacy write: its signals already hold the value, so
    /// only the rev advances.
    Advance(ProjectChangedEvent),
    /// An event was missed: reload the whole project, then call
    /// [`RevTracker::on_loaded`].
    Resync,
}

impl PartialEq for ProjectChangedEvent {
    fn eq(&self, other: &Self) -> bool {
        self.rev == other.rev && self.kind == other.kind && self.source == other.source
    }
}

/// Orders events by rev for one window. Events that arrive before the window
/// has loaded the project are queued until [`Self::on_loaded`].
#[derive(Debug)]
pub struct RevTracker {
    window_label: String,
    last_rev: Option<u64>,
    queued: Vec<ProjectChangedEvent>,
}

impl RevTracker {
    #[must_use]
    pub fn new(window_label: String) -> Self {
        Self {
            window_label,
            last_rev: None,
            queued: Vec::new(),
        }
    }

    /// The last rev this window has applied, once loaded.
    #[must_use]
    pub fn last_rev(&self) -> Option<u64> {
        self.last_rev
    }

    /// Accept an event from the backend.
    pub fn on_event(&mut self, event: ProjectChangedEvent) -> Vec<Step> {
        if self.last_rev.is_none() {
            self.queued.push(event);
            return Vec::new();
        }
        self.classify(event).into_iter().collect()
    }

    /// The window loaded the project at `rev`. Returns the queued events that
    /// are newer, in rev order.
    pub fn on_loaded(&mut self, rev: u64) -> Vec<Step> {
        self.last_rev = Some(rev);
        let mut queued = std::mem::take(&mut self.queued);
        queued.sort_by_key(|event| event.rev);
        let mut steps = Vec::new();
        for event in queued {
            if self.last_rev.is_none() {
                self.queued.push(event);
                continue;
            }
            steps.extend(self.classify(event));
        }
        steps
    }

    fn classify(&mut self, event: ProjectChangedEvent) -> Option<Step> {
        let last = self.last_rev?;
        if event.rev <= last {
            return None;
        }
        if event.rev > last + 1 {
            self.last_rev = None;
            self.queued.push(event);
            return Some(Step::Resync);
        }
        self.last_rev = Some(event.rev);
        let own_field_write =
            event.kind == ChangeKind::FieldWrite && event.source == self.window_label;
        Some(if own_field_write {
            Step::Advance(event)
        } else {
            Step::Apply(event)
        })
    }
}

/// A decoded field of an event.
#[derive(Debug)]
pub enum FieldUpdate {
    Graph(RailwayGraph),
    Lines(Vec<Line>),
    Views(Vec<GraphView>),
    Folders(Vec<LineFolder>),
    Settings(ProjectSettings),
    Legend(Legend),
    Project(Box<Project>),
}

fn decode<T: serde::de::DeserializeOwned>(name: &str, bytes: &[u8]) -> Result<T, String> {
    rmp_serde::from_slice(bytes).map_err(|e| format!("decode {name}: {e}"))
}

/// Decode one base64 `MessagePack` field of an event.
///
/// # Errors
/// When the field is unknown or does not decode.
pub fn decode_field(name: &str, encoded: &str) -> Result<FieldUpdate, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| format!("base64 {name}: {e}"))?;
    if name == REPLACE_FIELD {
        return Project::from_bytes(&bytes).map(|p| FieldUpdate::Project(Box::new(p)));
    }
    let field = ProjectField::from_name(name).ok_or_else(|| format!("unknown field {name}"))?;
    Ok(match field {
        ProjectField::Graph => FieldUpdate::Graph(decode(name, &bytes)?),
        ProjectField::Lines => FieldUpdate::Lines(decode(name, &bytes)?),
        ProjectField::Views => FieldUpdate::Views(decode(name, &bytes)?),
        ProjectField::Folders => FieldUpdate::Folders(decode(name, &bytes)?),
        ProjectField::Settings => FieldUpdate::Settings(decode(name, &bytes)?),
        ProjectField::Legend => FieldUpdate::Legend(decode(name, &bytes)?),
    })
}

/// The decoded start-up payload of `load_project_state`.
pub struct ProjectState {
    pub rev: u64,
    pub generations: IdGenerations,
    pub project: Project,
}

/// Split the start-up payload of `load_project_state`: the rev as 8
/// little-endian bytes, the length of the id generations as 8 little-endian
/// bytes, the generations as `MessagePack`, then the versioned project bytes.
///
/// # Errors
/// When the payload is too short or a part does not decode.
pub fn decode_project_state(bytes: &[u8]) -> Result<ProjectState, String> {
    const TOO_SHORT: &str = "project state payload too short";
    let (rev, rest) = bytes.split_first_chunk::<8>().ok_or(TOO_SHORT)?;
    let (generations_len, rest) = rest.split_first_chunk::<8>().ok_or(TOO_SHORT)?;
    let generations_len =
        usize::try_from(u64::from_le_bytes(*generations_len)).map_err(|_| TOO_SHORT)?;
    if rest.len() < generations_len {
        return Err(TOO_SHORT.to_string());
    }
    let (generations, project) = rest.split_at(generations_len);
    Ok(ProjectState {
        rev: u64::from_le_bytes(*rev),
        generations: decode("generations", generations)?,
        project: Project::from_bytes(project)?,
    })
}

/// The views a window shows for `project`: its views, or a generated main
/// line view when it has none.
#[must_use]
pub fn views_or_default(project: &Project) -> Vec<GraphView> {
    if project.views.is_empty() {
        return vec![GraphView::default_main_line(&project.graph)];
    }
    project.views.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: &str = "main";

    fn event(rev: u64, kind: ChangeKind, source: &str) -> ProjectChangedEvent {
        ProjectChangedEvent {
            rev,
            kind,
            source: source.to_string(),
            label: String::new(),
            fields: BTreeMap::new(),
            generations_delta: GenerationsDelta::default(),
            touched: Vec::new(),
        }
    }

    fn loaded_at(rev: u64) -> RevTracker {
        let mut tracker = RevTracker::new(WINDOW.to_string());
        assert!(tracker.on_loaded(rev).is_empty());
        tracker
    }

    #[test]
    fn applies_events_in_order_and_ignores_stale_ones() {
        let mut tracker = loaded_at(4);
        assert_eq!(tracker.on_event(event(4, ChangeKind::Op, "other")), vec![]);
        assert_eq!(
            tracker.on_event(event(5, ChangeKind::Op, "other")),
            vec![Step::Apply(event(5, ChangeKind::Op, "other"))]
        );
        assert_eq!(tracker.on_event(event(5, ChangeKind::Op, "other")), vec![]);
        assert_eq!(tracker.last_rev(), Some(5));
    }

    #[test]
    fn own_field_writes_only_advance_but_own_ops_and_replaces_apply() {
        let mut tracker = loaded_at(0);
        assert_eq!(
            tracker.on_event(event(1, ChangeKind::FieldWrite, WINDOW)),
            vec![Step::Advance(event(1, ChangeKind::FieldWrite, WINDOW))]
        );
        assert_eq!(
            tracker.on_event(event(2, ChangeKind::FieldWrite, "main-2")),
            vec![Step::Apply(event(2, ChangeKind::FieldWrite, "main-2"))]
        );
        assert_eq!(
            tracker.on_event(event(3, ChangeKind::Op, WINDOW)),
            vec![Step::Apply(event(3, ChangeKind::Op, WINDOW))]
        );
        assert_eq!(
            tracker.on_event(event(4, ChangeKind::Replace, WINDOW)),
            vec![Step::Apply(event(4, ChangeKind::Replace, WINDOW))]
        );
    }

    #[test]
    fn events_before_load_wait_and_older_ones_are_dropped() {
        let mut tracker = RevTracker::new(WINDOW.to_string());
        assert!(tracker.on_event(event(7, ChangeKind::Op, "x")).is_empty());
        assert!(tracker.on_event(event(6, ChangeKind::Op, "x")).is_empty());
        assert!(tracker.on_event(event(5, ChangeKind::Op, "x")).is_empty());
        let steps = tracker.on_loaded(5);
        assert_eq!(
            steps,
            vec![
                Step::Apply(event(6, ChangeKind::Op, "x")),
                Step::Apply(event(7, ChangeKind::Op, "x")),
            ]
        );
        assert_eq!(tracker.last_rev(), Some(7));
    }

    #[test]
    fn a_gap_asks_for_a_resync_and_holds_later_events() {
        let mut tracker = loaded_at(1);
        assert_eq!(
            tracker.on_event(event(3, ChangeKind::Op, "x")),
            vec![Step::Resync]
        );
        assert!(tracker.on_event(event(4, ChangeKind::Op, "x")).is_empty());
        // The reload sees rev 3, so only rev 4 remains to apply.
        assert_eq!(
            tracker.on_loaded(3),
            vec![Step::Apply(event(4, ChangeKind::Op, "x"))]
        );
    }

    #[test]
    fn conflict_inputs_are_graph_lines_settings_or_replace() {
        let mut lines = event(1, ChangeKind::FieldWrite, WINDOW);
        lines.fields.insert("lines".to_string(), String::new());
        assert!(lines.touches_conflict_inputs());
        let mut legend = event(2, ChangeKind::Op, WINDOW);
        legend.fields.insert("legend".to_string(), String::new());
        assert!(!legend.touches_conflict_inputs());
        assert!(event(3, ChangeKind::Replace, WINDOW).touches_conflict_inputs());
    }

    #[test]
    fn decodes_fields_and_the_start_up_payload() {
        let settings = ProjectSettings {
            default_node_distance_grid_squares: 6.0,
            ..ProjectSettings::default()
        };
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(rmp_serde::to_vec(&settings).expect("encode"));
        match decode_field("settings", &encoded).expect("decode") {
            FieldUpdate::Settings(decoded) => {
                assert!((decoded.default_node_distance_grid_squares - 6.0).abs() < f64::EPSILON);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(decode_field("metadata", &encoded).is_err());

        let project = Project::empty();
        let mut generations = IdGenerations::default();
        generations.apply_delta(&GenerationsDelta {
            nodes: vec![(3, 2)],
            edges: vec![(1, 5)],
        });
        let generations_bytes = rmp_serde::to_vec(&generations).expect("generations");
        let mut payload = 42u64.to_le_bytes().to_vec();
        payload.extend((generations_bytes.len() as u64).to_le_bytes());
        payload.extend(&generations_bytes);
        payload.extend(project.serialize_to_bytes().expect("bytes"));
        let decoded = decode_project_state(&payload).expect("decode");
        assert_eq!(decoded.rev, 42);
        assert_eq!(decoded.generations, generations);
        assert_eq!(decoded.project.metadata.id, project.metadata.id);
        assert!(decode_project_state(&[1, 2]).is_err());
        assert!(decode_project_state(&payload[..20]).is_err());
    }

    #[test]
    fn a_project_without_views_gets_a_main_line_view() {
        let project = Project::empty();
        let views = views_or_default(&project);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].name, "Main Line");
    }

    #[test]
    fn parses_the_backend_payload() {
        let json = r#"{"rev":9,"kind":"field-write","source":"main","label":"Edit lines","fields":{"lines":"kA=="},"generations_delta":{"nodes":[],"edges":[]},"touched":[]}"#;
        let parsed: ProjectChangedEvent = serde_json::from_str(json).expect("parse");
        assert_eq!(parsed.rev, 9);
        assert_eq!(parsed.kind, ChangeKind::FieldWrite);
        match decode_field("lines", &parsed.fields["lines"]).expect("decode") {
            FieldUpdate::Lines(lines) => assert!(lines.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }
}

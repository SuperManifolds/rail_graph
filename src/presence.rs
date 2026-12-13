//! What a window shows of the agent's work: the objects it just touched.

use std::collections::HashSet;

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use railgraph_core::models::RailwayGraph;
use railgraph_core::ops::{IdGenerations, ObjectId, Source};
use railgraph_core::ui_actions::ActivityEntry;
use uuid::Uuid;

/// What the sidebar shows of the agent: its activity, oldest first, and
/// whether this window follows it.
#[derive(Clone, Copy)]
pub struct PresenceSignals {
    pub activity: leptos::ReadSignal<Vec<ActivityEntry>>,
    pub follow_agent: leptos::RwSignal<bool>,
}

/// The agent's name in an entry's source (`agent:<name>`).
#[must_use]
pub fn agent_name(entry: &ActivityEntry) -> String {
    match Source::parse(&entry.source) {
        Source::Agent(name) => name,
        other => other.to_string(),
    }
}

/// Objects the agent touched, resolved against this window's graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Highlights {
    pub nodes: HashSet<NodeIndex>,
    pub edges: HashSet<EdgeIndex>,
    pub lines: HashSet<Uuid>,
}

impl Highlights {
    /// The objects of `ids` that still exist; stale graph ids are skipped.
    #[must_use]
    pub fn resolve(ids: &[ObjectId], generations: &IdGenerations, graph: &RailwayGraph) -> Self {
        let mut highlights = Self::default();
        for id in ids {
            match id {
                ObjectId::Node(..) => {
                    if let Ok(node) = generations.resolve_node(graph, id) {
                        highlights.nodes.insert(node);
                    }
                }
                ObjectId::Edge(..) => {
                    if let Ok(edge) = generations.resolve_edge(graph, id) {
                        highlights.edges.insert(edge);
                    }
                }
                ObjectId::Line(line) => {
                    highlights.lines.insert(*line);
                }
                ObjectId::View(_)
                | ObjectId::Folder(_)
                | ObjectId::Project(_)
                | ObjectId::Departure(_) => {}
            }
        }
        highlights
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.edges.is_empty() && self.lines.is_empty()
    }
}

/// The graph ids among activity entry ids (unparsable ones skipped).
#[must_use]
pub fn parse_ids(ids: &[String]) -> Vec<ObjectId> {
    ids.iter().filter_map(|id| id.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use railgraph_core::models::{Stations, Track, TrackDirection, Tracks};

    #[test]
    fn resolve_keeps_live_objects_and_lines() {
        let mut graph = RailwayGraph::new();
        let bergen = graph.add_or_get_station("Bergen".to_string());
        let arna = graph.add_or_get_station("Arna".to_string());
        let track = vec![Track {
            direction: TrackDirection::Bidirectional,
        }];
        let edge = graph.add_track(bergen, arna, track, Some(8.0));
        let generations = IdGenerations::default();
        let line = Uuid::new_v4();
        let ids = parse_ids(&[
            generations.node_id(arna).to_string(),
            generations.edge_id(edge).to_string(),
            format!("line:{line}"),
            "node:999@0".to_string(),
            "garbage".to_string(),
        ]);
        let highlights = Highlights::resolve(&ids, &generations, &graph);
        assert_eq!(highlights.nodes, HashSet::from([arna]));
        assert_eq!(highlights.edges, HashSet::from([edge]));
        assert_eq!(highlights.lines, HashSet::from([line]));
        assert!(Highlights::default().is_empty());
        assert!(!highlights.is_empty());
    }

    #[test]
    fn agent_names_drop_the_source_prefix() {
        let entry = ActivityEntry {
            seq: 1,
            at_ms: 0,
            source: "agent:claude-code".to_string(),
            kind: railgraph_core::ui_actions::ActivityKind::Status,
            message: "Checking R10".to_string(),
            touched: Vec::new(),
            focus: None,
        };
        assert_eq!(agent_name(&entry), "claude-code");
    }
}

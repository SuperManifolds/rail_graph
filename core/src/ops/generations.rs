//! Generation counters for graph node and edge indices.
//!
//! `StableGraph` reuses freed index slots, and deserialization rebuilds its free
//! list in a different order, so an index alone can name a different object
//! after a delete and an add. Each index carries a generation that the backend
//! bumps whenever the object at that index may have changed identity. An id
//! naming an old generation is stale.

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use petgraph::visit::{EdgeIndexable, NodeIndexable};
use serde::{Deserialize, Serialize};

use super::{ObjectId, OpError};
use crate::models::RailwayGraph;

/// Generation counters, one per node index and one per edge index. Not
/// persisted: a fresh app session starts every index at 0.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdGenerations {
    nodes: Vec<u32>,
    edges: Vec<u32>,
}

/// The generations that changed in one commit, as `(index, generation)` pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationsDelta {
    pub nodes: Vec<(u32, u32)>,
    pub edges: Vec<(u32, u32)>,
}

impl GenerationsDelta {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.edges.is_empty()
    }
}

fn get(counters: &[u32], index: usize) -> u32 {
    counters.get(index).copied().unwrap_or(0)
}

fn bump(counters: &mut Vec<u32>, index: usize, changed: &mut Vec<(u32, u32)>) {
    if counters.len() <= index {
        counters.resize(index + 1, 0);
    }
    counters[index] += 1;
    changed.push((to_u32(index), counters[index]));
}

fn to_u32(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

fn has_node(graph: &RailwayGraph, index: usize) -> bool {
    graph.graph.contains_node(NodeIndex::new(index))
}

/// What a node is, as far as ids are concerned: absent, a junction, or a
/// station with its name. A station renamed through a whole-graph write counts
/// as a new object, which errs on the side of rejecting an id.
#[derive(PartialEq)]
enum NodeIdentity<'a> {
    Absent,
    Junction,
    Station(&'a str),
}

fn node_identity(graph: &RailwayGraph, index: usize) -> NodeIdentity<'_> {
    match graph.graph.node_weight(NodeIndex::new(index)) {
        None => NodeIdentity::Absent,
        Some(crate::models::Node::Junction(_)) => NodeIdentity::Junction,
        Some(crate::models::Node::Station(station)) => NodeIdentity::Station(&station.name),
    }
}

/// Whether a station kept its slot and only took a name an op gave it.
fn is_rename(
    old: &NodeIdentity<'_>,
    new: &NodeIdentity<'_>,
    index: usize,
    renamed: &[(NodeIndex, String)],
) -> bool {
    let (NodeIdentity::Station(_), NodeIdentity::Station(name)) = (old, new) else {
        return false;
    };
    renamed
        .iter()
        .any(|(node, to)| node.index() == index && to == name)
}

fn edge_endpoints(graph: &RailwayGraph, index: usize) -> Option<(NodeIndex, NodeIndex)> {
    graph.graph.edge_endpoints(EdgeIndex::new(index))
}

fn node_bound(a: &RailwayGraph, b: &RailwayGraph) -> usize {
    a.graph.node_bound().max(b.graph.node_bound())
}

fn edge_bound(a: &RailwayGraph, b: &RailwayGraph) -> usize {
    a.graph.edge_bound().max(b.graph.edge_bound())
}

impl IdGenerations {
    #[must_use]
    pub fn node_generation(&self, index: usize) -> u32 {
        get(&self.nodes, index)
    }

    #[must_use]
    pub fn edge_generation(&self, index: usize) -> u32 {
        get(&self.edges, index)
    }

    #[must_use]
    pub fn node_id(&self, index: NodeIndex) -> ObjectId {
        ObjectId::Node(to_u32(index.index()), self.node_generation(index.index()))
    }

    #[must_use]
    pub fn edge_id(&self, index: EdgeIndex) -> ObjectId {
        ObjectId::Edge(to_u32(index.index()), self.edge_generation(index.index()))
    }

    /// `id` with the current generation of its index; other ids unchanged.
    /// Use it for objects that exist after a commit, such as created ones.
    #[must_use]
    pub fn current(&self, id: ObjectId) -> ObjectId {
        match id {
            ObjectId::Node(index, _) => ObjectId::Node(index, self.node_generation(index as usize)),
            ObjectId::Edge(index, _) => ObjectId::Edge(index, self.edge_generation(index as usize)),
            other => other,
        }
    }

    /// Resolve a node id against `graph`.
    ///
    /// # Errors
    /// `StaleId` when the generation is old, `NotFound` when no node sits at
    /// the index, `InvalidArgument` when `id` is not a node id.
    pub fn resolve_node(&self, graph: &RailwayGraph, id: &ObjectId) -> Result<NodeIndex, OpError> {
        let ObjectId::Node(index, generation) = *id else {
            return Err(OpError::InvalidArgument(format!("{id} is not a node id")));
        };
        let index = index as usize;
        if self.node_generation(index) != generation {
            return Err(OpError::StaleId(id.to_string()));
        }
        if !has_node(graph, index) {
            return Err(OpError::NotFound(id.to_string()));
        }
        Ok(NodeIndex::new(index))
    }

    /// Resolve an edge id against `graph`.
    ///
    /// # Errors
    /// `StaleId` when the generation is old, `NotFound` when no edge sits at
    /// the index, `InvalidArgument` when `id` is not an edge id.
    pub fn resolve_edge(&self, graph: &RailwayGraph, id: &ObjectId) -> Result<EdgeIndex, OpError> {
        let ObjectId::Edge(index, generation) = *id else {
            return Err(OpError::InvalidArgument(format!("{id} is not an edge id")));
        };
        let index = index as usize;
        if self.edge_generation(index) != generation {
            return Err(OpError::StaleId(id.to_string()));
        }
        if edge_endpoints(graph, index).is_none() {
            return Err(OpError::NotFound(id.to_string()));
        }
        Ok(EdgeIndex::new(index))
    }

    /// Update the counters after a commit changed the graph from `before` to
    /// `after`. A node index is bumped when it was removed or added, or when
    /// it changed between station and junction or a station's name changed
    /// (a slot reused within one write), unless the commit's ops renamed that
    /// station to its new name (`renamed`). An edge index is bumped when it
    /// was removed or added, when its endpoints changed (a slot reused by a
    /// bypass edge), or when either endpoint was bumped.
    pub fn observe_commit(
        &mut self,
        before: &RailwayGraph,
        after: &RailwayGraph,
        renamed: &[(NodeIndex, String)],
    ) -> GenerationsDelta {
        let mut delta = GenerationsDelta::default();
        for index in 0..node_bound(before, after) {
            let old = node_identity(before, index);
            let new = node_identity(after, index);
            if old != new && !is_rename(&old, &new, index, renamed) {
                bump(&mut self.nodes, index, &mut delta.nodes);
            }
        }
        let bumped_nodes: std::collections::HashSet<usize> = delta
            .nodes
            .iter()
            .map(|&(index, _)| index as usize)
            .collect();
        for index in 0..edge_bound(before, after) {
            let old = edge_endpoints(before, index);
            let new = edge_endpoints(after, index);
            let endpoint_bumped = new.is_some_and(|(a, b)| {
                bumped_nodes.contains(&a.index()) || bumped_nodes.contains(&b.index())
            });
            if old != new || endpoint_bumped {
                bump(&mut self.edges, index, &mut delta.edges);
            }
        }
        delta
    }

    /// Update the counters after undo or redo replaced the graph `current` with
    /// `restored`, a graph captured earlier together with the counters
    /// `snapshot`. An index keeps its generation only when the object at it was
    /// never bumped in between, which proves it is the same object.
    pub fn observe_restore(
        &mut self,
        current: &RailwayGraph,
        restored: &RailwayGraph,
        snapshot: &Self,
    ) -> GenerationsDelta {
        let mut delta = GenerationsDelta::default();
        for index in 0..node_bound(current, restored) {
            let now = has_node(current, index);
            let then = has_node(restored, index);
            let same =
                now && then && snapshot.node_generation(index) == self.node_generation(index);
            if (now || then) && !same {
                bump(&mut self.nodes, index, &mut delta.nodes);
            }
        }
        for index in 0..edge_bound(current, restored) {
            let now = edge_endpoints(current, index);
            let then = edge_endpoints(restored, index);
            let same = now.is_some()
                && now == then
                && snapshot.edge_generation(index) == self.edge_generation(index);
            if (now.is_some() || then.is_some()) && !same {
                bump(&mut self.edges, index, &mut delta.edges);
            }
        }
        delta
    }

    /// Update the counters after the whole project was replaced. Every index
    /// present in either graph is bumped, so no id survives a project switch or
    /// reload.
    pub fn observe_replace(
        &mut self,
        before: &RailwayGraph,
        after: &RailwayGraph,
    ) -> GenerationsDelta {
        let mut delta = GenerationsDelta::default();
        for index in 0..node_bound(before, after) {
            if has_node(before, index) || has_node(after, index) {
                bump(&mut self.nodes, index, &mut delta.nodes);
            }
        }
        for index in 0..edge_bound(before, after) {
            if edge_endpoints(before, index).is_some() || edge_endpoints(after, index).is_some() {
                bump(&mut self.edges, index, &mut delta.edges);
            }
        }
        delta
    }

    /// Apply a delta received from the backend.
    pub fn apply_delta(&mut self, delta: &GenerationsDelta) {
        for &(index, generation) in &delta.nodes {
            set(&mut self.nodes, index as usize, generation);
        }
        for &(index, generation) in &delta.edges {
            set(&mut self.edges, index as usize, generation);
        }
    }
}

fn set(counters: &mut Vec<u32>, index: usize, generation: u32) {
    if counters.len() <= index {
        counters.resize(index + 1, 0);
    }
    counters[index] = generation;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Stations, Track, TrackDirection, Tracks};

    fn single_track() -> Vec<Track> {
        vec![Track {
            direction: TrackDirection::Bidirectional,
        }]
    }

    /// A - B - C in a line.
    fn three_stations() -> (RailwayGraph, [NodeIndex; 3]) {
        let mut graph = RailwayGraph::new();
        let a = graph.add_or_get_station("A".to_string());
        let b = graph.add_or_get_station("B".to_string());
        let c = graph.add_or_get_station("C".to_string());
        graph.add_track(a, b, single_track(), Some(1.0));
        graph.add_track(b, c, single_track(), Some(1.0));
        (graph, [a, b, c])
    }

    #[test]
    fn delete_with_bypass_then_add_in_freed_slot_rejects_stale_ids() {
        let (mut graph, [_, b, _]) = three_stations();
        let mut generations = IdGenerations::default();
        let old_b = generations.node_id(b);
        let old_edges: Vec<ObjectId> = graph
            .graph
            .edge_indices()
            .map(|e| generations.edge_id(e))
            .collect();

        let before = graph.clone();
        graph.delete_station(b);
        generations.observe_commit(&before, &graph, &[]);

        assert!(matches!(
            generations.resolve_node(&graph, &old_b),
            Err(OpError::StaleId(_))
        ));
        for edge in &old_edges {
            assert!(
                matches!(
                    generations.resolve_edge(&graph, edge),
                    Err(OpError::StaleId(_))
                ),
                "{edge} should be stale after the bypass reused or removed its slot"
            );
        }

        let before = graph.clone();
        let d = graph.add_or_get_station("D".to_string());
        assert_eq!(d, b, "the new station reuses the freed slot");
        generations.observe_commit(&before, &graph, &[]);
        assert!(matches!(
            generations.resolve_node(&graph, &old_b),
            Err(OpError::StaleId(_))
        ));
        let new_d = generations.node_id(d);
        assert_eq!(generations.resolve_node(&graph, &new_d), Ok(d));
    }

    #[test]
    fn restore_keeps_unchanged_ids_and_bumps_replaced_ones() {
        let (graph, [a, b, _]) = three_stations();
        let mut generations = IdGenerations::default();
        let snapshot_graph = graph.clone();
        let snapshot = generations.clone();
        let id_a = generations.node_id(a);
        let id_b = generations.node_id(b);

        // Delete B, then add D into its slot, as two commits.
        let mut current = graph;
        let before = current.clone();
        current.delete_station(b);
        generations.observe_commit(&before, &current, &[]);
        let before = current.clone();
        let d = current.add_or_get_station("D".to_string());
        assert_eq!(d, b);
        generations.observe_commit(&before, &current, &[]);
        let id_d = generations.node_id(d);

        // Undo both at once: B returns at the slot D held.
        generations.observe_restore(&current, &snapshot_graph, &snapshot);
        assert!(matches!(
            generations.resolve_node(&snapshot_graph, &id_d),
            Err(OpError::StaleId(_))
        ));
        assert_eq!(generations.resolve_node(&snapshot_graph, &id_a), Ok(a));
        // B was bumped in between, so its old id stays stale even though B is back.
        assert!(matches!(
            generations.resolve_node(&snapshot_graph, &id_b),
            Err(OpError::StaleId(_))
        ));
    }

    #[test]
    fn delete_and_add_in_one_write_bumps_the_reused_slot() {
        let (mut graph, [_, b, _]) = three_stations();
        let mut generations = IdGenerations::default();
        let id_b = generations.node_id(b);
        let before = graph.clone();
        graph.delete_station(b);
        let d = graph.add_or_get_station("D".to_string());
        assert_eq!(d, b);
        generations.observe_commit(&before, &graph, &[]);
        assert!(matches!(
            generations.resolve_node(&graph, &id_b),
            Err(OpError::StaleId(_))
        ));
    }

    #[test]
    fn position_changes_keep_ids() {
        let (mut graph, [a, ..]) = three_stations();
        let mut generations = IdGenerations::default();
        let id_a = generations.node_id(a);
        let before = graph.clone();
        graph.set_station_position(a, (10.0, 20.0));
        let delta = generations.observe_commit(&before, &graph, &[]);
        assert!(delta.is_empty());
        assert_eq!(generations.resolve_node(&graph, &id_a), Ok(a));
    }

    #[test]
    fn renames_by_ops_keep_ids_and_other_name_changes_do_not() {
        let (mut graph, [a, b, _]) = three_stations();
        let mut generations = IdGenerations::default();
        let id_a = generations.node_id(a);
        let id_b = generations.node_id(b);
        let rename = |graph: &mut RailwayGraph, node: NodeIndex, name: &str| {
            if let Some(station) = graph.graph[node].as_station_mut() {
                station.name = name.to_string();
            }
        };
        let before = graph.clone();
        rename(&mut graph, a, "A2");
        rename(&mut graph, b, "B2");
        generations.observe_commit(&before, &graph, &[(a, "A2".to_string())]);
        assert_eq!(generations.resolve_node(&graph, &id_a), Ok(a));
        assert!(matches!(
            generations.resolve_node(&graph, &id_b),
            Err(OpError::StaleId(_))
        ));
    }

    #[test]
    fn current_refreshes_graph_ids_only() {
        let (mut graph, [_, b, _]) = three_stations();
        let mut generations = IdGenerations::default();
        let before = graph.clone();
        graph.delete_station(b);
        let d = graph.add_or_get_station("D".to_string());
        generations.observe_commit(&before, &graph, &[]);
        let stale = ObjectId::Node(to_u32(d.index()), 0);
        assert_eq!(generations.current(stale), generations.node_id(d));
        let line = ObjectId::Line(uuid::Uuid::nil());
        assert_eq!(generations.current(line), line);
    }

    #[test]
    fn replace_bumps_every_index() {
        let (graph, [a, ..]) = three_stations();
        let mut generations = IdGenerations::default();
        let id_a = generations.node_id(a);
        let reloaded = graph.clone();
        generations.observe_replace(&graph, &reloaded);
        assert!(matches!(
            generations.resolve_node(&reloaded, &id_a),
            Err(OpError::StaleId(_))
        ));
        let fresh = generations.node_id(a);
        assert_eq!(generations.resolve_node(&reloaded, &fresh), Ok(a));
    }

    #[test]
    fn delta_applies_to_another_table() {
        let (mut graph, [_, b, _]) = three_stations();
        let mut backend = IdGenerations::default();
        let mut window = IdGenerations::default();
        let before = graph.clone();
        graph.delete_station(b);
        let delta = backend.observe_commit(&before, &graph, &[]);
        window.apply_delta(&delta);
        assert_eq!(window, backend);
    }

    #[test]
    fn resolve_rejects_wrong_kind_and_missing_objects() {
        let (graph, _) = three_stations();
        let generations = IdGenerations::default();
        assert!(matches!(
            generations.resolve_node(&graph, &ObjectId::Edge(0, 0)),
            Err(OpError::InvalidArgument(_))
        ));
        assert!(matches!(
            generations.resolve_node(&graph, &ObjectId::Node(99, 0)),
            Err(OpError::NotFound(_))
        ));
    }
}

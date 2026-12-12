//! Generation counters for graph node and edge indices.
//!
//! `StableGraph` reuses freed index slots, and deserialization rebuilds its free
//! list in a different order, so an index alone can name a different object
//! after a delete and an add. Each index carries a generation that the backend
//! bumps whenever the object at that index may have changed identity. An id
//! naming an old generation is stale.

use std::collections::HashSet;

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use petgraph::visit::{EdgeIndexable, NodeIndexable};
use serde::{Deserialize, Serialize};

use super::{ObjectId, OpError};
use crate::models::RailwayGraph;

/// Generations one app session may hand out per index; each session's
/// generations start at its epoch times this.
pub const GENERATION_EPOCH_STRIDE: u32 = 1_000_000;
/// Session epochs are below this, so every generation fits in a `u32`.
pub const MAX_SESSION_EPOCH: u32 = u32::MAX / GENERATION_EPOCH_STRIDE;
/// Revs one app session may reach; each session's revs start at its epoch
/// times this, so a rev kept from another session is recognised.
pub const REV_EPOCH_STRIDE: u64 = 1_000_000_000;

/// The first rev of the app session with `epoch`.
#[must_use]
pub fn first_rev(epoch: u32) -> u64 {
    u64::from(epoch) * REV_EPOCH_STRIDE
}

/// Whether two revs come from the same app session.
#[must_use]
pub fn same_session_revs(a: u64, b: u64) -> bool {
    a / REV_EPOCH_STRIDE == b / REV_EPOCH_STRIDE
}

/// Generation counters, one per node index and one per edge index. Not
/// persisted: a fresh app session starts every index at its epoch's first
/// generation, `epoch * GENERATION_EPOCH_STRIDE`, so an id kept from another
/// session is refused instead of naming whatever sits at its index now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdGenerations {
    nodes: Vec<u32>,
    edges: Vec<u32>,
    /// The app session's epoch, below `MAX_SESSION_EPOCH`.
    #[serde(default)]
    epoch: u32,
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

/// Node and edge slots that ops removed during one commit. Each gets a new
/// generation, even when an object of the same kind and name fills the slot
/// again before the commit ends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovedSlots {
    pub nodes: Vec<usize>,
    pub edges: Vec<usize>,
}

impl RemovedSlots {
    /// Add a later op's removals.
    pub fn extend(&mut self, other: Self) {
        self.nodes.extend(other.nodes);
        self.edges.extend(other.edges);
    }
}

fn get(counters: &[u32], index: usize, base: u32) -> u32 {
    counters.get(index).copied().unwrap_or(base)
}

fn bump(counters: &mut Vec<u32>, index: usize, base: u32, changed: &mut Vec<(u32, u32)>) {
    if counters.len() <= index {
        counters.resize(index + 1, base);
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
    /// Fresh counters for the app session with `epoch`, which must be below
    /// `MAX_SESSION_EPOCH` (larger values are clamped to fit).
    #[must_use]
    pub fn for_session(epoch: u32) -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            epoch: epoch.min(MAX_SESSION_EPOCH - 1),
        }
    }

    /// The app session's epoch.
    #[must_use]
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// The generation of an index nothing has bumped this session.
    fn base(&self) -> u32 {
        self.epoch * GENERATION_EPOCH_STRIDE
    }

    /// Whether `generation` was handed out by this session.
    fn in_session(&self, generation: u32) -> bool {
        generation / GENERATION_EPOCH_STRIDE == self.epoch
    }

    #[must_use]
    pub fn node_generation(&self, index: usize) -> u32 {
        get(&self.nodes, index, self.base())
    }

    #[must_use]
    pub fn edge_generation(&self, index: usize) -> u32 {
        get(&self.edges, index, self.base())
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
    /// `OtherSession` when the id comes from another app session, `StaleId`
    /// when the generation is old, `NotFound` when no node sits at the index,
    /// `InvalidArgument` when `id` is not a node id.
    pub fn resolve_node(&self, graph: &RailwayGraph, id: &ObjectId) -> Result<NodeIndex, OpError> {
        let ObjectId::Node(index, generation) = *id else {
            return Err(OpError::InvalidArgument(format!("{id} is not a node id")));
        };
        if !self.in_session(generation) {
            return Err(OpError::OtherSession(id.to_string()));
        }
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
    /// `OtherSession` when the id comes from another app session, `StaleId`
    /// when the generation is old, `NotFound` when no edge sits at the index,
    /// `InvalidArgument` when `id` is not an edge id.
    pub fn resolve_edge(&self, graph: &RailwayGraph, id: &ObjectId) -> Result<EdgeIndex, OpError> {
        let ObjectId::Edge(index, generation) = *id else {
            return Err(OpError::InvalidArgument(format!("{id} is not an edge id")));
        };
        if !self.in_session(generation) {
            return Err(OpError::OtherSession(id.to_string()));
        }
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
    /// bypass edge), or when either endpoint was bumped. Every slot in
    /// `removed` is bumped too, whatever fills it after the commit.
    pub fn observe_commit(
        &mut self,
        before: &RailwayGraph,
        after: &RailwayGraph,
        renamed: &[(NodeIndex, String)],
        removed: &RemovedSlots,
    ) -> GenerationsDelta {
        let base = self.base();
        let mut delta = GenerationsDelta::default();
        let removed_nodes: HashSet<usize> = removed.nodes.iter().copied().collect();
        let removed_edges: HashSet<usize> = removed.edges.iter().copied().collect();
        for index in 0..node_bound(before, after) {
            let old = node_identity(before, index);
            let new = node_identity(after, index);
            let replaced = old != new && !is_rename(&old, &new, index, renamed);
            if replaced || removed_nodes.contains(&index) {
                bump(&mut self.nodes, index, base, &mut delta.nodes);
            }
        }
        let bumped_nodes: HashSet<usize> = delta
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
            if old != new || endpoint_bumped || removed_edges.contains(&index) {
                bump(&mut self.edges, index, base, &mut delta.edges);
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
        let base = self.base();
        let mut delta = GenerationsDelta::default();
        for index in 0..node_bound(current, restored) {
            let now = has_node(current, index);
            let then = has_node(restored, index);
            let same =
                now && then && snapshot.node_generation(index) == self.node_generation(index);
            if (now || then) && !same {
                bump(&mut self.nodes, index, base, &mut delta.nodes);
            }
        }
        for index in 0..edge_bound(current, restored) {
            let now = edge_endpoints(current, index);
            let then = edge_endpoints(restored, index);
            let same = now.is_some()
                && now == then
                && snapshot.edge_generation(index) == self.edge_generation(index);
            if (now.is_some() || then.is_some()) && !same {
                bump(&mut self.edges, index, base, &mut delta.edges);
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
        let base = self.base();
        let mut delta = GenerationsDelta::default();
        for index in 0..node_bound(before, after) {
            if has_node(before, index) || has_node(after, index) {
                bump(&mut self.nodes, index, base, &mut delta.nodes);
            }
        }
        for index in 0..edge_bound(before, after) {
            if edge_endpoints(before, index).is_some() || edge_endpoints(after, index).is_some() {
                bump(&mut self.edges, index, base, &mut delta.edges);
            }
        }
        delta
    }

    /// Apply a delta received from the backend.
    pub fn apply_delta(&mut self, delta: &GenerationsDelta) {
        let base = self.base();
        for &(index, generation) in &delta.nodes {
            set(&mut self.nodes, index as usize, base, generation);
        }
        for &(index, generation) in &delta.edges {
            set(&mut self.edges, index as usize, base, generation);
        }
    }
}

fn set(counters: &mut Vec<u32>, index: usize, base: u32, generation: u32) {
    if counters.len() <= index {
        counters.resize(index + 1, base);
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
        generations.observe_commit(&before, &graph, &[], &RemovedSlots::default());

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
        generations.observe_commit(&before, &graph, &[], &RemovedSlots::default());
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
        generations.observe_commit(&before, &current, &[], &RemovedSlots::default());
        let before = current.clone();
        let d = current.add_or_get_station("D".to_string());
        assert_eq!(d, b);
        generations.observe_commit(&before, &current, &[], &RemovedSlots::default());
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
        generations.observe_commit(&before, &graph, &[], &RemovedSlots::default());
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
        let delta = generations.observe_commit(&before, &graph, &[], &RemovedSlots::default());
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
        generations.observe_commit(
            &before,
            &graph,
            &[(a, "A2".to_string())],
            &RemovedSlots::default(),
        );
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
        generations.observe_commit(&before, &graph, &[], &RemovedSlots::default());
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
        let delta = backend.observe_commit(&before, &graph, &[], &RemovedSlots::default());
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

    #[test]
    fn ids_from_another_session_are_refused_as_such() {
        let (graph, [a, b, _]) = three_stations();
        let earlier = IdGenerations::for_session(3);
        let now = IdGenerations::for_session(5);
        let old_a = earlier.node_id(a);
        let old_edge = earlier.edge_id(graph.graph.edge_indices().next().expect("edge"));
        assert_eq!(old_a, ObjectId::Node(0, 3 * GENERATION_EPOCH_STRIDE));
        assert!(matches!(
            now.resolve_node(&graph, &old_a),
            Err(OpError::OtherSession(_))
        ));
        assert!(matches!(
            now.resolve_edge(&graph, &old_edge),
            Err(OpError::OtherSession(_))
        ));
        assert_eq!(now.resolve_node(&graph, &now.node_id(b)), Ok(b));

        let mut bumped = now.clone();
        let mut after = graph.clone();
        after.delete_station(b);
        let delta = bumped.observe_commit(&graph, &after, &[], &RemovedSlots::default());
        assert!(delta
            .nodes
            .iter()
            .all(|&(_, generation)| generation / GENERATION_EPOCH_STRIDE == 5));
        let mut window = IdGenerations::for_session(5);
        window.apply_delta(&delta);
        assert_eq!(
            window, bumped,
            "a window replays the delta to the same table"
        );
        assert!(same_session_revs(first_rev(5) + 7, first_rev(5)));
        assert!(!same_session_revs(first_rev(3) + 7, first_rev(5) + 7));
    }
}

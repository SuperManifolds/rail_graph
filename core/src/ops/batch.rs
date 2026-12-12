//! Applying a batch of ops in order.
//!
//! Every op resolves its ids against the generations from before the batch,
//! since they only change when the batch commits. `StableGraph` reuses freed
//! slots at once, so without a check an op could name a node or edge that an
//! earlier op of the same batch removed and another op refilled. The batch
//! watches the slots its ops name and refuses an op that names one an earlier
//! op removed, filled or re-joined.

use std::collections::HashSet;

use petgraph::stable_graph::{EdgeIndex, NodeIndex};

use super::{apply, ApplyCtx, ObjectId, Op, OpError, OpOutcome};
use crate::models::{Node, Project, RailwayGraph};

/// A graph slot an op names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Slot {
    Node(u32),
    Edge(u32),
}

/// What sits in a slot, as far as its id is concerned. A rename keeps a
/// node's state, so a batch may rename a station and then edit it.
#[derive(Debug, PartialEq, Eq)]
enum SlotState {
    Absent,
    Station,
    Junction,
    Edge(NodeIndex, NodeIndex),
}

fn slot_state(graph: &RailwayGraph, slot: Slot) -> SlotState {
    match slot {
        Slot::Node(index) => match graph.graph.node_weight(NodeIndex::new(index as usize)) {
            None => SlotState::Absent,
            Some(Node::Station(_)) => SlotState::Station,
            Some(Node::Junction(_)) => SlotState::Junction,
        },
        Slot::Edge(index) => graph
            .graph
            .edge_endpoints(EdgeIndex::new(index as usize))
            .map_or(SlotState::Absent, |(a, b)| SlotState::Edge(a, b)),
    }
}

/// The slot `text` names, when it is a node or edge id.
fn graph_id(text: &str) -> Option<(Slot, ObjectId)> {
    match text.parse::<ObjectId>() {
        Ok(id @ ObjectId::Node(index, _)) => Some((Slot::Node(index), id)),
        Ok(id @ ObjectId::Edge(index, _)) => Some((Slot::Edge(index), id)),
        _ => None,
    }
}

/// Every node and edge id in `value`, at any depth (map keys included).
fn collect_graph_ids(value: &serde_json::Value, ids: &mut Vec<(Slot, ObjectId)>) {
    match value {
        serde_json::Value::String(text) => ids.extend(graph_id(text)),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_graph_ids(item, ids);
            }
        }
        serde_json::Value::Object(object) => {
            for (key, item) in object {
                ids.extend(graph_id(key));
                collect_graph_ids(item, ids);
            }
        }
        _ => {}
    }
}

/// The graph slots `op` names, with the ids naming them.
fn named_slots(op: &Op) -> Vec<(Slot, ObjectId)> {
    let mut ids = Vec::new();
    if let Ok(value) = serde_json::to_value(op) {
        collect_graph_ids(&value, &mut ids);
    }
    ids
}

/// Apply `ops` in order through `ctx` and fold their outcomes. An op naming
/// a node or edge that an earlier op of the batch removed, added or re-joined
/// fails with `StaleId`. Stops at the first error, leaving `project` partly
/// changed; callers restore or discard it.
///
/// Watching costs one look-up per slot the batch names, per op.
///
/// # Errors
/// The first op error.
pub fn apply_batch(
    project: &mut Project,
    ops: &[Op],
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    let named: Vec<Vec<(Slot, ObjectId)>> = if ops.len() > 1 {
        ops.iter().map(named_slots).collect()
    } else {
        vec![Vec::new(); ops.len()]
    };
    let mut watched: Vec<Slot> = Vec::new();
    for &(slot, _) in named.iter().skip(1).flatten() {
        if !watched.contains(&slot) {
            watched.push(slot);
        }
    }
    let mut retired: HashSet<Slot> = HashSet::new();
    let mut outcome = OpOutcome::default();
    for (op, names) in ops.iter().zip(&named) {
        if let Some((_, id)) = names.iter().find(|(slot, _)| retired.contains(slot)) {
            return Err(OpError::StaleId(format!(
                "{id} (an earlier op in this batch removed or replaced it)"
            )));
        }
        let before: Vec<SlotState> = watched
            .iter()
            .map(|&slot| slot_state(&project.graph, slot))
            .collect();
        outcome.merge(apply(project, op, ctx)?);
        for (&slot, then) in watched.iter().zip(before) {
            if slot_state(&project.graph, slot) != then {
                retired.insert(slot);
            }
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Stations, Track, TrackDirection, Tracks};
    use crate::ops::{DistanceChange, IdGenerations, InfraOp, StationField};

    fn single_track() -> Vec<Track> {
        vec![Track {
            direction: TrackDirection::Bidirectional,
        }]
    }

    /// Bergen and Arna joined by one track.
    fn two_stations() -> Project {
        let mut project = Project::empty();
        let bergen = project.graph.add_or_get_station("Bergen".to_string());
        let arna = project.graph.add_or_get_station("Arna".to_string());
        project
            .graph
            .add_track(bergen, arna, single_track(), Some(8.0));
        project
    }

    fn add_station(name: &str) -> Op {
        Op::Infra(InfraOp::AddStation {
            name: name.to_string(),
            passing_loop: false,
            platforms: Vec::new(),
            position: None,
            connect_to: None,
            split_edge: None,
        })
    }

    fn rename(node: ObjectId, name: &str) -> Op {
        Op::Infra(InfraOp::EditStation {
            node,
            field: StationField::Name(name.to_string()),
        })
    }

    #[test]
    fn an_id_freed_and_reused_earlier_in_the_batch_is_stale() {
        let mut project = two_stations();
        let generations = IdGenerations::default();
        let ctx = ApplyCtx {
            generations: &generations,
            files: None,
        };
        let arna_index = project.graph.get_station_index("Arna").expect("arna");
        let arna = generations.node_id(arna_index);
        let ops = [
            Op::Infra(InfraOp::DeleteStation { node: arna }),
            add_station("Voss"),
            rename(arna, "Renamed"),
        ];
        let error = apply_batch(&mut project, &ops, &ctx).expect_err("stale");
        assert!(
            matches!(&error, OpError::StaleId(id) if id.starts_with(&arna.to_string())),
            "{error}"
        );
        let voss = project.graph.get_station_index("Voss").expect("voss");
        assert_eq!(voss, arna_index, "Voss took Arna's slot");
        assert!(project.graph.get_station_index("Renamed").is_none());
    }

    #[test]
    fn a_station_renamed_earlier_in_the_batch_can_still_be_edited() {
        let mut project = two_stations();
        let generations = IdGenerations::default();
        let ctx = ApplyCtx {
            generations: &generations,
            files: None,
        };
        let arna = generations.node_id(project.graph.get_station_index("Arna").expect("arna"));
        let ops = [
            rename(arna, "Arna stasjon"),
            Op::Infra(InfraOp::EditStation {
                node: arna,
                field: StationField::PassingLoop(true),
            }),
        ];
        apply_batch(&mut project, &ops, &ctx).expect("both apply");
        let renamed = project
            .graph
            .get_station_index("Arna stasjon")
            .expect("renamed");
        assert!(project.graph.graph[renamed]
            .as_station()
            .is_some_and(|s| s.passing_loop));
    }

    #[test]
    fn an_edge_freed_and_refilled_earlier_in_the_batch_is_stale() {
        let mut project = two_stations();
        let generations = IdGenerations::default();
        let ctx = ApplyCtx {
            generations: &generations,
            files: None,
        };
        let bergen = project.graph.get_station_index("Bergen").expect("bergen");
        let arna = project.graph.get_station_index("Arna").expect("arna");
        let index = project.graph.graph.find_edge(bergen, arna).expect("edge");
        let edge = generations.edge_id(index);
        let ops = [
            Op::Infra(InfraOp::DeleteTrack { edge }),
            Op::Infra(InfraOp::AddTrack {
                a: generations.node_id(bergen),
                b: generations.node_id(arna),
                tracks: 1,
                distance: Some(8.0),
            }),
            Op::Infra(InfraOp::EditTrack {
                edge,
                tracks: None,
                distance: Some(DistanceChange::Km(9.5)),
            }),
        ];
        let error = apply_batch(&mut project, &ops, &ctx).expect_err("stale");
        assert!(
            matches!(&error, OpError::StaleId(id) if id.starts_with(&edge.to_string())),
            "{error}"
        );
        let refilled = project
            .graph
            .graph
            .find_edge(bergen, arna)
            .expect("new edge");
        assert_eq!(refilled, index, "the new edge took the old slot");
        assert_eq!(project.graph.graph[refilled].distance, Some(8.0));
    }
}

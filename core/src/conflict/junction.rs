//! Conflicting movements through flat junctions.

use super::{overlap_secs, ConflictContext, ConflictResults};
use crate::conflict::types::{Conflict, ConflictType, SerializableConflictContext};
use crate::constants::BASE_MIDNIGHT;
use crate::models::TrackHandedness;
use crate::train_journey::TrainJourney;
use chrono::NaiveDateTime;

/// An edge and a track on it.
type EdgeTrack = (usize, usize);

/// One train passing through a junction that is not grade-separated.
pub(super) struct JunctionPassage {
    /// Display index of the junction.
    pub station_idx: usize,
    pub time_in: NaiveDateTime,
    pub time_out: NaiveDateTime,
    pub from: EdgeTrack,
    pub to: EdgeTrack,
    pub timing_uncertain: bool,
}

/// A journey's passages through flat junctions, in travel order.
pub(super) fn extract_passages(journey: &TrainJourney, ctx: &ConflictContext) -> Vec<JunctionPassage> {
    if ctx.serializable_ctx.junctions.is_empty() {
        return Vec::new();
    }
    journey
        .station_times
        .iter()
        .enumerate()
        .filter(|(_, (node, _, _))| ctx.index.is_flat_junction(*node))
        .filter_map(|(i, &(node, time_in, time_out))| {
            let from = journey.segments.get(i.checked_sub(1)?)?;
            let to = journey.segments.get(i)?;
            Some(JunctionPassage {
                station_idx: ctx.index.display(node)?,
                time_in,
                time_out,
                from: (from.edge_index, from.track_index),
                to: (to.edge_index, to.track_index),
                timing_uncertain: journey.timing_inherited.get(i).copied().unwrap_or(false),
            })
        })
        .collect()
}

/// One train's path through a junction: the edge and track it arrives on
/// and the edge and track it leaves on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Movement {
    pub from: EdgeTrack,
    pub to: EdgeTrack,
}

impl JunctionPassage {
    fn movement(&self) -> Movement {
        Movement {
            from: self.from,
            to: self.to,
        }
    }
}

/// Whether two movements through the junction with display index
/// `junction` cross or merge at grade: they enter the same track from
/// different tracks, or they run opposite ways on one section, to or from
/// different sections on the other side, on paths that cross. The conflict
/// checker and the solver's junction rule both decide by this.
pub(crate) fn movements_conflict(
    junction: usize,
    a: Movement,
    b: Movement,
    ctx: &SerializableConflictContext,
) -> bool {
    let converge = a.to == b.to && a.from != b.from;
    let a_leaves_where_b_arrives = a.from.0 == b.to.0 && a.to.0 != b.from.0;
    let b_leaves_where_a_arrives = a.to.0 == b.from.0 && a.from.0 != b.to.0;
    converge
        || (a_leaves_where_b_arrives && opposing_paths_cross(junction, a, b, ctx))
        || (b_leaves_where_a_arrives && opposing_paths_cross(junction, b, a, ctx))
}

/// Whether `outward`, entering the junction from a section, and `inward`,
/// leaving it onto that section from another one, cross. On one track of
/// the shared section they always do. On two tracks each train keeps to
/// its side: under right-hand running the outward train starts on the
/// right, seen from the shared section, so the paths cross when it turns
/// left of where the inward train comes from, and the other way round
/// under left-hand running. Sides come from the tracks' bearings at the
/// junction, or from the positions of the junction and its neighbours;
/// without either they are taken to cross.
fn opposing_paths_cross(
    junction: usize,
    outward: Movement,
    inward: Movement,
    ctx: &SerializableConflictContext,
) -> bool {
    if outward.from.1 == inward.to.1 {
        return true;
    }
    let Some(branches) = ctx.junction_branches.get(&junction) else {
        return true;
    };
    let direction = |edge: usize| branches.iter().find(|(e, _)| *e == edge).map(|(_, d)| *d);
    let (Some(shared), Some(to), Some(from)) = (
        direction(outward.from.0),
        direction(outward.to.0),
        direction(inward.from.0),
    ) else {
        return true;
    };
    // Facing into the junction from the shared section.
    let facing = (-shared.0, -shared.1);
    let (to_angle, from_angle) = (rightward_angle(facing, to), rightward_angle(facing, from));
    match ctx.handedness {
        TrackHandedness::RightHand => to_angle <= from_angle,
        TrackHandedness::LeftHand => to_angle >= from_angle,
    }
}

/// The angle from `facing` to `towards`, positive to the right and
/// negative to the left in canvas coordinates (y grows downward).
fn rightward_angle(facing: (f64, f64), towards: (f64, f64)) -> f64 {
    let cross = facing.0 * towards.1 - facing.1 * towards.0;
    let dot = facing.0 * towards.0 + facing.1 * towards.1;
    cross.atan2(dot)
}

/// Junction conflicts between two journeys: conflicting movements through
/// one flat junction less than the junction clearance apart.
pub(super) fn check_junction_conflicts(
    journey1: &TrainJourney,
    journey2: &TrainJourney,
    ctx: &ConflictContext,
    results: &mut ConflictResults,
    passages1: &[JunctionPassage],
    passages2: &[JunctionPassage],
) {
    if passages1.is_empty() || passages2.is_empty() {
        return;
    }
    let clearance = ctx.junction_clearance;
    for p1 in passages1 {
        // Passages are in travel order, so their times only grow.
        let start = passages2.partition_point(|p2| p2.time_out + clearance <= p1.time_in);
        for p2 in &passages2[start..] {
            if p2.time_in >= p1.time_out + clearance {
                break;
            }
            let signalled = ctx.inside_path_blocks(journey1.line_id, (p1.from.0, p1.to.0))
                && ctx.inside_path_blocks(journey2.line_id, (p2.from.0, p2.to.0));
            let conflict = p1.station_idx == p2.station_idx
                && !signalled
                && movements_conflict(
                    p1.station_idx,
                    p1.movement(),
                    p2.movement(),
                    ctx.serializable_ctx,
                );
            if !conflict {
                continue;
            }
            let time = p1.time_in.max(p2.time_in);
            if time < BASE_MIDNIGHT {
                continue;
            }
            results.conflicts.push(Conflict {
                station1_idx: p1.station_idx,
                station2_idx: p1.station_idx,
                segment1_times: Some((p1.time_in, p1.time_out)),
                segment2_times: Some((p2.time_in, p2.time_out)),
                timing_uncertain: p1.timing_uncertain || p2.timing_uncertain,
                overlap_s: overlap_secs(
                    (p1.time_in, p1.time_out + clearance),
                    (p2.time_in, p2.time_out + clearance),
                ),
                ..Conflict::between(ConflictType::Junction, time, journey1, journey2)
            });
            if ctx.is_full(results) {
                return;
            }
        }
    }
}

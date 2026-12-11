//! Conflicting movements through flat junctions.

use super::{overlap_secs, ConflictContext, ConflictResults};
use crate::conflict::types::{Conflict, ConflictType};
use crate::constants::BASE_MIDNIGHT;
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
    let junctions = &ctx.serializable_ctx.junctions;
    if junctions.is_empty() {
        return Vec::new();
    }
    let grade_separated = &ctx.serializable_ctx.grade_separated_junctions;
    journey
        .station_times
        .iter()
        .enumerate()
        .filter(|(_, (node, _, _))| {
            junctions.contains(&node.index()) && !grade_separated.contains(&node.index())
        })
        .filter_map(|(i, &(node, time_in, time_out))| {
            let from = journey.segments.get(i.checked_sub(1)?)?;
            let to = journey.segments.get(i)?;
            Some(JunctionPassage {
                station_idx: *ctx.station_indices.get(&node)?,
                time_in,
                time_out,
                from: (from.edge_index, from.track_index),
                to: (to.edge_index, to.track_index),
                timing_uncertain: journey.timing_inherited.get(i).copied().unwrap_or(false),
            })
        })
        .collect()
}

/// Whether two movements through one junction cross or merge at grade:
/// they enter the same track from different tracks, or they run opposite
/// ways on one section and to or from different sections on the other side.
fn movements_conflict(a: &JunctionPassage, b: &JunctionPassage) -> bool {
    let converge = a.to == b.to && a.from != b.from;
    let opposing = (a.from.0 == b.to.0 && a.to.0 != b.from.0)
        || (a.to.0 == b.from.0 && a.from.0 != b.to.0);
    converge || opposing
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
            if p1.station_idx != p2.station_idx || !movements_conflict(p1, p2) {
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

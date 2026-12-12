//! Grouping of conflicts that repeat through the week.

use super::{Conflict, ConflictType};
use chrono::NaiveDateTime;
use std::collections::hash_map::Entry;
use std::collections::HashMap;

/// A gap between occurrences is the period when at least one in this many
/// gaps has it.
const PERIOD_MIN_SHARE: usize = 2;

/// Conflicts of one type at one place between trains of the same two lines
/// running the same directions.
#[derive(Debug, Clone)]
pub struct ConflictGroup {
    /// The earliest conflict of the group.
    pub first: Conflict,
    pub count: usize,
    pub first_time: NaiveDateTime,
    /// The gap between consecutive occurrences, in seconds, that at least
    /// half of the gaps share; `None` for a single conflict or when no gap
    /// is that common.
    pub period_s: Option<i64>,
    /// The longest overlap of any conflict in the group, in seconds.
    pub max_overlap_s: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Edge(usize),
    Node(usize),
}

/// A line and whether its train runs the forward route.
type Train = (uuid::Uuid, bool);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GroupKey {
    kind: ConflictType,
    place: Place,
    trains: (Train, Train),
}

impl GroupKey {
    fn of(conflict: &Conflict) -> Self {
        let a = (conflict.line1_id, conflict.forward1);
        let b = (conflict.line2_id, conflict.forward2);
        Self {
            kind: conflict.conflict_type,
            place: conflict.edge_index.map_or(Place::Node(conflict.station1_idx), Place::Edge),
            trains: if a <= b { (a, b) } else { (b, a) },
        }
    }
}

fn time_order(a: &Conflict, b: &Conflict) -> std::cmp::Ordering {
    (a.time, &a.journey1_id, &a.journey2_id).cmp(&(b.time, &b.journey1_id, &b.journey2_id))
}

/// The gap at least half of the gaps between consecutive occurrences share.
fn period_s(times: &mut [i64]) -> Option<i64> {
    times.sort_unstable();
    let gaps: Vec<i64> = times
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .filter(|gap| *gap > 0)
        .collect();
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for gap in &gaps {
        *counts.entry(*gap).or_default() += 1;
    }
    let (gap, count) = counts
        .into_iter()
        .max_by_key(|&(gap, count)| (count, std::cmp::Reverse(gap)))?;
    (count * PERIOD_MIN_SHARE >= gaps.len()).then_some(gap)
}

/// What a group keeps of its conflicts: the earliest one, the time of each
/// in seconds, and the longest overlap.
struct Tally {
    first: Conflict,
    times: Vec<i64>,
    max_overlap_s: i64,
}

impl Tally {
    fn new(conflict: &Conflict) -> Self {
        Self {
            first: conflict.clone(),
            times: vec![conflict.time.and_utc().timestamp()],
            max_overlap_s: conflict.overlap_s,
        }
    }

    fn add(&mut self, conflict: &Conflict) {
        if time_order(conflict, &self.first).is_lt() {
            self.first = conflict.clone();
        }
        self.times.push(conflict.time.and_utc().timestamp());
        self.max_overlap_s = self.max_overlap_s.max(conflict.overlap_s);
    }

    fn into_group(mut self) -> ConflictGroup {
        ConflictGroup {
            count: self.times.len(),
            first_time: self.first.time,
            period_s: period_s(&mut self.times),
            max_overlap_s: self.max_overlap_s,
            first: self.first,
        }
    }
}

/// Groups conflicts by type, edge (or node for conflicts at a node), line
/// pair and directions, one conflict at a time. It keeps a copy of each
/// group's earliest conflict and the time of each conflict, never the
/// conflicts themselves.
#[derive(Default)]
pub struct ConflictGroups {
    by_key: HashMap<GroupKey, Tally>,
}

impl ConflictGroups {
    pub fn add(&mut self, conflict: &Conflict) {
        match self.by_key.entry(GroupKey::of(conflict)) {
            Entry::Occupied(tally) => tally.into_mut().add(conflict),
            Entry::Vacant(slot) => {
                slot.insert(Tally::new(conflict));
            }
        }
    }

    /// The groups, ordered by each group's first conflict.
    #[must_use]
    pub fn into_groups(self) -> Vec<ConflictGroup> {
        let mut groups: Vec<ConflictGroup> =
            self.by_key.into_values().map(Tally::into_group).collect();
        groups.sort_by(|a, b| {
            time_order(&a.first, &b.first)
                .then_with(|| a.first.conflict_type.cmp(&b.first.conflict_type))
                .then_with(|| a.first.edge_index.cmp(&b.first.edge_index))
                .then_with(|| a.first.station1_idx.cmp(&b.first.station1_idx))
        });
        groups
    }
}

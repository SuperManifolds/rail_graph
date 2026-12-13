//! The conflict rules as periodic spacings between pattern occupations.
//!
//! An occupation is a time interval a train holds a resource: a section
//! track, a platform, a junction. Two patterns repeating every `h1` and `h2`
//! seconds meet at every difference `x + k * gcd(h1, h2)`, so one integer
//! `k` per rule captures every pair of their trains. A rule holds the
//! intervals of one pattern apart from the other's:
//!
//! - `b.start + g * k + slack >= a.end + gap`
//! - `a.start + g + slack >= b.end + g * k + gap`
//!
//! Successive trains of one pattern need `a.start + h + slack >= a.end + gap`.

use std::collections::HashMap;

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use serde::Serialize;

use super::check::conflict_context;
use super::expr::{LinExpr, Program, VarId, VarSpec};
use super::pattern::{gcd, Pattern, Patterns};
use super::whole_seconds_f64;
use crate::conflict::junction::{self, Movement};
use crate::conflict::SerializableConflictContext;
use crate::models::{Line, Project};

/// Seconds kept between occupations on top of each rule, so rounding to
/// whole seconds never makes two of them touch.
const GAP_S: f64 = 1.0;
/// Objective cost of one second of slack, far above any dwell or shift.
pub(super) const SLACK_COST: f64 = 1000.0;

/// Which conflict rule a spacing models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    /// Two trains on one single-track section (block violation, crossing).
    SingleTrack,
    /// Opposing trains on one track of a multi-track section (head-on).
    SharedTrack,
    /// Same-direction trains on one track entering or leaving closer than
    /// the minimum headway, or overtaking.
    Headway,
    /// Same-direction trains holding one block of a section at once.
    Blocks,
    /// Two trains on one platform.
    Platform,
    /// A train turning at a terminus holds its platform until it leaves.
    Turnaround,
    /// Conflicting movements through a flat junction.
    Junction,
    /// A meet at a station that cannot hold both trains.
    Meet,
}

/// Where a rule applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// Edge index of a section.
    Section(usize),
    /// Node index of a station or junction.
    Node(usize),
}

/// One rule between two patterns (or a pattern and its own next train),
/// with the slack variable that says by how much it is broken.
#[derive(Debug, Clone)]
pub(super) struct Spacing {
    pub kind: RuleKind,
    pub place: Place,
    pub first: usize,
    pub second: usize,
    pub slack: VarId,
}

#[derive(Debug, Clone)]
struct Interval {
    start: LinExpr,
    end: LinExpr,
}

impl Interval {
    fn point(at: &LinExpr) -> Self {
        Self {
            start: at.clone(),
            end: at.clone(),
        }
    }

    fn has_vars(&self) -> bool {
        self.start.has_vars() || self.end.has_vars()
    }
}

/// One interval of each side, held `gap` seconds apart.
type Pair = (Interval, Interval, f64);

struct EdgeUse {
    edge: usize,
    track: usize,
    /// Travels from the edge's source to its target.
    forward: bool,
    /// Display index of the node it enters at.
    entered_at: usize,
    span: Interval,
}

struct PlatformUse {
    node: NodeIndex,
    platform: usize,
    /// Platforms the train takes instead when `platform` is held.
    alternatives: Vec<usize>,
    /// Arrival less the platform buffer to departure plus the buffer.
    occupied: Interval,
    /// Arrival to departure.
    standing: Interval,
    arrival_edge: Option<usize>,
    departure_edge: Option<usize>,
    turnaround: bool,
}

struct JunctionUse {
    node: NodeIndex,
    from: (usize, usize),
    to: (usize, usize),
    /// Arrival to departure plus the junction clearance.
    span: Interval,
}

impl JunctionUse {
    fn movement(&self) -> Movement {
        Movement {
            from: self.from,
            to: self.to,
        }
    }
}

#[derive(Default)]
struct Occupations {
    edges: Vec<EdgeUse>,
    platforms: Vec<PlatformUse>,
    junctions: Vec<JunctionUse>,
}

/// The conflict settings the rules read.
struct Rules {
    context: SerializableConflictContext,
    station_indices: HashMap<NodeIndex, usize>,
    buffer_s: f64,
    headway_s: f64,
    clearance_s: f64,
}

impl Rules {
    fn new(project: &Project, patterns: &Patterns) -> Self {
        let lines: Vec<Line> = project
            .lines
            .iter()
            .filter(|line| patterns.list.iter().any(|p| p.line == line.id))
            .cloned()
            .collect();
        let (context, station_indices) = conflict_context(project, &lines);
        Self {
            buffer_s: whole_seconds_f64(context.minimum_separation_secs),
            headway_s: whole_seconds_f64(context.minimum_headway_secs),
            clearance_s: whole_seconds_f64(context.junction_clearance_secs),
            context,
            station_indices,
        }
    }

    fn is_single_track(&self, edge: usize) -> bool {
        self.context
            .edge_info
            .get(&edge)
            .is_some_and(|&(single, _)| single)
    }

    fn is_flat_junction(&self, node: NodeIndex) -> bool {
        self.context.junctions.contains(&node.index())
            && !self
                .context
                .grade_separated_junctions
                .contains(&node.index())
    }

    /// Whether two movements through one junction cross or merge at grade,
    /// as the conflict checker decides it (track handedness included). A
    /// junction without a display index is never checked, so it never
    /// conflicts.
    fn movements_conflict(&self, a: &JunctionUse, b: &JunctionUse) -> bool {
        let Some(&junction) = self.station_indices.get(&a.node) else {
            return false;
        };
        junction::movements_conflict(junction, a.movement(), b.movement(), &self.context)
    }

    fn block_fractions(&self, use_: &EdgeUse) -> Option<&[f64]> {
        self.context
            .edge_blocks
            .get(&use_.edge)?
            .fractions(use_.track, use_.entered_at)
    }
}

/// Build every spacing between the patterns, and each pattern's spacing to
/// its own next train.
pub(super) fn build(project: &Project, patterns: &Patterns, program: &mut Program) -> Vec<Spacing> {
    let rules = Rules::new(project, patterns);
    let occupations: Vec<Occupations> = (0..patterns.list.len())
        .map(|index| occupations(project, patterns, index, &rules))
        .collect();
    let sides: Vec<Side> = patterns
        .list
        .iter()
        .zip(&occupations)
        .enumerate()
        .map(|(index, (pattern, occupations))| Side {
            index,
            pattern,
            occupations,
        })
        .collect();
    let mut spacings = Vec::new();
    for (first, own) in sides.iter().enumerate() {
        if !own.pattern.fixed {
            own_spacings(own, &rules, program, &mut spacings);
        }
        for other in sides.iter().skip(first + 1) {
            if own.pattern.fixed && other.pattern.fixed {
                continue;
            }
            pair_spacings(own, other, &rules, program, &mut spacings);
        }
    }
    spacings
}

fn occupations(project: &Project, patterns: &Patterns, index: usize, rules: &Rules) -> Occupations {
    let pattern = &patterns.list[index];
    Occupations {
        edges: edge_uses(project, pattern, rules),
        platforms: platform_uses(patterns, index, rules),
        junctions: junction_uses(pattern, rules),
    }
}

fn edge_uses(project: &Project, pattern: &Pattern, rules: &Rules) -> Vec<EdgeUse> {
    pattern
        .segments
        .iter()
        .enumerate()
        .filter_map(|(i, segment)| {
            let (source, _) = project
                .graph
                .graph
                .edge_endpoints(EdgeIndex::new(segment.edge_index))?;
            Some(EdgeUse {
                edge: segment.edge_index,
                track: segment.track_index,
                forward: source == pattern.nodes[i],
                entered_at: *rules.station_indices.get(&pattern.nodes[i])?,
                span: Interval {
                    start: pattern.departures[i].clone(),
                    end: pattern.arrivals[i + 1].clone(),
                },
            })
        })
        .collect()
}

/// Platform occupations as the conflict checker sees them. A train turning
/// on one platform holds it from its arrival until the buffer after its next
/// train of the line leaves, which covers that train's own first stop.
fn platform_uses(patterns: &Patterns, index: usize, rules: &Rules) -> Vec<PlatformUse> {
    let pattern = &patterns.list[index];
    let last = pattern.nodes.len() - 1;
    let turns_from = patterns
        .layovers
        .iter()
        .find(|l| l.from == index && l.holds_platform);
    let starts_turned = patterns
        .layovers
        .iter()
        .any(|l| l.to == index && l.holds_platform);
    (0..pattern.nodes.len())
        .filter(|&i| !rules.context.junctions.contains(&pattern.nodes[i].index()))
        .filter(|&i| !(i == 0 && starts_turned))
        .map(|i| {
            let arrival = &pattern.arrivals[i];
            let departure = &pattern.departures[i];
            let (platform, alternatives) = match i.checked_sub(1) {
                Some(previous) => {
                    let segment = &pattern.segments[previous];
                    (segment.destination_platform, segment.alternative_platforms.destination.clone())
                }
                None => pattern.segments.first().map_or((0, Vec::new()), |s| {
                    (s.origin_platform, s.alternative_platforms.origin.clone())
                }),
            };
            let start = if i == 0 {
                arrival.clone()
            } else {
                arrival.shifted(-rules.buffer_s)
            };
            let turned = turns_from.filter(|_| i == last);
            let end = match turned {
                Some(layover) => arrival
                    .plus(&layover.expression(&patterns.list))
                    .shifted(rules.buffer_s),
                None if i == last => departure.clone(),
                None => departure.shifted(rules.buffer_s),
            };
            PlatformUse {
                node: pattern.nodes[i],
                platform,
                alternatives,
                occupied: Interval { start, end },
                standing: Interval {
                    start: arrival.clone(),
                    end: departure.clone(),
                },
                arrival_edge: i.checked_sub(1).map(|p| pattern.segments[p].edge_index),
                departure_edge: pattern.segments.get(i).map(|s| s.edge_index),
                turnaround: turned.is_some(),
            }
        })
        .collect()
}

fn junction_uses(pattern: &Pattern, rules: &Rules) -> Vec<JunctionUse> {
    (1..pattern.segments.len())
        .filter(|&i| rules.is_flat_junction(pattern.nodes[i]))
        .map(|i| {
            let (from, to) = (&pattern.segments[i - 1], &pattern.segments[i]);
            JunctionUse {
                node: pattern.nodes[i],
                from: (from.edge_index, from.track_index),
                to: (to.edge_index, to.track_index),
                span: Interval {
                    start: pattern.arrivals[i].clone(),
                    end: pattern.departures[i].shifted(rules.clearance_s),
                },
            }
        })
        .collect()
}

/// One side of a spacing.
struct Side<'a> {
    index: usize,
    pattern: &'a Pattern,
    occupations: &'a Occupations,
}

/// How two uses of one section track are kept apart.
fn edge_rule(a: &EdgeUse, b: &EdgeUse, rules: &Rules) -> (RuleKind, Vec<Pair>) {
    let single = rules.is_single_track(a.edge);
    let whole = || vec![(a.span.clone(), b.span.clone(), GAP_S)];
    if a.forward != b.forward {
        let kind = if single {
            RuleKind::SingleTrack
        } else {
            RuleKind::SharedTrack
        };
        return (kind, whole());
    }
    if let Some(fractions) = rules.block_fractions(a) {
        return (RuleKind::Blocks, block_pairs(a, b, fractions));
    }
    if single {
        return (RuleKind::SingleTrack, whole());
    }
    let entries = (
        Interval::point(&a.span.start),
        Interval::point(&b.span.start),
        rules.headway_s,
    );
    let exits = (
        Interval::point(&a.span.end),
        Interval::point(&b.span.end),
        rules.headway_s,
    );
    (RuleKind::Headway, vec![entries, exits])
}

/// Each block's hold, the head moving at the section's average speed.
fn block_pairs(a: &EdgeUse, b: &EdgeUse, fractions: &[f64]) -> Vec<Pair> {
    let bounds: Vec<f64> = std::iter::once(0.0)
        .chain(fractions.iter().copied())
        .chain(std::iter::once(1.0))
        .collect();
    let hold = |span: &Interval, from: f64, to: f64| Interval {
        start: span.start.towards(&span.end, from),
        end: span.start.towards(&span.end, to),
    };
    bounds
        .windows(2)
        .map(|w| (hold(&a.span, w[0], w[1]), hold(&b.span, w[0], w[1]), GAP_S))
        .collect()
}

/// Whether two trains at one station meet there on single track and the
/// station cannot hold them both on different platforms among their own and
/// their alternatives (long enough for them, when the project checks
/// platform lengths).
fn bad_meet(
    a: &PlatformUse,
    b: &PlatformUse,
    lines: (uuid::Uuid, uuid::Uuid),
    rules: &Rules,
) -> bool {
    let single_meet = |arrival: Option<usize>, departure: Option<usize>| matches!((arrival, departure), (Some(x), Some(y)) if x == y && rules.is_single_track(x));
    if !(single_meet(a.arrival_edge, b.departure_edge)
        || single_meet(b.arrival_edge, a.departure_edge))
    {
        return false;
    }
    let station = rules
        .station_indices
        .get(&a.node)
        .and_then(|i| rules.context.stations.get(i))
        .filter(|s| s.can_host_meet());
    let Some(station) = station else { return true };
    let too_long = |line: uuid::Uuid, platform: usize| {
        let train = rules.context.train_lengths_m.get(&line);
        rules.context.check_platform_length
            && matches!((train, station.platform_length_m(platform)), (Some(t), Some(p)) if *t > p)
    };
    !a.candidates().any(|pa| {
        b.candidates()
            .any(|pb| pa != pb && !too_long(lines.0, pa) && !too_long(lines.1, pb))
    })
}

impl PlatformUse {
    /// Its platform, then its alternatives.
    fn candidates(&self) -> impl Iterator<Item = usize> + '_ {
        std::iter::once(self.platform).chain(self.alternatives.iter().copied())
    }

    /// Whether it holds its platform for itself: it has no alternative to
    /// move to. A stop with alternatives is left to the conflict check,
    /// which assigns them across every train.
    fn holds_its_platform(&self) -> bool {
        self.alternatives.is_empty()
    }
}

/// Spacings between two different patterns.
fn pair_spacings(
    a: &Side,
    b: &Side,
    rules: &Rules,
    program: &mut Program,
    spacings: &mut Vec<Spacing>,
) {
    let period = whole_seconds_f64(gcd(a.pattern.headway_s, b.pattern.headway_s));
    let mut add = |kind, place, pairs: Vec<Pair>| {
        if let Some(spacing) =
            add_spacing(program, (kind, place), (a.index, b.index), period, &pairs)
        {
            spacings.push(spacing);
        }
    };
    for u in &a.occupations.edges {
        for v in b
            .occupations
            .edges
            .iter()
            .filter(|v| v.edge == u.edge && v.track == u.track)
        {
            let (kind, pairs) = edge_rule(u, v, rules);
            add(kind, Place::Section(u.edge), pairs);
        }
    }
    let ignore_same_way = rules.context.ignore_same_direction_platform_conflicts;
    for u in &a.occupations.platforms {
        for v in b.occupations.platforms.iter().filter(|v| v.node == u.node) {
            let place = Place::Node(u.node.index());
            if v.platform == u.platform && u.holds_its_platform() && v.holds_its_platform() {
                if ignore_same_way && u.arrival_edge.is_some() && u.arrival_edge == v.arrival_edge {
                    continue;
                }
                let kind = if u.turnaround || v.turnaround {
                    RuleKind::Turnaround
                } else {
                    RuleKind::Platform
                };
                add(
                    kind,
                    place,
                    vec![(u.occupied.clone(), v.occupied.clone(), GAP_S)],
                );
            } else if bad_meet(u, v, (a.pattern.line, b.pattern.line), rules) {
                add(
                    RuleKind::Meet,
                    place,
                    vec![(u.standing.clone(), v.standing.clone(), GAP_S)],
                );
            }
        }
    }
    for u in &a.occupations.junctions {
        for v in b
            .occupations
            .junctions
            .iter()
            .filter(|v| v.node == u.node && rules.movements_conflict(u, v))
        {
            add(
                RuleKind::Junction,
                Place::Node(u.node.index()),
                vec![(u.span.clone(), v.span.clone(), GAP_S)],
            );
        }
    }
}

/// Spacings between successive trains of one pattern. Two trains of one
/// pattern make the same movement through a junction, which never conflicts.
fn own_spacings(a: &Side, rules: &Rules, program: &mut Program, spacings: &mut Vec<Spacing>) {
    let period = whole_seconds_f64(a.pattern.headway_s);
    let mut add = |kind, place, pairs: Vec<Pair>| {
        if let Some(spacing) = add_own_spacing(program, (kind, place), a.index, period, &pairs) {
            spacings.push(spacing);
        }
    };
    for u in &a.occupations.edges {
        let (kind, pairs) = edge_rule(u, u, rules);
        add(kind, Place::Section(u.edge), pairs);
    }
    for u in a.occupations.platforms.iter().filter(|u| u.holds_its_platform()) {
        let kind = if u.turnaround {
            RuleKind::Turnaround
        } else {
            RuleKind::Platform
        };
        add(
            kind,
            Place::Node(u.node.index()),
            vec![(u.occupied.clone(), u.occupied.clone(), GAP_S)],
        );
    }
}

/// The two rows of one pair at modulo integer `k`, without slack:
/// how far each is from holding.
fn pair_rows(pair: &Pair, period: f64, k: &LinExpr) -> [LinExpr; 2] {
    let (a, b, gap) = pair;
    let shift = k.scaled(period);
    let after = b.start.plus(&shift).minus(&a.end).shifted(-gap);
    let before = a
        .start
        .shifted(period)
        .minus(&b.end)
        .minus(&shift)
        .shifted(-gap);
    [after, before]
}

/// The modulo integer's range: the differences between the two sides,
/// over every variable's bounds, give at most a period either way.
fn modulo_range(pairs: &[Pair], period: f64, vars: &[VarSpec]) -> (f64, f64) {
    let (low, high) = pairs.iter().fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(low, high), (a, b, _)| {
            let (l, h) = b.start.minus(&a.start).range(vars);
            (low.min(l), high.max(h))
        },
    );
    ((-high / period).floor() - 1.0, (-low / period).ceil() + 1.0)
}

/// The modulo integer that needs the least slack at the starting values,
/// and that slack.
fn best_start(
    pairs: &[Pair],
    period: f64,
    (low, high): (f64, f64),
    vars: &[VarSpec],
) -> (f64, f64) {
    let starts: Vec<[f64; 4]> = pairs
        .iter()
        .map(|(a, b, gap)| {
            let start = |e: &LinExpr| e.eval_initial(vars);
            [
                start(&a.start),
                start(&a.end) + gap,
                start(&b.start),
                start(&b.end) + gap,
            ]
        })
        .collect();
    let needed = |k: f64| {
        starts
            .iter()
            .fold(0.0_f64, |most, [a_start, a_end, b_start, b_end]| {
                let after = b_start + period * k - a_end;
                let before = a_start + period - b_end - period * k;
                most.max(-after).max(-before)
            })
    };
    let mut best = (low, needed(low));
    let mut k = low + 1.0;
    while k <= high {
        let slack = needed(k);
        if slack < best.1 {
            best = (k, slack);
        }
        k += 1.0;
    }
    best
}

fn add_spacing(
    program: &mut Program,
    (kind, place): (RuleKind, Place),
    (first, second): (usize, usize),
    period: f64,
    pairs: &[Pair],
) -> Option<Spacing> {
    if !pairs.iter().any(|(a, b, _)| a.has_vars() || b.has_vars()) {
        return None;
    }
    let range = modulo_range(pairs, period, &program.vars);
    let (k_start, slack_start) = best_start(pairs, period, range, &program.vars);
    let k = program.add_var(VarSpec {
        initial: k_start,
        ..VarSpec::integer(range.0, range.1, 0.0)
    });
    let slack = program.add_var(VarSpec {
        initial: slack_start.max(0.0),
        ..VarSpec::non_negative(SLACK_COST)
    });
    for pair in pairs {
        for row in pair_rows(pair, period, &LinExpr::var(k)) {
            program.require(row.plus(&LinExpr::var(slack)));
        }
    }
    Some(Spacing {
        kind,
        place,
        first,
        second,
        slack,
    })
}

fn add_own_spacing(
    program: &mut Program,
    (kind, place): (RuleKind, Place),
    index: usize,
    period: f64,
    pairs: &[Pair],
) -> Option<Spacing> {
    if !pairs.iter().any(|(a, _, _)| a.has_vars()) {
        return None;
    }
    let rows: Vec<LinExpr> = pairs
        .iter()
        .map(|(a, _, gap)| a.start.shifted(period).minus(&a.end).shifted(-gap))
        .collect();
    let needed = rows.iter().fold(0.0_f64, |most, row| {
        most.max(-row.eval_initial(&program.vars))
    });
    let slack = program.add_var(VarSpec {
        initial: needed,
        ..VarSpec::non_negative(SLACK_COST)
    });
    for row in rows {
        program.require(row.plus(&LinExpr::var(slack)));
    }
    Some(Spacing {
        kind,
        place,
        first: index,
        second: index,
        slack,
    })
}
